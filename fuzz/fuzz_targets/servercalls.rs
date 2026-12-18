//! Sequences of servercalls, from arbitrary bytes, through the server's
//! dispatcher, its guests simulated processes whose memory is a byte
//! vector (`hyclone_server_core::fuzzing::Servercalls`, which documents
//! the encoding). The server must never panic, abort, allocate without
//! bound or hang, and once every connection has ended nothing may be left:
//! no team, connection, port, semaphore, area, shared file, I/O context or
//! pending request.
//!
//! Each input gets a new server, with the standard volumes of a scratch
//! prefix and a scratch shared-memory directory under `$TMPDIR`. Guests
//! may mount and change host directories as in the server, so run it as a
//! user that can write nothing that matters (README.md).

#![no_main]

use std::sync::OnceLock;

use hyclone_server_core::fuzzing::Servercalls;
use libfuzzer_sys::fuzz_target;

fn driver() -> &'static Servercalls {
    static DRIVER: OnceLock<Servercalls> = OnceLock::new();
    DRIVER.get_or_init(|| {
        let scratch =
            std::env::temp_dir().join(format!("hyclone-fuzz-servercalls-{}", std::process::id()));
        let shm = scratch.join("shm");
        std::fs::create_dir_all(&shm).expect("a scratch directory");
        Servercalls::new()
            .with_vfs(&scratch.join("prefix"))
            .with_shared_memory(&shm)
    })
}

fuzz_target!(|data: &[u8]| {
    driver().run(data);
});
