//! `hyclone_server`, the Rust server (docs/rust/ARCHITECTURE.md §16, §24).
//!
//! ```text
//! hyclone_server [--foreground]
//! ```
//!
//! As the C++ server: without `--foreground` it detaches before its socket
//! exists; with it (how the systemd user unit and the tests run it) it
//! stays attached. Either way it logs to its standard error stream only
//! and keeps no log file (the C++ server wrote `server.log` in the runtime
//! directory when detached). A socket passed by systemd is used either
//! way.
//!
//! The prefix is `$HPREFIX`, or `$HOME/.hprefix`, as for the C++ server.
//! Its `boot/system/etc/passwd` and `group` are rewritten from the user map
//! (the host's `/etc/passwd` and `/etc/group`), then its packagefs volumes
//! are extracted before the server answers calls (the socket already
//! listens: a client's calls wait for the set-up), and `ramfs` volumes
//! live in the runtime directory's `ramfs/`. Then `launch_daemon` is
//! started through the `haiku_loader` next to this binary, as the C++
//! server does. Without a prefix (`$HPREFIX` unset and no `~/.hprefix`),
//! the server runs without the file-system calls, which answer `ENOSYS`,
//! and starts no `launch_daemon`; the C++ server refuses to start.

use std::{
    path::{Path, PathBuf},
    process::{Command, ExitCode},
    sync::Arc,
    thread,
};

use hyclone_server_core::{RuntimeDir, SHM, Server, default_path, raise_open_files_limit};
use hyclone_vfs::{HostDb, UserMap, Vfs, write_user_files};

// The server core's simulated guests (its fuzz driver's processes, whose
// identity and memory are made up) exist only in its own tests and in fuzz
// builds. The server must never be built with them.
#[cfg(fuzzing)]
compile_error!("hyclone_server cannot be built with cfg(fuzzing): it would have simulated guests");
const _: () = assert!(
    !hyclone_server_core::fuzzing::SIMULATED_GUESTS,
    "the server core was built with simulated guests"
);

/// The prefix's host directory: `$HPREFIX` (created if missing), else
/// `$HOME/.hprefix` if it exists; canonical.
fn prefix() -> Option<PathBuf> {
    if let Some(prefix) = std::env::var_os("HPREFIX") {
        let _ = std::fs::create_dir_all(&prefix);
        return std::fs::canonicalize(prefix).ok();
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    std::fs::canonicalize(home.join(".hprefix")).ok()
}

/// The directory this binary is in (`<install>/bin`).
fn bin_dir() -> Option<PathBuf> {
    let exe = std::fs::canonicalize("/proc/self/exe").ok()?;
    Some(exe.parent()?.to_path_buf())
}

/// The `libroot.so` copied into extracted packages: `lib/libroot.so` of
/// the installation this binary is in (`<prefix>/bin/hyclone_server`), as
/// the C++ `server_replace_libroot` finds it.
fn libroot() -> Option<PathBuf> {
    Some(bin_dir()?.parent()?.join("lib/libroot.so"))
}

/// The user map of the host's users (the C++ `server_setup_usermap`); the
/// minimal one if the host's files cannot be read (the C++ server does not
/// start then).
fn user_map() -> (UserMap, Option<HostDb>) {
    let me = UserMap::of_this_process();
    match HostDb::read(me.host_owner()) {
        Ok(db) => (UserMap::of_host(&db), Some(db)),
        Err(e) => {
            eprintln!(
                "hyclone_server: cannot read the host's users ({e}): only the owner is mapped"
            );
            (me, None)
        }
    }
}

/// Starts `launch_daemon` as the C++ server does: `haiku_loader` from this
/// binary's directory, with the server's environment and streams. A thread
/// waits for it, so it does not stay a zombie, and logs how it ended.
fn start_launch_daemon(bin: &Path) {
    let loader = bin.join("haiku_loader");
    eprintln!("Starting launch_daemon");
    match Command::new(&loader)
        .arg("/boot/system/servers/launch_daemon")
        .spawn()
    {
        Ok(mut child) => {
            let waiter = thread::Builder::new()
                .name("launch_daemon".into())
                .spawn(move || match child.wait() {
                    Ok(status) => eprintln!("launch_daemon ended: {status}"),
                    Err(e) => eprintln!("launch_daemon: cannot wait for it: {e}"),
                });
            if let Err(e) = waiter {
                eprintln!("launch_daemon: no thread to wait for it: {e}");
            }
        }
        Err(e) => eprintln!("Cannot start launch_daemon ({}): {e}", loader.display()),
    }
}

fn main() -> ExitCode {
    let foreground = std::env::args().skip(1).any(|a| a == "--foreground");

    let path = default_path();
    let runtime = match RuntimeDir::open(&path) {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("hyclone_server: {e}");
            return ExitCode::FAILURE;
        }
    };
    let shm = match runtime.prepare_shm() {
        Ok(shm) => shm,
        Err(e) => {
            eprintln!("hyclone_server: {e}");
            return ExitCode::FAILURE;
        }
    };
    // Resolved before detaching, which moves to `/`.
    let prefix = prefix();
    let bin = bin_dir();
    let activated = runtime.take_activation();
    if !foreground && let Err(e) = runtime.detach() {
        eprintln!("hyclone_server: {e}");
        return ExitCode::FAILURE;
    }
    let listener = match activated.map_or_else(|| runtime.listen(), Ok) {
        Ok(listener) => listener,
        Err(e) => {
            eprintln!("hyclone_server: {e}");
            return ExitCode::FAILURE;
        }
    };

    let workers = thread::available_parallelism().map_or(4, |n| n.get());
    eprintln!(
        "HyClone server (Rust) listening in {} (pid {})",
        runtime.path().display(),
        std::process::id()
    );
    let (users, host_db) = user_map();
    let mut server = Server::new(workers)
        .with_shared_memory(shm, &runtime.path().join(SHM))
        .with_users(users.clone())
        .with_shutdown();
    let has_prefix = prefix.is_some();
    match prefix {
        Some(prefix) => {
            if let Some(db) = &host_db
                && let Err(e) = write_user_files(&prefix, &users, db)
            {
                eprintln!("hyclone_server: cannot write the prefix's passwd and group: {e}");
                return ExitCode::FAILURE;
            }
            let mut vfs = Vfs::new(users);
            match runtime.prepare_ramfs() {
                Ok((fd, path)) => vfs = vfs.with_ramfs(fd, &path),
                Err(e) => eprintln!("hyclone_server: no ramfs volumes: {e}"),
            }
            if let Some(libroot) = libroot() {
                vfs = vfs.with_libroot(&libroot);
            }
            if let Err(e) = vfs.mount_standard(&prefix) {
                eprintln!("hyclone_server: cannot set up {}: {e}", prefix.display());
                return ExitCode::FAILURE;
            }
            eprintln!("Prefix: {}", prefix.display());
            server = server.with_vfs(vfs);
        }
        None => eprintln!("hyclone_server: no prefix (HPREFIX): file-system calls disabled"),
    }
    let server = Arc::new(server);
    if has_prefix && let Some(bin) = bin {
        start_launch_daemon(&bin);
    }
    // Raised after launch_daemon started, so that it and the guests it
    // starts keep the usual limit (select() takes descriptors below 1024).
    match raise_open_files_limit() {
        Ok(limit) => eprintln!("hyclone_server: open files limit {limit}"),
        Err(e) => eprintln!("hyclone_server: open files limit not raised: {e}"),
    }
    server.serve(&listener);
    ExitCode::SUCCESS
}
