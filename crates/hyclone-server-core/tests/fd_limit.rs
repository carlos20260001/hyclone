//! The server against its open-file limit, in a test binary of its own: it
//! lowers this process's soft `RLIMIT_NOFILE`, which the server and its
//! guest (this process) share.
//!
//! Each guest thread costs the server its connection's socket, the peer's
//! pidfd and the thread's own pidfd (the thread table's handle). When the
//! thread pidfd cannot be opened for want of descriptors, `connect` answers
//! `B_NO_MORE_FDS`, not a refused claim, and the server goes on serving.

use std::{
    fs::File,
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

use haiku_abi::{B_BAD_VALUE, B_NO_MORE_FDS};
use hyclone_proto::{REPLY_SIZE, Request, ServercallId as Call, decode_reply};
use hyclone_server_core::{RuntimeDir, Server};

struct Harness {
    dir: PathBuf,
    path: PathBuf,
}

impl Harness {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hcfds-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let runtime = RuntimeDir::open(&dir.join("run")).unwrap();
        let listener = runtime.listen().unwrap();
        let server = Arc::new(Server::new(1));
        thread::spawn(move || server.serve(&listener));
        let path = runtime.path().join(hyclone_server_core::SOCKET);
        Self { dir, path }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct Client(UnixStream);

impl Client {
    fn call(&mut self, call: Call, args: &[i64]) -> i64 {
        let mut words = [0i64; 6];
        words[..args.len()].copy_from_slice(args);
        self.0
            .write_all(&Request::new(call, words).encode())
            .unwrap();
        let mut reply = [0u8; REPLY_SIZE];
        self.0.read_exact(&mut reply).unwrap();
        decode_reply(reply)
    }
}

fn pid() -> i64 {
    i64::from(std::process::id())
}

fn tid() -> i64 {
    // SAFETY: gettid has no preconditions.
    i64::from(unsafe { libc::gettid() })
}

fn err(code: i32) -> i64 {
    i64::from(code)
}

fn limits() -> libc::rlimit {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit writes the one rlimit passed, which lives for the
    // call.
    let result = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) };
    assert_eq!(result, 0);
    limit
}

fn set_soft_limit(soft: libc::rlim_t) {
    let limit = libc::rlimit {
        rlim_cur: soft,
        rlim_max: limits().rlim_max,
    };
    // SAFETY: setrlimit reads the one rlimit passed, which lives for the
    // call.
    let result = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit) };
    assert_eq!(result, 0);
}

/// Opens descriptors until the process has none left; returns them.
fn use_every_descriptor() -> Vec<File> {
    let mut held = Vec::new();
    loop {
        match File::open("/dev/null") {
            Ok(file) => held.push(file),
            Err(error) => {
                assert_eq!(error.raw_os_error(), Some(libc::EMFILE), "{error}");
                return held;
            }
        }
        assert!(held.len() < 4096, "the lowered limit holds");
    }
}

/// With every descriptor in use, a thread's `connect` answers
/// `B_NO_MORE_FDS` (the server cannot take the thread's handle), the
/// server goes on serving, and the same connection connects once
/// descriptors are free again.
#[test]
fn a_claim_without_descriptors_is_no_more_fds() {
    let harness = Harness::new();
    let mut main = Client(UnixStream::connect(&harness.path).unwrap());
    assert_eq!(main.call(Call::Connect, &[pid(), tid()]), 0);
    set_soft_limit(256);

    // Accepted and served before the descriptors run out: a call before
    // `connect` has an answer.
    let mut late = Client(UnixStream::connect(&harness.path).unwrap());
    assert_eq!(late.call(Call::GetServerPid, &[]), err(B_BAD_VALUE));
    let held = use_every_descriptor();
    let starved = late.call(Call::Connect, &[pid(), tid()]);
    let serving = main.call(Call::GetServerPid, &[]);
    drop(held);
    let after = late.call(Call::Connect, &[pid(), tid()]);
    assert_eq!(
        (starved, serving, after),
        (err(B_NO_MORE_FDS), pid(), 0),
        "connect with no descriptor left, the server meanwhile, connect after"
    );
}
