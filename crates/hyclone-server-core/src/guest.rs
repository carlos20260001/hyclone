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

use std::{io, sync::Arc, time::Duration};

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

/// The lowest userland address, as the system's kernel has it for x86_64
/// (`USER_BASE`, arch/x86/arch_kernel.h).
pub(crate) const USER_BASE: usize = 0x10_0000;

/// The highest userland address (`USER_TOP`, arch/x86/arch_kernel.h:
/// `USER_BASE + USER_SIZE - 1`, with `USER_SIZE` 0x800000000000 less
/// 0x200000 and `USER_BASE`).
pub(crate) const USER_TOP: usize = USER_BASE + (0x8000_0000_0000 - (0x20_0000 + USER_BASE)) - 1;

/// Whether a guest pointer is a userland address, as the kernel's
/// `IS_USER_ADDRESS` (kernel.h) checks a syscall's pointers before it
/// touches them: below `USER_BASE` or above `USER_TOP` is `B_BAD_ADDRESS`.
///
/// This is an extra refusal, made before the call looks at anything else;
/// it does not replace the copy's own checks (`process_vm_readv` and
/// `process_vm_writev` still refuse what the guest has not mapped).
pub(crate) const fn is_user_address(address: usize) -> bool {
    USER_BASE <= address && address <= USER_TOP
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
