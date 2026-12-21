use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt,
    sync::Arc,
};

use crate::{
    IdTable,
    events::{TeamEvents, ThreadEvents},
    image::{Image, TeamInfo},
    interrupt::Calls,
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
#[derive(Debug, Clone)]
pub struct Team {
    /// The team id (Linux pid).
    id: TeamId,
    /// The guest's ids.
    pub ids: GuestIds,
    /// The guest's supplementary groups (`setgroups`), empty at first as in
    /// the C++ server; a forked child gets a copy.
    pub groups: Vec<u32>,
    /// The team's registered threads.
    threads: BTreeSet<ThreadId>,
    /// Which lifetime of this id the team is: a number no other team has
    /// had, so a team that reuses a dead one's pid is told apart from it
    /// (a stale disconnect must not end the new team).
    incarnation: u64,
    /// The images its loader registered, by id. Ids are the team's own
    /// (a forked child keeps its parent's), start at 1, and are not
    /// reused until they wrap.
    pub images: IdTable<Image>,
    /// What the team registered about itself.
    pub info: TeamInfo,
    /// Its fork unlock and exec hand-off. Shared, so a call can wait on it
    /// without the teams lock.
    pub events: Arc<TeamEvents>,
}

impl Team {
    /// The team id (Linux pid). Fixed: [`Teams`] files the team under it.
    #[must_use]
    pub fn id(&self) -> TeamId {
        self.id
    }

    /// The team's registered threads. Changed only through [`Teams`], which
    /// keeps them filed both here and by thread id.
    #[must_use]
    pub fn threads(&self) -> &BTreeSet<ThreadId> {
        &self.threads
    }

    /// Which lifetime of its id the team is. Fixed: a disconnect compares it
    /// to tell a stale connection from the team's own.
    #[must_use]
    pub fn incarnation(&self) -> u64 {
        self.incarnation
    }
}

/// A thread of a team. Its id is the Linux thread id.
///
/// The id and the team are fixed: [`Teams`] files the thread under both, so
/// they are read through [`Thread::id`] and [`Thread::team`], and only the
/// thread's attributes can be changed through [`Teams::thread_mut`].
#[derive(Debug, Clone)]
pub struct Thread {
    id: ThreadId,
    team: TeamId,
    /// The thread's name: bytes, as the guest gave them, at most
    /// [`MAX_NAME`](crate::MAX_NAME).
    pub name: Vec<u8>,
    /// The priority last set by `set_thread_priority` or registered.
    pub priority: i32,
    /// The semaphore the thread said it waits on (`register_thread_info`).
    pub sem: i32,
    /// The registered lowest stack address.
    pub stack_base: u64,
    /// The registered highest stack address.
    pub stack_end: u64,
    /// The guest address of the thread's `user_thread` structure
    /// (`register_user_thread`), 0 before it is registered.
    pub user_thread: u64,
    /// Its suspension, `block_thread` and mailbox. Shared, so a call can
    /// wait on it without the teams lock.
    pub events: Arc<ThreadEvents>,
    /// The calls of the thread's primary connection, which
    /// `interrupt_call` interrupts (the connection's, set when it connects;
    /// ARCHITECTURE.md §25).
    pub calls: Arc<Calls>,
}

impl Thread {
    /// A thread `id` of `team`, with no name, the normal priority, running.
    #[must_use]
    pub fn new(id: ThreadId, team: TeamId) -> Self {
        Self {
            id,
            team,
            name: Vec::new(),
            priority: haiku_abi::B_NORMAL_PRIORITY,
            sem: 0,
            stack_base: 0,
            stack_end: 0,
            user_thread: 0,
            events: Arc::new(ThreadEvents::new()),
            calls: Arc::new(Calls::default()),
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
                groups: Vec::new(),
                threads: BTreeSet::new(),
                incarnation: self.incarnations,
                images: IdTable::new(),
                info: TeamInfo::new(ids.uid, ids.gid),
                events: Arc::new(TeamEvents::new()),
            },
        );
        true
    }

    /// The team with `id`, to change it.
    pub fn team_mut(&mut self, id: TeamId) -> Option<&mut Team> {
        self.teams.get_mut(&id)
    }

    /// The first team with an id greater than `after`, for iteration by
    /// cookie (`get_next_team_info`).
    #[must_use]
    pub fn next_team_after(&self, after: TeamId) -> Option<&Team> {
        let from = TeamId(after.0.checked_add(1)?);
        self.teams.range(from..).next().map(|(_, team)| team)
    }

    /// The first thread of `team` with an id greater than `after`
    /// (`get_next_thread_info`).
    #[must_use]
    pub fn next_thread_of(&self, team: TeamId, after: ThreadId) -> Option<&Thread> {
        let from = ThreadId(after.0.checked_add(1)?);
        let id = self.teams.get(&team)?.threads.range(from..).next()?;
        self.threads.get(id)
    }

    /// The team with `id`.
    #[must_use]
    pub fn team(&self, id: TeamId) -> Option<&Team> {
        self.teams.get(&id)
    }

    /// Removes team `id` and its threads, waking everything waiting on
    /// them.
    pub fn remove_team(&mut self, id: TeamId) -> Option<Team> {
        let team = self.teams.remove(&id)?;
        for thread in &team.threads {
            if let Some(thread) = self.threads.remove(thread) {
                thread.events.remove();
            }
        }
        team.events.remove();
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
        thread.events.remove();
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
