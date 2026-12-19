use std::{sync::PoisonError, time::Instant};

use crate::{
    Status, Timeout, Workers,
    port::truncate_name,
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

#[derive(Debug)]
struct State {
    team: i32,
    name: Vec<u8>,
    count: i32,
    waiting: i32,
    deleted: bool,
}

/// A counting semaphore.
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
                waiting: 0,
                deleted: false,
            }),
            released: Condvar::new(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes `count` units (`acquire_sem_etc`), waiting up to `timeout` for
    /// them.
    ///
    /// # Errors
    ///
    /// `B_WOULD_BLOCK` (no wait) or `B_TIMED_OUT` when the units do not come;
    /// `B_BAD_SEM_ID` when the semaphore is deleted; `B_BAD_VALUE` for a count
    /// below 1.
    pub fn acquire(&self, count: i32, timeout: Timeout, workers: &Workers) -> Result<(), Status> {
        if count < 1 {
            return Err(Status::BAD_VALUE);
        }
        let mut state = self.lock();
        if state.deleted {
            return Err(Status::BAD_SEM_ID);
        }
        if state.count >= count {
            state.count -= count;
            return Ok(());
        }
        if timeout == Timeout::Immediate {
            return Err(Status::WOULD_BLOCK);
        }

        let deadline = timeout.deadline();
        loop {
            let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
            if left.is_some_and(|left| left.is_zero()) {
                return Err(Status::TIMED_OUT);
            }
            // One wait with the worker slot given back, and the lock released
            // before the slot is taken again (see `Port::wait`); then the
            // state is locked anew and checked again.
            state.waiting += 1;
            let released = &self.released;
            workers.blocking(move || {
                // The guard is dropped either way, poisoned or not.
                match left {
                    None => drop(released.wait(state)),
                    Some(left) => drop(released.wait_timeout(state, left)),
                }
            });
            state = self.lock();
            state.waiting -= 1;

            if state.deleted {
                return Err(Status::BAD_SEM_ID);
            }
            if state.count >= count {
                state.count -= count;
                return Ok(());
            }
        }
    }

    /// Gives back `count` units (`release_sem_etc`) and wakes every waiter;
    /// whichever can take its units first does (as the C++ server does).
    ///
    /// # Errors
    ///
    /// `B_BAD_SEM_ID` when deleted; `B_BAD_VALUE` for a count below 1 or one
    /// that would overflow.
    pub fn release(&self, count: i32) -> Result<(), Status> {
        if count < 1 {
            return Err(Status::BAD_VALUE);
        }
        let mut state = self.lock();
        if state.deleted {
            return Err(Status::BAD_SEM_ID);
        }
        state.count = state.count.checked_add(count).ok_or(Status::BAD_VALUE)?;
        self.released.notify_all();
        Ok(())
    }

    /// The count (`get_sem_count`). Like the C++ server, never negative: it
    /// does not report waiting threads as a negative count
    /// (ARCHITECTURE.md §15).
    #[must_use]
    pub fn count(&self) -> i32 {
        self.lock().count
    }

    /// How many threads are waiting.
    #[must_use]
    pub fn waiting(&self) -> i32 {
        self.lock().waiting
    }

    /// Marks the semaphore deleted (`delete_sem`) and wakes every waiter;
    /// they fail with `B_BAD_SEM_ID`.
    pub fn delete(&self) {
        self.lock().deleted = true;
        self.released.notify_all();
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
