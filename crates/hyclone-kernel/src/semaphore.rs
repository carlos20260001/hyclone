use std::{
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    time::Instant,
};

use haiku_abi::{B_BAD_SEM_ID, B_BAD_VALUE, B_TIMED_OUT, B_WOULD_BLOCK};

use crate::{Status, Timeout, Workers, port::truncate_name};

/// What `get_sem_info` reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemaphoreInfo {
    /// The owning team.
    pub team: i32,
    /// The semaphore's name.
    pub name: String,
    /// Its count.
    pub count: i32,
}

#[derive(Debug)]
struct State {
    team: i32,
    name: String,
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
    pub fn new(team: i32, count: i32, name: &str) -> Result<Self, Status> {
        if count < 0 {
            return Err(B_BAD_VALUE);
        }
        Ok(Self {
            state: Mutex::new(State {
                team,
                name: truncate_name(name),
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
            return Err(B_BAD_VALUE);
        }
        let mut state = self.lock();
        if state.deleted {
            return Err(B_BAD_SEM_ID);
        }
        if state.count >= count {
            state.count -= count;
            return Ok(());
        }
        if timeout == Timeout::Immediate {
            return Err(B_WOULD_BLOCK);
        }

        let deadline = timeout.deadline();
        state.waiting += 1;
        let mut state = workers.blocking(|| {
            while state.count < count && !state.deleted {
                match deadline {
                    None => {
                        state = self
                            .released
                            .wait(state)
                            .unwrap_or_else(PoisonError::into_inner)
                    }
                    Some(deadline) => {
                        let left = deadline.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            break;
                        }
                        state = self
                            .released
                            .wait_timeout(state, left)
                            .unwrap_or_else(PoisonError::into_inner)
                            .0;
                    }
                }
            }
            state
        });
        state.waiting -= 1;

        if state.deleted {
            return Err(B_BAD_SEM_ID);
        }
        if state.count < count {
            return Err(B_TIMED_OUT);
        }
        state.count -= count;
        Ok(())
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
            return Err(B_BAD_VALUE);
        }
        let mut state = self.lock();
        if state.deleted {
            return Err(B_BAD_SEM_ID);
        }
        state.count = state.count.checked_add(count).ok_or(B_BAD_VALUE)?;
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
