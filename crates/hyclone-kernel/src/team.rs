use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt,
};

/// A team id: a guest process, and on Linux its process id.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TeamId(pub i32);

/// A thread id: on Linux the thread's id (its tid). A distinct type from
/// [`TeamId`], so the two cannot be swapped in a call.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ThreadId(pub i32);

impl fmt::Display for TeamId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl fmt::Display for ThreadId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A guest's user and group ids, as the guest sees them (after the user map).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GuestIds {
    /// Real user id.
    pub uid: u32,
    /// Real group id.
    pub gid: u32,
    /// Effective user id.
    pub euid: u32,
    /// Effective group id.
    pub egid: u32,
}

/// A team: one guest process. Its id is the Linux process id, as in the C++
/// server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Team {
    /// The team id (Linux pid).
    pub id: TeamId,
    /// The guest's ids.
    pub ids: GuestIds,
    /// The team's registered threads.
    pub threads: BTreeSet<ThreadId>,
    /// Which lifetime of this id the team is: a number no other team has
    /// had, so a team that reuses a dead one's pid is told apart from it
    /// (a stale disconnect must not end the new team).
    pub incarnation: u64,
}

/// A thread of a team. Its id is the Linux thread id.
///
/// The id and the team are fixed: [`Teams`] files the thread under both, so
/// they are read through [`Thread::id`] and [`Thread::team`], and only the
/// thread's attributes can be changed through [`Teams::thread_mut`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thread {
    id: ThreadId,
    team: TeamId,
    /// The thread's name.
    pub name: String,
    /// The priority last set by `set_thread_priority`.
    pub priority: i32,
    /// Whether the thread is suspended.
    pub suspended: bool,
}

impl Thread {
    /// A thread `id` of `team`, with no name, the normal priority, running.
    #[must_use]
    pub fn new(id: ThreadId, team: TeamId) -> Self {
        Self {
            id,
            team,
            name: String::new(),
            priority: haiku_abi::B_NORMAL_PRIORITY,
            suspended: false,
        }
    }

    /// The thread id (Linux tid).
    #[must_use]
    pub fn id(&self) -> ThreadId {
        self.id
    }

    /// The owning team.
    #[must_use]
    pub fn team(&self) -> TeamId {
        self.team
    }
}

/// All teams and threads the server knows.
#[derive(Debug, Default)]
pub struct Teams {
    teams: BTreeMap<TeamId, Team>,
    threads: HashMap<ThreadId, Thread>,
    /// The last incarnation handed out.
    incarnations: u64,
}

impl Teams {
    /// No teams.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers team `id` with `ids`, unless it exists. Returns whether it
    /// was new.
    pub fn add_team(&mut self, id: TeamId, ids: GuestIds) -> bool {
        if self.teams.contains_key(&id) {
            return false;
        }
        // 2^64 teams are never made: the counter cannot wrap in practice.
        self.incarnations = self.incarnations.wrapping_add(1);
        self.teams.insert(
            id,
            Team {
                id,
                ids,
                threads: BTreeSet::new(),
                incarnation: self.incarnations,
            },
        );
        true
    }

    /// The team with `id`.
    #[must_use]
    pub fn team(&self, id: TeamId) -> Option<&Team> {
        self.teams.get(&id)
    }

    /// Removes team `id` and its threads.
    pub fn remove_team(&mut self, id: TeamId) -> Option<Team> {
        let team = self.teams.remove(&id)?;
        for thread in &team.threads {
            self.threads.remove(thread);
        }
        Some(team)
    }

    /// Registers thread `id` of team `team`, which must exist. Returns
    /// whether the thread was new.
    pub fn add_thread(&mut self, team: TeamId, id: ThreadId) -> bool {
        // A thread already known (in this team or another) is left as it is:
        // checked before the team's set is touched, so a refused thread is
        // never filed under a second team.
        if self.threads.contains_key(&id) {
            return false;
        }
        let Some(owner) = self.teams.get_mut(&team) else {
            return false;
        };
        owner.threads.insert(id);
        self.threads.insert(id, Thread::new(id, team));
        true
    }

    /// The thread with `id`.
    #[must_use]
    pub fn thread(&self, id: ThreadId) -> Option<&Thread> {
        self.threads.get(&id)
    }

    /// The thread with `id`, to change it.
    pub fn thread_mut(&mut self, id: ThreadId) -> Option<&mut Thread> {
        self.threads.get_mut(&id)
    }

    /// Removes thread `id`. Returns how many threads its team has left, or
    /// `None` if the thread was not registered.
    pub fn remove_thread(&mut self, id: ThreadId) -> Option<usize> {
        let thread = self.threads.remove(&id)?;
        let team = self.teams.get_mut(&thread.team)?;
        team.threads.remove(&id);
        Some(team.threads.len())
    }

    /// The number of teams.
    #[must_use]
    pub fn team_count(&self) -> usize {
        self.teams.len()
    }
}
