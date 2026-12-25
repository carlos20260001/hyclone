//! The debugger calls (R2f, `server_debug.cpp`): `debug_output`,
//! `install_default_debugger`, `install_team_debugger`, `register_nub`, and
//! `remove_team_debugger` and `write_debugger_area` (the Rust server's only),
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
    /// The sample areas the debuggers named in their
    /// `B_DEBUG_MESSAGE_START_PROFILER` messages, by debugged team and
    /// thread: the only memory of a debugger its debugged team may write
    /// (`write_debugger_area`). A leaf, taken alone.
    profiles: Mutex<HashMap<(i32, i32), SampleArea>>,
}

/// A profiled thread's sample area, as the debugger named it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SampleArea {
    /// The debugger's area.
    area: i32,
    /// `false` once the debugger sent `B_DEBUG_MESSAGE_STOP_PROFILER`: the
    /// nub may still write the profile's samples once.
    active: bool,
}

impl Default for Debug {
    fn default() -> Self {
        Self {
            teams: Mutex::new(HashMap::new()),
            default_port: Mutex::new(-1),
            profiles: Mutex::new(HashMap::new()),
        }
    }
}

impl Debug {
    fn teams(&self) -> MutexGuard<'_, HashMap<i32, Debugger>> {
        self.teams.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn profiles(&self) -> MutexGuard<'_, HashMap<(i32, i32), SampleArea>> {
        self.profiles.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The profiles of debugged team `team` end (its debugger went, or it
    /// did).
    fn end_profiles(&self, team: i32) {
        self.profiles().retain(|&(t, _), _| t != team);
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
            let freed: Vec<i32> = teams
                .iter()
                .filter(|(_, d)| d.team == pid)
                .map(|(&t, _)| t)
                .collect();
            teams.retain(|_, d| d.team != pid);
            for team in freed {
                self.debug.end_profiles(team);
            }
            teams.remove(&pid)
        };
        self.debug.end_profiles(pid);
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

/// How many times, and how long apart, `remove_team_debugger` looks for the
/// nub thread to have ended (at most a second).
const NUB_LOOKS: usize = 100;
const NUB_LOOK_INTERVAL: Duration = Duration::from_millis(10);

/// `B_PERMISSION_DENIED`.
const PERMISSION_DENIED: Status = Status::from_code(haiku_abi::B_PERMISSION_DENIED);

/// `remove_team_debugger(team)`, as `debug/user_debugger.cpp:
/// _user_remove_team_debugger`: `B_BAD_VALUE` when no debugger is installed,
/// `B_PERMISSION_DENIED` unless the caller runs as root, as the team's
/// effective user or is its debugger. The record goes (a new debugger may
/// attach), the nub port is deleted, which ends the nub thread in the
/// debugged team and with it the debugger and its profiles there, and the
/// call waits for that thread to end, as the kernel waits for its nub
/// thread. The write lock goes with the debugger: the threads waiting for
/// it get `B_BAD_SEM_ID`, as they do when the debugger dies.
pub(crate) fn remove_team_debugger(server: &Server, pid: i32, team: i32) -> Result<(), Status> {
    let (nub_port, nub_thread, write_lock) = {
        let mut teams = server.teams();
        let caller_euid = teams.team(TeamId(pid)).ok_or(Status::BAD_VALUE)?.ids.euid;
        let target = teams.team_mut(TeamId(team)).ok_or(Status::BAD_TEAM_ID)?;
        let mut debugged = server.debug.teams();
        let record = debugged
            .get(&team)
            .filter(|d| d.installed)
            .copied()
            .ok_or(Status::BAD_VALUE)?;
        if caller_euid != 0 && caller_euid != target.ids.euid && record.team != pid {
            return Err(PERMISSION_DENIED);
        }
        debugged.remove(&team);
        server.debug.end_profiles(team);
        let nub = (
            target.info.debugger_nub_port,
            target.info.debugger_nub_thread,
        );
        target.info.debugger_nub_port = -1;
        target.info.debugger_nub_thread = -1;
        (nub.0, nub.1, record.write_lock)
    };
    let (nub, lock) = {
        let mut objects = server.objects();
        let nub = (nub_port >= 0)
            .then(|| objects.remove_port(nub_port))
            .flatten();
        let lock = (write_lock >= 0)
            .then(|| objects.remove_semaphore(write_lock))
            .flatten();
        (nub, lock)
    };
    if let Some(port) = nub {
        port.delete();
    }
    if let Some(sem) = lock {
        sem.delete();
    }
    if nub_thread >= 0 {
        for _ in 0..NUB_LOOKS {
            if server.teams().thread(ThreadId(nub_thread)).is_none() {
                break;
            }
            let pause = guest::limit_duration(server, NUB_LOOK_INTERVAL);
            server.workers.blocking(|| std::thread::sleep(pause));
        }
    }
    Ok(())
}

/// The most bytes one `write_debugger_area` copies: more than the loader's
/// largest batch of samples (4096 entries).
pub const MAX_AREA_WRITE: usize = 64 * 1024;

/// `B_DEBUG_MESSAGE_START_PROFILER` and `B_DEBUG_MESSAGE_STOP_PROFILER`.
const NUB_START_PROFILER: i32 = 2000;
const NUB_STOP_PROFILER: i32 = 2001;

fn i32_at(data: &[u8], at: usize) -> Option<i32> {
    let bytes = data.get(at..at.checked_add(4)?)?;
    Some(i32::from_ne_bytes(bytes.try_into().ok()?))
}

/// A message team `pid` writes to port `port` (`write_port_etc`, before it
/// is queued). When `pid` is the installed debugger of the team whose nub
/// port `port` is, a `B_DEBUG_MESSAGE_START_PROFILER` (`debug_nub_start_
/// profiler`: the thread at 4, the sample area at 16) records the sample
/// area for that thread, if it is one of the debugger's own areas, and a
/// `B_DEBUG_MESSAGE_STOP_PROFILER` (the thread at 4) marks it stopped. As
/// in the kernel, the area the debugger named is the only one the profile
/// writes (`debug/user_debugger.cpp`: the nub clones exactly that area).
/// A start for a thread with a live profile changes nothing (the nub
/// answers `B_BAD_VALUE`).
pub(crate) fn note_nub_message(server: &Server, pid: i32, port: i32, code: i32, data: &[u8]) {
    if code != NUB_START_PROFILER && code != NUB_STOP_PROFILER {
        return;
    }
    let Some(thread) = i32_at(data, 4) else {
        return;
    };
    let debugged = {
        let teams = server.teams();
        let debug = server.debug.teams();
        debug
            .iter()
            .filter(|(_, d)| d.installed && d.team == pid)
            .map(|(&t, _)| t)
            .find(|&t| {
                teams
                    .team(TeamId(t))
                    .is_some_and(|team| team.info.debugger_nub_port == port)
            })
    };
    let Some(debugged) = debugged else {
        return;
    };
    if code == NUB_STOP_PROFILER {
        if let Some(profile) = server.debug.profiles().get_mut(&(debugged, thread)) {
            profile.active = false;
        }
        return;
    }
    let Some(area) = i32_at(data, 16) else {
        return;
    };
    let own = server.areas().get(area).is_some_and(|a| a.info.team == pid);
    if !own {
        return;
    }
    let mut profiles = server.debug.profiles();
    if !profiles.get(&(debugged, thread)).is_some_and(|p| p.active) {
        profiles.insert((debugged, thread), SampleArea { area, active: true });
    }
}

/// Where `length` bytes at `offset` in `debugger`'s area `area` begin:
/// `B_BAD_VALUE` for no such area or a range that does not lie inside it,
/// `B_NOT_ALLOWED` for another team's area.
fn target_address(
    areas: &crate::area::AreaTable,
    (area, debugger): (i32, i32),
    offset: usize,
    length: usize,
) -> Result<usize, Status> {
    let found = areas.get(area).ok_or(Status::BAD_VALUE)?;
    if found.info.team != debugger {
        return Err(Status::NOT_ALLOWED);
    }
    offset
        .checked_add(length)
        .filter(|&end| end <= found.info.size)
        .ok_or(Status::BAD_VALUE)?;
    found
        .info
        .address
        .checked_add(offset)
        .ok_or(Status::BAD_VALUE)
}

/// `write_debugger_area(area, offset, buffer, size)`: the profiler's samples
/// (`debug/user_debugger.cpp:profiling_do_sample` writes them into the
/// debugger's sample area, which the kernel clones into itself). The loader
/// of a debugged team cannot map its debugger's memory, so the server copies
/// `size` bytes from the caller's `buffer` to `offset` in `area`.
///
/// Only into a sample area the caller's installed debugger named for one of
/// the caller's threads (`note_nub_message`), while that profile is live or
/// once after its stop (the nub writes the samples when it handles the
/// stop): `B_NOT_ALLOWED` otherwise. Only inside the area and at most
/// [`MAX_AREA_WRITE`] bytes (`B_BAD_VALUE`). The area is checked again and
/// pinned under the area registry's lock, and the copy runs with the area
/// pinned and no lock held (`area::Pins`): until it ends, the debugger's
/// calls that would delete, resize or unmap the area wait, and monika
/// unregisters an area before it unmaps it, so the copy writes only into
/// the area the check found. (A first version held the registry across the
/// copy, so a copy that waited on the debugger's page faults stopped every
/// team's area calls.)
pub(crate) fn write_debugger_area(
    server: &Server,
    pid: i32,
    area: i32,
    offset: usize,
    (buffer, length): (i64, usize),
) -> Result<(), Status> {
    let debugger = server
        .debug
        .teams()
        .get(&pid)
        .filter(|d| d.installed)
        .map(|d| d.team)
        .ok_or(Status::NOT_ALLOWED)?;
    if length > MAX_AREA_WRITE {
        return Err(Status::BAD_VALUE);
    }
    let profile = server
        .debug
        .profiles()
        .iter()
        .find(|((team, _), p)| *team == pid && p.area == area)
        .map(|(&key, &p)| (key, p))
        .ok_or(Status::NOT_ALLOWED)?;
    // Checked before the caller's memory is read, and again, with the
    // registry held, as the area is pinned for the write.
    target_address(&server.areas(), (area, debugger), offset, length)?;
    let mut data = vec![0u8; length];
    caller(server, pid)?
        .read_bytes(size(buffer), &mut data)
        .map_err(|_| Status::BAD_ADDRESS)?;
    let target = caller(server, debugger)?;
    let (address, pin) = {
        let areas = server.areas();
        let address = target_address(&areas, (area, debugger), offset, length)?;
        let pin = server
            .area_pins
            .pin(&areas, (debugger, area), address, length);
        (address, pin)
    };
    let written = target.write_bytes(address, &data);
    drop(pin);
    written.map_err(|_| Status::BAD_ADDRESS)?;
    // The samples of a stopped profile are written once.
    if !profile.1.active {
        let mut profiles = server.debug.profiles();
        if profiles.get(&profile.0) == Some(&profile.1) {
            profiles.remove(&profile.0);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use hyclone_kernel::{GuestIds, Port, Semaphore, TeamId, ThreadId, Timeout, Workers};

    use super::{
        DEBUGGER_MESSAGE_SIZE, Debugger, PERMISSION_DENIED, TEAM_DELETED, install_request,
        note_nub_message, register_nub, remove_team_debugger, team_deleted, write_debugger_area,
    };
    use crate::server::Server;
    use hyclone_kernel::Status;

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
    fn removing_the_debugger_ends_the_nub_and_frees_the_team() {
        let server = Server::new(1);
        let (_, lock) = debugging(&server);
        // No debugger for team 1; team 2's may be removed by its debugger.
        assert_eq!(remove_team_debugger(&server, 2, 1), Err(Status::BAD_VALUE));
        assert_eq!(
            remove_team_debugger(&server, 1, 99),
            Err(Status::BAD_TEAM_ID)
        );
        assert_eq!(remove_team_debugger(&server, 1, 2), Ok(()));
        assert!(server.debug.is_empty());
        assert!(server.objects().find_port(b"nub").is_none());
        assert_eq!(
            lock.acquire(1, Timeout::Immediate, &Workers::new(1)),
            Err(Status::BAD_SEM_ID)
        );
        let teams = server.teams();
        let info = &teams.team(TeamId(2)).unwrap().info;
        assert_eq!((info.debugger_nub_port, info.debugger_nub_thread), (-1, -1));
        drop(teams);
        assert_eq!(remove_team_debugger(&server, 1, 2), Err(Status::BAD_VALUE));
    }

    #[test]
    fn only_root_the_owner_or_the_debugger_may_remove_it() {
        let server = Server::new(1);
        debugging(&server);
        let mut teams = server.teams();
        teams.add_team(
            TeamId(3),
            GuestIds {
                euid: 1000,
                ..GuestIds::default()
            },
        );
        teams.team_mut(TeamId(2)).unwrap().ids.euid = 2000;
        drop(teams);
        assert_eq!(remove_team_debugger(&server, 3, 2), Err(PERMISSION_DENIED));
        assert!(!server.debug.is_empty());
        server.debug.teams().clear();
    }

    /// An area of `team`, `pages` pages at `address`.
    fn area(server: &Server, team: i32, address: usize, pages: usize) -> i32 {
        let info = hyclone_kernel::AreaInfo {
            name: [0; hyclone_kernel::AREA_NAME_LENGTH],
            size: pages * 4096,
            lock: 0,
            protection: 3,
            team,
            ram_size: 0,
            copy_count: 0,
            in_count: 0,
            out_count: 0,
            address,
        };
        server.areas().register(team, info, 0).unwrap()
    }

    /// `debug_nub_start_profiler` / `debug_nub_stop_profiler` bytes.
    fn nub_message(thread: i32, area: i32) -> Vec<u8> {
        let mut data = vec![0u8; 32];
        data[4..8].copy_from_slice(&thread.to_ne_bytes());
        data[16..20].copy_from_slice(&area.to_ne_bytes());
        data
    }

    #[test]
    fn a_debugged_team_writes_only_the_sample_area_its_debugger_named() {
        let server = Server::new(1);
        file_team(&server, 4);
        assert_eq!(
            write_debugger_area(&server, 4, 1, 0, (0x1000, 8)),
            Err(Status::NOT_ALLOWED),
            "not debugged"
        );
        debugging(&server);
        file_team(&server, 3);
        let nub = server
            .teams()
            .team(TeamId(2))
            .unwrap()
            .info
            .debugger_nub_port;
        let samples = area(&server, 1, 0x10_0000, 2);
        let stack = area(&server, 1, 0x20_0000, 2);
        let theirs = area(&server, 3, 0x30_0000, 2);
        // Nothing named yet.
        assert_eq!(
            write_debugger_area(&server, 2, samples, 0, (0x1000, 8)),
            Err(Status::NOT_ALLOWED)
        );
        // Named by someone who is not the debugger, or on another port,
        // or another team's area: nothing recorded.
        note_nub_message(&server, 3, nub, 2000, &nub_message(2, samples));
        note_nub_message(&server, 1, nub + 1, 2000, &nub_message(2, samples));
        note_nub_message(&server, 1, nub, 2000, &nub_message(2, theirs));
        note_nub_message(&server, 1, nub, 2000, &[0; 8]);
        assert!(server.debug.profiles().is_empty());
        // The debugger names its sample area for thread 2.
        note_nub_message(&server, 1, nub, 2000, &nub_message(2, samples));
        assert_eq!(server.debug.profiles().len(), 1);
        // Any other area of the debugger is refused.
        for other in [stack, theirs] {
            assert_eq!(
                write_debugger_area(&server, 2, other, 0, (0x1000, 8)),
                Err(Status::NOT_ALLOWED)
            );
        }
        // Inside the area only, and no overflow.
        for (offset, length) in [(usize::MAX, 8), (8192, 1), (8190, 4)] {
            assert_eq!(
                write_debugger_area(&server, 2, samples, offset, (0x1000, length)),
                Err(Status::BAD_VALUE)
            );
        }
        assert_eq!(
            write_debugger_area(&server, 2, samples, 0, (0x1000, super::MAX_AREA_WRITE + 1)),
            Err(Status::BAD_VALUE)
        );
        // A stop from someone else changes nothing; the debugger's leaves
        // the profile for its one last write.
        note_nub_message(&server, 3, nub, 2001, &nub_message(2, 0));
        assert!(server.debug.profiles().values().all(|p| p.active));
        note_nub_message(&server, 1, nub, 2001, &nub_message(2, 0));
        assert!(server.debug.profiles().values().all(|p| !p.active));
        // A deleted area is refused.
        drop(server.areas().unregister(1, samples));
        assert_eq!(
            write_debugger_area(&server, 2, samples, 0, (0x1000, 8)),
            Err(Status::BAD_VALUE)
        );
        // The debugger's removal ends the profiles.
        assert_eq!(remove_team_debugger(&server, 1, 2), Ok(()));
        assert!(server.debug.profiles().is_empty());
    }

    /// The copy of `write_debugger_area` runs with the area registry free,
    /// and the debugger's `unregister_area` of the sample area meanwhile
    /// returns only once the copy has written the area.
    #[test]
    fn the_copy_into_the_sample_area_holds_the_area_not_the_registry() {
        use std::{sync::Barrier, thread};

        use hyclone_proto::ServercallId;

        use crate::{
            guest::Peer,
            simulated::{Simulated, WriteHook},
        };

        const MEMORY: usize = 0x10_0000;
        let server = Arc::new(Server::simulated(2));
        let ids = hyclone_auth::Ids {
            uid: 0,
            euid: 0,
            gid: 0,
            egid: 0,
        };
        let mut processes = Vec::new();
        for pid in [1, 2] {
            let mut memory = vec![0u8; 2 * 4096];
            memory[4096..4104].copy_from_slice(b"samples!");
            let process = Arc::new(Simulated::new(
                (pid, None),
                vec![pid],
                ids,
                (MEMORY, memory),
                None,
            ));
            let world = server.registry.world().unwrap();
            world.spawn(Arc::clone(&process));
            server
                .registry
                .attach(&Peer::Simulated(Arc::clone(&process)))
                .unwrap();
            processes.push(process);
        }
        debugging(&server);
        let nub = server
            .teams()
            .team(TeamId(2))
            .unwrap()
            .info
            .debugger_nub_port;
        let samples = area(&server, 1, MEMORY, 1);
        note_nub_message(&server, 1, nub, 2000, &nub_message(2, samples));

        // The copy into the debugger waits in the middle until `go`.
        let (entered, go) = (Arc::new(Barrier::new(2)), Arc::new(Barrier::new(2)));
        let hook: WriteHook = {
            let (entered, go) = (Arc::clone(&entered), Arc::clone(&go));
            Arc::new(move || {
                entered.wait();
                go.wait();
            })
        };
        processes[0].set_write_hook(hook);
        let source = i64::try_from(MEMORY + 4096).unwrap();
        let writer = {
            let server = Arc::clone(&server);
            thread::spawn(move || write_debugger_area(&server, 2, samples, 0, (source, 8)))
        };
        entered.wait();
        let registry_free = server.areas.try_lock().is_ok();
        let unregister = {
            let (server, debugger) = (Arc::clone(&server), Arc::clone(&processes[0]));
            thread::spawn(move || {
                let workers = server.workers.clone();
                let done = workers.run(|| {
                    crate::area::dispatch(
                        &server,
                        1,
                        ServercallId::UnregisterArea,
                        [i64::from(samples), 0, 0, 0, 0, 0],
                    )
                });
                let mut seen = [0u8; 8];
                debugger.read_bytes(MEMORY, &mut seen).unwrap();
                (done, seen)
            })
        };
        go.wait();
        let written = writer.join().unwrap();
        let (unregistered, seen) = unregister.join().unwrap();
        assert!(registry_free, "the area registry was held across the copy");
        assert_eq!(written, Ok(()));
        assert_eq!(unregistered, Some(Ok(0)));
        assert_eq!(&seen, b"samples!", "the area went before the copy ended");
        assert!(server.areas().get(samples).is_none());
        assert_eq!(remove_team_debugger(&server, 1, 2), Ok(()));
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
