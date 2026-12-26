//! The guests as the server core sees them: a connection's [`Peer`], the
//! processes the server holds ([`Guests`]) and access to one's memory
//! ([`Process`]), plus the few things the server asks of the system about
//! a guest (its parent, its threads' scheduling) and how long it may wait,
//! and the host's handle on a guest thread ([`claim_thread`]).
//!
//! In the server these are `hyclone_auth`'s types themselves, with nothing
//! in between, and the functions below are the plain system calls and the
//! timeouts as given: the seam costs nothing and changes nothing.
//!
//! Only the crate's own unit tests (`cfg(test)`) and fuzz builds
//! (`cfg(fuzzing)`, which cargo-fuzz sets) have a second kind of guest, a
//! simulated process (see `simulated`): its memory is a byte vector, its
//! identity what the fuzz driver says, and a server that serves simulated
//! guests cuts every wait short. Neither cfg is ever set for the server
//! binary: `cfg(test)` applies to a crate's own test build only, never to
//! a dependency, and `hyclone_server` refuses to compile with
//! `cfg(fuzzing)` (and asserts [`crate::fuzzing::SIMULATED_GUESTS`] is
//! `false`), so a release server has no way to reach a simulated guest.

use std::{
    io,
    sync::{Arc, OnceLock},
    time::Duration,
};

use hyclone_auth::{AuthError, ThreadHandle};
use hyclone_kernel::{HostThread, Status, Timeout};

use crate::{server::Server, sys::Policy};

#[cfg(not(any(test, fuzzing)))]
pub(crate) use hyclone_auth::{Peer, ProcessHandle as Process, Registry as Guests};

#[cfg(any(test, fuzzing))]
pub(crate) use crate::simulated::{Guests, Peer, Process};

/// A real guest thread as the server's thread table holds it: its own
/// thread pidfd, taken when its claim was checked, so it names that thread
/// and no later one with its tid. Kernels before 6.9 have no thread
/// pidfds: the thread is then the peer's tid checked against the peer's
/// pidfd at each use (`Peer::owns_thread`, `tgkill`), which cannot tell a
/// later thread of the peer with the same tid from it.
#[derive(Debug)]
enum KernelThread {
    Handle(ThreadHandle),
    ByTid { peer: hyclone_auth::Peer, tid: i32 },
}

impl HostThread for KernelThread {
    fn ended(&self) -> bool {
        match self {
            // A pidfd that cannot be polled says nothing of the thread: it
            // is taken as ended, so that nothing reaches it.
            Self::Handle(handle) => handle.ended().unwrap_or(true),
            // By tid: a thread of the peer that got this tid after the
            // claimed one ended passes this check (no thread pidfds).
            Self::ByTid { peer, tid } => !peer.owns_thread(*tid),
        }
    }

    fn signal(&self, signal: i32) -> Result<(), Status> {
        match self {
            Self::Handle(handle) => handle.send_signal(signal),
            // By tid (`tgkill`): this can reach a later thread of the peer
            // that reused the tid, which only thread pidfds rule out.
            Self::ByTid { peer, tid } => peer.pidfd().send_thread_signal(*tid, signal),
        }
        .map_err(|_| Status::BAD_THREAD_ID)
    }

    fn signal_value(&self, signal: i32, value: u64) -> Result<(), Status> {
        let value = usize::try_from(value).map_err(|_| Status::BAD_THREAD_ID)?;
        match self {
            Self::Handle(handle) => handle.send_signal_value(signal, value),
            // By tid (`rt_tgsigqueueinfo`), with the window above.
            Self::ByTid { peer, tid } => peer.pidfd().send_thread_signal_value(*tid, signal, value),
        }
        .map_err(|_| Status::BAD_THREAD_ID)
    }
}

/// The end of the host's user space (Linux's `TASK_SIZE`): no process
/// maps memory at or above it.
#[cfg(target_arch = "x86_64")]
const TASK_SIZE: usize = 0x7fff_ffff_f000;
/// On aarch64 `TASK_SIZE` is `1 << VA_BITS`; 52 bits is the most a kernel
/// gives a process (above 48 only on request), and a copy above what the
/// process has fails anyway.
#[cfg(target_arch = "aarch64")]
const TASK_SIZE: usize = 1 << 52;

/// The lowest address a guest can map: Linux's `vm.mmap_min_addr`, read
/// once (65536 when it cannot be read), and never below one page, so
/// NULL and the addresses just above it are never guest buffers.
fn mmap_min_addr() -> usize {
    static MIN: OnceLock<usize> = OnceLock::new();
    *MIN.get_or_init(|| {
        std::fs::read_to_string("/proc/sys/vm/mmap_min_addr")
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or(0x1_0000)
            .max(0x1000)
    })
}

/// Whether `address` may be a guest buffer: the system's
/// `kernel.h:IS_USER_ADDRESS` check, which syscalls make on their pointers
/// before anything else (`B_BAD_ADDRESS`), with the host's bounds. Guest
/// memory is host memory laid out by Linux, which puts the main thread's
/// stack above the system's `USER_TOP` (always with address-space
/// randomization off), so the bounds are what a Linux process can map,
/// [`mmap_min_addr`] up to [`TASK_SIZE`]; a copy from an address in
/// between that is not mapped fails by itself.
pub(crate) fn is_user_address(address: usize) -> bool {
    (mmap_min_addr()..TASK_SIZE).contains(&address)
}

/// Why a claimed thread got no handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The thread is not a live thread of the peer.
    NotPeers,
    /// The server has no file descriptor left for the thread's pidfd
    /// (`EMFILE`, `ENFILE`).
    NoDescriptors,
}

/// Whether `error` is the system's want of file descriptors.
fn out_of_descriptors(error: &AuthError) -> bool {
    matches!(error, AuthError::Os { source, .. }
        if matches!(source.raw_os_error(), Some(libc::EMFILE | libc::ENFILE)))
}

/// The host's handle on `tid`, if it is a live thread of the authenticated
/// `peer`: taken by the claim check itself, to keep for the thread's life.
pub(crate) fn claim_kernel_thread(
    peer: &hyclone_auth::Peer,
    tid: i32,
) -> Result<Arc<dyn HostThread>, Refusal> {
    let thread = match peer.thread(tid) {
        Ok(handle) => KernelThread::Handle(handle),
        Err(error) if out_of_descriptors(&error) => return Err(Refusal::NoDescriptors),
        Err(error) if error.is_unsupported() && peer.owns_thread(tid) => KernelThread::ByTid {
            peer: peer.clone(),
            tid,
        },
        Err(_) => return Err(Refusal::NotPeers),
    };
    Ok(Arc::new(thread))
}

/// The host's handle on `tid`, if it is a live thread of `peer`'s process
/// (the claim check of `connect` and the calls like it).
#[cfg(not(any(test, fuzzing)))]
pub(crate) fn claim_thread(peer: &Peer, tid: i32) -> Result<Arc<dyn HostThread>, Refusal> {
    claim_kernel_thread(peer, tid)
}

/// The host's handle on `tid`, if it is a live thread of `peer`'s process
/// (real or simulated).
#[cfg(any(test, fuzzing))]
pub(crate) fn claim_thread(peer: &Peer, tid: i32) -> Result<Arc<dyn HostThread>, Refusal> {
    peer.claim_thread(tid)
}

/// Whether `server` serves simulated guests: never, outside tests and fuzz
/// builds.
#[cfg(not(any(test, fuzzing)))]
const fn simulated(_: &Server) -> bool {
    false
}

#[cfg(any(test, fuzzing))]
fn simulated(server: &Server) -> bool {
    server.registry.is_simulated()
}

/// How long a call may wait: `timeout` itself, except for simulated guests,
/// whose calls never wait (a wait would be over at once, as if its time
/// had passed), so a fuzz driver on one thread cannot hang.
pub(crate) fn limit(server: &Server, timeout: Timeout) -> Timeout {
    if simulated(server) && timeout != Timeout::Immediate {
        Timeout::After(Duration::ZERO)
    } else {
        timeout
    }
}

/// [`limit`] for a wait given as a duration.
pub(crate) fn limit_duration(server: &Server, duration: Duration) -> Duration {
    if simulated(server) {
        Duration::ZERO
    } else {
        duration
    }
}

/// The parent of process `pid`, as the system reports it.
#[cfg(not(any(test, fuzzing)))]
pub(crate) fn parent_of(_: &Server, pid: i32) -> Option<i32> {
    hyclone_auth::parent_of(pid)
}

/// The parent of process `pid`, as the system (or the simulation) reports
/// it.
#[cfg(any(test, fuzzing))]
pub(crate) fn parent_of(server: &Server, pid: i32) -> Option<i32> {
    server.registry.parent_of(pid)
}

/// The real-time priority thread `tid`'s process may use
/// ([`crate::sys::rt_priority_limit`]).
#[cfg(not(any(test, fuzzing)))]
pub(crate) fn rt_priority_limit(_: &Server, tid: i32) -> u64 {
    crate::sys::rt_priority_limit(tid)
}

/// The real-time priority thread `tid`'s process may use; none for a
/// simulated thread.
#[cfg(any(test, fuzzing))]
pub(crate) fn rt_priority_limit(server: &Server, tid: i32) -> u64 {
    if simulated(server) {
        return 0;
    }
    crate::sys::rt_priority_limit(tid)
}

/// Sets thread `tid`'s scheduling policy ([`crate::sys::set_scheduler`]).
///
/// # Errors
///
/// The system's refusal.
#[cfg(not(any(test, fuzzing)))]
pub(crate) fn set_scheduler(_: &Server, tid: i32, policy: Policy) -> io::Result<()> {
    crate::sys::set_scheduler(tid, policy)
}

/// Sets thread `tid`'s scheduling policy; a simulated thread is no host
/// thread, so nothing is asked of the system for it.
///
/// # Errors
///
/// The system's refusal.
#[cfg(any(test, fuzzing))]
pub(crate) fn set_scheduler(server: &Server, tid: i32, policy: Policy) -> io::Result<()> {
    if simulated(server) {
        return Ok(());
    }
    crate::sys::set_scheduler(tid, policy)
}
