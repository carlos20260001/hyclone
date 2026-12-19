//! How the binary starts (R2g, as the C++ server): it detaches without
//! `--foreground` and logs to `server.log` in the runtime directory, it
//! writes the prefix's `passwd` and `group`, and it starts `launch_daemon`
//! through the `haiku_loader` next to it.

use std::{
    fs,
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hcstartup-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = Command::new("chmod")
            .arg("-R")
            .arg("u+rwx")
            .arg(&self.0)
            .status();
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Waits up to 60 s for `done` to hold.
fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(50));
    }
}

/// A reply word to an (unconnected) request on `socket`.
fn answers(socket: &Path) -> bool {
    UnixStream::connect(socket)
        .and_then(|mut stream| {
            stream.set_read_timeout(Some(Duration::from_secs(5)))?;
            stream.write_all(&[0u8; 56])?;
            let mut reply = [0u8; 8];
            stream.read_exact(&mut reply)
        })
        .is_ok()
}

/// The pid in the log's "listening in ... (pid N)" line.
fn logged_pid(log: &str) -> Option<i32> {
    let line = log.lines().find(|line| line.contains(" listening in "))?;
    let start = line.rfind("(pid ")? + 5;
    line.get(start..line.len() - 1)?.parse().ok()
}

/// The pids of processes whose environment names `runtime` as their
/// runtime directory.
fn servers_of(runtime: &Path) -> Vec<i32> {
    let wanted = format!("HYCLONE_RUNTIME_DIR={}", runtime.display());
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
        .filter(|pid| {
            fs::read(format!("/proc/{pid}/environ")).is_ok_and(|environ| {
                environ
                    .split(|&b| b == 0)
                    .any(|var| var == wanted.as_bytes())
            })
        })
        .collect()
}

fn kill(pid: i32) {
    let _ = Command::new("kill").arg(pid.to_string()).status();
}

#[test]
fn without_foreground_the_server_detaches_and_logs_to_the_runtime_directory() {
    let scratch = Scratch::new();
    let runtime = scratch.0.join("runtime");
    let home = scratch.0.join("home");
    fs::create_dir_all(&home).unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_hyclone_server"))
        .env("HYCLONE_RUNTIME_DIR", &runtime)
        .env_remove("HPREFIX")
        .env("HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    // The process started returns at once: a detached one serves.
    assert!(status.success());
    let log = runtime.join("server.log");
    wait_for("the detached server's log", || {
        fs::read_to_string(&log).is_ok_and(|text| logged_pid(&text).is_some())
    });
    let pid = logged_pid(&fs::read_to_string(&log).unwrap()).unwrap();
    let socket = runtime.join("server.sock");
    wait_for("the detached server's answer", || answers(&socket));
    let mode = fs::metadata(&log).unwrap().permissions().mode();
    let found = servers_of(&runtime);
    kill(pid);
    assert_eq!(mode & 0o777, 0o600);
    // The serving process is the logged one, and the only one left.
    assert_eq!(found, vec![pid]);
}

#[test]
fn a_symlink_in_place_of_the_log_is_not_followed() {
    let scratch = Scratch::new();
    let runtime = scratch.0.join("runtime");
    fs::create_dir_all(&runtime).unwrap();
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
    let outside = scratch.0.join("outside");
    fs::write(&outside, "keep").unwrap();
    std::os::unix::fs::symlink(&outside, runtime.join("server.log")).unwrap();
    let home = scratch.0.join("home");
    fs::create_dir_all(&home).unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_hyclone_server"))
        .env("HYCLONE_RUNTIME_DIR", &runtime)
        .env_remove("HPREFIX")
        .env("HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    let socket = runtime.join("server.sock");
    wait_for("the detached server's answer", || answers(&socket));
    assert_eq!(fs::read_to_string(&outside).unwrap(), "keep");
    // No log, so its pid is found through its environment.
    for pid in servers_of(&runtime) {
        kill(pid);
    }
}

#[test]
fn launch_daemon_is_started_through_the_loader_next_to_the_server() {
    let scratch = Scratch::new();
    // An installation: the server and a stand-in loader in `bin/`.
    let bin = scratch.0.join("install/bin");
    fs::create_dir_all(&bin).unwrap();
    let server = bin.join("hyclone_server");
    if fs::hard_link(env!("CARGO_BIN_EXE_hyclone_server"), &server).is_err() {
        fs::copy(env!("CARGO_BIN_EXE_hyclone_server"), &server).unwrap();
    }
    let started = scratch.0.join("started");
    fs::write(
        bin.join("haiku_loader"),
        format!(
            "#!/bin/sh\necho \"$@\" > {}.tmp && mv {}.tmp {}\n",
            started.display(),
            started.display(),
            started.display()
        ),
    )
    .unwrap();
    fs::set_permissions(bin.join("haiku_loader"), fs::Permissions::from_mode(0o755)).unwrap();
    let prefix = scratch.0.join("prefix");
    let mut child = Command::new(&server)
        .arg("--foreground")
        .env("HYCLONE_RUNTIME_DIR", scratch.0.join("runtime"))
        .env("HPREFIX", &prefix)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for("launch_daemon", || started.exists());
    let args = fs::read_to_string(&started).unwrap();
    // The prefix's user files were written before.
    let passwd = fs::read_to_string(prefix.join("boot/system/etc/passwd")).unwrap();
    let group = fs::read_to_string(prefix.join("boot/system/etc/group")).unwrap();
    thread::sleep(Duration::from_millis(200));
    child.kill().unwrap();
    let output = child.wait_with_output().unwrap();
    let log = String::from_utf8_lossy(&output.stderr);
    assert_eq!(args.trim(), "/boot/system/servers/launch_daemon");
    assert!(
        passwd.lines().any(|line| line.contains(":x:0:0:")),
        "{passwd}"
    );
    assert!(group.lines().any(|line| line.contains(":x:0:")), "{group}");
    assert!(log.contains("launch_daemon ended: exit status: 0"), "{log}");
}
