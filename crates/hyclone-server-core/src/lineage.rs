//! Where a new team's ids, groups, root and working directory come from
//! when its first thread connects.
//!
//! In the kernel a team gets them from its parent
//! (`team.cpp:load_image_internal` and `fork_team`, through
//! `usergroup.cpp:inherit_parent_user_and_group`), and a team lasts as
//! long as its process. Here a team is filed by its process's `connect`,
//! and goes when its last connection ends, while the process may live
//! on. So a new team is one of four, tried in this order:
//!
//! - **A spawned child that was named**: right after `load_image` spawns
//!   a process, the parent's loader names it (`name_spawned_child`), and
//!   what the parent has is kept for it. This holds even when the parent
//!   ends before the child connects, and the child is reparented.
//! - **The same process again**: its team went with its last connection,
//!   and the process connects again. It gets back its ids, groups and
//!   root (its descriptors and working directory went with the team).
//!   Without this, reconnecting would make a team root again, with the
//!   loader's start (see `fs_calls::change_root`) open.
//! - **A child of a team**: a process whose parent process is a team that
//!   started no later than it did. It gets its parent's ids, groups, root
//!   and working directory.
//! - **Started by the host**: anything else. Its ids are the host
//!   credentials' (through the user map), and its loader may set its root
//!   and working directory until its first `setcwd`.
//!
//! A process is told by its pid and its start time
//! ([`crate::guest::identity_of`]): a pid is not reused while its process
//! exists, and a later process with it started later. Every team's
//! process identity is kept while the team exists, so a record is matched
//! without reading `/proc` under the teams lock: what is read from the
//! system is read before the lock is taken, and checked against these
//! identities under it.
//!
//! A process whose start time cannot be read is refused at connect (its
//! records stay for a retry), never started as the host's.
//!
//! A process started by guest code with raw system calls (a double fork,
//! say) whose parent ended counts as started by the host: a known gap
//! (ARCHITECTURE.md §6.4).
//!
//! The records of retired teams and named children are kept while their
//! process may still connect. When the two tables together have doubled
//! since they were last cleaned (and hold at least [`CLEAN_AT`]), the
//! records of processes that ended are dropped, with no lock held while
//! `/proc` is read. They hold about as many records as there are live
//! processes that may still connect.
//!
//! Locks: the table is a leaf, taken under the teams lock or alone.

use std::{collections::HashMap, time::Duration};

use hyclone_kernel::{GuestIds, RateLimit, Status, TeamId, Teams};
use hyclone_vfs::VfsPath;

use crate::{guest, server::Server};

/// The table size at which ended processes' records are first dropped.
pub(crate) const CLEAN_AT: usize = 1024;

/// What a team had, for its process or its children.
#[derive(Debug, Clone)]
pub(crate) struct Inherited {
    pub(crate) ids: GuestIds,
    pub(crate) groups: Vec<u32>,
    pub(crate) root: VfsPath,
    pub(crate) cwd: Option<VfsPath>,
}

/// What a process that may connect later gets, if it is still the same
/// process (`identity`).
#[derive(Debug)]
struct Record {
    identity: u64,
    had: Inherited,
    /// The start time of the team that went (`Team::start_time`), for the
    /// same process connecting again; `None` for a named child, whose team
    /// is a new one.
    start_time: Option<u64>,
}

/// The identities of the teams' processes, and the records of processes
/// that may connect later.
#[derive(Debug, Default)]
pub(crate) struct Lineage {
    /// By pid, the start time of each team's process, where it is known.
    identities: HashMap<i32, u64>,
    /// Spawned children their parent named, by pid.
    named: HashMap<i32, Record>,
    /// Processes whose team went with their last connection, by pid.
    retired: HashMap<i32, Record>,
    /// The size of the two tables after the last clean-up.
    cleaned_at: usize,
}

impl Lineage {
    fn records(&self) -> usize {
        self.named.len().saturating_add(self.retired.len())
    }
}

/// What connect reads from the system about process `pid` before it takes
/// the teams lock: its start time, its parent and the parent's start time.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Origin {
    identity: Option<u64>,
    parent: Option<(i32, Option<u64>)>,
}

impl Origin {
    /// Reads them (no lock may be held: this reads `/proc`).
    pub(crate) fn read(server: &Server, pid: i32) -> Self {
        let identity = guest::identity_of(server, pid);
        let parent = guest::parent_of(server, pid)
            .filter(|&parent| parent != pid)
            .map(|parent| (parent, guest::identity_of(server, parent)));
        Self { identity, parent }
    }

    /// Process `pid`'s start time, as read.
    pub(crate) fn identity(self) -> Option<u64> {
        self.identity
    }
}

/// How a new team starts.
#[derive(Debug)]
pub(crate) enum Start {
    /// From what it, or its parent, had.
    Inherited(Inherited),
    /// The same process again: what its team had, its start time
    /// included (the kernel's team never ended).
    Returned(Inherited, Option<u64>),
    /// From the host, with these ids.
    Host(GuestIds),
}

impl Start {
    /// The team's ids.
    pub(crate) fn ids(&self) -> GuestIds {
        match self {
            Self::Inherited(had) | Self::Returned(had, _) => had.ids,
            Self::Host(ids) => *ids,
        }
    }

    /// The start time the team keeps, when it continues one that went.
    pub(crate) fn start_time(&self) -> Option<u64> {
        match self {
            Self::Returned(_, start_time) => *start_time,
            Self::Inherited(_) | Self::Host(_) => None,
        }
    }
}

/// What team `pid` has now, if it exists. With the teams lock held.
pub(crate) fn of_locked(server: &Server, teams: &Teams, pid: i32) -> Option<Inherited> {
    let team = teams.team(TeamId(pid))?;
    let (root, cwd) = crate::fs_calls::root_and_cwd(server, pid);
    Some(Inherited {
        ids: team.ids,
        groups: team.groups.clone(),
        root,
        cwd,
    })
}

/// Connects refused because the process's start time could not be read.
static UNREADABLE: RateLimit =
    RateLimit::new("unreadable start times", 8, 4, Duration::from_secs(60));

/// How the new team of process `pid` starts (see the module's notes):
/// `origin` was read before the teams lock was taken, and is checked here
/// against the teams' identities; `host` are the host credentials' ids.
///
/// # Errors
///
/// `B_NOT_ALLOWED` when the process's start time could not be read: it
/// cannot be matched to a record, and starting it as the host's would give
/// a team that dropped its ids, or its child, the guest's root. Its
/// records stay for a later connect, as `connect` refuses a process whose
/// ids cannot be read.
pub(crate) fn start_locked(
    server: &Server,
    teams: &Teams,
    pid: i32,
    origin: Origin,
    host: GuestIds,
) -> Result<Start, Status> {
    let Some(identity) = origin.identity else {
        UNREADABLE.log(format_args!(
            "Process {pid}: its start time could not be read; connect refused"
        ));
        return Err(Status::NOT_ALLOWED);
    };
    let mut lineage = server.lineage();
    let named = lineage.named.remove(&pid);
    let retired = lineage.retired.remove(&pid);
    if let Some(record) = named.filter(|record| record.identity == identity) {
        return Ok(Start::Inherited(record.had));
    }
    if let Some(record) = retired.filter(|record| record.identity == identity) {
        return Ok(Start::Returned(record.had, record.start_time));
    }
    // The parent read before the lock is the team with that pid only if
    // that team's process is the one read, and it started no later than
    // this one (a later process with the parent's pid is no parent).
    if let Some((parent, Some(parent_identity))) = origin.parent
        && parent_identity <= identity
        && lineage.identities.get(&parent) == Some(&parent_identity)
    {
        drop(lineage);
        if let Some(had) = of_locked(server, teams, parent) {
            return Ok(Start::Inherited(had));
        }
    }
    Ok(Start::Host(host))
}

/// Gives the new team `pid`, whose process started at `identity`, what
/// `start` holds. With the teams lock held.
pub(crate) fn begin_locked(
    server: &Server,
    teams: &mut Teams,
    pid: i32,
    identity: Option<u64>,
    start: Start,
) {
    filed_locked(server, pid, identity);
    match start {
        Start::Inherited(had) | Start::Returned(had, _) => {
            if let Some(team) = teams.team_mut(TeamId(pid)) {
                team.groups = had.groups;
            }
            crate::fs_calls::team_inherited_locked(server, pid, had.root, had.cwd);
        }
        Start::Host(_) => crate::fs_calls::team_started_locked(server, pid),
    }
}

/// Team `pid` was filed (by `connect` or `fork`); its process started at
/// `identity`, read before the teams lock was taken. With the teams lock
/// held.
pub(crate) fn filed_locked(server: &Server, pid: i32, identity: Option<u64>) {
    let mut lineage = server.lineage();
    match identity {
        Some(identity) => lineage.identities.insert(pid, identity),
        None => lineage.identities.remove(&pid),
    };
}

/// Team `pid` went. With the teams lock held.
pub(crate) fn removed_locked(server: &Server, pid: i32) {
    server.lineage().identities.remove(&pid);
}

/// The start time of team `pid`'s process, if known. With the teams lock
/// held.
pub(crate) fn identity_locked(server: &Server, pid: i32) -> Option<u64> {
    server.lineage().identities.get(&pid).copied()
}

/// Keeps what process `pid`'s team had (its start time included), now
/// that the team went with its last connection while the process (which
/// started at `identity`) may live on. With the teams lock held; reads
/// nothing.
pub(crate) fn retire_locked(
    server: &Server,
    pid: i32,
    (identity, start_time): (u64, Option<u64>),
    mut had: Inherited,
) {
    // Its descriptors and working directory went with the team; its ids,
    // groups and root are what must not start over.
    had.cwd = None;
    server.lineage().retired.insert(
        pid,
        Record {
            identity,
            had,
            start_time,
        },
    );
}

/// `name_spawned_child(child)`: the caller's loader spawned process
/// `child` for `load_image`; what the caller has is kept for it, so it
/// gets it even if the caller ends before it connects
/// (team.cpp:load_image_internal). Only the caller's own child can be
/// named, and only before it is a team: else `B_NOT_ALLOWED`.
///
/// # Errors
///
/// `B_NOT_ALLOWED` as above; `B_BAD_VALUE` for an unknown caller.
pub(crate) fn name_spawned_child(server: &Server, pid: i32, child: i32) -> Result<(), Status> {
    // Read with no lock held. The start time before and after the parent:
    // the same both times, the parent read is this process's.
    let before = guest::identity_of(server, child);
    let parent = guest::parent_of(server, child);
    let after = guest::identity_of(server, child);
    let identity = before
        .filter(|_| before == after && parent == Some(pid) && child != pid)
        .ok_or(Status::NOT_ALLOWED)?;
    {
        let teams = server.teams();
        if teams.team(TeamId(child)).is_some() {
            // It connected first, as the parent's child.
            return Ok(());
        }
        let had = of_locked(server, &teams, pid).ok_or(Status::BAD_VALUE)?;
        server.lineage().named.insert(
            child,
            Record {
                identity,
                had,
                start_time: None,
            },
        );
    }
    clean(server);
    Ok(())
}

/// Drops the records of processes that ended, once the tables have
/// doubled since the last time (and hold at least [`CLEAN_AT`]). Takes no
/// lock but the table's, and not while it reads `/proc`.
pub(crate) fn clean(server: &Server) {
    let candidates: Vec<(i32, u64)> = {
        let lineage = server.lineage();
        if lineage.records() < CLEAN_AT.max(lineage.cleaned_at.saturating_mul(2)) {
            return;
        }
        lineage
            .named
            .iter()
            .chain(&lineage.retired)
            .map(|(&pid, record)| (pid, record.identity))
            .collect()
    };
    let ended: Vec<(i32, u64)> = candidates
        .into_iter()
        .filter(|&(pid, identity)| guest::identity_of(server, pid) != Some(identity))
        .collect();
    let mut guard = server.lineage();
    let lineage = &mut *guard;
    for (pid, identity) in ended {
        for table in [&mut lineage.named, &mut lineage.retired] {
            if table.get(&pid).is_some_and(|r| r.identity == identity) {
                table.remove(&pid);
            }
        }
    }
    lineage.cleaned_at = lineage.records();
}
