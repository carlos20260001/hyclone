use std::{
    collections::VecDeque,
    sync::{Arc, PoisonError},
    time::Instant,
};

use crate::{
    Status, Timeout,
    interrupt::{Wait, Wake},
    port::truncate_name,
    select::{EVENT_ACQUIRE_SEMAPHORE, EVENT_INVALID, Selection, Selectors},
    sync::{Condvar, Mutex, MutexGuard},
};

/// What `get_sem_info` reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemaphoreInfo {
    /// The owning team.
    pub team: i32,
    /// The semaphore's name (bytes, at most 31; see [`crate::Port::new`]).
    pub name: Vec<u8>,
    /// Its count.
    pub count: i32,
}

/// One thread waiting in [`Semaphore::acquire`] (the system's
/// `queued_thread`).
#[derive(Debug, Clone, Copy)]
struct Waiter {
    ticket: u64,
    count: i32,
}

#[derive(Debug)]
struct State {
    team: i32,
    name: Vec<u8>,
    /// The system's `u.used.count`: the free units less what the queued
    /// waiters asked for, so negative while anyone waits.
    count: i32,
    /// The system's `u.used.net_count`: the free units, not counting
    /// units already handed to woken waiters.
    net_count: i32,
    /// Waiters in arrival order; the head is served first.
    queue: VecDeque<Waiter>,
    /// Waiters handed their units (or a status) and not yet returned.
    woken: Vec<(u64, Result<(), Status>)>,
    next_ticket: u64,
    deleted: bool,
    /// The `wait_for_objects` calls watching it (`u.used.select_infos`).
    selectors: Selectors,
}

impl State {
    /// Hands the head waiter its units with `status` and takes it out of
    /// the queue.
    fn wake_head(&mut self, status: Result<(), Status>) {
        if let Some(head) = self.queue.pop_front() {
            self.woken.push((head.ticket, status));
        }
    }

    /// Takes waiter `ticket` out of the queue after its wait failed, gives
    /// its units back, and serves the waiters behind it that can now be
    /// served, in order (`sem.cpp:remove_thread_from_sem`).
    fn remove_waiter(&mut self, ticket: u64) {
        let Some(at) = self.queue.iter().position(|w| w.ticket == ticket) else {
            return;
        };
        let Some(waiter) = self.queue.remove(at) else {
            return;
        };
        // Its units were taken off `count` when it queued.
        self.count = self.count.saturating_add(waiter.count);
        while let Some(&head) = self.queue.front() {
            if head.count > self.net_count {
                break;
            }
            self.net_count -= head.count;
            self.wake_head(Ok(()));
        }
        // `remove_thread_from_sem`: acquirable now.
        if self.count > 0 {
            self.selectors.notify(EVENT_ACQUIRE_SEMAPHORE);
        }
    }
}

impl Wake for Semaphore {
    fn wake(&self) {
        let _state = self.lock();
        self.released.notify_all();
    }
}

/// A counting semaphore, as the system's `sem.cpp` keeps one: waiters
/// queue in order and are served in order (a waiter that wants more than
/// is free holds up the ones behind it), and the count goes below zero by
/// what the waiters ask for.
#[derive(Debug)]
pub struct Semaphore {
    state: Mutex<State>,
    released: Condvar,
}

impl Semaphore {
    /// A semaphore owned by `team` with `count` free units.
    ///
    /// # Errors
    ///
    /// `B_BAD_VALUE` for a negative count.
    pub fn new(team: i32, count: i32, name: impl AsRef<[u8]>) -> Result<Self, Status> {
        if count < 0 {
            return Err(Status::BAD_VALUE);
        }
        Ok(Self {
            state: Mutex::new(State {
                team,
                name: truncate_name(name.as_ref()),
                count,
                net_count: count,
                queue: VecDeque::new(),
                woken: Vec::new(),
                next_ticket: 0,
                deleted: false,
                selectors: Selectors::default(),
            }),
            released: Condvar::new(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes `count` units (`acquire_sem_etc`), waiting up to `timeout`
    /// for them, behind the waiters already queued
    /// (`sem.cpp:switch_sem_etc`). A wait that ends without the units
    /// gives its place up and lets the waiters behind it through
    /// (`remove_thread_from_sem`).
    ///
    /// # Errors
    ///
    /// `B_WOULD_BLOCK` (no wait) or `B_TIMED_OUT` when the units do not come;
    /// `B_BAD_SEM_ID` when the semaphore is deleted; `B_BAD_VALUE` for a count
    /// below 1, or one the count cannot take; a status
    /// [`Semaphore::release`] hands out with `B_RELEASE_ALL`;
    /// `B_INTERRUPTED` when `wait` is interrupted before the units come
    /// (`sem.cpp:switch_sem_etc`: the thread's wait is interruptible, and a
    /// thread already handed its units keeps them).
    pub fn acquire<'w>(
        self: &Arc<Self>,
        count: i32,
        timeout: Timeout,
        wait: impl Into<Wait<'w>>,
    ) -> Result<(), Status> {
        let wait = wait.into();
        let workers = wait.workers();
        if count < 1 {
            return Err(Status::BAD_VALUE);
        }
        let mut state = self.lock();
        if state.deleted {
            return Err(Status::BAD_SEM_ID);
        }
        let left_over = state.count.checked_sub(count).ok_or(Status::BAD_VALUE)?;
        if left_over >= 0 {
            state.count = left_over;
            state.net_count -= count;
            return Ok(());
        }
        let deadline = timeout.deadline();
        if timeout == Timeout::Immediate {
            return Err(Status::WOULD_BLOCK);
        }
        if deadline.is_some_and(|d| d <= Instant::now()) {
            return Err(Status::TIMED_OUT);
        }
        // A signal that came before the wait ends it at once
        // (`thread.cpp:thread_block` with a signal pending).
        let _watch = wait.watch(Arc::clone(self) as Arc<dyn Wake>);
        if wait.interrupted() {
            return Err(Status::INTERRUPTED);
        }

        state.count = left_over;
        let ticket = state.next_ticket;
        state.next_ticket = state.next_ticket.wrapping_add(1);
        state.queue.push_back(Waiter { ticket, count });
        loop {
            let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
            if !left.is_some_and(|left| left.is_zero()) {
                // One wait with the worker slot given back, and the lock
                // released before the slot is taken again (see
                // `Port::wait`); then the state is locked anew and
                // checked again.
                let released = &self.released;
                workers.blocking(move || {
                    // The guard is dropped either way, poisoned or not.
                    match left {
                        None => drop(released.wait(state)),
                        Some(left) => drop(released.wait_timeout(state, left)),
                    }
                });
                state = self.lock();
            }

            if let Some(at) = state.woken.iter().position(|(t, _)| *t == ticket) {
                return state.woken.swap_remove(at).1;
            }
            if state.deleted {
                return Err(Status::BAD_SEM_ID);
            }
            // An interrupted waiter gives its place up as one that timed
            // out (`remove_thread_from_sem`).
            let interrupted = wait.interrupted();
            if interrupted || deadline.is_some_and(|d| d <= Instant::now()) {
                state.remove_waiter(ticket);
                self.released.notify_all();
                return Err(if interrupted {
                    Status::INTERRUPTED
                } else {
                    Status::TIMED_OUT
                });
            }
        }
    }

    /// Gives back `count` units (`release_sem_etc`), serving the waiters
    /// in order exactly as the system's `sem.cpp:release_sem_etc` does: the
    /// head is woken when the free units plus those still to release cover
    /// it, a head that wants more holds up the rest, and only this call's
    /// units wake anyone.
    ///
    /// With `release_all` (`B_RELEASE_ALL`), exactly what the waiters ask
    /// for is released and every one of them is woken; a negative `count`
    /// is then the status they get. With `if_waiting_only`
    /// (`B_RELEASE_IF_WAITING_ONLY`), units nobody waits for are dropped.
    ///
    /// # Errors
    ///
    /// `B_BAD_SEM_ID` when deleted; `B_BAD_VALUE` for a count below 1
    /// (without `release_all`) or one that would overflow.
    pub fn release_etc(
        &self,
        count: i32,
        release_all: bool,
        if_waiting_only: bool,
    ) -> Result<(), Status> {
        if count <= 0 && !release_all {
            return Err(Status::BAD_VALUE);
        }
        let mut state = self.lock();
        if state.deleted {
            return Err(Status::BAD_SEM_ID);
        }
        let mut status = Ok(());
        let mut count = count;
        let mut if_waiting_only = if_waiting_only;
        if release_all {
            if count < 0 {
                status = Err(Status::new(count).unwrap_or(Status::BAD_VALUE));
            }
            // What the waiters ask for: count is net_count less it.
            count = state
                .net_count
                .checked_sub(state.count)
                .ok_or(Status::BAD_VALUE)?;
            if count == 0 {
                return Ok(());
            }
            if_waiting_only = true;
        }
        if state.count.checked_add(count).is_none() || state.net_count.checked_add(count).is_none()
        {
            return Err(Status::BAD_VALUE);
        }

        let waiting = state.queue.len();
        while count > 0 {
            let Some(&head) = state.queue.front() else {
                if !if_waiting_only {
                    state.count += count;
                    state.net_count += count;
                }
                break;
            };
            if head.count > state.net_count.saturating_add(count) {
                state.count += count;
                state.net_count += count;
                break;
            }
            let delta = count.min(head.count);
            state.count += delta;
            state.net_count += delta - head.count;
            count -= delta;
            state.wake_head(status);
        }
        // As the system's loop: only the units of this call are handed
        // out. When they are used up, free units left over (a release of 2
        // to a waiter for 2 with 1 unit free, a waiter for 1 behind it)
        // wake nobody until a later release.
        if state.queue.len() != waiting {
            self.released.notify_all();
        }
        // `release_sem_etc`: acquirable now.
        if state.count > 0 {
            state.selectors.notify(EVENT_ACQUIRE_SEMAPHORE);
        }
        Ok(())
    }

    /// Gives back `count` units (`release_sem`): [`Semaphore::release_etc`]
    /// without flags.
    ///
    /// # Errors
    ///
    /// As for [`Semaphore::release_etc`].
    pub fn release(&self, count: i32) -> Result<(), Status> {
        self.release_etc(count, false, false)
    }

    /// The count (`get_sem_count`): the free units, or, while threads
    /// wait, minus the units they wait for (`sem.cpp:get_sem_count`
    /// reports `u.used.count`).
    #[must_use]
    pub fn count(&self) -> i32 {
        self.lock().count
    }

    /// How many threads are waiting.
    #[must_use]
    pub fn waiting(&self) -> i32 {
        i32::try_from(self.lock().queue.len()).unwrap_or(i32::MAX)
    }

    /// Marks the semaphore deleted (`delete_sem`) and wakes every waiter;
    /// they fail with `B_BAD_SEM_ID`.
    pub fn delete(&self) {
        let mut state = self.lock();
        state.deleted = true;
        // A waiter already handed its units keeps them (`woken`).
        state.queue.clear();
        // `uninit_sem`.
        state.selectors.notify_and_clear(EVENT_INVALID);
        drop(state);
        self.released.notify_all();
    }

    /// Files entry `index` of `selection` (`sem.cpp:select_sem`), which
    /// learns at once if the semaphore can be acquired, and later when it
    /// can be again, or goes.
    ///
    /// # Errors
    ///
    /// `B_BAD_SEM_ID` when deleted.
    pub fn select(&self, selection: &Arc<Selection>, index: usize) -> Result<(), Status> {
        let mut state = self.lock();
        if state.deleted {
            return Err(Status::BAD_SEM_ID);
        }
        let now = if state.count > 0 {
            EVENT_ACQUIRE_SEMAPHORE
        } else {
            0
        };
        state.selectors.add(selection, index, now);
        Ok(())
    }

    /// Takes `selection` out (`deselect_sem`).
    pub fn deselect(&self, selection: &Arc<Selection>) {
        self.lock().selectors.remove(selection);
    }

    /// The owning team.
    #[must_use]
    pub fn owner(&self) -> i32 {
        self.lock().team
    }

    /// Gives the semaphore to `team` (the debugger, for a team's debugger
    /// write lock: `register_nub`), so it goes with that team.
    pub fn set_owner(&self, team: i32) {
        self.lock().team = team;
    }

    /// The semaphore's state, for `get_sem_info`.
    #[must_use]
    pub fn info(&self) -> SemaphoreInfo {
        let state = self.lock();
        SemaphoreInfo {
            team: state.team,
            name: state.name.clone(),
            count: state.count,
        }
    }
}
