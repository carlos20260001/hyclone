//! The debugger calls (R2f, `server_debug.cpp`): `debug_output`,
//! `install_default_debugger`, `install_team_debugger` and `register_nub`,
//! and the debugger's `B_DEBUGGER_MESSAGE_TEAM_DELETED` when a debugged
//! team goes.
//!
//! The debugging itself happens in the debugged team: `install_team_debugger`
//! is a request (R2d, `requests`) to the target team's main thread, whose
//! loader creates the nub port and thread (`loader_debugger.cpp`), gives
//! the nub port to the debugger team, and calls `register_nub` on the
//! request's connection. Its threads then stop and talk to the debugger
//! through the debugger port and the nub port, all guest to guest. The
//! server records who debugs whom, hands the debugged team's write lock to
//! the debugger, and tells the debugger when the team is gone.
//!
//! # Locks and waits
//!
//! `Debug::teams` is a leaf, taken under the teams lock (a team's records
//! go with it) or alone. `install_team_debugger` blocks: it waits for its
//! target team to appear (as the C++ server does, ten steps of 100 ms) and
//! for the request's answer, each with no lock held and its worker slot
//! given back. The debugger's message for a team that went is written
//! when the team's `Orphans` drop, with no lock held and without waiting
//! (see `notify::Event::Debugger`).
//!
//! # Where this differs from the C++ server
//!
//! Each is deliberate and listed in ARCHITECTURE.md §23:
//!
//! - The debugger port must be the caller's own, and a team cannot debug
//!   itself (`B_NOT_ALLOWED`), as on the system, where the debugger team is
//!   the port's owner. A team may debug another only if it runs as the
//!   same user or as the guest's root (the system's rule). The C++ server
//!   takes any port and any team, its own included.
//! - Two debuggers racing for one team: the second is refused at once
//!   (the first holds a reservation from before its request); in the C++
//!   server both requests are sent and the loader refuses the second.
//! - `register_nub` gives the write lock semaphore to the debugger only if
//!   it is the caller's own (the C++ server moves whatever id it is given
//!   into the debugger's list, so the debugger's end would delete another
//!   team's semaphore).
//! - The debugger's message for a team that went is written without
//!   waiting, under the write lock only if it can be taken at once; the C++
//!   server waits for the lock and for room in the port for ever, in the
//!   disconnect of the team's last thread. The message's padding is zero.
//! - `debug_output` reads at most [`MAX_OUTPUT`] bytes (the rest is not
//!   read) and prints the bytes escaped; the C++ server allocates whatever
//!   the guest names.
//! - A debugger's team going ends its debugging of other teams, so a new
//!   debugger can attach (the C++ server keeps the old debugger's pid
//!   recorded, and refuses every later one).

use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use hyclone_kernel::{
    Message, MessageInfo, RateLimit, Repeat, Repeats, Status, TeamId, ThreadId, shown,
};

use crate::{
    guest,
    ipc::{caller, size},
    notify::Event,
    server::Server,
};

/// Guests' debug output: every guest writes some at start-up (the burst),
/// then at most 120 lines a minute; the rest is counted, not written.
static DEBUG_OUTPUT: RateLimit = RateLimit::new("debug output", 2048, 120, Duration::from_secs(60));

/// Debug output already written in this run: a guest repeating the same
/// line (monika's stubs report the same missing call at every call) is
/// shown once, then counted, with one summary line a minute.
static DEBUG_REPEATS: Repeats = Repeats::new(4096, Duration::from_secs(60));

/// The most bytes of one debug output line written (escaped).
const MAX_SHOWN: usize = 1024;

/// The most bytes of a `debug_output` string read.
pub const MAX_OUTPUT: usize = 4096;

/// `REQUEST_ID_install_team_debugger`.
const REQUEST_ID_INSTALL_TEAM_DEBUGGER: u32 = 1;

/// `B_DEBUGGER_MESSAGE_TEAM_DELETED`.
const TEAM_DELETED: i32 = 10;

/// `sizeof(debug_debugger_message_data)` on x86-64 (measured with the
/// shared headers).
const DEBUGGER_MESSAGE_SIZE: usize = 1136;

/// How many times, and how long apart, `install_team_debugger` looks for
/// its target team (the C++ server's ten steps of 100 ms: a team just
/// spawned may not have connected yet).
const LOOKS: usize = 10;
const LOOK_INTERVAL: Duration = Duration::from_millis(100);

/// A debugged team's debugger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Debugger {
    /// The debugger team.
    team: i32,
    /// The debugger port.
    port: i32,
    /// The debugged team's write lock (`register_nub`), -1 before.
    write_lock: i32,
    /// `false` while the install request is out.
    installed: bool,
}

/// The debugger records.
#[derive(Debug)]
pub(crate) struct Debug {
    /// By debugged team.
    teams: Mutex<HashMap<i32, Debugger>>,
    /// The port of the default debugger (`install_default_debugger`), -1
    /// for none. Recorded only, as in the C++ server.
    default_port: Mutex<i32>,
}

impl Default for Debug {
    fn default() -> Self {
        Self {
            teams: Mutex::new(HashMap::new()),
            default_port: Mutex::new(-1),
        }
    }
}

impl Debug {
    fn teams(&self) -> MutexGuard<'_, HashMap<i32, Debugger>> {
        self.teams.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether no team is recorded as debugged (for the fuzz driver's
    /// checks).
    #[cfg(any(test, fuzzing))]
    pub(crate) fn is_empty(&self) -> bool {
        self.teams().is_empty()
    }
}

impl Server {
    /// Called under the teams lock when team `pid` goes (not for `exec`):
    /// its debugger is told (an event for the caller's notices), with the
    /// team's nub port, which the caller deletes; and the teams it debugged
    /// are free for another debugger. Returns the event and the nub port.
    pub(crate) fn end_debugging_locked(
        &self,
        pid: i32,
        nub_port: i32,
    ) -> (Option<Event>, Option<std::sync::Arc<hyclone_kernel::Port>>) {
        let debugger = {
            let mut teams = self.debug.teams();
            teams.retain(|_, d| d.team != pid);
            teams.remove(&pid)
        };
        let Some(debugger) = debugger.filter(|d| d.installed) else {
            return (None, None);
        };
        let mut objects = self.objects();
        let nub = (nub_port >= 0)
            .then(|| objects.remove_port(nub_port))
            .flatten();
        let event = objects.port(debugger.port).map(|port| Event::Debugger {
            port,
            lock: objects.semaphore(debugger.write_lock),
            message: team_deleted(pid),
        });
        (event, nub)
    }
}

/// `B_DEBUGGER_MESSAGE_TEAM_DELETED` for team `pid`: the message data, zero
/// but its origin (thread -1, team `pid`, nub port -1).
fn team_deleted(pid: i32) -> Message {
    let mut data = vec![0u8; DEBUGGER_MESSAGE_SIZE];
    for (at, value) in [(0, -1i32), (4, pid), (8, -1)] {
        if let Some(slot) = data.get_mut(at..at + 4) {
            slot.copy_from_slice(&value.to_ne_bytes());
        }
    }
    Message {
        code: TEAM_DELETED,
        data,
        info: MessageInfo {
            size: DEBUGGER_MESSAGE_SIZE,
            sender: 0,
            sender_group: 0,
            sender_team: pid,
        },
    }
}

/// `debug_output(string, length)`: prints a guest's debug line.
pub(crate) fn debug_output(
    server: &Server,
    (pid, tid): (i32, i32),
    address: i64,
    length: usize,
) -> Result<(), Status> {
    let mut text = vec![0u8; length.min(MAX_OUTPUT)];
    caller(server, pid)?
        .read_bytes(size(address), &mut text)
        .map_err(|_| Status::BAD_ADDRESS)?;
    match DEBUG_REPEATS.check(&text, Instant::now()) {
        Repeat::New => DEBUG_OUTPUT.log(format_args!(
            "[{pid}] [{tid}] _kern_debug_output: {}",
            shown(&text, MAX_SHOWN)
        )),
        Repeat::Again {
            summary: Some(dropped),
        } => DEBUG_OUTPUT.log(format_args!(
            "(debug output: {dropped} repeated lines not shown)"
        )),
        Repeat::Again { summary: None } => {}
    }
    Ok(())
}

/// `install_default_debugger(port)`: records the default debugger's port.
pub(crate) fn install_default_debugger(server: &Server, port: i32) -> Result<(), Status> {
    if !server.port_exists(port) {
        return Err(Status::BAD_PORT_ID);
    }
    *server
        .debug
        .default_port
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = port;
    Ok(())
}

/// The arguments of an install request, as the loader reads them
/// (`InstallTeamDebuggerRequestArgs`): the request id, the debugger team,
/// the debugger port.
fn install_request(debugger: i32, port: i32) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(12);
    bytes.extend_from_slice(&REQUEST_ID_INSTALL_TEAM_DEBUGGER.to_ne_bytes());
    bytes.extend_from_slice(&debugger.to_ne_bytes());
    bytes.extend_from_slice(&port.to_ne_bytes());
    bytes
}

/// `install_team_debugger(team, port)`: the caller becomes `team`'s
/// debugger, with `port` its debugger port. Returns the team's nub port.
pub(crate) fn install_team_debugger(
    server: &Server,
    pid: i32,
    team: i32,
    port: i32,
) -> Result<i64, Status> {
    // A team just spawned may not have connected yet.
    for _ in 0..LOOKS {
        let found = {
            let teams = server.teams();
            teams.team(TeamId(team)).is_some() && teams.thread(ThreadId(team)).is_some()
        };
        if found {
            break;
        }
        let pause = guest::limit_duration(server, LOOK_INTERVAL);
        server.workers.blocking(|| std::thread::sleep(pause));
    }
    {
        let teams = server.teams();
        let target = teams.team(TeamId(team)).ok_or(Status::BAD_TEAM_ID)?;
        teams.thread(ThreadId(team)).ok_or(Status::BAD_TEAM_ID)?;
        let owner = server.objects().port(port).map(|p| p.owner());
        match owner {
            None => return Err(Status::BAD_PORT_ID),
            Some(owner) if owner != pid => return Err(Status::NOT_ALLOWED),
            Some(_) => {}
        }
        let caller = teams.team(TeamId(pid)).ok_or(Status::BAD_VALUE)?.ids;
        if team == pid || (caller.euid != 0 && caller.euid != target.ids.uid) {
            return Err(Status::NOT_ALLOWED);
        }
        // Reserved under the teams lock: a team being removed takes its
        // record with it.
        let mut debugged = server.debug.teams();
        if debugged.contains_key(&team) {
            return Err(Status::NOT_ALLOWED);
        }
        debugged.insert(
            team,
            Debugger {
                team: pid,
                port,
                write_lock: -1,
                installed: false,
            },
        );
    }
    let answer = crate::requests::send(server, team, install_request(pid, port));
    let mut debugged = server.debug.teams();
    let mine = |d: &Debugger| d.team == pid && d.port == port && !d.installed;
    match answer {
        Ok(nub) if nub >= 0 => match debugged.get_mut(&team) {
            Some(record) if mine(record) => {
                record.installed = true;
                Ok(nub)
            }
            // The team (or this debugger) went meanwhile.
            _ => Err(Status::BAD_TEAM_ID),
        },
        failed => {
            if debugged.get(&team).is_some_and(mine) {
                debugged.remove(&team);
            }
            match failed {
                Ok(status) => Err(i32::try_from(status)
                    .ok()
                    .and_then(Status::new)
                    .unwrap_or(Status::BAD_VALUE)),
                Err(status) => Err(status),
            }
        }
    }
}

/// `register_nub(port, thread, write_lock)`: the caller's loader names its
/// nub port and thread and its debugger write lock; the write lock goes to
/// the debugger team, if it is the caller's.
pub(crate) fn register_nub(
    server: &Server,
    pid: i32,
    port: i32,
    thread: i32,
    write_lock: i32,
) -> Result<(), Status> {
    let mut teams = server.teams();
    let team = teams.team_mut(TeamId(pid)).ok_or(Status::BAD_VALUE)?;
    team.info.debugger_nub_port = port;
    team.info.debugger_nub_thread = thread;
    let debugger = {
        let mut debugged = server.debug.teams();
        debugged.get_mut(&pid).map(|record| {
            record.write_lock = write_lock;
            record.team
        })
    };
    if let Some(debugger) = debugger
        && let Some(sem) = server.objects().semaphore(write_lock)
        && sem.owner() == pid
    {
        sem.set_owner(debugger);
    }
    drop(teams);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use hyclone_kernel::{GuestIds, Port, Semaphore, TeamId, ThreadId, Timeout, Workers};

    use super::{
        DEBUGGER_MESSAGE_SIZE, Debugger, TEAM_DELETED, install_request, register_nub, team_deleted,
    };
    use crate::server::Server;

    fn file_team(server: &Server, pid: i32) {
        let mut teams = server.teams();
        teams.add_team(TeamId(pid), GuestIds::default());
        teams.add_thread(TeamId(pid), ThreadId(pid));
    }

    /// Team 1 debugs team 2 through port `port`; returns it and team 2's
    /// write lock, already handed over by `register_nub`.
    fn debugging(server: &Server) -> (Arc<Port>, Arc<Semaphore>) {
        file_team(server, 1);
        file_team(server, 2);
        let port = Arc::new(Port::new(1, 4, "debugger").unwrap());
        let port_id = server.objects().add_port(Arc::clone(&port)).unwrap();
        let lock = Arc::new(Semaphore::new(2, 1, "write lock").unwrap());
        let lock_id = server.objects().add_semaphore(Arc::clone(&lock)).unwrap();
        let nub = Arc::new(Port::new(1, 1, "nub").unwrap());
        let nub_id = server.objects().add_port(nub).unwrap();
        server.debug.teams().insert(
            2,
            Debugger {
                team: 1,
                port: port_id,
                write_lock: -1,
                installed: true,
            },
        );
        register_nub(server, 2, nub_id, 2, lock_id).unwrap();
        assert_eq!(lock.owner(), 1, "the write lock is the debugger's now");
        (port, lock)
    }

    #[test]
    fn a_debugged_team_going_tells_its_debugger_and_drops_its_nub() {
        let server = Server::new(1);
        let (port, lock) = debugging(&server);
        let orphans = server.remove_team_locked(&mut server.teams(), 2);
        drop(orphans);
        let workers = Workers::new(1);
        let message = workers
            .run(|| port.read(Timeout::Immediate, &workers))
            .unwrap();
        assert_eq!(message.code, TEAM_DELETED);
        assert_eq!(&message.data[4..8], &2i32.to_ne_bytes());
        // The write lock was taken and given back; the nub port is gone.
        assert_eq!(lock.count(), 1);
        assert!(server.objects().find_port(b"nub").is_none());
        assert!(server.debug.is_empty());
    }

    #[test]
    fn a_debugger_going_frees_its_teams_for_another() {
        let server = Server::new(1);
        let (_, lock) = debugging(&server);
        let orphans = server.remove_team_locked(&mut server.teams(), 1);
        drop(orphans);
        assert!(server.debug.is_empty());
        // The debugger's objects went with it: its port, the nub it was
        // given, and the write lock it took over.
        assert!(server.objects().find_port(b"nub").is_none());
        assert_eq!(
            lock.acquire(1, Timeout::Immediate, &Workers::new(1)),
            Err(hyclone_kernel::Status::BAD_SEM_ID)
        );
    }

    #[test]
    fn only_the_callers_own_write_lock_goes_to_the_debugger() {
        let server = Server::new(1);
        file_team(&server, 3);
        let theirs = Arc::new(Semaphore::new(4, 1, "someone else's").unwrap());
        let id = server.objects().add_semaphore(Arc::clone(&theirs)).unwrap();
        server.debug.teams().insert(
            3,
            Debugger {
                team: 5,
                port: 0,
                write_lock: -1,
                installed: false,
            },
        );
        register_nub(&server, 3, 9, 3, id).unwrap();
        assert_eq!(theirs.owner(), 4);
        server.debug.teams().clear();
    }

    #[test]
    fn messages_are_laid_out_as_the_loader_and_debugger_read_them() {
        let request = install_request(5, 9);
        assert_eq!(request.len(), 12);
        assert_eq!(&request[..4], &1u32.to_ne_bytes());
        assert_eq!(&request[8..], &9i32.to_ne_bytes());
        let message = team_deleted(77);
        assert_eq!(message.code, TEAM_DELETED);
        assert_eq!(message.data.len(), DEBUGGER_MESSAGE_SIZE);
        assert_eq!(
            &message.data[..12],
            &[255, 255, 255, 255, 77, 0, 0, 0, 255, 255, 255, 255]
        );
        assert!(message.data[12..].iter().all(|&b| b == 0));
        assert_eq!(message.info.sender_team, 77);
    }
}
