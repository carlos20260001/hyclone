//! Server-to-client requests (R2d, docs/goals/specs/R2d-requests.md): the
//! server asks one guest thread to do something in its own process (map a
//! transferred area, install a debugger), as the C++ server's
//! `Thread::SendRequest` and `server_requests.cpp` do.
//!
//! # Protocol
//!
//! The C++ server's, unchanged, so the C++ loader answers unchanged
//! (`loader_requests.cpp`):
//!
//! 1. The server files the request with the target thread
//!    ([`hyclone_kernel::ThreadEvents::request`]) and sends that thread
//!    [`request_signal`] (`SIGREQUEST`, `SIGRTMIN + 3`).
//! 2. The thread's handler opens a new connection and calls
//!    `request_ack(pid, tid)`, naming itself. The claim is checked as
//!    `connect`'s is (the kernel's peer and one of its threads); the
//!    connection becomes a secondary connection of that thread, and the
//!    reply is the request's size.
//! 3. `request_read(address)`: the server writes the request's bytes there.
//! 4. The handler does the work, making servercalls on the same connection
//!    as the target thread, and calls `request_reply(result)`. The
//!    requester's call goes on with `result`.
//!
//! # Identity
//!
//! A request is answered only through a connection that acknowledged it,
//! and only a thread of the target's own process can acknowledge it (the
//! claim check). The acknowledgement records the request's ticket, so a
//! handler that comes late, after its request timed out, cannot answer a
//! later one. The signal goes through the target process's pidfd, held by
//! the registry, to that thread alone ([`hyclone_auth::ProcessHandle::
//! signal_thread`]).
//!
//! # Locks and waits
//!
//! The first place the server waits *for a client*. The requester clones
//! the target's events out under the teams lock, releases it, and waits on
//! the events alone with its worker slot given back, so the target's
//! handler can run even on a server with one slot. Every wait ends at the
//! request timeout ([`REQUEST_TIMEOUT`] by default), when the target
//! thread or its team goes, or when the connection that acknowledged the
//! request ends without answering. The table of acknowledgements
//! ([`Requests`]) has its own lock, a leaf never held with another; guest
//! memory is written with no lock held.
//!
//! A cycle cannot wedge the server: a target blocked in a servercall of
//! its own (even the one that sent it the request) is interrupted by the
//! signal and answers on its secondary connection, which needs no lock the
//! blocked call holds; one that never answers costs its requester the
//! timeout, nothing more.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use haiku_abi::B_ERROR;
use hyclone_kernel::{Calls, RequestTicket, Status, TeamId, ThreadEvents, ThreadId, Timeout};

use crate::{
    guest,
    ipc::{caller, size},
    server::{Connection, Server},
};

/// How long the server waits for a thread to answer a request before the
/// requester's call fails with `B_TIMED_OUT`. The C++ server waits
/// forever. A handler answers with a few servercalls of its own.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// The signal that tells a thread a request is waiting: `SIGREQUEST`,
/// `SIGRTMIN + 3` (`extended_signal.h`), as the C++ server computes it.
#[must_use]
pub fn request_signal() -> i32 {
    libc::SIGRTMIN() + 3
}

/// What the request a connection acknowledged is.
#[derive(Debug, Clone)]
struct Acknowledged {
    /// The thread the request was sent to.
    events: Arc<ThreadEvents>,
    /// Which request.
    ticket: RequestTicket,
}

/// The requests acknowledged and not answered yet, by connection, and the
/// timeout of new requests.
#[derive(Debug)]
pub(crate) struct Requests {
    acknowledged: Mutex<HashMap<u64, Acknowledged>>,
    timeout: Duration,
}

impl Default for Requests {
    fn default() -> Self {
        Self {
            acknowledged: Mutex::new(HashMap::new()),
            timeout: REQUEST_TIMEOUT,
        }
    }
}

impl Requests {
    /// Whether no request is acknowledged and unanswered (for the fuzz
    /// driver's checks).
    #[cfg(any(test, fuzzing))]
    pub(crate) fn is_empty(&self) -> bool {
        self.table().is_empty()
    }

    fn table(&self) -> MutexGuard<'_, HashMap<u64, Acknowledged>> {
        self.acknowledged
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl Server {
    /// The same server, waiting at most `timeout` for a thread to answer a
    /// request (default [`REQUEST_TIMEOUT`]).
    #[must_use]
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.requests.timeout = timeout;
        self
    }
}

/// Sends thread `target` a request of `args` and waits for its answer,
/// with no lock held and the worker slot given back.
///
/// # Errors
///
/// `B_BAD_THREAD_ID` when the thread is not registered, its process cannot
/// be signalled, or it goes before answering; `B_TIMED_OUT`; the error an
/// abandoned request carries. A thread's negative answer is returned as
/// the `Ok` value: what it means is the requester's business.
pub(crate) fn send(server: &Server, target: i32, args: Vec<u8>) -> Result<i64, Status> {
    let (team, events) = {
        let teams = server.teams();
        let thread = teams
            .thread(ThreadId(target))
            .ok_or(Status::BAD_THREAD_ID)?;
        (thread.team(), Arc::clone(&thread.events))
    };
    // Only a process the registry holds is signalled.
    let process = server
        .registry
        .handle(team.0)
        .map_err(|_| Status::BAD_THREAD_ID)?;
    events.request(
        args,
        guest::limit(server, Timeout::After(server.requests.timeout)),
        &server.workers,
        || {
            process
                .signal_thread(target, request_signal())
                .map_err(|_| Status::BAD_THREAD_ID)
        },
    )
}

/// `request_ack(pid, tid)` on a new connection, once the claim was found
/// to be the peer's own thread (as for `connect`): the thread takes its
/// pending request. Returns the request's size.
///
/// # Errors
///
/// `B_NOT_ALLOWED` on a connection that is already a thread's;
/// `B_BAD_VALUE` when the thread is not registered or has no request
/// pending.
pub(crate) fn acknowledge(
    server: &Server,
    connection: u64,
    (pid, tid): (i32, i32),
) -> Result<i64, Status> {
    // A connection speaks for one thread from its first call on: a primary
    // connection (or one that acknowledged before) cannot become another
    // thread's secondary.
    if server.connections().contains_key(&connection) {
        return Err(Status::NOT_ALLOWED);
    }
    let (events, incarnation) = {
        let teams = server.teams();
        let thread = teams.thread(ThreadId(tid)).ok_or(Status::BAD_VALUE)?;
        if thread.team() != TeamId(pid) {
            return Err(Status::BAD_VALUE);
        }
        let team = teams.team(TeamId(pid)).ok_or(Status::BAD_VALUE)?;
        (Arc::clone(&thread.events), team.incarnation())
    };
    let (ticket, length) = events.acknowledge_request()?;
    {
        // Calls on one connection are sequential: nothing registered it
        // since the check above.
        let mut connections = server.connections();
        connections.insert(
            connection,
            Connection {
                pid,
                tid,
                primary: false,
                level: 0,
                incarnation,
                // `connect` was not one of its calls: `request_ack` is the
                // first.
                calls: Arc::new(Calls::after(1)),
            },
        );
    }
    server
        .requests
        .table()
        .insert(connection, Acknowledged { events, ticket });
    i64::try_from(length).map_err(|_| Status::BAD_VALUE)
}

/// `request_read(address)`: writes the acknowledged request's bytes into
/// the caller at `address`.
///
/// # Errors
///
/// `B_BAD_VALUE` when this connection acknowledged no request that is
/// still pending; `B_BAD_ADDRESS`.
pub(crate) fn read(server: &Server, connection: u64, pid: i32, address: i64) -> Result<(), Status> {
    let Acknowledged { events, ticket } = acknowledged(server, connection)?;
    let args = events.request_args(ticket)?;
    caller(server, pid)?
        .write_bytes(size(address), &args)
        .map_err(|_| Status::BAD_ADDRESS)
}

/// `request_reply(result)`: answers the acknowledged request.
///
/// # Errors
///
/// `B_BAD_VALUE` when this connection acknowledged no request that is
/// still pending (it timed out, or was answered).
pub(crate) fn reply(server: &Server, connection: u64, result: i64) -> Result<(), Status> {
    let Some(Acknowledged { events, ticket }) = server.requests.table().remove(&connection) else {
        return Err(Status::BAD_VALUE);
    };
    events.answer_request(ticket, Ok(result))
}

/// The connection ended: a request it acknowledged and did not answer
/// fails at once (`B_ERROR`) instead of at its timeout.
pub(crate) fn forget(server: &Server, connection: u64) {
    let abandoned = server.requests.table().remove(&connection);
    if let Some(Acknowledged { events, ticket }) = abandoned {
        // Already answered or withdrawn: nothing to do.
        let _ = events.answer_request(ticket, Err(Status::from_code(B_ERROR)));
    }
}

fn acknowledged(server: &Server, connection: u64) -> Result<Acknowledged, Status> {
    server
        .requests
        .table()
        .get(&connection)
        .cloned()
        .ok_or(Status::BAD_VALUE)
}
