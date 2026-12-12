//! `hyclone_server`, the Rust server (docs/rust/ARCHITECTURE.md §16).
//!
//! ```text
//! hyclone_server --foreground
//! ```
//!
//! Only `--foreground` is supported: it is how the systemd user unit and the
//! tests run the server. Detaching (the C++ server's default) and starting
//! `launch_daemon` are not ported yet.

use std::{process::ExitCode, sync::Arc, thread};

use hyclone_server_core::{RuntimeDir, SHM, Server, default_path};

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
    let server = Arc::new(Server::new(workers).with_shared_memory(shm, &runtime.path().join(SHM)));
    server.serve(&listener);
    ExitCode::SUCCESS
}
