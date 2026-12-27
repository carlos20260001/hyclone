//! Teams and threads (R2c, docs/goals/specs/R2c-images-teams.md): the
//! remaining team and thread servercalls of the C++ server's `process.cpp`,
//! `thread.cpp` and `system.cpp`, the fork and exec hand-offs, and the one
//! dispatch entry for R2c's calls (images included, see [`crate::image`]).
//!
//! # Identity
//!
//! The caller's team and thread are its connection's, which `connect` took
//! from the kernel, never from a claim. `register_team_info` and
//! `register_thread_info` must name the caller itself. A process the server
//! touches (its memory, its scheduling) is a registered team, held through
//! its pidfd by the registry.
//!
//! # Locks and waits
//!
//! Team and thread records (with each team's images and what it registered)
//! are under the teams lock. Waits use each record's events
//! ([`hyclone_kernel::ThreadEvents`], [`hyclone_kernel::TeamEvents`]), whose
//! mutex is a leaf after the teams lock: a call clones the events' `Arc`
//! out under the teams lock, drops it, and waits on the events alone with its
//! worker slot given back. A team's or thread's removal marks its events
//! gone, which ends every wait on them, so no waiter is left behind by a dead
//! team. Order: **teams → objects → an object's state**, with a thread's or
//! team's events at the object-state level.
//!
//! Guest memory is read and written with no lock held, except in
//! `block_thread` and `unblock_thread`, which read and write the guest's
//! `wait_status` word under the target thread's events lock (as the C++
//! server and the system's kernel do), so an unblock cannot slip between a
//! block's check and its wait.
//!
//! Blocking calls: `wait_for_resume`, `block_thread`, `send_data` (while the
//! target's mailbox is full), `receive_data`, `wait_for_fork_unlock`,
//! `wait_for_app_load`, and `connect` while its team is in `exec`.
//!
//! # Where this differs from the C++ server
//!
//! Each is deliberate and listed in ARCHITECTURE.md §20:
//!
//! - `send_data` refuses a buffer above [`MAX_DATA_SIZE`] (64 KiB, the
//!   system's limit) with `B_NO_MEMORY` before reading it; the C++ server
//!   allocates whatever the guest names.
//! - `suspend_thread` on the caller really suspends it: the following
//!   `wait_for_resume` waits for `resume_thread`, as the loader's debugger
//!   support expects. The C++ server only sets the reported state, so the
//!   wait returned at once.
//! - The waits end with `B_BAD_THREAD_ID` / `B_BAD_TEAM_ID` when the thread
//!   or team is removed; `block_thread` in the C++ server waited on.
//! - `get_team_info` reports the server's own thread and image counts
//!   (falling back on `/proc` when there are none); the C++ server reports
//!   counts that `register_team_info` resets to 0 until the next thread or
//!   image registers.
//! - `get_team_info` writes the R1 fields (real ids, group, session,
//!   parent, name, start time; [`TeamInfoAbi::of`]); the C++ server leaves
//!   them as registered.
//! - A `connect` that waits for its team's `exec` gives up after
//!   [`EXEC_WAIT`] and clears the mark (the C++ server waits forever).
//! - `get_extended_team_info` is in `fs_calls` (R2e); the team and thread
//!   notifications (`TEAM_ADDED`, `THREAD_NAME_CHANGED`, ...) in `notify`
//!   (R2f).

use std::{mem::offset_of, sync::Arc, time::Duration};

use haiku_abi::{
    B_ABSOLUTE_TIMEOUT, B_CURRENT_TEAM, B_IDLE_PRIORITY, B_REAL_TIME_PRIORITY, B_RELATIVE_TIMEOUT,
    B_SYSTEM_TEAM, B_TIMEOUT_REAL_TIME_BASE, B_URGENT_DISPLAY_PRIORITY,
    haiku_thread_state_B_THREAD_SUSPENDED,
};
use hyclone_auth::{Plain, RemotePtr};
use hyclone_kernel::{
    Calls, IdTable, Interruptible, MAX_NAME, Mail, RateLimit, Status, Team, TeamId, TeamInfo,
    Teams, ThreadEvents, ThreadId, Timeout, Wait,
};
use hyclone_proto::ServercallId;
use hyclone_vfs::UserMap;

use crate::{
    guest::{self, Process},
    image,
    ipc::{Orphans, caller, int, size, uint, write},
    server::{Connection, Server},
    sys::{self, Policy},
    thread_info::ThreadInfo,
};

/// `exec` waits that ran out: a guest can exec in a loop.
static EXEC_WAITS: RateLimit = RateLimit::new("exec waits", 32, 10, Duration::from_secs(60));

/// The largest `send_data` buffer, in bytes (the system's
/// `THREAD_MAX_MESSAGE_SIZE`).
pub const MAX_DATA_SIZE: usize = 64 * 1024;

/// How long a `connect` waits for its team's old image to end after
/// `exec`, before it goes on without it.
pub const EXEC_WAIT: Duration = Duration::from_secs(10);

/// Runs one of R2c's calls on `connection`, or `None` if `call` is not
/// one (the one list of R2c's calls is this function's `match`).
///
/// `calls` are the connection's calls, which interrupt the waits that the
/// kernel makes interruptible: `block_thread` by any caught signal
/// (`thread.cpp:_user_block_thread`, `B_CAN_INTERRUPT`); `send_data`,
/// `receive_data` and a suspended thread only by a kill
/// (`_user_send_data`, `_user_receive_data`: `B_KILL_CAN_INTERRUPT`;
/// `signal.cpp:send_signal_to_thread_locked` wakes a suspended thread for
/// `SIGKILLTHR`).
pub(crate) fn dispatch(
    server: &Server,
    connection: u64,
    calls: &Calls,
    call: ServercallId,
    args: [i64; 6],
) -> Option<Result<i64, Status>> {
    use ServercallId as C;
    let by_kill = Wait::new(&server.workers).interruptible(calls, Interruptible::ByKill);
    let by_signal = Wait::new(&server.workers).interruptible(calls, Interruptible::BySignal);
    // The dispatcher found the connection just before; it is only gone if
    // it disconnected in between.
    let Some(Connection { pid, tid, .. }) = server.connections().get(&connection).cloned() else {
        return Some(Err(Status::BAD_VALUE));
    };
    let [a1, a2, a3, a4, ..] = args;
    let done = |r: Result<(), Status>| r.map(|()| 0);
    let result = match call {
        C::RegisterImage => image::register_image(server, pid, a1, size(a2)),
        C::GetImageInfo => done(image::get_image_info(server, pid, int(a1), a2, size(a3))),
        C::GetNextImageInfo => done(image::get_next_image_info(
            server,
            pid,
            (int(a1), a2, a3, size(a4)),
        )),
        C::UnregisterImage => done(image::unregister_image(server, pid, int(a1))),
        C::ImageRelocated => done(image::image_relocated(server, pid, int(a1))),
        C::NotifyLoadingApp => {
            image::notify_loading_app(server, pid, a1);
            Ok(0)
        }
        C::WaitForAppLoad => image::wait_for_app_load(server, pid, int(a1)),
        C::Exec => done(exec(server, pid, a1 != 0)),
        C::WaitForForkUnlock => done(wait_for_fork_unlock(server, pid)),
        C::RegisterTeamInfo => done(register_team_info(server, pid, a1)),
        C::GetTeamInfo => done(get_team_info(server, pid, int(a1), a2)),
        C::GetNextTeamInfo => done(get_next_team_info(server, pid, a1, a2)),
        C::RegisterThreadInfo => done(register_thread_info(server, (pid, tid), a1)),
        C::GetNextThreadInfo => done(get_next_thread_info(server, pid, int(a1), a2, a3)),
        C::RenameThread => done(rename_thread(server, pid, int(a1), a2, a3)),
        C::SetThreadPriority => done(set_thread_priority(server, int(a1), int(a2))),
        C::SuspendThread => done(suspend_thread(server, tid, int(a1))),
        C::ResumeThread => done(thread_events(server, int(a1)).map(|events| events.resume())),
        C::WaitForResume => {
            done(thread_events(server, tid).and_then(|events| events.wait_for_resume(by_kill)))
        }
        C::RegisterUserThread => done(register_user_thread(server, tid, a1)),
        C::BlockThread => block_thread(server, (pid, tid), by_signal, uint(a1), a2),
        C::KillThread => done(kill_thread(server, pid, int(a1))),
        C::UnblockThread => done(unblock_thread(server, int(a1), int(a2))),
        C::SendData => done(send_data(
            server,
            (pid, tid, by_kill),
            int(a1),
            int(a2),
            (a3, size(a4)),
        )),
        C::ReceiveData => receive_data(server, (pid, tid, by_kill), a1, (a2, size(a3))),
        _ => return None,
    };
    Some(result)
}

/// `haiku_team_info` as read from and written into a guest: the system's
/// current `team_info` (`OS.h`), with the R1 fields. The server always
/// writes all of it; monika copies to the caller only the size it asked
/// for (`team.cpp:_user_get_team_info`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TeamInfoAbi {
    team: i32,
    thread_count: i32,
    image_count: i32,
    area_count: i32,
    debugger_nub_thread: i32,
    debugger_nub_port: i32,
    argc: i32,
    args: [u8; 64],
    uid: u32,
    gid: u32,
    real_uid: u32,
    real_gid: u32,
    group_id: i32,
    session_id: i32,
    parent: i32,
    name: [u8; 32],
    start_time: u64,
}

const _: () = {
    use haiku_abi::haiku_team_info as C;
    assert!(size_of::<TeamInfoAbi>() == size_of::<C>());
    assert!(offset_of!(TeamInfoAbi, team) == offset_of!(C, team));
    assert!(offset_of!(TeamInfoAbi, thread_count) == offset_of!(C, thread_count));
    assert!(offset_of!(TeamInfoAbi, image_count) == offset_of!(C, image_count));
    assert!(offset_of!(TeamInfoAbi, area_count) == offset_of!(C, area_count));
    assert!(offset_of!(TeamInfoAbi, debugger_nub_thread) == offset_of!(C, debugger_nub_thread));
    assert!(offset_of!(TeamInfoAbi, debugger_nub_port) == offset_of!(C, debugger_nub_port));
    assert!(offset_of!(TeamInfoAbi, argc) == offset_of!(C, argc));
    assert!(offset_of!(TeamInfoAbi, args) == offset_of!(C, args));
    assert!(offset_of!(TeamInfoAbi, uid) == offset_of!(C, uid));
    assert!(offset_of!(TeamInfoAbi, gid) == offset_of!(C, gid));
    assert!(offset_of!(TeamInfoAbi, real_uid) == offset_of!(C, real_uid));
    assert!(offset_of!(TeamInfoAbi, real_gid) == offset_of!(C, real_gid));
    assert!(offset_of!(TeamInfoAbi, group_id) == offset_of!(C, group_id));
    assert!(offset_of!(TeamInfoAbi, session_id) == offset_of!(C, session_id));
    assert!(offset_of!(TeamInfoAbi, parent) == offset_of!(C, parent));
    assert!(offset_of!(TeamInfoAbi, name) == offset_of!(C, name));
    assert!(offset_of!(TeamInfoAbi, start_time) == offset_of!(C, start_time));
    // The system's team_info: 160 bytes, the R1 fields from 100 on.
    assert!(size_of::<TeamInfoAbi>() == 160);
    assert!(offset_of!(TeamInfoAbi, real_uid) == 100);
    assert!(offset_of!(TeamInfoAbi, start_time) == 152);
};

// SAFETY: integers and byte arrays with no gaps (the asserts above pin the
// C layout; `start_time` at 152 is 8-aligned and ends the struct): no
// padding, every bit pattern valid.
unsafe impl Plain for TeamInfoAbi {}

impl TeamInfoAbi {
    /// What a team reports: what it registered, with the server's own id
    /// and counts of its threads that have not ended and of its images.
    fn of(teams: &Teams, team: &Team) -> Self {
        let count = |n: usize| i32::try_from(n).unwrap_or(i32::MAX);
        let info = &team.info;
        Self {
            // The R1 fields (`team.cpp:fill_team_info`): the real ids from
            // the server's table, the program's file name (`Team::SetName`:
            // after the last `/`, at most 31 bytes); the group, session,
            // parent and start time from `/proc` (`fill_from_proc`).
            real_uid: team.ids.uid,
            real_gid: team.ids.gid,
            group_id: 0,
            session_id: 0,
            parent: 0,
            name: team_name_field(&crate::fs_calls::team_name(&info.args)),
            start_time: 0,
            team: team.id().0,
            thread_count: count(teams.live_thread_count(team.id())),
            image_count: count(team.images.len()),
            area_count: info.area_count,
            debugger_nub_thread: info.debugger_nub_thread,
            debugger_nub_port: info.debugger_nub_port,
            argc: info.argc,
            args: info.args,
            uid: info.uid,
            gid: info.gid,
        }
    }

    /// The system team (`B_SYSTEM_TEAM`): everything left to `/proc`, as the
    /// C++ server does (so its id becomes the server's own pid), except
    /// what the kernel team has (`team.cpp:team_init`): the name
    /// `kernel_team`, root's real ids and no parent (-1).
    fn system() -> Self {
        Self {
            team: 0,
            thread_count: 0,
            image_count: 0,
            area_count: 0,
            debugger_nub_thread: -1,
            debugger_nub_port: -1,
            argc: 0,
            args: [0; 64],
            uid: 0,
            gid: 0,
            real_uid: 0,
            real_gid: 0,
            group_id: 0,
            session_id: 0,
            parent: -1,
            name: team_name_field(b"kernel_team"),
            start_time: 0,
        }
    }

    /// What it registers about itself. The R1 fields a loader passes are
    /// not taken: the server fills them itself.
    fn info(&self) -> TeamInfo {
        TeamInfo {
            thread_count: self.thread_count,
            image_count: self.image_count,
            area_count: self.area_count,
            debugger_nub_thread: self.debugger_nub_thread,
            debugger_nub_port: self.debugger_nub_port,
            argc: self.argc,
            args: self.args,
            uid: self.uid,
            gid: self.gid,
        }
    }

    /// Fills what is still 0 (or, for the uid, -1) from `/proc`, as
    /// `server_fill_team_info` does, with ids through the user map.
    fn fill_from_proc(&mut self, users: &UserMap) {
        if self.team == 0 {
            self.team = i32::try_from(std::process::id()).unwrap_or(0);
        }
        let proc = format!("/proc/{}", self.team);
        if self.thread_count == 0 {
            self.thread_count = std::fs::read_dir(format!("{proc}/task"))
                .map_or(0, |dir| i32::try_from(dir.count()).unwrap_or(i32::MAX));
        }
        if self.image_count == 0 || self.area_count == 0 {
            // Streamed: the target team decides how long its maps are.
            let (images, areas) = std::fs::File::open(format!("{proc}/maps"))
                .map_or((1, 0), |maps| count_maps(std::io::BufReader::new(maps)));
            if self.image_count == 0 {
                self.image_count = images;
            }
            if self.area_count == 0 {
                self.area_count = areas;
            }
        }
        if self.argc == 0
            && let Ok(cmdline) = std::fs::read(format!("{proc}/cmdline"))
        {
            (self.argc, self.args) = args_from_cmdline(&cmdline);
        }
        if self.uid == u32::MAX {
            use std::os::unix::fs::MetadataExt;
            if let Ok(meta) = std::fs::metadata(&proc) {
                self.uid = users.guest_uid(meta.uid());
                self.gid = users.guest_gid(meta.gid());
            }
        }
        if let Some(stat) = proc_stat(self.team) {
            // A guest's process group, session and parent are Linux's, as
            // monika's getpgid, getsid and getppid report them. The system
            // team keeps its parent of -1.
            self.group_id = stat.group;
            self.session_id = stat.session;
            if self.parent == 0 {
                self.parent = stat.parent;
            }
            self.start_time = stat.start_time;
        }
    }
}

/// A team name as `team_info::name` holds it: at most 31 bytes, then NULs
/// (`strlcpy` into `B_OS_NAME_LENGTH`).
fn team_name_field(name: &[u8]) -> [u8; 32] {
    let mut field = [0u8; 32];
    let length = name.len().min(field.len() - 1);
    field[..length].copy_from_slice(&name[..length]);
    field
}

/// What `/proc/<pid>/stat` says of a team.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ProcStat {
    /// The parent's pid (field 4).
    pub(crate) parent: i32,
    /// The process group (field 5).
    pub(crate) group: i32,
    /// The session (field 6).
    pub(crate) session: i32,
    /// When it started, on the monotonic clock in microseconds, the clock
    /// a guest's `system_time()` reads (`team->start_time` is
    /// `system_time()` at the team's creation). From field 22, in clock
    /// ticks on the boot-time clock: to clock-tick precision.
    pub(crate) start_time: u64,
}

/// [`ProcStat`] of host process `pid`, or `None` when it is gone. At most
/// 4 KiB of the file is read: the process names itself, and its name is
/// at most 64 bytes (`TASK_COMM_LEN`), so a longer file is not one.
pub(crate) fn proc_stat(pid: i32) -> Option<ProcStat> {
    use std::io::Read;
    let mut text = Vec::new();
    std::fs::File::open(format!("/proc/{pid}/stat"))
        .and_then(|f| f.take(4096).read_to_end(&mut text))
        .ok()?;
    parse_proc_stat(
        &text,
        sys::clock_ticks(),
        sys::boottime_micros().saturating_sub(sys::monotonic_micros()),
    )
}

/// [`ProcStat`] from a `/proc/<pid>/stat` line, with `ticks_per_second`
/// clock ticks and the boot-time clock `suspended` microseconds ahead of
/// the monotonic one.
fn parse_proc_stat(text: &[u8], ticks_per_second: u64, suspended: i64) -> Option<ProcStat> {
    // The fields after the name, which ends at the last ')': field 3 (the
    // state) onwards.
    let end = text.iter().rposition(|&b| b == b')')?;
    let fields: Vec<&[u8]> = text
        .get(end + 1..)?
        .split(|b| b.is_ascii_whitespace())
        .filter(|f| !f.is_empty())
        .take(20)
        .collect();
    let number =
        |n: usize| -> Option<i64> { std::str::from_utf8(fields.get(n - 3)?).ok()?.parse().ok() };
    let pid = |n: usize| number(n).and_then(|v| i32::try_from(v).ok());
    let ticks = u64::try_from(number(22)?).ok()?;
    let boot_micros =
        i64::try_from(u128::from(ticks) * 1_000_000 / u128::from(ticks_per_second.max(1)))
            .unwrap_or(i64::MAX);
    Some(ProcStat {
        parent: pid(4)?,
        group: pid(5)?,
        session: pid(6)?,
        start_time: u64::try_from(boot_micros.saturating_sub(suspended)).unwrap_or(0),
    })
}

/// The most lines of a `/proc/<pid>/maps` listing [`count_maps`] reads:
/// the kernel's default `vm.max_map_count` is 65530.
const MAX_MAPS_LINES: usize = 1 << 20;

/// From a `/proc/<pid>/maps` listing: the images (one for the program, plus
/// each distinct executable mapping whose path names a `.so`) and the areas
/// (one per line), as `server_fill_team_info` counts them.
///
/// The listing is read a line at a time and at most [`MAX_MAPS_LINES`]
/// lines are looked at; libraries are remembered by a hash of their path,
/// not the path. The team being described controls the listing, so
/// neither its size nor its paths may decide what the server allocates
/// (antipattern pass 29).
fn count_maps(maps: impl std::io::BufRead) -> (i32, i32) {
    use std::hash::{BuildHasher, RandomState};
    let hasher = RandomState::new();
    let mut libraries = std::collections::HashSet::new();
    let mut lines = 0usize;
    for line in maps.lines().take(MAX_MAPS_LINES) {
        let Ok(line) = line else { break };
        lines += 1;
        let mut fields = line.split_whitespace();
        let permissions = fields.nth(1).unwrap_or("");
        if !permissions.contains('x') {
            continue;
        }
        // offset, device, inode, then the path.
        if let Some(path) = fields.nth(3)
            && path.contains(".so")
        {
            libraries.insert(hasher.hash_one(path));
        }
    }
    let count = |n: usize| i32::try_from(n).unwrap_or(i32::MAX);
    (count(libraries.len().saturating_add(1)), count(lines))
}

/// From a `/proc/<pid>/cmdline` (NUL-separated arguments): the argument count
/// and the arguments joined by spaces into 64 bytes, as
/// `server_fill_team_info` builds them (a space after each, while there is
/// room; NUL-terminated if it fits).
fn args_from_cmdline(cmdline: &[u8]) -> (i32, [u8; 64]) {
    let mut argc = 0i32;
    let mut joined = Vec::new();
    let body = cmdline.strip_suffix(&[0]).unwrap_or(cmdline);
    if !cmdline.is_empty() {
        for arg in body.split(|&b| b == 0) {
            argc = argc.saturating_add(1);
            if joined.len() < 64 {
                joined.extend_from_slice(arg);
                joined.push(b' ');
            }
        }
    }
    joined.push(0);
    let mut args = [0u8; 64];
    let length = joined.len().min(64);
    args[..length].copy_from_slice(&joined[..length]);
    (argc, args)
}

/// The caller's team, or `B_BAD_TEAM_ID`; `team` 0 is the caller.
fn team_id(pid: i32, team: i32) -> TeamId {
    TeamId(if team == B_CURRENT_TEAM { pid } else { team })
}

/// `exec`: the caller is about to run a new image (`true`), or its attempt
/// failed (`false`). While the mark is set, the end of the old image keeps
/// the team for the new one (see [`team_emptied_locked`]), and a new thread
/// of the team waits in `connect` (see [`wait_for_exec`]).
fn exec(server: &Server, pid: i32, starting: bool) -> Result<(), Status> {
    team_events(server, pid)?.set_exec(starting);
    Ok(())
}

/// `wait_for_fork_unlock`: a forked child waits until its parent's `fork`
/// call has copied the parent's state into it.
fn wait_for_fork_unlock(server: &Server, pid: i32) -> Result<(), Status> {
    team_events(server, pid)?.wait_for_fork_unlock(&server.workers)
}

fn team_events(server: &Server, pid: i32) -> Result<Arc<hyclone_kernel::TeamEvents>, Status> {
    server
        .teams()
        .team(TeamId(pid))
        .map(|team| Arc::clone(&team.events))
        .ok_or(Status::BAD_TEAM_ID)
}

/// `register_team_info`: what the caller's loader says about the team. It
/// must name the caller.
fn register_team_info(server: &Server, pid: i32, address: i64) -> Result<(), Status> {
    let info: TeamInfoAbi = caller(server, pid)?
        .read(RemotePtr::new(size(address)))
        .map_err(|_| Status::BAD_ADDRESS)?;
    if info.team != pid {
        return Err(Status::NOT_ALLOWED);
    }
    server
        .teams()
        .team_mut(TeamId(pid))
        .ok_or(Status::BAD_TEAM_ID)?
        .info = info.info();
    Ok(())
}

/// `get_team_info`: a team's information (`B_SYSTEM_TEAM` is the server's
/// own process, `B_CURRENT_TEAM` the caller).
fn get_team_info(server: &Server, pid: i32, team: i32, address: i64) -> Result<(), Status> {
    let mut info = if team == B_SYSTEM_TEAM {
        TeamInfoAbi::system()
    } else {
        let teams = server.teams();
        let found = teams.team(team_id(pid, team)).ok_or(Status::BAD_TEAM_ID)?;
        TeamInfoAbi::of(&teams, found)
    };
    // /proc is read with no lock held.
    info.fill_from_proc(&server.users);
    write(&caller(server, pid)?, address, &info)
}

/// `get_next_team_info`: walks the teams by cookie. Cookie 0 gives the
/// system team and becomes -2; otherwise the cookie is the last team given.
/// After the last, -1 is written and `B_BAD_VALUE` returned, and a cookie of
/// -1 is `B_BAD_VALUE` at once.
fn get_next_team_info(server: &Server, pid: i32, cookie: i64, address: i64) -> Result<(), Status> {
    let process = caller(server, pid)?;
    let last: i32 = process
        .read(RemotePtr::new(size(cookie)))
        .map_err(|_| Status::BAD_ADDRESS)?;
    if last == -1 {
        return Err(Status::BAD_VALUE);
    }
    let found = if last == 0 {
        Some((-2, TeamInfoAbi::system()))
    } else {
        let teams = server.teams();
        teams
            .next_team_after(TeamId(last))
            .map(|team| (team.id().0, TeamInfoAbi::of(&teams, team)))
    };
    let Some((next, mut info)) = found else {
        write(&process, cookie, &-1i32)?;
        return Err(Status::BAD_VALUE);
    };
    info.fill_from_proc(&server.users);
    write(&process, cookie, &next)?;
    write(&process, address, &info)
}

/// The events of thread `tid`, or `B_BAD_THREAD_ID`.
fn thread_events(server: &Server, tid: i32) -> Result<Arc<ThreadEvents>, Status> {
    server
        .teams()
        .thread(ThreadId(tid))
        .map(|thread| Arc::clone(&thread.events))
        .ok_or(Status::BAD_THREAD_ID)
}

/// A thread name as kept: up to the first NUL, at most [`MAX_NAME`] bytes.
fn thread_name(name: &[u8]) -> Vec<u8> {
    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    name[..end.min(MAX_NAME)].to_vec()
}

/// `register_thread_info`: what the caller's loader says about the calling
/// thread (name, priority, stack, whether it starts suspended). It must name
/// the caller's own thread and team.
fn register_thread_info(
    server: &Server,
    (pid, tid): (i32, i32),
    address: i64,
) -> Result<(), Status> {
    let info: ThreadInfo = caller(server, pid)?
        .read(RemotePtr::new(size(address)))
        .map_err(|_| Status::BAD_ADDRESS)?;
    if info.thread != tid || info.team != pid {
        return Err(Status::NOT_ALLOWED);
    }
    let mut teams = server.teams();
    let thread = teams
        .thread_mut(ThreadId(tid))
        .ok_or(Status::BAD_THREAD_ID)?;
    thread.name = thread_name(&info.name);
    thread.priority = info.priority;
    thread.sem = info.sem;
    thread.stack_base = info.stack_base;
    thread.stack_end = info.stack_end;
    // A thread spawned suspended waits for resume_thread.
    if info.state == haiku_thread_state_B_THREAD_SUSPENDED {
        thread.events.suspend();
    }
    Ok(())
}

/// `get_next_thread_info`: walks a team's threads by cookie (the last
/// thread given; -1 is `B_BAD_VALUE`). After the last, -1 is written and
/// `B_BAD_VALUE` returned.
fn get_next_thread_info(
    server: &Server,
    pid: i32,
    team: i32,
    cookie: i64,
    address: i64,
) -> Result<(), Status> {
    let team = team_id(pid, team);
    if server.teams().team(team).is_none() {
        return Err(Status::BAD_TEAM_ID);
    }
    let process = caller(server, pid)?;
    let last: i32 = process
        .read(RemotePtr::new(size(cookie)))
        .map_err(|_| Status::BAD_ADDRESS)?;
    if last == -1 {
        return Err(Status::BAD_VALUE);
    }
    let found = server.teams().next_thread_of(team, ThreadId(last)).cloned();
    let Some(thread) = found else {
        write(&process, cookie, &-1i32)?;
        return Err(Status::BAD_VALUE);
    };
    // /proc is read with no lock held.
    write(&process, address, &ThreadInfo::of(&thread))?;
    write(&process, cookie, &thread.id().0)
}

/// `rename_thread`: any registered thread, as in the C++ server. The name is
/// read only as far as a thread keeps it.
fn rename_thread(
    server: &Server,
    pid: i32,
    tid: i32,
    name: i64,
    length: i64,
) -> Result<(), Status> {
    if server.teams().thread(ThreadId(tid)).is_none() {
        return Err(Status::BAD_THREAD_ID);
    }
    let mut bytes = vec![0; size(length).min(MAX_NAME)];
    caller(server, pid)?
        .read_bytes(size(name), &mut bytes)
        .map_err(|_| Status::BAD_ADDRESS)?;
    let team = {
        let mut teams = server.teams();
        let thread = teams
            .thread_mut(ThreadId(tid))
            .ok_or(Status::BAD_THREAD_ID)?;
        thread.name = thread_name(&bytes);
        thread.team().0
    };
    crate::notify::announce(
        server,
        crate::notify::Event::Thread(crate::notify::ThreadEvent::Renamed, tid, team),
    );
    Ok(())
}

/// `set_thread_priority`: up to `B_URGENT_DISPLAY_PRIORITY` a thread runs
/// under `SCHED_OTHER`; above, under `SCHED_RR`. Without the right to
/// real-time scheduling (the server has no `CAP_SYS_NICE`; it works only
/// within `RLIMIT_RTPRIO`), the thread stays on `SCHED_OTHER` and the
/// priority is still recorded, as the C++ server does.
///
/// Linux has no pidfd form of `sched_setscheduler`, so the thread is named
/// by its tid after the table found it live. Between that check and the
/// call, the thread could end and its tid could name another thread; but
/// Linux hands tids out in a cycle (`alloc_pid`, `idr_alloc_cyclic`), so
/// the tid names another thread only once the whole cycle (`pid_max`) has
/// wrapped in that one system call's time. Having the thread set its own
/// policy (`sched_setscheduler(0, …)`) on a request through its handle
/// would close even that, and is not done: the kernel's
/// `thread.cpp:thread_set_thread_priority` acts on the thread without its
/// help, while a request waits for the thread to run its handler, so a
/// thread that is stopped, suspended or has the request signal blocked
/// would cost the caller the request timeout and a `B_TIMED_OUT` the
/// kernel never answers here; and both loaders would need a new request.
fn set_thread_priority(server: &Server, tid: i32, priority: i32) -> Result<(), Status> {
    if server.teams().thread(ThreadId(tid)).is_none() {
        return Err(Status::BAD_THREAD_ID);
    }
    if !(B_IDLE_PRIORITY..=B_REAL_TIME_PRIORITY).contains(&priority) {
        return Err(Status::BAD_VALUE);
    }
    let policy = if priority <= B_URGENT_DISPLAY_PRIORITY {
        Policy::Other
    } else {
        Policy::RoundRobin(priority - B_URGENT_DISPLAY_PRIORITY)
    };
    if let Err(error) = guest::set_scheduler(server, tid, policy) {
        let refused = error.raw_os_error() == Some(libc::EPERM);
        if !(refused && matches!(policy, Policy::RoundRobin(_))) {
            return Err(Status::NOT_ALLOWED);
        }
        guest::set_scheduler(server, tid, Policy::Other).map_err(|_| Status::NOT_ALLOWED)?;
    }
    if let Some(thread) = server.teams().thread_mut(ThreadId(tid)) {
        thread.priority = priority;
    }
    Ok(())
}

/// `suspend_thread`: only the calling thread itself, as in the C++ server
/// (`ENOSYS` for another); its next `wait_for_resume` waits.
fn suspend_thread(server: &Server, caller_tid: i32, tid: i32) -> Result<(), Status> {
    let events = thread_events(server, tid)?;
    if tid != caller_tid {
        return Err(Status::NOT_IMPLEMENTED);
    }
    events.suspend();
    Ok(())
}

/// `register_user_thread`: where the calling thread's `user_thread`
/// structure is, for `block_thread` and `unblock_thread`.
fn register_user_thread(server: &Server, tid: i32, address: i64) -> Result<(), Status> {
    server
        .teams()
        .thread_mut(ThreadId(tid))
        .ok_or(Status::BAD_THREAD_ID)?
        .user_thread = address.cast_unsigned();
    Ok(())
}

/// The guest address of a thread's `user_thread.wait_status` word.
fn wait_status_word(user_thread: u64) -> usize {
    let offset = offset_of!(haiku_abi::user_thread, wait_status);
    usize::try_from(user_thread)
        .unwrap_or(usize::MAX)
        .wrapping_add(offset)
}

fn read_status(process: &Process, word: usize) -> Result<i32, Status> {
    process
        .read(RemotePtr::new(word))
        .map_err(|_| Status::BAD_ADDRESS)
}

fn write_status(process: &Process, word: usize, status: i32) -> Result<(), Status> {
    process
        .write(RemotePtr::new(word), &status)
        .map_err(|_| Status::BAD_ADDRESS)
}

/// `block_thread`'s timeout: none unless a timeout flag is given; relative,
/// or absolute on the monotonic clock (`system_time()`) or, with
/// `B_TIMEOUT_REAL_TIME_BASE`, the real-time clock. An expired timeout is
/// `B_TIMED_OUT`, never `B_WOULD_BLOCK`.
fn block_timeout(flags: u32, timeout: i64) -> Timeout {
    if flags & B_RELATIVE_TIMEOUT != 0 {
        Timeout::relative_micros(timeout)
    } else if flags & B_ABSOLUTE_TIMEOUT != 0 {
        let now = if flags & B_TIMEOUT_REAL_TIME_BASE != 0 {
            sys::realtime_micros()
        } else {
            sys::monotonic_micros()
        };
        Timeout::absolute_micros(timeout, now)
    } else {
        Timeout::Never
    }
}

/// `block_thread`: the calling thread waits until `unblock_thread` or the
/// timeout, unless its `wait_status` word says it was unblocked already.
/// Returns the status, which is also stored in the word.
fn block_thread(
    server: &Server,
    (pid, tid): (i32, i32),
    wait: Wait<'_>,
    flags: u32,
    timeout: i64,
) -> Result<i64, Status> {
    let (events, user_thread) = {
        let teams = server.teams();
        let thread = teams.thread(ThreadId(tid)).ok_or(Status::BAD_THREAD_ID)?;
        (Arc::clone(&thread.events), thread.user_thread)
    };
    let process = caller(server, pid)?;
    let word = wait_status_word(user_thread);
    events
        .block(
            guest::limit(server, block_timeout(flags, timeout)),
            wait,
            || read_status(&process, word),
            |status| write_status(&process, word, status),
        )
        .map(i64::from)
}

/// The host signal that kills a guest thread: the loader's `SIGKILLTHR`,
/// `SIGRTMIN + 0` (`extended_signal.h`).
#[must_use]
pub fn kill_signal() -> i32 {
    libc::SIGRTMIN()
}

/// `kill_thread` (`thread.cpp:thread_kill_thread`, which sends the thread
/// `SIGKILLTHR`): the thread gets the host's thread-kill signal. Its
/// handler in the guest ends the call the thread is blocked in, if any
/// (`interrupt_call` for a kill), and then the thread; the main thread's
/// takes the team with it (`signal.cpp:handle_signals`). Who may kill
/// whom is `thread.cpp:thread_check_permissions`: a thread of the same
/// team, a team running as root, or one with the target's real user.
///
/// The thread is looked up in the thread table, which no longer finds an
/// ended thread, and signalled through the handle its record keeps, never
/// by its id (`signal.cpp:send_signal_to_thread_id`: `Thread::Get`, else
/// `B_BAD_THREAD_ID`).
///
/// # Errors
///
/// `B_BAD_VALUE` for an id at or below 0; `B_BAD_THREAD_ID` when the
/// thread is not registered, has ended or cannot be signalled;
/// `B_NOT_ALLOWED`.
fn kill_thread(server: &Server, pid: i32, tid: i32) -> Result<(), Status> {
    if tid <= 0 {
        return Err(Status::BAD_VALUE);
    }
    let host = {
        let teams = server.teams();
        let thread = teams.thread(ThreadId(tid)).ok_or(Status::BAD_THREAD_ID)?;
        let target = teams.team(thread.team()).ok_or(Status::BAD_THREAD_ID)?;
        let caller = teams.team(TeamId(pid)).ok_or(Status::BAD_VALUE)?;
        let allowed =
            target.id() == caller.id() || caller.ids.euid == 0 || target.ids.uid == caller.ids.uid;
        if !allowed {
            return Err(Status::NOT_ALLOWED);
        }
        thread.host().cloned().ok_or(Status::BAD_THREAD_ID)?
    };
    // Signalled with no lock held.
    host.signal(kill_signal())
}

/// `unblock_thread`: stores `status` in the thread's `wait_status` word and
/// wakes it if it is blocked. Any registered thread, as in the C++ server.
fn unblock_thread(server: &Server, tid: i32, status: i32) -> Result<(), Status> {
    let (events, team, user_thread) = {
        let teams = server.teams();
        let thread = teams.thread(ThreadId(tid)).ok_or(Status::BAD_THREAD_ID)?;
        (
            Arc::clone(&thread.events),
            thread.team(),
            thread.user_thread,
        )
    };
    let process = server
        .registry
        .handle(team.0)
        .map_err(|_| Status::BAD_ADDRESS)?;
    let word = wait_status_word(user_thread);
    events.unblock(status, |status| write_status(&process, word, status))
}

/// `send_data`: leaves a message for thread `tid`, waiting while it holds an
/// unread one.
fn send_data(
    server: &Server,
    (pid, sender, wait): (i32, i32, Wait<'_>),
    tid: i32,
    code: i32,
    (buffer, length): (i64, usize),
) -> Result<(), Status> {
    let events = thread_events(server, tid)?;
    if length > MAX_DATA_SIZE {
        return Err(Status::NO_MEMORY);
    }
    let mut data = vec![0; length];
    caller(server, pid)?
        .read_bytes(size(buffer), &mut data)
        .map_err(|_| Status::BAD_ADDRESS)?;
    events.send(Mail { sender, code, data }, wait)
}

/// `receive_data`: takes the calling thread's message, waiting for one;
/// copies as much as fits and the sender, and returns the code.
fn receive_data(
    server: &Server,
    (pid, tid, wait): (i32, i32, Wait<'_>),
    sender: i64,
    (buffer, length): (i64, usize),
) -> Result<i64, Status> {
    let mail = thread_events(server, tid)?.receive(wait)?;
    let process = caller(server, pid)?;
    let copied = mail.data.len().min(length);
    process
        .write_bytes(size(buffer), &mail.data[..copied])
        .map_err(|_| Status::BAD_ADDRESS)?;
    write(&process, sender, &mail.sender)?;
    Ok(i64::from(mail.code))
}

/// Called by `connect` before it files a thread of team `pid`: if the team
/// is in `exec`, waits (no lock held, worker slot given back) for its old
/// image to end, as the C++ server's `WaitForExec`. After [`EXEC_WAIT`] the
/// mark is cleared and the thread goes on.
pub(crate) fn wait_for_exec(server: &Server, pid: i32) {
    let events = server
        .teams()
        .team(TeamId(pid))
        .map(|team| Arc::clone(&team.events));
    if let Some(events) = events
        && events.is_exec()
        && !events.wait_for_exec(
            guest::limit(server, Timeout::After(EXEC_WAIT)),
            &server.workers,
        )
    {
        EXEC_WAITS.log(format_args!(
            "Team {pid}: the image before exec did not end; going on without it"
        ));
        events.set_exec(false);
    }
}

/// Called with the teams lock held when team `pid`'s last thread is gone.
/// Normally the team goes, with what it owns, and the server stops holding
/// the process. In `exec`, the team stays for the new image (as in the C++
/// server): what the old image owned (ports, semaphores, images) goes, and
/// the mark clears, letting the new image's `connect` go on.
pub(crate) fn team_emptied_locked(server: &Server, teams: &mut Teams, pid: i32) -> Orphans {
    let execing = teams
        .team(TeamId(pid))
        .is_some_and(|team| team.events.is_exec());
    if execing {
        let mut orphans = server.orphan_objects(pid);
        orphans.notices.push(crate::notify::Event::Team(
            crate::notify::TeamEvent::Exec,
            pid,
        ));
        if let Some(team) = teams.team_mut(TeamId(pid)) {
            team.images = IdTable::new();
            team.events.set_exec(false);
        }
        orphans
    } else {
        let orphans = server.remove_team_locked(teams, pid);
        server.registry.detach(pid);
        orphans
    }
}

/// Called by `fork` with the teams lock held, once the child's team is
/// filed: the child gets the parent's images (with their ids) and team
/// information. It is *not* unlocked here: `fork` unlocks it with
/// [`unlock_forked`] only after the child's shared files are copied, as
/// `Process::Fork` does, since the child opens them as soon as it runs.
pub(crate) fn forked_locked(teams: &mut Teams, parent: i32, child: i32) {
    let Some((images, info, groups)) = teams
        .team(TeamId(parent))
        .map(|team| (team.images.clone(), team.info, team.groups.clone()))
    else {
        return;
    };
    if let Some(team) = teams.team_mut(TeamId(child)) {
        team.images = images;
        team.info = info;
        team.groups = groups;
    }
}

/// Lets a forked child's `wait_for_fork_unlock` return. Called with no lock
/// held, after everything the child will look at is in place.
pub(crate) fn unlock_forked(server: &Server, child: i32) {
    let events = server
        .teams()
        .team(TeamId(child))
        .map(|team| Arc::clone(&team.events));
    if let Some(events) = events {
        events.unlock_fork();
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, thread, time::Duration};

    use hyclone_kernel::{GuestIds, Image, Status, TeamId, ThreadId, Timeout};

    use super::{
        ProcStat, args_from_cmdline, block_timeout, count_maps, forked_locked, parse_proc_stat,
        team_emptied_locked, team_name_field, thread_name, unlock_forked,
    };
    use crate::server::Server;

    #[test]
    fn proc_stat_gives_parent_group_session_and_start() {
        // A name with spaces and a ')' of its own: the fields start after
        // the last one. starttime (22) is 250 ticks at 100 a second: 2.5 s
        // on the boot-time clock, 0.5 s ahead of the monotonic one.
        let line = b"42 (a) b) S 7 8 9 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 1 0 250 1 2 3\n";
        assert_eq!(
            parse_proc_stat(line, 100, 500_000),
            Some(ProcStat {
                parent: 7,
                group: 8,
                session: 9,
                start_time: 2_000_000,
            })
        );
        // Before the clocks' difference: 0, not a wrapped time.
        assert_eq!(parse_proc_stat(line, 100, 3_000_000).unwrap().start_time, 0);
        // Cut short or unparsable: nothing.
        assert_eq!(parse_proc_stat(b"42 (a) S 7 8 9 0", 100, 0), None);
        assert_eq!(parse_proc_stat(b"42 a S 7 8 9", 100, 0), None);
    }

    #[test]
    fn team_names_fit_the_field_with_a_nul() {
        assert_eq!(&team_name_field(b"app")[..4], b"app\0");
        let long = [b'x'; 40];
        let field = team_name_field(&long);
        assert_eq!(&field[..31], &long[..31]);
        assert_eq!(field[31], 0);
    }

    /// Files team `pid` with main thread `pid` and one image.
    fn file_team(server: &Server, pid: i32) {
        let mut teams = server.teams();
        teams.add_team(TeamId(pid), GuestIds::default());
        teams.add_thread(TeamId(pid), ThreadId(pid));
        let team = teams.team_mut(TeamId(pid)).unwrap();
        team.images.add(Image::default()).unwrap();
        team.info.argc = 3;
    }

    /// A wait run on the server, for the test below.
    type Wait = dyn FnOnce(&Server) -> Result<i32, Status> + Send;

    /// HARDENING.md R2c D: a dead team leaves no waiter behind.
    #[test]
    fn a_removed_team_wakes_every_waiter_and_drops_its_images() {
        let server = Arc::new(Server::new(1));
        file_team(&server, 55);
        let (thread, team) = {
            let teams = server.teams();
            (
                Arc::clone(&teams.thread(ThreadId(55)).unwrap().events),
                Arc::clone(&teams.team(TeamId(55)).unwrap().events),
            )
        };
        thread.suspend();
        let spawn = |wait: Box<Wait>| {
            let server = Arc::clone(&server);
            thread::spawn(move || server.workers.run(|| wait(&server)))
        };
        let waits = [
            {
                let t = Arc::clone(&thread);
                spawn(Box::new(move |s| t.receive(&s.workers).map(|m| m.code)))
            },
            {
                let t = Arc::clone(&thread);
                spawn(Box::new(move |s| t.wait_for_resume(&s.workers).map(|()| 0)))
            },
            {
                let t = Arc::clone(&thread);
                spawn(Box::new(move |s| {
                    t.block(Timeout::Never, &s.workers, || Ok(1), |_| Ok(()))
                }))
            },
            {
                let t = Arc::clone(&team);
                spawn(Box::new(move |s| {
                    t.wait_for_fork_unlock(&s.workers).map(|()| 0)
                }))
            },
        ];
        thread::sleep(Duration::from_millis(50));
        let mut teams = server.teams();
        let orphans = server.remove_team_locked(&mut teams, 55);
        drop(teams);
        drop(orphans);
        let results: Vec<_> = waits.into_iter().map(|w| w.join().unwrap()).collect();
        assert_eq!(
            results,
            [
                Err(Status::BAD_THREAD_ID),
                Ok(0),
                Err(Status::BAD_THREAD_ID),
                Err(Status::BAD_TEAM_ID)
            ]
        );
        assert!(server.teams().team(TeamId(55)).is_none());
    }

    #[test]
    fn exec_keeps_the_team_without_its_images() {
        let server = Server::new(1);
        file_team(&server, 66);
        let events = Arc::clone(&server.teams().team(TeamId(66)).unwrap().events);
        events.set_exec(true);
        let mut teams = server.teams();
        teams.remove_thread(ThreadId(66));
        drop(team_emptied_locked(&server, &mut teams, 66));
        let team = teams.team(TeamId(66)).expect("kept for the new image");
        assert!(team.images.is_empty());
        assert_eq!(team.info.argc, 3);
        assert!(!events.is_exec());
        // Without the mark, the team goes.
        drop(team_emptied_locked(&server, &mut teams, 66));
        assert!(teams.team(TeamId(66)).is_none());
    }

    #[test]
    fn a_forked_child_gets_the_parents_images_and_is_unlocked() {
        let server = Server::new(1);
        file_team(&server, 70);
        let mut teams = server.teams();
        teams.add_team(TeamId(71), GuestIds::default());
        forked_locked(&mut teams, 70, 71);
        // Not yet: the files come first.
        assert!(!teams.team(TeamId(71)).unwrap().events.is_fork_unlocked());
        let parent: Vec<i32> = teams
            .team(TeamId(70))
            .unwrap()
            .images
            .iter()
            .map(|(id, _)| id)
            .collect();
        let child = teams.team(TeamId(71)).unwrap();
        let ids: Vec<i32> = child.images.iter().map(|(id, _)| id).collect();
        assert_eq!(ids, parent);
        assert_eq!(child.info.argc, 3);
        let events = Arc::clone(&child.events);
        drop(teams);
        unlock_forked(&server, 71);
        assert_eq!(
            server
                .workers
                .run(|| events.wait_for_fork_unlock(&server.workers)),
            Ok(())
        );
    }

    #[test]
    fn maps_are_counted_as_the_cxx_server_counts_them() {
        let maps = "\
00400000-00452000 r-xp 00000000 08:02 173521 /usr/bin/prog
00651000-00652000 r--p 00051000 08:02 173521 /usr/bin/prog
7f0000000000-7f0000001000 r-xp 00000000 08:02 1 /lib/libc.so.6
7f0000002000-7f0000003000 r-xp 00001000 08:02 1 /lib/libc.so.6
7f0000004000-7f0000005000 rw-p 00000000 00:00 0
";
        assert_eq!(count_maps(maps.as_bytes()), (2, 5));
        assert_eq!(count_maps(&b""[..]), (1, 0));
    }

    #[test]
    fn cmdline_args_are_joined_with_spaces() {
        let (argc, args) = args_from_cmdline(b"/bin/sh\0-c\0true\0");
        assert_eq!(argc, 3);
        assert_eq!(&args[..17], b"/bin/sh -c true \0");
        let (argc, args) = args_from_cmdline(&[b'a'; 100]);
        assert_eq!(argc, 1);
        assert_eq!(args, [b'a'; 64]);
        assert_eq!(args_from_cmdline(b"").0, 0);
    }

    #[test]
    fn names_stop_at_nul_and_31_bytes() {
        assert_eq!(thread_name(b"worker\0x"), b"worker");
        assert_eq!(thread_name(&[b'n'; 40]).len(), 31);
    }

    #[test]
    fn block_timeouts_follow_the_flags() {
        assert_eq!(block_timeout(0, 5), Timeout::Never);
        assert_eq!(
            block_timeout(haiku_abi::B_RELATIVE_TIMEOUT, haiku_abi::B_INFINITE_TIMEOUT),
            Timeout::Never
        );
        assert_eq!(
            block_timeout(haiku_abi::B_RELATIVE_TIMEOUT, 0),
            Timeout::Immediate
        );
        // An absolute moment long past, on either clock.
        let past = Timeout::After(std::time::Duration::ZERO);
        assert_eq!(block_timeout(haiku_abi::B_ABSOLUTE_TIMEOUT, 1), past);
        assert_eq!(
            block_timeout(
                haiku_abi::B_ABSOLUTE_TIMEOUT | haiku_abi::B_TIMEOUT_REAL_TIME_BASE,
                1
            ),
            past
        );
    }
}
