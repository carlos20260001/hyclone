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
//! Without one (`$HPREFIX` unset and no `~/.hprefix`), the server runs
//! without the file-system calls, which answer `ENOSYS`; the C++ server
//! refuses to start.

use std::{path::PathBuf, process::ExitCode, sync::Arc, thread};

use hyclone_server_core::{RuntimeDir, SHM, Server, default_path};
use hyclone_vfs::{UserMap, Vfs};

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
        Some(prefix) => match Vfs::standard(&prefix, UserMap::of_this_process()) {
            Ok(vfs) => {
                eprintln!("Prefix: {}", prefix.display());
                server = server.with_vfs(vfs);
            }
            Err(e) => {
                eprintln!("hyclone_server: cannot set up {}: {e}", prefix.display());
                return ExitCode::FAILURE;
            }
        },
        None => eprintln!("hyclone_server: no prefix (HPREFIX): file-system calls disabled"),
    }
    let server = Arc::new(server);
    server.serve(&listener);
    ExitCode::SUCCESS
}
