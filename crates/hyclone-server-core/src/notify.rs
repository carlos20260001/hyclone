//! Team, thread and system notifications (R2f, `server_notifications.cpp`,
//! `server_notificationimpl.cpp`, `server_systemnotification.cpp`):
//! `start_watching_system` and `stop_watching_system`, and the events the
//! server announces as teams and threads come and go.
//!
//! # How an event travels
//!
//! A team or thread event (a team created, removed or replaced by `exec`; a
//! thread created, removed or renamed) is collected where it happens, often
//! under the teams lock, as an [`Event`] in a [`Notices`]. Dropping the
//! `Notices`, which callers do once their locks are released, delivers
//! them: each event is matched against the system listeners (by its team
//! and by `-1`, any team) and the `B_SYSTEM_OBJECT_UPDATE` message goes to
//! the messaging service's queue for its targets (`messaging`). So no
//! notification is delivered while a registry lock is held, and none waits.
//!
//! # Locks
//!
//! The listeners (`Notify::system`) are a leaf: taken under the teams lock
//! (a team's listeners go with it) or alone, never with another lock
//! inside. Delivery takes the listeners' lock to copy the targets out,
//! releases it, then pushes onto the messaging queue.
//!
//! # Where this differs from the C++ server
//!
//! Each is deliberate and listed in ARCHITECTURE.md §23:
//!
//! - Each event is announced once. The C++ `NotifyLocked` walks its
//!   listeners twice, so every system notification was sent twice.
//! - A thread event names the thread as the thread and its team as the
//!   team. The C++ `ThreadNotificationService::Notify(eventCode, thread)`
//!   passes them swapped, so a thread event reached the listeners of a
//!   team whose id is the thread's, and named the team as the thread.
//! - A team has at most [`MAX_LISTENERS`] system listeners
//!   (`B_NO_MEMORY` beyond); the C++ server has no bound.
//! - Only the team that started a listener can stop it (else
//!   `B_ENTRY_NOT_FOUND`); in the C++ server any team that names its port
//!   and token can. Two teams naming the same port, token and object have
//!   a listener each; a message still goes to a target once.
//! - A listener keeps the port it named as that port's identity, not only
//!   its id. `system_info.cpp:SystemNotificationService::StartListening`
//!   accepts any port id that is not negative, so a listener may name a
//!   port that does not exist; the kernel then queues its notifications
//!   for an id nobody owns, and the registrar drops them. Here they are
//!   dropped before they are queued, and stay dropped if a port with that
//!   id is created later (by any team): a team's notifications never reach
//!   a port that did not exist when it asked. A listener on a deleted port
//!   hears nothing either, as in the kernel (the write fails there).

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
};

use hyclone_kernel::{Message, Port, Semaphore, Status, Timeout, Workers};

use crate::{kmessage::KMessage, messaging::Messaging, server::Server};

/// The most system listeners one team may have.
pub(crate) const MAX_LISTENERS: usize = 4096;

/// `B_SYSTEM_OBJECT_UPDATE`, the code of a system notification.
const SYSTEM_OBJECT_UPDATE: u32 = u32::from_be_bytes(*b"SOUP");

/// `B_WATCH_SYSTEM_TEAM_CREATION`.
pub(crate) const WATCH_TEAM_CREATION: u32 = 0x01;
/// `B_WATCH_SYSTEM_TEAM_DELETION`.
pub(crate) const WATCH_TEAM_DELETION: u32 = 0x02;
/// `B_WATCH_SYSTEM_THREAD_CREATION`.
pub(crate) const WATCH_THREAD_CREATION: u32 = 0x04;
/// `B_WATCH_SYSTEM_THREAD_DELETION`.
pub(crate) const WATCH_THREAD_DELETION: u32 = 0x08;
/// `B_WATCH_SYSTEM_THREAD_PROPERTIES`.
pub(crate) const WATCH_THREAD_PROPERTIES: u32 = 0x10;
/// `B_WATCH_SYSTEM_ALL`.
const WATCH_ALL: u32 = 0x1f;

/// What happened to a team (the C++ `TEAM_ADDED`, `TEAM_REMOVED`,
/// `TEAM_EXEC`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TeamEvent {
    /// Created (a new process connected, or a fork child was filed).
    Added,
    /// Gone.
    Removed,
    /// Its image was replaced by `exec`.
    Exec,
}

/// What happened to a thread (`THREAD_ADDED`, `THREAD_REMOVED`,
/// `THREAD_NAME_CHANGED`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ThreadEvent {
    /// Created.
    Added,
    /// Gone.
    Removed,
    /// Renamed.
    Renamed,
}

/// Something to announce once the locks are released.
#[derive(Debug)]
pub(crate) enum Event {
    /// A team event.
    Team(TeamEvent, i32),
    /// A thread event: the thread and its team.
    Thread(ThreadEvent, i32, i32),
    /// A message for a team's debugger (R2f, `debug`): written to its port
    /// without waiting, under its write lock if that can be taken at once.
    Debugger {
        /// The debugger's port.
        port: Arc<Port>,
        /// The debugged team's debugger write lock, if it has one.
        lock: Option<Arc<Semaphore>>,
        /// The message.
        message: Message,
    },
}

impl Event {
    /// The system notification for this event: its opcode, the object it
    /// names (`"team"` or `"thread"`), the team whose listeners hear it,
    /// and the watch flags that select them (the translation of
    /// `SystemNotificationService::EventOccurred`).
    fn system(&self) -> Option<(i32, &'static [u8], i32, i32, u32)> {
        Some(match *self {
            Self::Team(TeamEvent::Added, team) => (0, b"team", team, team, WATCH_TEAM_CREATION),
            Self::Team(TeamEvent::Removed, team) => (1, b"team", team, team, WATCH_TEAM_DELETION),
            Self::Team(TeamEvent::Exec, team) => (
                2,
                b"team",
                team,
                team,
                WATCH_TEAM_CREATION | WATCH_TEAM_DELETION,
            ),
            Self::Thread(ThreadEvent::Added, thread, team) => {
                (3, b"thread", thread, team, WATCH_THREAD_CREATION)
            }
            Self::Thread(ThreadEvent::Removed, thread, team) => {
                (4, b"thread", thread, team, WATCH_THREAD_DELETION)
            }
            Self::Thread(ThreadEvent::Renamed, thread, team) => {
                (5, b"thread", thread, team, WATCH_THREAD_PROPERTIES)
            }
            Self::Debugger { .. } => return None,
        })
    }
}

/// One system listener.
#[derive(Debug, Clone)]
struct Listener {
    port: i32,
    token: i32,
    flags: u32,
    /// The team that started it.
    team: i32,
    /// The port `port` named when it was started: `None` when none did
    /// (its notifications are dropped), else the port itself, so a later
    /// port that is given the same id does not hear it.
    target: Option<Weak<Port>>,
}

impl Listener {
    /// Whether the port it named still exists.
    fn reaches_its_port(&self) -> bool {
        self.target
            .as_ref()
            .is_some_and(|port| port.strong_count() > 0)
    }
}

/// The system listeners, by the object they watch (a team id, or -1 for
/// every team).
#[derive(Debug, Default)]
pub(crate) struct SystemListeners {
    by_object: HashMap<i32, Vec<Listener>>,
    per_team: HashMap<i32, usize>,
}

impl SystemListeners {
    /// `StartListening`: adds `flags` to `team`'s listener for `object`,
    /// `port` and `token`, or makes one. `target` is the port with id
    /// `port` now, if there is one; an existing listener takes it too.
    fn start(
        &mut self,
        team: i32,
        object: i32,
        flags: u32,
        (port, token): (i32, i32),
        target: Option<&Arc<Port>>,
    ) -> Result<(), Status> {
        let target = target.map(Arc::downgrade);
        let list = self.by_object.entry(object).or_default();
        if let Some(listener) = list
            .iter_mut()
            .find(|l| l.port == port && l.token == token && l.team == team)
        {
            listener.flags |= flags;
            listener.target = target;
            return Ok(());
        }
        let count = self.per_team.entry(team).or_default();
        if *count >= MAX_LISTENERS {
            if list.is_empty() {
                self.by_object.remove(&object);
            }
            return Err(Status::NO_MEMORY);
        }
        *count += 1;
        list.push(Listener {
            port,
            token,
            flags,
            team,
            target,
        });
        Ok(())
    }

    /// `StopListening`: clears `flags` from `team`'s listener, which goes
    /// once it has none.
    fn stop(
        &mut self,
        team: i32,
        object: i32,
        flags: u32,
        (port, token): (i32, i32),
    ) -> Result<(), Status> {
        let list = self
            .by_object
            .get_mut(&object)
            .ok_or(Status::from_code(haiku_abi::B_ENTRY_NOT_FOUND))?;
        let index = list
            .iter()
            .position(|l| l.port == port && l.token == token && l.team == team)
            .ok_or(Status::from_code(haiku_abi::B_ENTRY_NOT_FOUND))?;
        let listener = list.get_mut(index).ok_or(Status::BAD_VALUE)?;
        listener.flags &= !flags;
        if listener.flags == 0 {
            list.remove(index);
            if list.is_empty() {
                self.by_object.remove(&object);
            }
            self.forget_one(team);
        }
        Ok(())
    }

    fn forget_one(&mut self, team: i32) {
        if let Some(count) = self.per_team.get_mut(&team) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.per_team.remove(&team);
            }
        }
    }

    /// Removes every listener `team` started (it is gone).
    pub(crate) fn remove_team(&mut self, team: i32) {
        if self.per_team.remove(&team).is_none() {
            return;
        }
        self.by_object.retain(|_, list| {
            list.retain(|l| l.team != team);
            !list.is_empty()
        });
    }

    /// The targets for an event of `team` selected by `flags`: the
    /// listeners of the team and of every team (-1) whose port still
    /// exists, each target once.
    fn targets(&self, team: i32, flags: u32) -> Vec<(i32, i32)> {
        let mut targets = Vec::new();
        for object in [team, -1] {
            for listener in self.by_object.get(&object).into_iter().flatten() {
                let target = (listener.port, listener.token);
                if listener.flags & flags != 0
                    && listener.reaches_its_port()
                    && !targets.contains(&target)
                {
                    targets.push(target);
                }
            }
        }
        targets
    }

    /// Whether no listener is left (for the fuzz driver's checks).
    #[cfg(any(test, fuzzing))]
    pub(crate) fn is_empty(&self) -> bool {
        self.by_object.is_empty() && self.per_team.is_empty()
    }
}

/// What delivering a notification needs: the listeners and the messaging
/// service. Shared, so a [`Notices`] can deliver after its creator's locks
/// are gone.
#[derive(Debug, Default)]
pub(crate) struct Notify {
    pub(crate) messaging: Messaging,
    system: Mutex<SystemListeners>,
}

impl Notify {
    pub(crate) fn system(&self) -> MutexGuard<'_, SystemListeners> {
        self.system.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Delivers `event` (no lock may be held by the caller but leaves).
    fn deliver(&self, event: Event) {
        if let Event::Debugger {
            port,
            lock,
            message,
        } = event
        {
            deliver_to_debugger(&port, lock.as_ref(), message);
            return;
        }
        let Some((opcode, kind, object, team, flags)) = event.system() else {
            return;
        };
        let targets = self.system().targets(team, flags);
        if targets.is_empty() {
            return;
        }
        let mut message = KMessage::new(SYSTEM_OBJECT_UPDATE);
        message.add_i32(b"opcode", opcode);
        message.add_i32(kind, object);
        self.messaging.send(message.bytes(), &targets);
    }
}

/// Writes `message` to a debugger's `port` without waiting: under the
/// debugged team's write lock if it can be taken at once (the C++ server
/// waits for it, and for room in the port, for ever), else without it (a
/// message is written whole either way). A full or deleted port loses the
/// message.
fn deliver_to_debugger(port: &Arc<Port>, lock: Option<&Arc<Semaphore>>, message: Message) {
    let workers = Workers::new(1);
    let locked = lock.is_some_and(|lock| lock.acquire(1, Timeout::Immediate, &workers).is_ok());
    let _ = port.write(message, Timeout::Immediate, &workers);
    if locked && let Some(lock) = lock {
        let _ = lock.release(1);
    }
}

/// Events collected under locks, delivered when dropped (after the locks
/// are released, as every caller drops it).
#[derive(Debug)]
pub(crate) struct Notices {
    notify: Arc<Notify>,
    events: Vec<Event>,
}

impl Notices {
    /// No events yet.
    pub(crate) fn new(server: &Server) -> Self {
        Self {
            notify: Arc::clone(&server.notify),
            events: Vec::new(),
        }
    }

    /// Adds `event`.
    pub(crate) fn push(&mut self, event: Event) {
        self.events.push(event);
    }

    /// Takes `other`'s events, after this one's.
    pub(crate) fn absorb(&mut self, mut other: Notices) {
        self.events.append(&mut other.events);
    }
}

impl Drop for Notices {
    fn drop(&mut self) {
        for event in self.events.drain(..) {
            self.notify.deliver(event);
        }
    }
}

/// Announces `event` now; the caller holds no lock.
pub(crate) fn announce(server: &Server, event: Event) {
    let mut notices = Notices::new(server);
    notices.push(event);
}

/// `start_watching_system(object, flags, port, token)`, as
/// `system_info.cpp:SystemNotificationService::StartListening`: only a
/// negative port id is refused, so a port that does not exist is B_OK (its
/// notifications are dropped, see the module's notes).
pub(crate) fn start_watching(
    server: &Server,
    pid: i32,
    object: i32,
    flags: u32,
    (port, token): (i32, i32),
) -> Result<(), Status> {
    if (object < 0 && object != -1) || port < 0 {
        return Err(Status::BAD_VALUE);
    }
    if flags & WATCH_ALL == 0 || flags & !WATCH_ALL != 0 {
        return Err(Status::BAD_VALUE);
    }
    // Taken before the teams lock, which is not held with the objects'.
    let target = server.objects().port(port);
    // Under the teams lock: a team being removed takes its listeners with
    // it, so none is added after.
    let teams = server.teams();
    if teams.team(hyclone_kernel::TeamId(pid)).is_none() {
        return Err(Status::BAD_VALUE);
    }
    server
        .notify
        .system()
        .start(pid, object, flags, (port, token), target.as_ref())
}

/// `stop_watching_system(object, flags, port, token)`.
pub(crate) fn stop_watching(
    server: &Server,
    pid: i32,
    object: i32,
    flags: u32,
    (port, token): (i32, i32),
) -> Result<(), Status> {
    server
        .notify
        .system()
        .stop(pid, object, flags, (port, token))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use hyclone_kernel::{Port, Status};

    use super::{
        Event, MAX_LISTENERS, SystemListeners, TeamEvent, ThreadEvent, WATCH_TEAM_CREATION,
        WATCH_TEAM_DELETION, WATCH_THREAD_CREATION,
    };

    /// A port that exists while the test holds it (the listeners' ids are
    /// the tests' own; the port is what they reach).
    fn live_port() -> Arc<Port> {
        Arc::new(Port::new(1, 1, "p").unwrap())
    }

    #[test]
    fn listeners_are_matched_by_team_and_flags() {
        let port = live_port();
        let mut listeners = SystemListeners::default();
        listeners
            .start(1, 5, WATCH_TEAM_CREATION, (10, 0), Some(&port))
            .unwrap();
        listeners
            .start(1, -1, WATCH_TEAM_DELETION, (11, 0), Some(&port))
            .unwrap();
        listeners
            .start(2, -1, WATCH_TEAM_DELETION, (11, 0), Some(&port))
            .unwrap();
        listeners
            .start(1, 5, WATCH_TEAM_DELETION, (10, 0), Some(&port))
            .unwrap();
        // Team 5's deletion: its own listener and the -1 one, once each.
        assert_eq!(
            listeners.targets(5, WATCH_TEAM_DELETION),
            [(10, 0), (11, 0)]
        );
        assert_eq!(listeners.targets(6, WATCH_TEAM_CREATION), []);
        // Only the team that started a listener stops it.
        let not_found = Status::from_code(haiku_abi::B_ENTRY_NOT_FOUND);
        assert_eq!(
            listeners.stop(2, 5, WATCH_TEAM_CREATION, (10, 0)),
            Err(not_found)
        );
        listeners.stop(1, 5, WATCH_TEAM_CREATION, (10, 0)).unwrap();
        assert_eq!(listeners.targets(5, WATCH_TEAM_CREATION), []);
        assert_eq!(
            listeners.targets(5, WATCH_TEAM_DELETION),
            [(10, 0), (11, 0)]
        );
        listeners.remove_team(1);
        assert_eq!(listeners.targets(5, WATCH_TEAM_DELETION), [(11, 0)]);
        listeners.remove_team(2);
        assert!(listeners.is_empty());
    }

    #[test]
    fn a_team_has_a_bounded_number_of_listeners() {
        let port = live_port();
        let mut listeners = SystemListeners::default();
        for token in 0..MAX_LISTENERS {
            let token = i32::try_from(token).unwrap();
            listeners
                .start(3, -1, WATCH_TEAM_CREATION, (1, token), Some(&port))
                .unwrap();
        }
        assert_eq!(
            listeners.start(3, 7, WATCH_TEAM_CREATION, (1, 0), Some(&port)),
            Err(Status::NO_MEMORY)
        );
        // Others are not affected, and adding flags still works.
        listeners
            .start(4, 7, WATCH_TEAM_CREATION, (1, 0), Some(&port))
            .unwrap();
        listeners
            .start(3, -1, WATCH_TEAM_DELETION, (1, 0), Some(&port))
            .unwrap();
        listeners.remove_team(3);
        listeners.remove_team(4);
        assert!(listeners.is_empty());
    }

    #[test]
    fn thread_events_name_the_thread_and_reach_its_teams_listeners() {
        let event = Event::Thread(ThreadEvent::Added, 101, 100);
        assert_eq!(
            event.system(),
            Some((3, &b"thread"[..], 101, 100, WATCH_THREAD_CREATION))
        );
        assert_eq!(
            Event::Team(TeamEvent::Exec, 100).system().map(|s| s.4),
            Some(WATCH_TEAM_CREATION | WATCH_TEAM_DELETION)
        );
    }

    /// A server with teams `teams`, for the calls' tests.
    fn server(teams: &[i32]) -> crate::server::Server {
        let server = crate::server::Server::new(1);
        {
            let mut table = server.teams();
            for &team in teams {
                table.add_team(
                    hyclone_kernel::TeamId(team),
                    hyclone_kernel::GuestIds::default(),
                );
            }
        }
        server
    }

    fn add_port(server: &crate::server::Server, team: i32) -> i32 {
        let port = Arc::new(Port::new(team, 1, "p").unwrap());
        server.objects().add_port(port).unwrap()
    }

    /// `system_info.cpp:SystemNotificationService::StartListening` refuses
    /// only a negative port id; a port that does not exist is B_OK, and
    /// its notifications go nowhere, even to a port another team creates
    /// with that id later.
    #[test]
    fn a_listener_on_a_port_that_does_not_exist_reaches_no_later_port() {
        let (a, b) = (60, 61);
        let server = server(&[a, b]);
        let before = add_port(&server, a);
        let unknown = before + 1;
        assert!(server.objects().port(unknown).is_none());
        assert_eq!(
            super::start_watching(&server, a, -1, WATCH_TEAM_CREATION, (unknown, 1)),
            Ok(())
        );
        assert_eq!(
            super::start_watching(&server, a, -1, WATCH_TEAM_CREATION, (-1, 1)),
            Err(Status::BAD_VALUE)
        );
        assert_eq!(server.notify.system().targets(a, WATCH_TEAM_CREATION), []);
        // Team b's next port is given that id; it hears nothing of a's.
        assert_eq!(add_port(&server, b), unknown);
        assert_eq!(server.notify.system().targets(a, WATCH_TEAM_CREATION), []);
        assert_eq!(server.notify.system().targets(b, WATCH_TEAM_CREATION), []);
        // A listener on a port that exists is heard; once it is deleted,
        // not any more.
        assert_eq!(
            super::start_watching(&server, a, -1, WATCH_TEAM_CREATION, (before, 2)),
            Ok(())
        );
        assert_eq!(
            server.notify.system().targets(b, WATCH_TEAM_CREATION),
            [(before, 2)]
        );
        drop(server.objects().remove_port(before));
        assert_eq!(server.notify.system().targets(b, WATCH_TEAM_CREATION), []);
    }

    /// Listeners on ports that do not exist count against the team's
    /// bound: past [`MAX_LISTENERS`] the call is refused with B_NO_MEMORY,
    /// and every listener goes with its team.
    #[test]
    fn listeners_on_unknown_ports_are_bounded_and_go_with_their_team() {
        let (a, b) = (62, 63);
        let server = server(&[a, b]);
        for token in 0..MAX_LISTENERS {
            let token = i32::try_from(token).unwrap();
            assert_eq!(
                super::start_watching(&server, a, -1, WATCH_TEAM_CREATION, (999_999, token)),
                Ok(())
            );
        }
        assert_eq!(
            super::start_watching(&server, a, -1, WATCH_TEAM_CREATION, (999_998, 0)),
            Err(Status::NO_MEMORY)
        );
        // Another team is not affected.
        assert_eq!(
            super::start_watching(&server, b, -1, WATCH_TEAM_CREATION, (999_999, 0)),
            Ok(())
        );
        for team in [a, b] {
            let orphans = server.remove_team_locked(&mut server.teams(), team);
            drop(orphans);
        }
        assert!(server.notify.system().is_empty());
    }
}
