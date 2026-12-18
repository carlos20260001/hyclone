//! `hyclone_server`, the Rust server (docs/rust/ARCHITECTURE.md §16).
//!
//! ```text
//! hyclone_server --foreground
//! ```
//!
//! Only `--foreground` is supported: it is how the systemd user unit and the
//! tests run the server. Detaching (the C++ server's default) and starting
//! `launch_daemon` are not ported yet.
//!
//! The prefix is `$HPREFIX`, or `$HOME/.hprefix`, as for the C++ server.
//! Its packagefs volumes are extracted before the server answers calls
//! (the socket already listens: a client's calls wait for the set-up), and
//! `ramfs` volumes live in the runtime directory's `ramfs/`.
//! Without one (`$HPREFIX` unset and no `~/.hprefix`), the server runs
//! without the file-system calls, which answer `ENOSYS`; the C++ server
//! refuses to start.

use std::{path::PathBuf, process::ExitCode, sync::Arc, thread};

use hyclone_server_core::{RuntimeDir, SHM, Server, default_path};
use hyclone_vfs::{UserMap, Vfs};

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

/// The `libroot.so` copied into extracted packages: `lib/libroot.so` of
/// the installation this binary is in (`<prefix>/bin/hyclone_server`), as
/// the C++ `server_replace_libroot` finds it.
fn libroot() -> Option<PathBuf> {
    let exe = std::fs::canonicalize("/proc/self/exe").ok()?;
    Some(exe.parent()?.parent()?.join("lib/libroot.so"))
}

fn main() -> ExitCode {
    let foreground = std::env::args().skip(1).any(|a| a == "--foreground");
    if !foreground {
        eprintln!("hyclone_server: only --foreground is supported by this server yet");
        return ExitCode::from(2);
    }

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
    let listener = match runtime.listen() {
        Ok(listener) => listener,
        Err(e) => {
            eprintln!("hyclone_server: {e}");
            return ExitCode::FAILURE;
        }
    };

    let workers = thread::available_parallelism().map_or(4, |n| n.get());
    eprintln!(
        "HyClone server (Rust) listening in {}",
        runtime.path().display()
    );
    let mut server = Server::new(workers).with_shared_memory(shm, &runtime.path().join(SHM));
    match prefix() {
        Some(prefix) => {
            let mut vfs = Vfs::new(UserMap::of_this_process());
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
    server.serve(&listener);
    ExitCode::SUCCESS
}
