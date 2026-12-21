//! `wait_for_objects`: one wait on several objects at once, as the
//! system's `events/wait_for_objects.cpp:common_wait_for_objects` keeps it
//! (ARCHITECTURE.md §25).
//!
//! A [`Selection`] is the kernel's `select_sync`: one entry per object the
//! caller named, with the events it selected and the events that happened.
//! Each object ([`crate::Semaphore`], [`crate::Port`],
//! [`crate::ThreadEvents`]) keeps the selections that watch it, as the
//! kernel's objects keep `select_infos`: `select` files one and reports at
//! once what is true already, every change of the object reports to them,
//! and `deselect` takes it out again. Events are collected, not sampled:
//! an event that came and went while the caller waited still counts, as
//! in the kernel.
//!
//! # Locks
//!
//! A selection's lock is a leaf, taken while an object's lock is held
//! (the object reports under its own lock), never the other way round. A
//! wait on a selection holds no object lock, gives its worker slot back,
//! and is interruptible ([`crate::Wait`]). The optional bell
//! ([`Selection::with_bell`]: the server's way of waking a wait that polls
//! host descriptors too) is rung with the selection's lock released.

use std::{
    fmt,
    sync::{Arc, PoisonError},
    time::Instant,
};

use crate::{
    Status, Timeout,
    interrupt::{Wait, Wake},
    sync::{Condvar, Mutex, MutexGuard},
};

/// `B_EVENT_READ`: a port (or descriptor) has something to read.
pub const EVENT_READ: u16 = 0x0001;
/// `B_EVENT_WRITE`: a port (or descriptor) has room to write.
pub const EVENT_WRITE: u16 = 0x0002;
/// `B_EVENT_ERROR`: a descriptor's error.
pub const EVENT_ERROR: u16 = 0x0004;
/// `B_EVENT_PRIORITY_READ`.
pub const EVENT_PRIORITY_READ: u16 = 0x0008;
/// `B_EVENT_PRIORITY_WRITE`.
pub const EVENT_PRIORITY_WRITE: u16 = 0x0010;
/// `B_EVENT_HIGH_PRIORITY_READ`.
pub const EVENT_HIGH_PRIORITY_READ: u16 = 0x0020;
/// `B_EVENT_HIGH_PRIORITY_WRITE`.
pub const EVENT_HIGH_PRIORITY_WRITE: u16 = 0x0040;
/// `B_EVENT_DISCONNECTED`: a descriptor's other end is gone.
pub const EVENT_DISCONNECTED: u16 = 0x0080;
/// `B_EVENT_ACQUIRE_SEMAPHORE`: a semaphore can be acquired.
pub const EVENT_ACQUIRE_SEMAPHORE: u16 = 0x0001;
/// `B_EVENT_INVALID`: the object is not, or no longer, valid.
pub const EVENT_INVALID: u16 = 0x1000;

/// The events every entry selects whether it asked or not
/// (`common_wait_for_objects`).
pub const ALWAYS_SELECTED: u16 = EVENT_INVALID | EVENT_ERROR | EVENT_DISCONNECTED;

#[derive(Debug, Default)]
struct SelectionState {
    /// What each entry selected.
    selected: Vec<u16>,
    /// What happened to each entry, of what it selected.
    happened: Vec<u16>,
}

impl SelectionState {
    fn any(&self) -> bool {
        self.happened.iter().any(|&events| events != 0)
    }
}

/// One `wait_for_objects` call's entries (the kernel's `select_sync`).
pub struct Selection {
    state: Mutex<SelectionState>,
    changed: Condvar,
    bell: Option<Box<dyn Fn() + Send + Sync>>,
}

impl fmt::Debug for Selection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Selection")
            .field("state", &*self.lock())
            .field("bell", &self.bell.is_some())
            .finish()
    }
}

impl Wake for Selection {
    fn wake(&self) {
        drop(self.lock());
        self.changed.notify_all();
        self.ring();
    }
}

impl Selection {
    /// A selection of `selected.len()` entries, each with the events it
    /// selects ([`ALWAYS_SELECTED`] is added).
    #[must_use]
    pub fn new(selected: &[u16]) -> Self {
        Self {
            state: Mutex::new(SelectionState {
                selected: selected.iter().map(|s| s | ALWAYS_SELECTED).collect(),
                happened: vec![0; selected.len()],
            }),
            changed: Condvar::new(),
            bell: None,
        }
    }

    /// The same selection, calling `bell` (with no lock of its own held)
    /// whenever an event is reported or the wait is interrupted.
    #[must_use]
    pub fn with_bell(mut self, bell: impl Fn() + Send + Sync + 'static) -> Self {
        self.bell = Some(Box::new(bell));
        self
    }

    fn lock(&self) -> MutexGuard<'_, SelectionState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ring(&self) {
        if let Some(bell) = &self.bell {
            bell();
        }
    }

    /// What entry `index` selected (0 for an index out of range).
    #[must_use]
    pub fn selected(&self, index: usize) -> u16 {
        self.lock().selected.get(index).copied().unwrap_or(0)
    }

    /// Reports `events` for entry `index` (`notify_select_events`): what it
    /// selected of them is kept, and a waiter wakes.
    pub fn notify(&self, index: usize, events: u16) {
        let woken = {
            let mut state = self.lock();
            let selected = state.selected.get(index).copied().unwrap_or(0);
            match state.happened.get_mut(index) {
                Some(happened) if events & selected != 0 => {
                    *happened |= events & selected;
                    true
                }
                _ => false,
            }
        };
        if woken {
            self.changed.notify_all();
            self.ring();
        }
    }

    /// Whether any entry has an event.
    #[must_use]
    pub fn any(&self) -> bool {
        self.lock().any()
    }

    /// The events each entry got.
    #[must_use]
    pub fn events(&self) -> Vec<u16> {
        self.lock().happened.clone()
    }

    /// Waits until an entry has an event (`acquire_sem_etc` of the sync's
    /// semaphore), with the worker slot given back.
    ///
    /// # Errors
    ///
    /// `B_WOULD_BLOCK` (no wait) or `B_TIMED_OUT` when nothing happens;
    /// `B_INTERRUPTED` when `how` is interrupted first.
    pub fn wait<'w>(
        self: &Arc<Self>,
        timeout: Timeout,
        how: impl Into<Wait<'w>>,
    ) -> Result<(), Status> {
        let how = how.into();
        let workers = how.workers();
        let _watch = how.watch(Arc::clone(self) as Arc<dyn Wake>);
        let deadline = timeout.deadline();
        let mut state = self.lock();
        loop {
            if state.any() {
                return Ok(());
            }
            if how.interrupted() {
                return Err(Status::INTERRUPTED);
            }
            if timeout == Timeout::Immediate {
                return Err(Status::WOULD_BLOCK);
            }
            let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
            if left.is_some_and(|left| left.is_zero()) {
                return Err(Status::TIMED_OUT);
            }
            let changed = &self.changed;
            workers.blocking(move || match left {
                None => drop(changed.wait(state)),
                Some(left) => drop(changed.wait_timeout(state, left)),
            });
            state = self.lock();
        }
    }
}

/// One selection watching an object, for entry `index`.
#[derive(Debug, Clone)]
pub(crate) struct Selector {
    selection: Arc<Selection>,
    index: usize,
}

/// The selections watching one object (an object's `select_infos`).
#[derive(Debug, Clone, Default)]
pub(crate) struct Selectors(Vec<Selector>);

impl Selectors {
    /// Files entry `index` of `selection`, and reports `now` (what is true
    /// already) to it.
    pub(crate) fn add(&mut self, selection: &Arc<Selection>, index: usize, now: u16) {
        self.0.push(Selector {
            selection: Arc::clone(selection),
            index,
        });
        if now != 0 {
            selection.notify(index, now);
        }
    }

    /// Takes every entry of `selection` out.
    pub(crate) fn remove(&mut self, selection: &Arc<Selection>) {
        self.0.retain(|s| !Arc::ptr_eq(&s.selection, selection));
    }

    /// Reports `events` to every selection.
    pub(crate) fn notify(&self, events: u16) {
        for selector in &self.0 {
            selector.selection.notify(selector.index, events);
        }
    }

    /// Reports `events` to every selection and forgets them all (an object
    /// that goes).
    pub(crate) fn notify_and_clear(&mut self, events: u16) {
        self.notify(events);
        self.0.clear();
    }

    /// Whether no selection watches.
    #[cfg(all(test, not(loom)))]
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use std::{sync::Arc, thread, time::Duration};

    use super::{
        EVENT_ACQUIRE_SEMAPHORE, EVENT_INVALID, EVENT_READ, EVENT_WRITE, Selection, Selectors,
    };
    use crate::{
        Calls, Interruptible, Interruption, Port, Semaphore, Status, Timeout, Wait, Workers,
    };

    fn message() -> crate::Message {
        crate::Message::default()
    }

    #[test]
    fn selectors_report_and_forget() {
        let selection = Arc::new(Selection::new(&[EVENT_READ, EVENT_WRITE]));
        let mut selectors = Selectors::default();
        selectors.add(&selection, 1, EVENT_WRITE | EVENT_READ);
        // Only what entry 1 selected (and the events always selected).
        assert_eq!(selection.events(), [0, EVENT_WRITE]);
        selectors.notify_and_clear(EVENT_INVALID);
        assert_eq!(selection.events(), [0, EVENT_WRITE | EVENT_INVALID]);
        assert!(selectors.is_empty());
        selectors.add(&selection, 0, 0);
        selectors.remove(&selection);
        assert!(selectors.is_empty());
    }

    #[test]
    fn objects_report_what_is_true_and_what_changes() {
        let workers = Workers::new(1);
        let sem = Arc::new(Semaphore::new(1, 0, "s").unwrap());
        let port = Arc::new(Port::new(1, 1, "p").unwrap());
        let selection = Arc::new(Selection::new(&[
            EVENT_ACQUIRE_SEMAPHORE,
            EVENT_READ,
            EVENT_WRITE,
        ]));
        sem.select(&selection, 0).unwrap();
        port.select(&selection, 1).unwrap();
        port.select(&selection, 2).unwrap();
        // `select_port`: room to write at once.
        assert_eq!(selection.events(), [0, 0, EVENT_WRITE]);
        sem.release(1).unwrap();
        port.write(message(), Timeout::Immediate, &workers).unwrap();
        assert_eq!(
            selection.events(),
            [EVENT_ACQUIRE_SEMAPHORE, EVENT_READ, EVENT_WRITE]
        );
        sem.deselect(&selection);
        port.deselect(&selection);
        sem.delete();
        // Taken out: the deletion is not reported.
        assert_eq!(selection.events()[0], EVENT_ACQUIRE_SEMAPHORE);
        // A closed port cannot be selected (`select_port`).
        port.close().unwrap();
        assert_eq!(port.select(&selection, 1), Err(Status::BAD_PORT_ID));
    }

    #[test]
    fn a_wait_ends_on_an_event_a_timeout_or_an_interruption() {
        let workers = Workers::new(1);
        let selection = Arc::new(Selection::new(&[EVENT_ACQUIRE_SEMAPHORE]));
        assert_eq!(
            selection.wait(Timeout::Immediate, &workers),
            Err(Status::WOULD_BLOCK)
        );
        assert_eq!(
            workers.run(|| selection.wait(Timeout::After(Duration::from_millis(10)), &workers)),
            Err(Status::TIMED_OUT)
        );
        let sem = Arc::new(Semaphore::new(1, 0, "s").unwrap());
        sem.select(&selection, 0).unwrap();
        let waiter = {
            let (selection, workers) = (Arc::clone(&selection), workers.clone());
            thread::spawn(move || workers.run(|| selection.wait(Timeout::Never, &workers)))
        };
        thread::sleep(Duration::from_millis(30));
        // One slot: the waiter gave it back.
        workers.run(|| sem.release(1)).unwrap();
        assert_eq!(waiter.join().unwrap(), Ok(()));
        sem.deselect(&selection);

        let calls = Arc::new(Calls::after(0));
        let empty = Arc::new(Selection::new(&[EVENT_READ]));
        let waiter = {
            let (empty, workers, calls) = (Arc::clone(&empty), workers.clone(), Arc::clone(&calls));
            thread::spawn(move || {
                let running = calls.begin();
                let how = Wait::new(&workers).interruptible(&calls, Interruptible::BySignal);
                let result = workers.run(|| empty.wait(Timeout::Never, how));
                drop(running);
                result
            })
        };
        thread::sleep(Duration::from_millis(30));
        workers.run(|| calls.interrupt(1, Interruption::Signal));
        assert_eq!(waiter.join().unwrap(), Err(Status::INTERRUPTED));
    }
}
