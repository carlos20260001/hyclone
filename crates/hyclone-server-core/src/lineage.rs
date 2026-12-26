//! Where a new team's ids, groups, root and working directory come from
//! when its first thread connects.
//!
//! In the kernel a team gets them from its parent
//! (`team.cpp:load_image_internal` and `fork_team`, through
//! `usergroup.cpp:inherit_parent_user_and_group`), and a team lasts as
//! long as its process. Here a team is filed by its process's `connect`,
//! and goes when its last connection ends, while the process may live
//! on. So a new team is one of three:
//!
//! - **The same process again**: its team went with its last connection,
//!   and the process connects again. It is recognised by its pid and its
//!   start time ([`crate::guest::identity_of`]), and gets back its ids,
//!   groups and root (its descriptors and working directory went with the
//!   team). Without this, reconnecting would make a team root again, with
//!   the loader's start (see `fs_calls::change_root`) open.
//! - **A child of a team**: a process whose parent process is a team
//!   (`load_image`, a spawn; a fork child is filed by `fork`). It gets
//!   its parent's ids, groups, root and working directory.
//! - **Started by the host**: anything else. Its ids are the host
//!   credentials' (through the user map), and its loader may set its root
//!   and working directory until its first `setcwd`.
//!
//! A child whose parent ended before it connected counts as started by
//! the host; so does a process guest code starts with raw system calls.
//! Both are known gaps (ARCHITECTURE.md §6.4).
//!
//! The records of processes whose team went are kept while they may still
//! connect. Records of processes that ended are dropped when the table
//! has doubled since it was last cleaned (and at least [`CLEAN_AT`]), so
//! it holds about as many records as there are live processes that
//! disconnected.
//!
//! Locks: the table is a leaf, taken under the teams lock.

use std::collections::HashMap;

use hyclone_kernel::{GuestIds, TeamId, Teams};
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

/// A process whose team went with its last connection.
#[derive(Debug)]
struct Retired {
    identity: u64,
    had: Inherited,
}

/// The records of processes whose team went.
#[derive(Debug, Default)]
pub(crate) struct Lineage {
    retired: HashMap<i32, Retired>,
    cleaned_at: usize,
}

/// How a new team starts.
#[derive(Debug)]
pub(crate) enum Start {
    /// From what it, or its parent, had.
    Inherited(Inherited),
    /// From the host, with these ids.
    Host(GuestIds),
}

impl Start {
    /// The team's ids.
    pub(crate) fn ids(&self) -> GuestIds {
        match self {
            Self::Inherited(had) => had.ids,
            Self::Host(ids) => *ids,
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

/// How the new team of process `pid` starts: its process's own record, its
/// parent team's state, or the host's `host` ids. `identity` and `parent`
/// were read from the system before the teams lock was taken.
pub(crate) fn start_locked(
    server: &Server,
    teams: &Teams,
    pid: i32,
    (identity, parent): (Option<u64>, Option<i32>),
    host: GuestIds,
) -> Start {
    let retired = server.lineage().retired.remove(&pid);
    if let (Some(retired), Some(identity)) = (retired, identity)
        && retired.identity == identity
    {
        return Start::Inherited(retired.had);
    }
    if let Some(parent) = parent.filter(|&parent| parent != pid)
        && let Some(had) = of_locked(server, teams, parent)
    {
        return Start::Inherited(had);
    }
    Start::Host(host)
}

/// Gives the new team `pid` what `start` holds. With the teams lock held.
pub(crate) fn begin_locked(server: &Server, teams: &mut Teams, pid: i32, start: Start) {
    match start {
        Start::Inherited(had) => {
            if let Some(team) = teams.team_mut(TeamId(pid)) {
                team.groups = had.groups;
            }
            crate::fs_calls::team_inherited_locked(server, pid, had.root, had.cwd);
        }
        Start::Host(_) => crate::fs_calls::team_started_locked(server, pid),
    }
}

/// Keeps what process `pid`'s team had, now that the team went with its
/// last connection while the process may live on. With the teams lock
/// held.
pub(crate) fn retire_locked(server: &Server, pid: i32, mut had: Inherited) {
    let Some(identity) = guest::identity_of(server, pid) else {
        return;
    };
    // Its descriptors and working directory went with the team; its ids,
    // groups and root are what must not start over.
    had.cwd = None;
    let mut lineage = server.lineage();
    lineage.retired.insert(pid, Retired { identity, had });
    if lineage.retired.len() >= CLEAN_AT.max(lineage.cleaned_at.saturating_mul(2)) {
        lineage
            .retired
            .retain(|&pid, retired| guest::identity_of(server, pid) == Some(retired.identity));
        lineage.cleaned_at = lineage.retired.len();
    }
}
