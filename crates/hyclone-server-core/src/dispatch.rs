//! The servercall dispatcher, over the table in `hyclone-proto`. Calls not
//! ported yet return `ENOSYS`, as the C++ dispatcher does for unknown ids.

use haiku_abi::{
    B_BAD_ADDRESS, B_BAD_THREAD_ID, B_BAD_VALUE, B_NOT_ALLOWED, B_OK, HAIKU_POSIX_ENOSYS,
};
use hyclone_auth::{Peer, RemotePtr};
use hyclone_kernel::GuestIds;
use hyclone_proto::{Request, ServercallId};

use crate::{
    server::{Connection, Server},
    thread_info::ThreadInfo,
};

/// The context of a call on an established connection. (The calling
/// thread joins it when a servercall first needs it.)
struct Context {
    pid: i32,
}

/// Runs one request and returns the reply word.
pub(crate) fn dispatch(server: &Server, connection: u64, peer: &Peer, request: &Request) -> i64 {
    let [a1, a2, ..] = request.args;
    match request.call() {
        Some(ServercallId::Connect) => i64::from(connect(server, connection, peer, a1, a2)),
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
                ServercallId::Fork => i64::from(fork(server, &context, a1)),
                ServercallId::GetThreadInfo => i64::from(get_thread_info(server, &context, a1, a2)),
                _ => i64::from(HAIKU_POSIX_ENOSYS),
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
    server.teams().team(pid)?;
    Some(Context { pid })
}

/// The guest's view of a host id: the server's own user and group are the
/// guest's 0 (`server_usermap.cpp` maps the owner to the system's single
/// user); others pass through. The C++ server's full user map, built from
/// /etc/passwd and /etc/group, is not ported yet.
fn guest_id(host: u32, owner: u32) -> u32 {
    if host == owner { 0 } else { host }
}

fn connect(server: &Server, connection: u64, peer: &Peer, pid: i64, tid: i64) -> i32 {
    if !claim_is_peers(peer, pid, tid) {
        eprintln!("Connection {connection} claimed pid {pid} tid {tid}: refused");
        return B_NOT_ALLOWED;
    }
    // The claim matched the peer's own thread, so it fits.
    let Ok(tid) = i32::try_from(tid) else {
        return B_NOT_ALLOWED;
    };
    let pid = peer.pid();

    // An entry left by a process that died with this PID. The teams lock is
    // released before the registry is asked: no lock is held while taking
    // another.
    let known = server.teams().team(pid).is_some();
    if known && server.registry.handle(pid).is_err() {
        server.teams().remove_team(pid);
        server.registry.detach(pid);
    }
    if server.registry.attach(peer).is_err() {
        return B_NOT_ALLOWED;
    }
    // The ids the client sent are ignored: the kernel's are used.
    let Ok(ids) = server.registry.ids(pid) else {
        return B_NOT_ALLOWED;
    };
    let (owner_uid, owner_gid) = server.owner;
    let ids = GuestIds {
        uid: guest_id(ids.uid, owner_uid),
        gid: guest_id(ids.gid, owner_gid),
        euid: guest_id(ids.euid, owner_uid),
        egid: guest_id(ids.egid, owner_gid),
    };

    let mut teams = server.teams();
    teams.add_team(pid, ids);
    teams.add_thread(pid, tid);
    drop(teams);
    server.connections().insert(
        connection,
        Connection {
            pid,
            tid,
            primary: true,
        },
    );
    B_OK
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
    if teams.remove_thread(tid) == Some(0) {
        teams.remove_team(pid);
        drop(teams);
        server.registry.detach(pid);
    }
}

/// `fork`: the caller names its new child. The claim is checked: only a real
/// child of the caller is registered.
fn fork(server: &Server, context: &Context, child: i64) -> i32 {
    let Ok(child) = i32::try_from(child) else {
        return B_BAD_VALUE;
    };
    if server.registry.attach_child(child, context.pid).is_err() {
        return B_NOT_ALLOWED;
    }
    let mut teams = server.teams();
    let Some(ids) = teams.team(context.pid).map(|t| t.ids) else {
        return B_BAD_VALUE;
    };
    teams.add_team(child, ids);
    B_OK
}

/// `get_thread_info`: writes the thread's information into the caller.
fn get_thread_info(server: &Server, context: &Context, thread: i64, address: i64) -> i32 {
    let Ok(thread) = i32::try_from(thread) else {
        return B_BAD_THREAD_ID;
    };
    let Some(record) = server.teams().thread(thread).cloned() else {
        return B_BAD_THREAD_ID;
    };
    let info = ThreadInfo::of(&record);
    let Ok(handle) = server.registry.handle(context.pid) else {
        return B_BAD_VALUE;
    };
    let Ok(address) = usize::try_from(address) else {
        return B_BAD_ADDRESS;
    };
    match handle.write(RemotePtr::<ThreadInfo>::new(address), &info) {
        Ok(()) => B_OK,
        Err(_) => B_BAD_ADDRESS,
    }
}
