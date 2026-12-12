//! The servercall dispatcher, over the table in `hyclone-proto`. Calls not
//! ported yet return `ENOSYS`, as the C++ dispatcher does for unknown ids.

use haiku_abi::{B_BAD_VALUE, B_NOT_ALLOWED, B_OK, HAIKU_POSIX_ENOSYS};
use hyclone_auth::{Peer, RemotePtr};
use hyclone_kernel::{GuestIds, Status, TeamId, ThreadId, status_word};
use hyclone_proto::{Request, ServercallId};

use crate::{
    ipc,
    server::{Connection, Server},
    thread_info::ThreadInfo,
};

/// The context of a call on an established connection. (The calling
/// thread joins it when a servercall first needs it.)
struct Context {
    pid: i32,
}

/// A handler's outcome; [`reply`] turns it into the wire's status word.
type CallResult = Result<(), Status>;

/// The reply word for a handler's outcome: `B_OK` or the error's status.
fn reply(result: CallResult) -> i64 {
    i64::from(status_word(&result))
}

/// The reply word for a handler that returns a value (an id, a size) on
/// success: the value, or the error's status.
fn value(result: Result<i64, Status>) -> i64 {
    result.unwrap_or_else(|status| i64::from(status.code()))
}

/// Runs one request and returns the reply word.
pub(crate) fn dispatch(server: &Server, connection: u64, peer: &Peer, request: &Request) -> i64 {
    let [a1, a2, ..] = request.args;
    match request.call() {
        Some(ServercallId::Connect) => reply(connect(server, connection, peer, a1, a2)),
        Some(ServercallId::RequestAck) => {
            // As for connect, the claimed process and thread must be the
            // peer's. No request is ever pending yet (requests are not ported),
            // so a valid claim still finds nothing to acknowledge.
            if !claim_is_peers(peer, a1, a2) {
                return i64::from(B_NOT_ALLOWED);
            }
            i64::from(B_BAD_VALUE)
        }
        Some(call) => {
            let Some(context) = context(server, connection) else {
                return i64::from(B_BAD_VALUE);
            };
            match call {
                ServercallId::Disconnect => {
                    disconnect(server, connection);
                    i64::from(B_OK)
                }
                ServercallId::GetServerPid => i64::from(std::process::id()),
                ServercallId::Fork => reply(fork(server, &context, a1)),
                ServercallId::GetThreadInfo => reply(get_thread_info(server, &context, a1, a2)),
                call => match ipc::dispatch(server, context.pid, call, request.args) {
                    Some(result) => value(result),
                    None => i64::from(HAIKU_POSIX_ENOSYS),
                },
            }
        }
        None => i64::from(HAIKU_POSIX_ENOSYS),
    }
}

/// Whether `pid` and `tid` as claimed are the peer and one of its threads.
fn claim_is_peers(peer: &Peer, pid: i64, tid: i64) -> bool {
    let (Ok(pid), Ok(tid)) = (i32::try_from(pid), i32::try_from(tid)) else {
        return false;
    };
    pid == peer.pid() && peer.owns_thread(tid)
}

/// The established connection's process and thread, if its process is still
/// held.
fn context(server: &Server, connection: u64) -> Option<Context> {
    let Connection { pid, .. } = *server.connections().get(&connection)?;
    server.teams().team(TeamId(pid))?;
    Some(Context { pid })
}

/// The guest's view of a host id: the server's own user and group are the
/// guest's 0 (`server_usermap.cpp` maps the owner to the system's single
/// user); others pass through. The C++ server's full user map, built from
/// /etc/passwd and /etc/group, is not ported yet.
fn guest_id(host: u32, owner: u32) -> u32 {
    if host == owner { 0 } else { host }
}

fn connect(server: &Server, connection: u64, peer: &Peer, pid: i64, tid: i64) -> CallResult {
    if !claim_is_peers(peer, pid, tid) {
        eprintln!("Connection {connection} claimed pid {pid} tid {tid}: refused");
        return Err(Status::NOT_ALLOWED);
    }
    // The claim matched the peer's own thread, so it fits.
    let tid = i32::try_from(tid).map_err(|_| Status::NOT_ALLOWED)?;
    let pid = peer.pid();

    // An entry left by a process that died with this PID. The teams lock is
    // released before the registry is asked: no lock is held while taking
    // another.
    let known = server.teams().team(TeamId(pid)).is_some();
    if known && server.registry.handle(pid).is_err() {
        server.forget_team(pid);
        server.registry.detach(pid);
    }
    server
        .registry
        .attach(peer)
        .map_err(|_| Status::NOT_ALLOWED)?;
    // The ids the client sent are ignored: the kernel's are used.
    let ids = server.registry.ids(pid).map_err(|_| Status::NOT_ALLOWED)?;
    let (owner_uid, owner_gid) = server.owner;
    let ids = GuestIds {
        uid: guest_id(ids.uid, owner_uid),
        gid: guest_id(ids.gid, owner_gid),
        euid: guest_id(ids.euid, owner_uid),
        egid: guest_id(ids.egid, owner_gid),
    };

    forget_dead(server);
    let mut teams = server.teams();
    teams.add_team(TeamId(pid), ids);
    teams.add_thread(TeamId(pid), ThreadId(tid));
    drop(teams);
    server.connections().insert(
        connection,
        Connection {
            pid,
            tid,
            primary: true,
        },
    );
    Ok(())
}

/// Drops the teams of processes that died without disconnecting (see
/// `Registry::sweep`), after each new process is held.
fn forget_dead(server: &Server) {
    for pid in server.registry.sweep() {
        server.forget_team(pid);
    }
}

/// Forgets a connection. When it was its team's last thread, the team goes
/// too, and the server stops holding the process.
pub(crate) fn disconnect(server: &Server, connection: u64) {
    let Some(Connection { pid, tid, primary }) = server.connections().remove(&connection) else {
        return;
    };
    if !primary {
        return;
    }
    let mut teams = server.teams();
    if teams.remove_thread(ThreadId(tid)) == Some(0) {
        // The thread and the team go under one lock, so no new thread of
        // the team slips in between; its objects go after it is released.
        teams.remove_team(TeamId(pid));
        drop(teams);
        server.forget_objects(pid);
        server.registry.detach(pid);
    }
}

/// `fork`: the caller names its new child. The claim is checked: only a real
/// child of the caller is registered.
fn fork(server: &Server, context: &Context, child: i64) -> CallResult {
    let child = i32::try_from(child).map_err(|_| Status::BAD_VALUE)?;
    server
        .registry
        .attach_child(child, context.pid)
        .map_err(|_| Status::NOT_ALLOWED)?;
    forget_dead(server);
    let mut teams = server.teams();
    let ids = teams
        .team(TeamId(context.pid))
        .map(|t| t.ids)
        .ok_or(Status::BAD_VALUE)?;
    teams.add_team(TeamId(child), ids);
    Ok(())
}

/// `get_thread_info`: writes the thread's information into the caller.
fn get_thread_info(server: &Server, context: &Context, thread: i64, address: i64) -> CallResult {
    let thread = i32::try_from(thread).map_err(|_| Status::BAD_THREAD_ID)?;
    let record = server
        .teams()
        .thread(ThreadId(thread))
        .cloned()
        .ok_or(Status::BAD_THREAD_ID)?;
    let info = ThreadInfo::of(&record);
    let handle = server
        .registry
        .handle(context.pid)
        .map_err(|_| Status::BAD_VALUE)?;
    let address = usize::try_from(address).map_err(|_| Status::BAD_ADDRESS)?;
    handle
        .write(RemotePtr::<ThreadInfo>::new(address), &info)
        .map_err(|_| Status::BAD_ADDRESS)
}
