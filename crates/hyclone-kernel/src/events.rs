//! What a thread or a team can wait for in the server (R2c), ported from the
//! C++ server's `Thread` (`thread.cpp`: suspension, `block_thread`,
//! `send_data`/`receive_data`) and `Process` (`process.cpp`: the fork
//! unlock and the exec hand-off).
//!
//! Each [`ThreadEvents`] and [`TeamEvents`] has its own mutex, a leaf in the
//! server's lock order (teams → objects → an object's state): it is taken
//! inside the teams lock (to mark a thread or team gone) but never the other
//! way round. Every wait releases it, with the worker slot given back
//! ([`Workers::blocking`]), and ends when the thread or team is removed, so no
//! waiter is left behind by a dead team.

use std::{
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    time::Instant,
};

use crate::{Status, Timeout, Workers};

/// A message `send_data` left for a thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mail {
    /// The sending thread.
    pub sender: i32,
    /// The message code.
    pub code: i32,
    /// The message body.
    pub data: Vec<u8>,
}

#[derive(Debug, Default)]
struct ThreadState {
    /// The thread is no longer registered: every wait ends.
    gone: bool,
    /// `wait_for_resume` waits while this is set.
    suspended: bool,
    /// The thread is in `block_thread`.
    blocked: bool,
    /// The status `unblock_thread` gave.
    block_status: i32,
    /// The one message a thread can hold (`send_data`).
    mail: Option<Mail>,
}

/// One thread's waits: suspension, `block_thread` and its one-message
/// mailbox.
#[derive(Debug, Default)]
pub struct ThreadEvents {
    state: Mutex<ThreadState>,
    changed: Condvar,
}

/// Waits on `changed` until `done` holds, `gone(state)` holds, or the
/// deadline passes, with the worker slot given back. Returns the lock.
fn wait<'a, S>(
    mutex: &'a Mutex<S>,
    changed: &Condvar,
    mut state: MutexGuard<'a, S>,
    deadline: Option<Instant>,
    workers: &Workers,
    done: impl Fn(&S) -> bool,
) -> MutexGuard<'a, S> {
    loop {
        if done(&state) {
            return state;
        }
        let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
        if left.is_some_and(|left| left.is_zero()) {
            return state;
        }
        // As in `Port::wait`: the lock is released before the slot is taken
        // again, then taken anew and the state checked again.
        workers.blocking(move || match left {
            None => drop(changed.wait(state)),
            Some(left) => drop(changed.wait_timeout(state, left)),
        });
        state = mutex.lock().unwrap_or_else(PoisonError::into_inner);
    }
}

impl ThreadEvents {
    /// A registered thread: not suspended, not blocked, no message.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, ThreadState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Marks the thread gone (it was unregistered) and wakes everything
    /// waiting on it, or for it, as the C++ `UnregisterThread` does.
    pub fn remove(&self) {
        let mut state = self.lock();
        state.gone = true;
        state.suspended = false;
        state.mail = None;
        self.changed.notify_all();
    }

    /// Whether the thread is suspended.
    #[must_use]
    pub fn is_suspended(&self) -> bool {
        self.lock().suspended
    }

    /// Suspends the thread: its next [`ThreadEvents::wait_for_resume`]
    /// waits for [`ThreadEvents::resume`].
    pub fn suspend(&self) {
        let mut state = self.lock();
        if !state.gone {
            state.suspended = true;
        }
    }

    /// Resumes the thread (`resume_thread`).
    pub fn resume(&self) {
        let mut state = self.lock();
        state.suspended = false;
        self.changed.notify_all();
    }

    /// Waits while the thread is suspended (`wait_for_resume`). Ends when
    /// it is resumed or removed.
    pub fn wait_for_resume(&self, workers: &Workers) {
        let state = self.lock();
        drop(wait(
            &self.state,
            &self.changed,
            state,
            None,
            workers,
            |s| s.gone || !s.suspended,
        ));
    }

    /// `block_thread`: `read` gives the guest's `wait_status` word, and a
    /// value of 0 or less is returned at once (the guest was unblocked
    /// already). Otherwise waits for [`ThreadEvents::unblock`] or the
    /// timeout (then the status is `B_TIMED_OUT`), and `write` stores the
    /// status back into the guest's word. `read` and `write` run under the
    /// thread's lock, as in the C++ server and the system's kernel, so an
    /// unblock cannot come between the check and the wait.
    ///
    /// # Errors
    ///
    /// What `read` or `write` return (a bad guest address); `B_BAD_THREAD_ID`
    /// when the thread is removed while it waits.
    pub fn block(
        &self,
        timeout: Timeout,
        workers: &Workers,
        read: impl FnOnce() -> Result<i32, Status>,
        write: impl FnOnce(i32) -> Result<(), Status>,
    ) -> Result<i32, Status> {
        let mut state = self.lock();
        let current = read()?;
        if current <= 0 {
            return Ok(current);
        }
        state.blocked = true;
        state = wait(
            &self.state,
            &self.changed,
            state,
            timeout.deadline(),
            workers,
            |s| s.gone || !s.blocked,
        );
        if state.gone {
            return Err(Status::BAD_THREAD_ID);
        }
        if state.blocked {
            state.block_status = Status::TIMED_OUT.code();
        }
        state.blocked = false;
        let status = state.block_status;
        write(status)?;
        Ok(status)
    }

    /// `unblock_thread`: `write` stores `status` into the thread's guest
    /// `wait_status` word (under the thread's lock, see
    /// [`ThreadEvents::block`]), then a blocked thread wakes with it.
    ///
    /// # Errors
    ///
    /// What `write` returns.
    pub fn unblock(
        &self,
        status: i32,
        write: impl FnOnce(i32) -> Result<(), Status>,
    ) -> Result<(), Status> {
        let mut state = self.lock();
        write(status)?;
        state.block_status = status;
        state.blocked = false;
        self.changed.notify_all();
        Ok(())
    }

    /// `send_data`: leaves `mail` for the thread, first waiting (without a
    /// timeout, as the C++ server and the system do) while an earlier
    /// message is still unread.
    ///
    /// # Errors
    ///
    /// `B_BAD_THREAD_ID` when the thread is, or becomes, gone.
    pub fn send(&self, mail: Mail, workers: &Workers) -> Result<(), Status> {
        let state = self.lock();
        let mut state = wait(&self.state, &self.changed, state, None, workers, |s| {
            s.gone || s.mail.is_none()
        });
        if state.gone {
            return Err(Status::BAD_THREAD_ID);
        }
        state.mail = Some(mail);
        self.changed.notify_all();
        Ok(())
    }

    /// `receive_data`: takes the thread's message, waiting for one.
    ///
    /// # Errors
    ///
    /// `B_BAD_THREAD_ID` when the thread is, or becomes, gone.
    pub fn receive(&self, workers: &Workers) -> Result<Mail, Status> {
        let state = self.lock();
        let mut state = wait(&self.state, &self.changed, state, None, workers, |s| {
            s.gone || s.mail.is_some()
        });
        if state.gone {
            return Err(Status::BAD_THREAD_ID);
        }
        let mail = state.mail.take().ok_or(Status::BAD_THREAD_ID)?;
        // A sender may be waiting for the mailbox to empty.
        self.changed.notify_all();
        Ok(mail)
    }

    /// Whether a message is waiting (for tests and `has_data`).
    #[must_use]
    pub fn has_mail(&self) -> bool {
        self.lock().mail.is_some()
    }
}

#[derive(Debug, Default)]
struct TeamState {
    /// The team was removed: every wait ends.
    gone: bool,
    /// The parent's `fork` call has copied its state into this team.
    fork_unlocked: bool,
    /// The team is between `exec(true)` and the end of its old image.
    exec: bool,
}

/// One team's waits: the fork unlock and the exec hand-off.
#[derive(Debug, Default)]
pub struct TeamEvents {
    state: Mutex<TeamState>,
    changed: Condvar,
}

impl TeamEvents {
    /// A team that is neither unlocked by a fork nor executing.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, TeamState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Marks the team removed and wakes everything waiting on it.
    pub fn remove(&self) {
        let mut state = self.lock();
        state.gone = true;
        state.exec = false;
        self.changed.notify_all();
    }

    /// The parent's `fork` call has copied its state: the child may go on.
    pub fn unlock_fork(&self) {
        let mut state = self.lock();
        state.fork_unlocked = true;
        self.changed.notify_all();
    }

    /// Whether [`TeamEvents::unlock_fork`] has been called.
    #[must_use]
    pub fn is_fork_unlocked(&self) -> bool {
        self.lock().fork_unlocked
    }

    /// Waits until [`TeamEvents::unlock_fork`] (`wait_for_fork_unlock`).
    ///
    /// # Errors
    ///
    /// `B_BAD_TEAM_ID` when the team is removed first.
    pub fn wait_for_fork_unlock(&self, workers: &Workers) -> Result<(), Status> {
        let state = self.lock();
        let state = wait(&self.state, &self.changed, state, None, workers, |s| {
            s.gone || s.fork_unlocked
        });
        if state.fork_unlocked {
            Ok(())
        } else {
            Err(Status::BAD_TEAM_ID)
        }
    }

    /// Sets or clears the exec mark (`exec`), waking those waiting for it
    /// to clear.
    pub fn set_exec(&self, exec: bool) {
        let mut state = self.lock();
        state.exec = exec && !state.gone;
        self.changed.notify_all();
    }

    /// Whether the team is executing a new image.
    #[must_use]
    pub fn is_exec(&self) -> bool {
        self.lock().exec
    }

    /// Waits until the exec mark clears, the team goes, or `timeout`
    /// passes. Returns whether the mark is clear.
    pub fn wait_for_exec(&self, timeout: Timeout, workers: &Workers) -> bool {
        let state = self.lock();
        let state = wait(
            &self.state,
            &self.changed,
            state,
            timeout.deadline(),
            workers,
            |s| s.gone || !s.exec,
        );
        !state.exec
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, thread, time::Duration};

    use super::{Mail, TeamEvents, ThreadEvents};
    use crate::{Status, Timeout, Workers};

    fn mail(code: i32) -> Mail {
        Mail {
            sender: 1,
            code,
            data: vec![1, 2, 3],
        }
    }

    #[test]
    fn a_second_message_waits_for_the_first_to_be_read() {
        let events = Arc::new(ThreadEvents::new());
        let workers = Workers::new(1);
        workers.run(|| events.send(mail(1), &workers)).unwrap();
        let sender = {
            let (events, workers) = (Arc::clone(&events), workers.clone());
            thread::spawn(move || workers.run(|| events.send(mail(2), &workers)))
        };
        thread::sleep(Duration::from_millis(30));
        assert!(!sender.is_finished());
        // One slot: the waiting sender must have handed it back.
        assert_eq!(workers.run(|| events.receive(&workers)).unwrap().code, 1);
        sender.join().unwrap().unwrap();
        assert_eq!(workers.run(|| events.receive(&workers)).unwrap().code, 2);
    }

    #[test]
    fn removal_wakes_receivers_and_resume_waiters() {
        let events = Arc::new(ThreadEvents::new());
        let workers = Workers::new(2);
        events.suspend();
        let receiver = {
            let (events, workers) = (Arc::clone(&events), workers.clone());
            thread::spawn(move || workers.run(|| events.receive(&workers)))
        };
        let resumer = {
            let (events, workers) = (Arc::clone(&events), workers.clone());
            thread::spawn(move || workers.run(|| events.wait_for_resume(&workers)))
        };
        thread::sleep(Duration::from_millis(30));
        events.remove();
        assert_eq!(receiver.join().unwrap(), Err(Status::BAD_THREAD_ID));
        resumer.join().unwrap();
        // Gone: sends fail at once.
        assert_eq!(
            workers.run(|| events.send(mail(3), &workers)),
            Err(Status::BAD_THREAD_ID)
        );
    }

    #[test]
    fn block_returns_at_once_when_already_unblocked_and_times_out_otherwise() {
        let events = ThreadEvents::new();
        let workers = Workers::new(1);
        let written = std::cell::Cell::new(None);
        let result =
            workers.run(|| events.block(Timeout::Immediate, &workers, || Ok(0), |_| Ok(())));
        assert_eq!(result, Ok(0));
        let result = workers.run(|| {
            events.block(
                Timeout::After(Duration::from_millis(10)),
                &workers,
                || Ok(1),
                |s| {
                    written.set(Some(s));
                    Ok(())
                },
            )
        });
        assert_eq!(result, Ok(Status::TIMED_OUT.code()));
        assert_eq!(written.get(), Some(Status::TIMED_OUT.code()));
    }

    #[test]
    fn unblock_wakes_a_blocked_thread_with_its_status() {
        let events = Arc::new(ThreadEvents::new());
        let workers = Workers::new(1);
        let blocked = {
            let (events, workers) = (Arc::clone(&events), workers.clone());
            thread::spawn(move || {
                workers.run(|| events.block(Timeout::Never, &workers, || Ok(1), |_| Ok(())))
            })
        };
        thread::sleep(Duration::from_millis(30));
        workers.run(|| events.unblock(-7, |_| Ok(()))).unwrap();
        assert_eq!(blocked.join().unwrap(), Ok(-7));
    }

    #[test]
    fn fork_unlock_and_exec_waits_end() {
        let team = Arc::new(TeamEvents::new());
        let workers = Workers::new(1);
        let child = {
            let (team, workers) = (Arc::clone(&team), workers.clone());
            thread::spawn(move || workers.run(|| team.wait_for_fork_unlock(&workers)))
        };
        thread::sleep(Duration::from_millis(30));
        team.unlock_fork();
        assert_eq!(child.join().unwrap(), Ok(()));

        team.set_exec(true);
        assert!(!workers.run(|| team.wait_for_exec(Timeout::Immediate, &workers)));
        team.set_exec(false);
        assert!(workers.run(|| team.wait_for_exec(Timeout::Never, &workers)));

        let gone = TeamEvents::new();
        gone.remove();
        assert_eq!(
            workers.run(|| gone.wait_for_fork_unlock(&workers)),
            Err(Status::BAD_TEAM_ID)
        );
    }
}
