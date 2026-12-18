//! The guests as the server core sees them: a connection's [`Peer`], the
//! processes the server holds ([`Guests`]) and access to one's memory
//! ([`Process`]), plus the few things the server asks of the system about
//! a guest (its parent, its threads' scheduling) and how long it may wait.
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

use std::{io, time::Duration};

use hyclone_kernel::Timeout;

use crate::{server::Server, sys::Policy};

#[cfg(not(any(test, fuzzing)))]
pub(crate) use hyclone_auth::{Peer, ProcessHandle as Process, Registry as Guests};

#[cfg(any(test, fuzzing))]
pub(crate) use crate::simulated::{Guests, Peer, Process};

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
