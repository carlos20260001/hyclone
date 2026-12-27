//! The servercall dispatcher, over the table in `hyclone-proto`. Calls not
//! ported yet return `ENOSYS`, as the C++ dispatcher does for unknown ids.

use haiku_abi::{B_BAD_VALUE, B_NOT_ALLOWED, B_OK, HAIKU_POSIX_ENOSYS};
use hyclone_auth::{AttachResult, RemotePtr};
use std::sync::Arc;

use hyclone_kernel::{
    Calls, GuestIds, HostThread, Interruptible, Interruption, RateLimit, Status, TeamId, Teams,
    Thread, ThreadId, Wait, status_word,
};
use hyclone_proto::{Request, ServercallId};

use crate::{
    area, debug, fs_calls,
    guest::{self, Peer},
    ids,
    ipc::{self, Orphans, int, size, uint},
    lineage, messaging, node_monitor,
    notify::{self, Event, Notices, TeamEvent, ThreadEvent},
    requests,
    server::{Connection, Server},
    team_calls,
    thread_info::ThreadInfo,
    wait_objects,
};

/// Refused `connect` and `request_ack` claims: any client can make them
/// in a loop.
static REFUSED_CLAIMS: RateLimit =
    RateLimit::new("refused claims", 32, 10, std::time::Duration::from_secs(60));

/// Claims refused because the server had no file descriptor left for the
/// thread's pidfd: any number of threads can connect at once.
static NO_DESCRIPTORS: RateLimit = RateLimit::new(
    "claims without descriptors",
    4,
    1,
    std::time::Duration::from_secs(60),
);

/// The context of a call on an established connection. (The calling
/// thread joins it when a servercall first needs it.)
struct Context {
    pid: i32,
    tid: i32,
    /// The connection's calls (see `hyclone_kernel::Calls`).
    calls: Arc<Calls>,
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
            // peer's.
            let (Ok(pid), Ok(tid)) = (i32::try_from(a1), i32::try_from(a2)) else {
                return i64::from(B_NOT_ALLOWED);
            };
            if let Err(status) = claim(connection, peer, a1, a2) {
                return i64::from(status.code());
            }
            value(requests::acknowledge(server, connection, (pid, tid)))
        }
        Some(ServercallId::ConnectSecondary) => reply(connect_secondary(
            server,
            (connection, peer),
            (a1, a2),
            request.args[2],
        )),
        Some(ServercallId::InterruptCall) => reply(interrupt_call(
            server,
            (connection, peer),
            (a1, a2),
            request.args[2],
            request.args[3],
        )),
        Some(call) => {
            let Some(context) = context(server, connection) else {
                return i64::from(B_BAD_VALUE);
            };
            // The call is running until the reply: `interrupt_call` may end
            // its waits.
            let running = context.calls.begin();
            let wait =
                Wait::new(&server.workers).interruptible(&context.calls, Interruptible::BySignal);
            let reply = match call {
                ServercallId::Disconnect => {
                    disconnect(server, connection);
                    i64::from(B_OK)
                }
                ServercallId::GetServerPid => i64::from(std::process::id()),
                ServercallId::Shutdown => reply(server.shutdown(a1 != 0)),
                ServercallId::RequestRead => {
                    reply(requests::read(server, connection, context.pid, a1))
                }
                ServercallId::RequestReply => reply(requests::reply(server, connection, a1)),
                ServercallId::Fork => reply(fork(server, &context, a1)),
                ServercallId::NameSpawnedChild => reply(
                    i32::try_from(a1)
                        .map_err(|_| Status::NOT_ALLOWED)
                        .and_then(|child| lineage::name_spawned_child(server, context.pid, child)),
                ),
                ServercallId::GetThreadInfo => reply(get_thread_info(server, &context, a1, a2)),
                ServercallId::WaitForObjects => value(wait_objects::wait_for_objects(
                    server,
                    (context.pid, wait),
                    (a1, a2),
                    uint(request.args[2]),
                    request.args[3],
                )),
                ServercallId::RegisterMessagingService => {
                    value(messaging::register(server, context.pid, int(a1), int(a2)))
                }
                ServercallId::UnregisterMessagingService => {
                    reply(messaging::unregister(server, context.pid))
                }
                ServercallId::StartWatchingSystem => reply(notify::start_watching(
                    server,
                    context.pid,
                    int(a1),
                    uint(a2),
                    (int(request.args[2]), int(request.args[3])),
                )),
                ServercallId::StartWatching => reply(node_monitor::start_watching(
                    server,
                    context.pid,
                    (int(a1), a2),
                    uint(request.args[2]),
                    (int(request.args[3]), uint(request.args[4])),
                )),
                ServercallId::StopWatching => reply(node_monitor::stop_watching(
                    server,
                    context.pid,
                    (int(a1), a2),
                    (int(request.args[2]), uint(request.args[3])),
                )),
                ServercallId::StopNotifying => reply(node_monitor::stop_notifying(
                    server,
                    context.pid,
                    (int(a1), uint(a2)),
                )),
                ServercallId::DebugOutput => reply(debug::debug_output(
                    server,
                    (context.pid, context.tid),
                    a1,
                    size(a2),
                )),
                ServercallId::InstallDefaultDebugger => {
                    reply(debug::install_default_debugger(server, int(a1)))
                }
                ServercallId::InstallTeamDebugger => value(debug::install_team_debugger(
                    server,
                    context.pid,
                    int(a1),
                    int(a2),
                )),
                ServercallId::WriteDebuggerArea => reply(debug::write_debugger_area(
                    server,
                    context.pid,
                    int(a1),
                    size(a2),
                    (request.args[2], size(request.args[3])),
                )),
                ServercallId::RemoveTeamDebugger => {
                    reply(debug::remove_team_debugger(server, context.pid, int(a1)))
                }
                ServercallId::RegisterNub => reply(debug::register_nub(
                    server,
                    context.pid,
                    int(a1),
                    int(a2),
                    int(request.args[2]),
                )),
                ServercallId::StopWatchingSystem => reply(notify::stop_watching(
                    server,
                    context.pid,
                    int(a1),
                    uint(a2),
                    (int(request.args[2]), int(request.args[3])),
                )),
                call => match ipc::dispatch(server, context.pid, wait, call, request.args)
                    .or_else(|| ids::dispatch(server, context.pid, call, request.args))
                    .or_else(|| area::dispatch(server, context.pid, call, request.args))
                    .or_else(|| {
                        team_calls::dispatch(server, connection, &context.calls, call, request.args)
                    })
                    .or_else(|| fs_calls::dispatch(server, context.pid, call, request.args))
                {
                    Some(result) => value(result),
                    None => i64::from(HAIKU_POSIX_ENOSYS),
                },
            };
            drop(running);
            reply
        }
        None => i64::from(HAIKU_POSIX_ENOSYS),
    }
}

/// The host's handle on the thread, if `pid` and `tid` as claimed by
/// `connection` are the peer and one of its live threads. The handle is
/// taken by the check itself, so a thread that ends right after it is
/// still the one checked.
///
/// # Errors
///
/// `B_NOT_ALLOWED` for a claim that is not the peer's own live thread;
/// `B_NO_MORE_FDS` when the server has no file descriptor left for the
/// thread's handle. Both are logged, bounded.
fn claim(connection: u64, peer: &Peer, pid: i64, tid: i64) -> Result<Arc<dyn HostThread>, Status> {
    let refused = || {
        REFUSED_CLAIMS.log(format_args!(
            "Connection {connection} claimed pid {pid} tid {tid}: refused"
        ));
        Status::NOT_ALLOWED
    };
    let (Ok(pid32), Ok(tid32)) = (i32::try_from(pid), i32::try_from(tid)) else {
        return Err(refused());
    };
    if pid32 != peer.pid() {
        return Err(refused());
    }
    guest::claim_thread(peer, tid32).map_err(|refusal| match refusal {
        guest::Refusal::NotPeers => refused(),
        guest::Refusal::NoDescriptors => {
            NO_DESCRIPTORS.log(format_args!(
                "Connection {connection} (pid {pid} tid {tid}): no file descriptor \
                 left for the thread's handle (RLIMIT_NOFILE)"
            ));
            Status::NO_MORE_FDS
        }
    })
}

/// The established connection's process and thread, if its process is still
/// held.
fn context(server: &Server, connection: u64) -> Option<Context> {
    let Connection {
        pid, tid, calls, ..
    } = server.connections().get(&connection)?.clone();
    server.teams().team(TeamId(pid))?;
    Some(Context { pid, tid, calls })
}

/// The most secondary connections a thread may have at once: the levels
/// of signal handlers' calls on top of a waiting call
/// (docs/rust/LOADER.md §1.3, rule 4).
pub const MAX_SECONDARY_LEVEL: i64 = 15;

/// `connect_secondary(pid, tid, level)`, as the first call of a new
/// connection: thread `tid` of process `pid` (the peer's own, the claim
/// check of `connect`) opens a connection for the calls of a signal
/// handler that runs while its call at `level - 1` waits for its reply.
/// Its calls run as the thread's, as on the primary connection; its
/// disconnect ends nothing (it is not primary), and `interrupt_call` names
/// it by its level. A newer secondary connection of the same level replaces
/// an older one (whose calls a handler jumped out of).
fn connect_secondary(
    server: &Server,
    (connection, peer): (u64, &Peer),
    (pid, tid): (i64, i64),
    level: i64,
) -> CallResult {
    claim(connection, peer, pid, tid)?;
    let level = u8::try_from(level)
        .ok()
        .filter(|&l| l >= 1 && i64::from(l) <= MAX_SECONDARY_LEVEL)
        .ok_or(Status::BAD_VALUE)?;
    let (pid, tid) = (
        peer.pid(),
        i32::try_from(tid).map_err(|_| Status::NOT_ALLOWED)?,
    );
    let teams = server.teams();
    if teams.thread(ThreadId(tid)).map(|t| t.team()) != Some(TeamId(pid)) {
        return Err(Status::BAD_VALUE);
    }
    let incarnation = teams
        .team(TeamId(pid))
        .map(|team| team.incarnation())
        .ok_or(Status::BAD_VALUE)?;
    let mut connections = server.connections();
    // A connection speaks for one thread from its first call on.
    if connections.contains_key(&connection) {
        return Err(Status::NOT_ALLOWED);
    }
    for old in connections.values_mut() {
        if old.pid == pid && old.tid == tid && old.level == level {
            old.level = 0;
        }
    }
    connections.insert(
        connection,
        Connection {
            pid,
            tid,
            primary: false,
            level,
            incarnation,
            // `connect_secondary` is its first call.
            calls: Arc::new(Calls::after(1)),
        },
    );
    drop(connections);
    drop(teams);
    Ok(())
}

/// `interrupt_call(pid, tid, call, flags)`, on a connection of its own (a
/// new one, as `request_ack`'s): thread `tid` of process `pid`, which must
/// be the peer's own (the claim check of `connect`), had call number
/// `call` of one of its connections interrupted on the host, by a caught
/// signal whose handler has no `SA_RESTART`, or by a kill when bit 0 of
/// `flags` is set. Bits 8 to 15 name the connection: 0 the primary, else
/// the secondary connection of that level (`connect_secondary`). That
/// call's interruptible waits end with `B_INTERRUPTED`, now or as soon as
/// it waits (ARCHITECTURE.md §25). A call that has ended is left alone.
fn interrupt_call(
    server: &Server,
    (connection, peer): (u64, &Peer),
    (pid, tid): (i64, i64),
    call: i64,
    kill: i64,
) -> CallResult {
    claim(connection, peer, pid, tid)?;
    let call = u64::try_from(call).map_err(|_| Status::BAD_VALUE)?;
    let level = (kill >> 8) & 0xff;
    let tid = i32::try_from(tid).map_err(|_| Status::BAD_THREAD_ID)?;
    let calls = {
        let teams = server.teams();
        let thread = teams
            .thread(ThreadId(tid))
            .filter(|thread| i64::from(thread.team().0) == pid)
            .ok_or(Status::BAD_THREAD_ID)?;
        if level == 0 {
            Arc::clone(&thread.calls)
        } else {
            server
                .connections()
                .values()
                .find(|c| c.tid == tid && i64::from(c.pid) == pid && i64::from(c.level) == level)
                .map(|c| Arc::clone(&c.calls))
                .ok_or(Status::BAD_VALUE)?
        }
    };
    let why = if kill & 1 == 0 {
        Interruption::Signal
    } else {
        Interruption::Kill
    };
    calls.interrupt(call, why);
    Ok(())
}

fn connect(server: &Server, connection: u64, peer: &Peer, pid: i64, tid: i64) -> CallResult {
    // The handle the check takes is the thread's record from now on.
    let host = claim(connection, peer, pid, tid)?;
    // The claim matched the peer's own thread, so it fits.
    let tid = i32::try_from(tid).map_err(|_| Status::NOT_ALLOWED)?;
    let pid = peer.pid();

    // The ids the client sent are ignored: the kernel's are used. Read
    // before the teams lock is taken: /proc can be slow.
    let ids = peer.ids().map_err(|_| Status::NOT_ALLOWED)?;
    let users = &server.users;
    // The saved ids start as the effective ones.
    let ids = GuestIds {
        uid: users.guest_uid(ids.uid),
        gid: users.guest_gid(ids.gid),
        euid: users.guest_uid(ids.euid),
        egid: users.guest_gid(ids.egid),
        suid: users.guest_uid(ids.euid),
        sgid: users.guest_gid(ids.egid),
    };

    // Which process this is, and its parent, for a new team (`lineage`).
    let origin = lineage::Origin::read(server, pid);

    // A team in `exec`: its old image ends first (no lock held here).
    team_calls::wait_for_exec(server, pid);

    // From here to the end under the teams lock: the process is held, a
    // stale team of a dead process with this pid goes, and the team and
    // thread are filed, with no disconnect, fork or sweep in between.
    let mut teams = server.teams();
    let mut orphans = sweep_dead(server, &mut teams);
    let attached = server
        .registry
        .attach(peer)
        .map_err(|_| Status::NOT_ALLOWED)?;
    // Anything but `Same` means no live process with this pid was held, so
    // a team filed under it belonged to a dead one.
    if attached != AttachResult::Same && teams.team(TeamId(pid)).is_some() {
        orphans.push(server.remove_team_locked(&mut teams, pid));
    }
    // Announced once the lock is released, after what the sweep found.
    let mut notices = Notices::new(server);
    if teams.team(TeamId(pid)).is_none() {
        let start = match lineage::start_locked(server, &teams, pid, origin, ids) {
            Ok(start) => start,
            Err(refused) => {
                // What the sweep found goes once the lock is released.
                drop(teams);
                drop(orphans);
                drop(notices);
                return Err(refused);
            }
        };
        if teams.add_team(TeamId(pid), start.ids()) {
            notices.push(Event::Team(TeamEvent::Added, pid));
            team_calls::started_locked(&mut teams, pid, origin.identity(), start.start_time());
            lineage::begin_locked(server, &mut teams, pid, origin.identity(), start);
        }
    }
    // A record of an ended thread with this tid, whose exit was not
    // reported: that thread is gone, as from the kernel's thread hash, and
    // the thread connecting is a new one that got its tid.
    if let Some(team) = teams.ended_thread(ThreadId(tid)).map(Thread::team) {
        orphans.extend(forget_ended_thread_locked(
            server,
            (&mut teams, &mut notices),
            (team.0, tid),
            pid,
        ));
    }
    let incarnation = teams
        .team(TeamId(pid))
        .map(|team| team.incarnation())
        .ok_or(Status::NOT_ALLOWED)?;
    // `connect` is the connection's first call; the thread's interruptions
    // go to this connection's calls from now on.
    let calls = Arc::new(Calls::after(1));
    if teams.add_host_thread(TeamId(pid), ThreadId(tid), host) {
        notices.push(Event::Thread(ThreadEvent::Added, tid, pid));
    } else {
        // Known already: this thread connected before (a new image after
        // `exec`). The thread must belong to this team; its old
        // connection no longer speaks for it.
        if teams.thread(ThreadId(tid)).map(|t| t.team()) != Some(TeamId(pid)) {
            return Err(Status::NOT_ALLOWED);
        }
        for old in server.connections().values_mut() {
            if old.pid == pid && old.tid == tid {
                old.primary = false;
            }
        }
    }
    if let Some(thread) = teams.thread_mut(ThreadId(tid)) {
        thread.calls = Arc::clone(&calls);
    }
    server.connections().insert(
        connection,
        Connection {
            pid,
            tid,
            primary: true,
            level: 0,
            incarnation,
            calls,
        },
    );
    drop(teams);
    drop(orphans);
    drop(notices);
    Ok(())
}

/// Forgets thread `tid` of team `team`, which ended without its exit
/// reported, as its primary connection's disconnect would: the thread is
/// removed and announced, and its connections no longer speak for its
/// tid as primary ones. With the teams lock held. Returns what the team
/// owned when that was its last thread, unless the team is `keep` (the
/// caller files a new thread in it next).
fn forget_ended_thread_locked(
    server: &Server,
    (teams, notices): (&mut Teams, &mut Notices),
    (team, tid): (i32, i32),
    keep: i32,
) -> Option<Orphans> {
    let left = teams.remove_thread(ThreadId(tid))?;
    for old in server.connections().values_mut() {
        if old.pid == team && old.tid == tid {
            old.primary = false;
        }
    }
    notices.push(Event::Thread(ThreadEvent::Removed, tid, team));
    (left == 0 && team != keep).then(|| team_calls::team_emptied_locked(server, teams, team))
}

/// Removes the teams of processes that died without disconnecting (see
/// `Registry::sweep`), with the teams lock held, and returns what they
/// owned for the caller to delete once it is released.
fn sweep_dead(server: &Server, teams: &mut Teams) -> Vec<Orphans> {
    server
        .registry
        .sweep()
        .into_iter()
        .map(|pid| server.remove_team_locked(teams, pid))
        .collect()
}

/// Forgets a connection. When it was its team's last thread, the team goes
/// too, and the server stops holding the process. A connection whose team
/// was replaced (its process died and the pid was reused) touches nothing.
pub(crate) fn disconnect(server: &Server, connection: u64) {
    requests::forget(server, connection);
    let mut teams = server.teams();
    let Some(Connection {
        pid,
        tid,
        primary,
        incarnation,
        ..
    }) = server.connections().remove(&connection)
    else {
        return;
    };
    let current = teams.team(TeamId(pid)).map(|team| team.incarnation());
    if !primary || current != Some(incarnation) {
        return;
    }
    let left = teams.remove_thread(ThreadId(tid));
    // The team's event (if it goes) before the thread's, as the C++
    // disconnect announces them.
    let mut notices = Notices::new(server);
    let orphans = if left == Some(0) {
        let had = lineage::of_locked(server, &teams, pid);
        let identity = lineage::identity_locked(server, pid);
        let start_time = teams.team(TeamId(pid)).and_then(|team| team.start_time);
        let orphans = team_calls::team_emptied_locked(server, &mut teams, pid);
        // Gone (not kept for an `exec`): the process may connect again.
        if teams.team(TeamId(pid)).is_none()
            && let (Some(had), Some(identity)) = (had, identity)
        {
            lineage::retire_locked(server, pid, (identity, start_time), had);
        }
        Some(orphans)
    } else {
        None
    };
    if left.is_some() {
        notices.push(Event::Thread(ThreadEvent::Removed, tid, pid));
    }
    drop(teams);
    let retired = orphans.is_some();
    match orphans {
        Some(mut orphans) => {
            orphans.notices.absorb(notices);
            drop(orphans);
        }
        None => drop(notices),
    }
    if retired {
        lineage::clean(server);
    }
}

/// `fork`: the caller names its new child. The claim is checked: only a real
/// child of the caller is registered.
fn fork(server: &Server, context: &Context, child: i64) -> CallResult {
    let child = i32::try_from(child).map_err(|_| Status::BAD_VALUE)?;
    // Read before the teams lock (`lineage`).
    let identity = guest::identity_of(server, child);
    // Under the teams lock, as connect: a stale team of a dead process with
    // the child's pid goes before the child's is filed.
    let mut teams = server.teams();
    let mut orphans = sweep_dead(server, &mut teams);
    let attached = server
        .registry
        .attach_child(child, context.pid)
        .map_err(|_| Status::NOT_ALLOWED)?;
    if attached != AttachResult::Same && teams.team(TeamId(child)).is_some() {
        orphans.push(server.remove_team_locked(&mut teams, child));
    }
    let mut notices = Notices::new(server);
    let result = teams
        .team(TeamId(context.pid))
        .map(|t| t.ids)
        .ok_or(Status::BAD_VALUE)
        .map(|ids| {
            if teams.add_team(TeamId(child), ids) {
                notices.push(Event::Team(TeamEvent::Added, child));
                team_calls::started_locked(&mut teams, child, identity, None);
                lineage::filed_locked(server, child, identity);
            }
            team_calls::forked_locked(&mut teams, context.pid, child);
            fs_calls::forked_locked(server, context.pid, child);
        });
    // The child's areas are recorded with the child (teams → areas); the
    // files it gets copies of are copied once the lock is released.
    let copies = match result {
        Ok(()) => area::fork_locked(server, context.pid, child),
        Err(_) => Vec::new(),
    };
    drop(teams);
    drop(orphans);
    area::finish_fork(server, child, copies);
    // Only now: the child opens its areas' files as soon as it runs.
    team_calls::unlock_forked(server, child);
    drop(notices);
    result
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

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, PoisonError};

    use haiku_abi::B_BAD_THREAD_ID;
    use hyclone_auth::Ids;
    use hyclone_kernel::{GuestIds, Port, Status, TeamId, ThreadId};
    use hyclone_proto::{Request, ServercallId as Call};

    use super::{disconnect, dispatch};
    use crate::{
        guest::Peer,
        requests,
        server::{Connection, Server},
        simulated::Simulated,
        team_calls::kill_signal,
    };

    /// A team `pid` with main thread `pid`, as connect files it; returns
    /// its incarnation.
    fn file_team(server: &Server, pid: i32) -> u64 {
        let mut teams = server.teams();
        teams.add_team(TeamId(pid), GuestIds::default());
        teams.add_thread(TeamId(pid), ThreadId(pid));
        teams.team(TeamId(pid)).unwrap().incarnation()
    }

    /// The audit's high finding (docs/rust/HARDENING.md, R2a): a connection
    /// of a dead process, ending after its pid was reused, must leave the
    /// new team, its thread and its objects alone.
    #[test]
    fn a_stale_disconnect_leaves_the_pids_new_team_alone() {
        let server = Server::new(1);
        let old = file_team(&server, 77);
        // The old process died; its pid was reused by a new process.
        drop(server.remove_team_locked(&mut server.teams(), 77));
        let new = file_team(&server, 77);
        assert_ne!(old, new);
        let port = Arc::new(Port::new(77, 1, "new").unwrap());
        let id = server.objects().add_port(port).unwrap();

        let stale = |incarnation| Connection {
            pid: 77,
            tid: 77,
            primary: true,
            level: 0,
            incarnation,
            calls: Arc::default(),
        };
        server.connections().insert(1, stale(old));
        disconnect(&server, 1);
        assert!(server.teams().thread(ThreadId(77)).is_some());
        assert_eq!(server.objects().find_port(b"new"), Some(id));

        // The new team's own last connection ends it, objects and all.
        server.connections().insert(2, stale(new));
        disconnect(&server, 2);
        assert!(server.teams().team(TeamId(77)).is_none());
        assert_eq!(server.objects().find_port(b"new"), None);
    }

    /// A connection superseded by a later one of the same thread (the new
    /// image after exec) does not end the team when it closes.
    #[test]
    fn a_superseded_connection_does_not_end_the_team() {
        let server = Server::new(1);
        let incarnation = file_team(&server, 88);
        server.connections().insert(
            1,
            Connection {
                pid: 88,
                tid: 88,
                primary: false,
                level: 0,
                incarnation,
                calls: Arc::default(),
            },
        );
        disconnect(&server, 1);
        assert!(server.teams().team(TeamId(88)).is_some());
    }

    /// The signals the simulated threads got: thread and signal.
    type Signals = Arc<Mutex<Vec<(i32, i32)>>>;

    /// Where the simulated process's memory starts, and its size.
    const BASE: usize = 0x1000;
    const MEMORY: usize = 4096;

    /// A simulated server and process 500, with threads 500 and 501, whose
    /// signalled threads are recorded.
    fn simulated_team() -> (Arc<Server>, Arc<Simulated>, Signals) {
        simulated_team_on(Server::simulated(1))
    }

    /// [`simulated_team`] on `server`.
    fn simulated_team_on(server: Server) -> (Arc<Server>, Arc<Simulated>, Signals) {
        let server = Arc::new(server);
        let (uid, gid) = server.users.host_owner();
        let ids = Ids {
            uid,
            euid: uid,
            gid,
            egid: gid,
        };
        let signals = Signals::default();
        let record = Arc::clone(&signals);
        let process = Arc::new(Simulated::new(
            (500, None),
            vec![500, 501],
            ids,
            (BASE, vec![0; MEMORY]),
            Some(Arc::new(move |_, tid, signal| {
                record
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((tid, signal));
            })),
        ));
        server
            .registry
            .world()
            .expect("a simulated server has a simulated world")
            .spawn(Arc::clone(&process));
        (server, process, signals)
    }

    fn signalled(signals: &Signals) -> Vec<(i32, i32)> {
        signals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// `call` with `args` on `connection` of `peer`, as the server runs it.
    fn call(server: &Server, connection: u64, peer: &Peer, call: Call, args: &[i64]) -> i64 {
        let mut words = [0; 6];
        words[..args.len()].copy_from_slice(args);
        let request = Request::new(call, words);
        server
            .workers
            .run(|| dispatch(server, connection, peer, &request))
    }

    const BAD_THREAD_ID: i64 = B_BAD_THREAD_ID as i64;

    /// The server's record of a thread keeps the thread's handle, so an
    /// ended thread whose exit was not reported yet (its connection is
    /// still open) is gone, as from the kernel's thread hash
    /// (`signal.cpp:send_signal_to_thread_id`: `B_BAD_THREAD_ID`), even
    /// when a new thread of the team has its tid: neither the kill nor the
    /// request reaches the new thread. Once the new thread connects, its
    /// own record replaces the stale one and the kill reaches it.
    #[test]
    fn a_reused_tid_is_not_signalled_through_a_stale_record() {
        let (server, process, signals) = simulated_team();
        let peer = Peer::Simulated(Arc::clone(&process));
        assert_eq!(call(&server, 1, &peer, Call::Connect, &[500, 500]), 0);
        assert_eq!(call(&server, 2, &peer, Call::Connect, &[500, 501]), 0);
        process.end_thread(501);
        process.start_thread(501);
        let stale = (
            call(&server, 1, &peer, Call::KillThread, &[501]),
            requests::send(&server, 501, vec![0; 8]),
            signalled(&signals),
        );
        assert_eq!(stale, (BAD_THREAD_ID, Err(Status::BAD_THREAD_ID), vec![]));

        assert_eq!(call(&server, 3, &peer, Call::Connect, &[500, 501]), 0);
        let renewed = (
            call(&server, 1, &peer, Call::KillThread, &[501]),
            signalled(&signals),
        );
        assert_eq!(renewed, (0, vec![(501, kill_signal())]));
    }

    /// The check-then-use gap: the thread ends right after its claim was
    /// checked, before `connect` files it. The record keeps the handle the
    /// claim took, so the thread is known to have ended: calls on it answer
    /// `B_BAD_THREAD_ID`, and a new thread that gets its tid is not
    /// signalled.
    #[test]
    fn a_thread_that_ends_right_after_its_claim_is_checked_is_gone() {
        let (server, process, signals) = simulated_team();
        let peer = Peer::Simulated(Arc::clone(&process));
        assert_eq!(call(&server, 1, &peer, Call::Connect, &[500, 500]), 0);
        process.end_after_claim(501);
        assert_eq!(call(&server, 2, &peer, Call::Connect, &[500, 501]), 0);
        let base = i64::try_from(BASE).unwrap();
        let ended = (
            call(&server, 1, &peer, Call::GetThreadInfo, &[501, base]),
            call(&server, 1, &peer, Call::KillThread, &[501]),
            requests::send(&server, 501, vec![0; 8]),
        );
        assert_eq!(
            ended,
            (BAD_THREAD_ID, BAD_THREAD_ID, Err(Status::BAD_THREAD_ID))
        );
        process.start_thread(501);
        let reused = (
            call(&server, 1, &peer, Call::KillThread, &[501]),
            signalled(&signals),
        );
        assert_eq!(reused, (BAD_THREAD_ID, vec![]));
    }

    /// A second simulated process `pid`, child of `parent`, with one thread.
    fn simulated_child(server: &Server, pid: i32, parent: i32) -> Arc<Simulated> {
        let (uid, gid) = server.users.host_owner();
        let ids = Ids {
            uid,
            euid: uid,
            gid,
            egid: gid,
        };
        let process = Arc::new(Simulated::new(
            (pid, Some(parent)),
            vec![pid],
            ids,
            (BASE, vec![0; MEMORY]),
            None,
        ));
        server
            .registry
            .world()
            .expect("a simulated server has a simulated world")
            .spawn(Arc::clone(&process));
        process
    }

    const NOT_ALLOWED: i64 = haiku_abi::B_NOT_ALLOWED as i64;
    const ROOT: i64 = 0x1000;
    const OTHER: i64 = ROOT + 2;

    /// `/` at `ROOT` and `/x` at `OTHER` in `process`'s memory.
    fn write_paths(process: &Simulated) {
        assert_eq!(usize::try_from(ROOT).ok(), Some(BASE));
        process.write_bytes(BASE, b"/\0/x\0").unwrap();
    }

    /// The loader's start: its root and working directory, then the
    /// program's own `change_root` with flag 0 is refused.
    fn start(server: &Server, connection: u64, peer: &Peer) {
        let fd = i64::from(haiku_abi::HAIKU_AT_FDCWD);
        assert_eq!(
            call(server, connection, peer, Call::Setcwd, &[fd, ROOT, 1, 0]),
            0
        );
    }

    /// A simulated server with standard volumes in a fresh prefix (kept
    /// while the returned directory guard lives), and process 500.
    fn simulated_team_with_vfs(tag: &str) -> (Arc<Server>, Arc<Simulated>, Prefix) {
        let dir = std::env::temp_dir().join(format!("hcdisp-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (uid, gid) = crate::sys::user();
        let vfs = hyclone_vfs::Vfs::standard(&dir, hyclone_vfs::UserMap::owner(uid, gid)).unwrap();
        let (server, process, _) = simulated_team_on(Server::simulated(1).with_vfs(vfs));
        (server, process, Prefix(dir))
    }

    /// Removes a test's prefix when dropped.
    struct Prefix(std::path::PathBuf);

    impl Drop for Prefix {
        fn drop(&mut self) {
            let _ = std::process::Command::new("chmod")
                .args(["-R", "u+rwx"])
                .arg(&self.0)
                .status();
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A team whose only connection ends is removed, but its process lives
    /// on and connects again: it is the same process (its pid and start
    /// time), so it keeps its ids and root and gets no new start, as the
    /// kernel's team, which a connection does not end, would.
    #[test]
    fn a_process_that_connects_again_keeps_its_ids_and_root() {
        let (server, process, _prefix) = simulated_team_with_vfs("again");
        write_paths(&process);
        let peer = Peer::Simulated(Arc::clone(&process));
        assert_eq!(call(&server, 1, &peer, Call::Connect, &[500, 500]), 0);
        start(&server, 1, &peer);
        assert_eq!(
            call(&server, 1, &peer, Call::Setreuid, &[1000, -1, 1, 0, 0]),
            0
        );
        assert_eq!(call(&server, 1, &peer, Call::Disconnect, &[]), 0);
        assert!(server.teams().team(TeamId(500)).is_none());

        assert_eq!(call(&server, 2, &peer, Call::Connect, &[500, 500]), 0);
        assert_eq!(call(&server, 2, &peer, Call::Getuid, &[0]), 1000);
        assert_eq!(call(&server, 2, &peer, Call::Getuid, &[1]), 1000);
        assert_eq!(
            call(&server, 2, &peer, Call::ChangeRoot, &[OTHER, 2, 0]),
            NOT_ALLOWED
        );
        assert_eq!(call(&server, 2, &peer, Call::ChangeRoot, &[ROOT, 1, 0]), 0);
        assert_eq!(
            call(&server, 2, &peer, Call::Setreuid, &[0, -1, 1, 0, 0]),
            NOT_ALLOWED
        );
    }

    /// A new process whose parent is a team (`load_image`, a spawn) is the
    /// parent's child, as team.cpp:load_image_internal makes it
    /// (usergroup.cpp:inherit_parent_user_and_group, and the parent's root
    /// and working directory): it has the parent's ids, not the host's,
    /// and gets no start of its own.
    #[test]
    fn a_child_of_a_team_has_its_parents_ids_and_root() {
        let (server, parent, _prefix) = simulated_team_with_vfs("child");
        write_paths(&parent);
        let parent_peer = Peer::Simulated(Arc::clone(&parent));
        assert_eq!(
            call(&server, 1, &parent_peer, Call::Connect, &[500, 500]),
            0
        );
        start(&server, 1, &parent_peer);
        assert_eq!(
            call(
                &server,
                1,
                &parent_peer,
                Call::Setreuid,
                &[1000, -1, 1, 0, 0]
            ),
            0
        );

        let child = simulated_child(&server, 600, 500);
        write_paths(&child);
        let peer = Peer::Simulated(Arc::clone(&child));
        assert_eq!(call(&server, 3, &peer, Call::Connect, &[600, 600]), 0);
        assert_eq!(call(&server, 3, &peer, Call::Getuid, &[0]), 1000);
        assert_eq!(call(&server, 3, &peer, Call::Getuid, &[1]), 1000);
        assert_eq!(
            call(&server, 3, &peer, Call::Setreuid, &[0, -1, 1, 0, 0]),
            NOT_ALLOWED
        );
        assert_eq!(
            call(&server, 3, &peer, Call::ChangeRoot, &[OTHER, 2, 0]),
            NOT_ALLOWED
        );
        assert_eq!(call(&server, 3, &peer, Call::ChangeRoot, &[ROOT, 1, 0]), 0);
    }

    /// A parent at uid 1000 names the child it spawned (`name_spawned_child`)
    /// and ends at once, before the child connects, so the child's parent
    /// is no team any more (it was reparented, as after a double fork).
    /// The record made at the spawn still gives the child the parent's ids
    /// and root, and no start of its own (team.cpp:load_image_internal).
    /// The simulated registry stands in for `/proc` (parents and start
    /// times); the real reads are procfs.rs's unit test's.
    #[test]
    fn a_spawned_child_keeps_its_parents_ids_after_the_parent_ends() {
        let (server, parent, _prefix) = simulated_team_with_vfs("spawned");
        write_paths(&parent);
        let parent_peer = Peer::Simulated(Arc::clone(&parent));
        assert_eq!(
            call(&server, 1, &parent_peer, Call::Connect, &[500, 500]),
            0
        );
        start(&server, 1, &parent_peer);
        assert_eq!(
            call(
                &server,
                1,
                &parent_peer,
                Call::Setreuid,
                &[1000, -1, 1, 0, 0]
            ),
            0
        );
        let child = simulated_child(&server, 600, 500);
        write_paths(&child);
        assert_eq!(
            call(&server, 1, &parent_peer, Call::NameSpawnedChild, &[600]),
            0
        );
        assert_eq!(call(&server, 1, &parent_peer, Call::Disconnect, &[]), 0);
        parent.kill();
        assert!(server.teams().team(TeamId(500)).is_none());

        let peer = Peer::Simulated(Arc::clone(&child));
        assert_eq!(call(&server, 3, &peer, Call::Connect, &[600, 600]), 0);
        assert_eq!(call(&server, 3, &peer, Call::Getuid, &[0]), 1000);
        assert_eq!(call(&server, 3, &peer, Call::Getuid, &[1]), 1000);
        assert_eq!(
            call(&server, 3, &peer, Call::ChangeRoot, &[OTHER, 2, 0]),
            NOT_ALLOWED
        );
    }

    /// Only a team's own children can be named: another process's child,
    /// or the caller itself, is refused, and leaves no record.
    /// The simulated registry stands in for `/proc` (parents and start
    /// times); the real reads are procfs.rs's unit test's.
    #[test]
    fn a_team_names_only_its_own_children() {
        let (server, parent, _prefix) = simulated_team_with_vfs("names");
        let parent_peer = Peer::Simulated(Arc::clone(&parent));
        assert_eq!(
            call(&server, 1, &parent_peer, Call::Connect, &[500, 500]),
            0
        );
        assert_eq!(
            call(
                &server,
                1,
                &parent_peer,
                Call::Setreuid,
                &[1000, -1, 1, 0, 0]
            ),
            0
        );
        let stranger = simulated_child(&server, 700, 999);
        for pid in [700, 500, 12_345] {
            assert_eq!(
                call(&server, 1, &parent_peer, Call::NameSpawnedChild, &[pid]),
                NOT_ALLOWED,
                "{pid}"
            );
        }
        // The stranger is a team started by the host: root, with a start.
        let peer = Peer::Simulated(Arc::clone(&stranger));
        assert_eq!(call(&server, 3, &peer, Call::Connect, &[700, 700]), 0);
        assert_eq!(call(&server, 3, &peer, Call::Getuid, &[1]), 0);
    }

    /// The parent is checked again under the teams lock: a process whose
    /// parent's pid now belongs to a team that started after it (the
    /// parent ended and its pid was taken) does not get that team's ids.
    /// The simulated registry stands in for `/proc` (parents and start
    /// times); the real reads are procfs.rs's unit test's.
    #[test]
    fn a_child_does_not_inherit_from_a_later_process_with_its_parents_pid() {
        let (server, _old_parent, _prefix) = simulated_team_with_vfs("reused");
        let child = simulated_child(&server, 600, 500);
        // The old parent ended; a new process took pid 500 and is a team
        // at uid 2000.
        let newcomer = simulated_child(&server, 500, 1);
        let newcomer_peer = Peer::Simulated(Arc::clone(&newcomer));
        assert_eq!(
            call(&server, 1, &newcomer_peer, Call::Connect, &[500, 500]),
            0
        );
        assert_eq!(
            call(
                &server,
                1,
                &newcomer_peer,
                Call::Setreuid,
                &[2000, -1, 1, 0, 0]
            ),
            0
        );
        let peer = Peer::Simulated(Arc::clone(&child));
        assert_eq!(call(&server, 3, &peer, Call::Connect, &[600, 600]), 0);
        assert_eq!(call(&server, 3, &peer, Call::Getuid, &[1]), 0);
    }

    /// The start time of a connecting process cannot be read (`/proc`
    /// failed, say under load): the connect is refused, as when its ids
    /// cannot be read, rather than starting a team as the host's (root,
    /// with the loader's start open). The record kept for it stays, so a
    /// later connect gets it. The simulated registry stands in for `/proc`
    /// here; the real reads are procfs.rs's unit test's.
    #[test]
    fn a_process_whose_start_time_cannot_be_read_is_refused() {
        let (server, parent, _prefix) = simulated_team_with_vfs("unreadable");
        let parent_peer = Peer::Simulated(Arc::clone(&parent));
        assert_eq!(
            call(&server, 1, &parent_peer, Call::Connect, &[500, 500]),
            0
        );
        assert_eq!(
            call(
                &server,
                1,
                &parent_peer,
                Call::Setreuid,
                &[1000, -1, 1, 0, 0]
            ),
            0
        );
        let child = simulated_child(&server, 600, 500);
        assert_eq!(
            call(&server, 1, &parent_peer, Call::NameSpawnedChild, &[600]),
            0
        );
        assert_eq!(call(&server, 1, &parent_peer, Call::Disconnect, &[]), 0);
        parent.kill();

        let peer = Peer::Simulated(Arc::clone(&child));
        child.hide_start_time(true);
        assert_eq!(
            call(&server, 3, &peer, Call::Connect, &[600, 600]),
            NOT_ALLOWED
        );
        assert!(server.teams().team(TeamId(600)).is_none());
        child.hide_start_time(false);
        assert_eq!(call(&server, 4, &peer, Call::Connect, &[600, 600]), 0);
        assert_eq!(call(&server, 4, &peer, Call::Getuid, &[1]), 1000);
    }

    /// The `start_time` (offset 152) and `parent` (offset 116) of team
    /// `team`'s `team_info`, as `get_team_info` on `connection` of `peer`
    /// writes it at [`BASE`], and its status.
    fn start_and_parent(
        server: &Server,
        (connection, peer): (u64, &Peer),
        team: i64,
    ) -> (i64, u64, i32) {
        let at = i64::try_from(BASE).unwrap();
        let status = call(server, connection, peer, Call::GetTeamInfo, &[team, at]);
        let Peer::Simulated(process) = peer else {
            unreachable!("a simulated peer")
        };
        let mut info = [0u8; 160];
        process.read_bytes(BASE, &mut info).unwrap();
        let start = u64::from_ne_bytes(info[152..160].try_into().unwrap());
        let parent = i32::from_ne_bytes(info[116..120].try_into().unwrap());
        (status, start, parent)
    }

    /// team.cpp:574 (`Team::Create`): a team's `start_time` is set once,
    /// when the team is made, and `fill_team_info` copies it: what
    /// `get_team_info` reports is the team's own value, every call.
    #[test]
    fn get_team_info_reports_the_start_time_the_team_has() {
        let (server, process, _) = simulated_team();
        let peer = Peer::Simulated(Arc::clone(&process));
        assert_eq!(call(&server, 1, &peer, Call::Connect, &[500, 500]), 0);
        server.teams().team_mut(TeamId(500)).unwrap().start_time = Some(123_456_789);
        for _ in 0..3 {
            let (status, start, _) = start_and_parent(&server, (1, &peer), 0);
            assert_eq!((status, start), (0, 123_456_789));
        }
    }

    /// The same process connecting again after its team went with its last
    /// connection (`lineage`, "the same process again") is the team the
    /// kernel never ended: it keeps its start time (team.cpp:574 sets it
    /// once, at `Team::Create`).
    #[test]
    fn a_team_connecting_again_keeps_its_start_time() {
        let (server, process, _) = simulated_team();
        let peer = Peer::Simulated(Arc::clone(&process));
        assert_eq!(call(&server, 1, &peer, Call::Connect, &[500, 500]), 0);
        server.teams().team_mut(TeamId(500)).unwrap().start_time = Some(42);
        disconnect(&server, 1);
        assert!(server.teams().team(TeamId(500)).is_none());
        assert_eq!(call(&server, 2, &peer, Call::Connect, &[500, 500]), 0);
        let (status, start, _) = start_and_parent(&server, (2, &peer), 0);
        assert_eq!((status, start), (0, 42));
    }

    /// In the kernel a team's parent is always a team: the one that made
    /// it, or the kernel team once that one ended (team.cpp:team_remove_team,
    /// "move the team's children to the kernel team"); only the kernel team
    /// has none (`fill_team_info`: -1). A parent process that is no team
    /// (the host's shell) is the system team, here the server's process;
    /// a parent that is a team is that team.
    #[test]
    fn a_parent_that_is_no_team_is_the_system_team() {
        let (server, process, _) = simulated_team();
        let peer = Peer::Simulated(Arc::clone(&process));
        let host_shell = 400;
        let (uid, gid) = server.users.host_owner();
        let ids = Ids {
            uid,
            euid: uid,
            gid,
            egid: gid,
        };
        let world = server.registry.world().unwrap();
        world.spawn(Arc::new(Simulated::new(
            (host_shell, None),
            vec![host_shell],
            ids,
            (BASE, vec![0; MEMORY]),
            None,
        )));
        let orphan = Arc::new(Simulated::new(
            (700, Some(host_shell)),
            vec![700],
            ids,
            (BASE, vec![0; MEMORY]),
            None,
        ));
        world.spawn(Arc::clone(&orphan));
        let child = Arc::new(Simulated::new(
            (600, Some(500)),
            vec![600],
            ids,
            (BASE, vec![0; MEMORY]),
            None,
        ));
        world.spawn(Arc::clone(&child));
        assert_eq!(call(&server, 1, &peer, Call::Connect, &[500, 500]), 0);
        let child_peer = Peer::Simulated(Arc::clone(&child));
        assert_eq!(call(&server, 2, &child_peer, Call::Connect, &[600, 600]), 0);
        let orphan_peer = Peer::Simulated(Arc::clone(&orphan));
        assert_eq!(
            call(&server, 3, &orphan_peer, Call::Connect, &[700, 700]),
            0
        );

        let system = i32::try_from(std::process::id()).unwrap();
        assert_eq!(start_and_parent(&server, (3, &orphan_peer), 0).2, system);
        assert_eq!(start_and_parent(&server, (2, &child_peer), 0).2, 500);
        // The system team itself has none.
        assert_eq!(start_and_parent(&server, (1, &peer), 1).2, -1);
    }
}
