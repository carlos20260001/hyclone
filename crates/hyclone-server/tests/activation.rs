//! Socket activation end to end, as systemd does it: a listening socket as
//! fd 3, `LISTEN_PID` set to the server's own pid and `LISTEN_FDS` to 1. The
//! server must serve on that socket and make none of its own.

use std::{
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::PermissionsExt,
            net::{UnixListener, UnixStream},
            process::CommandExt,
        },
    },
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[test]
fn the_server_serves_on_the_socket_it_is_handed() {
    let dir = std::env::temp_dir().join(format!("hcactivation-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = dir.join("activated.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let fd = listener.as_raw_fd();

    // `sh` sets LISTEN_PID to its own pid, which `exec` hands to the server.
    let mut command = Command::new("sh");
    command
        .args([
            "-c",
            "LISTEN_PID=$$ LISTEN_FDS=1 exec \"$0\" --foreground",
            env!("CARGO_BIN_EXE_hyclone_server"),
        ])
        .env("HYCLONE_RUNTIME_DIR", dir.join("runtime"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    // SAFETY: dup2 and fcntl are async-signal-safe; between fork and exec
    // they only put the listener at fd 3 without close-on-exec, as systemd
    // does. When the listener already is fd 3, dup2 does nothing, not even
    // clear close-on-exec, so the flag is cleared directly.
    unsafe {
        command.pre_exec(move || {
            let result = if fd == 3 {
                libc::fcntl(3, libc::F_SETFD, 0)
            } else {
                libc::dup2(fd, 3)
            };
            if result < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut server = command.spawn().unwrap();

    // A request on the handed socket gets a reply word: the server serves
    // there. (Unconnected, the reply is an error status; any reply will do.)
    let deadline = Instant::now() + Duration::from_secs(10);
    let reply = loop {
        let attempt = UnixStream::connect(&socket).and_then(|mut stream| {
            stream.set_read_timeout(Some(Duration::from_secs(5)))?;
            stream.write_all(&[0u8; 56])?;
            let mut reply = [0u8; 8];
            stream.read_exact(&mut reply)?;
            Ok(reply)
        });
        match attempt {
            Ok(reply) => break reply,
            Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
            Err(e) => panic!("no reply on the handed socket: {e}"),
        }
    };
    let made_its_own = dir.join("runtime/server.sock").exists();

    server.kill().unwrap();
    let output = server.wait_with_output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(reply.len(), 8);
    assert!(
        !made_its_own,
        "the server made its own socket: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
