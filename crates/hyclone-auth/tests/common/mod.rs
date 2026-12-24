//! Helpers shared by the test binaries.

use std::{os::unix::net::UnixStream, sync::mpsc, thread, time::Duration};

use hyclone_auth::{Peer, Registry};

/// How long a test waits for a thread's pidfd event before it fails.
pub const END_TIMEOUT: Duration = Duration::from_secs(10);

pub fn gettid() -> i32 {
    // SAFETY: gettid has no preconditions.
    unsafe { libc::gettid() }
}

/// Starts a thread that reports its tid and then waits for a word to end.
/// The thread returns whether it got the word (`true`) or its caller
/// dropped the sender without one (`false`: the caller no longer wants it,
/// or has failed); it ends either way.
pub fn parked_thread() -> (i32, mpsc::Sender<()>, thread::JoinHandle<bool>) {
    let (tx, rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let thread = thread::spawn(move || {
        tx.send(gettid()).unwrap();
        match done_rx.recv() {
            Ok(()) => true,
            Err(mpsc::RecvError) => false,
        }
    });
    (rx.recv().unwrap(), done_tx, thread)
}

/// This process, authenticated as a peer through a socket pair, as the
/// server authenticates a client.
pub fn this_process(registry: &Registry) -> Peer {
    let (a, _b) = UnixStream::pair().unwrap();
    let peer = Peer::of(&a).unwrap();
    registry.attach(&peer).unwrap();
    peer
}
