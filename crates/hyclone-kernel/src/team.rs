use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt,
    sync::Arc,
};

use crate::{
    IdTable, Status,
    events::{TeamEvents, ThreadEvents},
    image::{Image, TeamInfo},
    interrupt::Calls,
};

/// The host's own handle on a guest thread (on Linux, the thread's pidfd,
/// taken when the thread's claim was checked). It names the thread, not
/// its id: a later thread with the same id is another thread.
///
/// The server's thread table is the truth for a guest thread's life, as
/// the kernel's thread hash is: a thread whose handle says it has ended is
/// gone from the table's lookups (`thread.cpp:thread_exit` makes a thread
/// invisible to `Thread::Get` before it wakes its waiters), and it is
/// signalled through the handle only.
pub trait HostThread: fmt::Debug + Send + Sync {
    /// Whether the thread has ended. Once true, it stays true. A handle
    /// that cannot tell says it has ended. Called with the server's teams
    /// lock held, so it must not wait (a pidfd is polled with a timeout of
    /// 0).
    fn ended(&self) -> bool;

    /// Sends host signal `signal` to the thread, and to no other.
    ///
    /// # Errors
    ///
    /// `B_BAD_THREAD_ID`: the thread has ended, or the signal cannot be
    /// sent to it.
    fn signal(&self, signal: i32) -> Result<(), Status>;

    /// Sends host signal `signal` to the thread, and to no other, with
    /// `value` for its handler to read (`si_value`, `SI_QUEUE`). A handle
    /// that cannot carry a value refuses, which this default does.
    ///
    /// # Errors
    ///
    /// `B_BAD_THREAD_ID`: the thread has ended, or the signal cannot be
    /// sent to it with a value.
    fn signal_value(&self, signal: i32, value: u64) -> Result<(), Status> {
        let _ = (signal, value);
        Err(Status::BAD_THREAD_ID)
    }
}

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
    /// Saved set-user id (`usergroup.cpp`'s `saved_set_uid`).
    pub suid: u32,
    /// Saved set-group id.
    pub sgid: u32,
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
    /// When the team was made, in microseconds on the clock a guest's
    /// `system_time()` reads: set once, by the server, when it files the
    /// team (`team.cpp:Team::Create`: `team->start_time = system_time()`),
    /// and never changed. `None` only for a team filed without it.
    pub start_time: Option<u64>,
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
/// The id, the team and the host handle are fixed: [`Teams`] files the
/// thread under the first two, so they are read through [`Thread::id`] and
/// [`Thread::team`], and only the thread's attributes can be changed
/// through [`Teams::thread_mut`].
#[derive(Debug, Clone)]
pub struct Thread {
    id: ThreadId,
    team: TeamId,
    /// The host's handle on the thread; `None` for a thread filed without
    /// one ([`Teams::add_thread`]), which never ends and takes no signal.
    host: Option<Arc<dyn HostThread>>,
    /// The thread's name: bytes, as the guest gave them, at most
    /// [`MAX_NAME`](crate::MAX_NAME).
    pub name: Vec<u8>,
    /// The priority last set by `set_thread_priority` or registered.
    pub priority: i32,
    /// Whether `set_thread_priority` set [`priority`](Self::priority): it is
    /// then the kernel's `thread->priority`, which `get_thread_info`
    /// reports (`thread.cpp:fill_thread_info`).
    pub priority_set: bool,
    /// The generation of the last stop sent to the thread and not yet
    /// continued (`suspend_thread` of another thread), 0 for none.
    pub stop: u64,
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
    /// A thread `id` of `team`, with no name, the normal priority, running,
    /// and no host handle.
    #[must_use]
    pub fn new(id: ThreadId, team: TeamId) -> Self {
        Self {
            id,
            team,
            host: None,
            name: Vec::new(),
            priority: haiku_abi::B_NORMAL_PRIORITY,
            priority_set: false,
            stop: 0,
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

    /// The host's handle on the thread, if it was filed with one.
    #[must_use]
    pub fn host(&self) -> Option<&Arc<dyn HostThread>> {
        self.host.as_ref()
    }

    /// Whether the host's handle says the thread has ended.
    #[must_use]
    pub fn ended(&self) -> bool {
        self.host.as_ref().is_some_and(|host| host.ended())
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
                start_time: None,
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

    /// The first thread of `team` with an id greater than `after` that has
    /// not ended (`get_next_thread_info`).
    #[must_use]
    pub fn next_thread_of(&self, team: TeamId, after: ThreadId) -> Option<&Thread> {
        let from = ThreadId(after.0.checked_add(1)?);
        self.teams
            .get(&team)?
            .threads
            .range(from..)
            .filter_map(|id| self.threads.get(id))
            .find(|thread| !thread.ended())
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

    /// Registers thread `id` of team `team`, which must exist, with no host
    /// handle. Returns whether the thread was new.
    pub fn add_thread(&mut self, team: TeamId, id: ThreadId) -> bool {
        self.file_thread(team, Thread::new(id, team))
    }

    /// Registers thread `id` of team `team`, which must exist, with the
    /// host's handle on it. Returns whether the thread was new. A record
    /// of an ended thread with this id is left too: the caller removes it
    /// first ([`Teams::ended_thread`]).
    pub fn add_host_thread(
        &mut self,
        team: TeamId,
        id: ThreadId,
        host: Arc<dyn HostThread>,
    ) -> bool {
        let mut thread = Thread::new(id, team);
        thread.host = Some(host);
        self.file_thread(team, thread)
    }

    fn file_thread(&mut self, team: TeamId, thread: Thread) -> bool {
        // A thread already known (in this team or another) is left as it is:
        // checked before the team's set is touched, so a refused thread is
        // never filed under a second team.
        let id = thread.id;
        if self.threads.contains_key(&id) {
            return false;
        }
        let Some(owner) = self.teams.get_mut(&team) else {
            return false;
        };
        owner.threads.insert(id);
        self.threads.insert(id, thread);
        true
    }

    /// The live thread with `id`. A thread whose host handle says it has
    /// ended is not found, as the kernel's `Thread::Get` no longer finds a
    /// thread once `thread_exit` has made it invisible.
    #[must_use]
    pub fn thread(&self, id: ThreadId) -> Option<&Thread> {
        self.threads.get(&id).filter(|thread| !thread.ended())
    }

    /// The live thread with `id`, to change it ([`Teams::thread`]).
    pub fn thread_mut(&mut self, id: ThreadId) -> Option<&mut Thread> {
        self.threads.get_mut(&id).filter(|thread| !thread.ended())
    }

    /// The record of thread `id` if the thread has ended but is still
    /// filed (its exit was not reported yet), for the caller to remove.
    #[must_use]
    pub fn ended_thread(&self, id: ThreadId) -> Option<&Thread> {
        self.threads.get(&id).filter(|thread| thread.ended())
    }

    /// Removes thread `id`, live or ended. Returns how many threads its
    /// team has left, or `None` if the thread was not registered.
    pub fn remove_thread(&mut self, id: ThreadId) -> Option<usize> {
        let thread = self.threads.remove(&id)?;
        thread.events.remove();
        let team = self.teams.get_mut(&thread.team)?;
        team.threads.remove(&id);
        Some(team.threads.len())
    }

    /// How many of team `team`'s threads have not ended (0 for no such
    /// team): the kernel takes a thread out of its team's count
    /// (`thread.cpp:remove_thread_from_team`) before it becomes invisible.
    #[must_use]
    pub fn live_thread_count(&self, team: TeamId) -> usize {
        self.teams.get(&team).map_or(0, |team| {
            team.threads
                .iter()
                .filter(|id| self.threads.get(id).is_some_and(|t| !t.ended()))
                .count()
        })
    }

    /// The number of teams.
    #[must_use]
    pub fn team_count(&self) -> usize {
        self.teams.len()
    }
}
