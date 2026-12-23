//! What a thread or a team can wait for in the server (R2c), ported from the
//! C++ server's `Thread` (`thread.cpp`: suspension, `block_thread`,
//! `send_data`/`receive_data`, and the server's requests to it, R2d) and
//! `Process` (`process.cpp`: the fork unlock and the exec hand-off).
//!
//! Each [`ThreadEvents`] and [`TeamEvents`] has its own mutex, a leaf in the
//! server's lock order (teams → objects → an object's state): it is taken
//! inside the teams lock (to mark a thread or team gone) but never the other
//! way round. Every wait releases it, with the worker slot given back
//! ([`Workers::blocking`]), and ends when the thread or team is removed, so no
//! waiter is left behind by a dead team.

use std::{
    sync::{Arc, PoisonError},
    time::Instant,
};

use crate::{
    Status, Timeout,
    interrupt::{Wait, Wake},
    select::{EVENT_INVALID, Selection, Selectors},
    sync::{Condvar, Mutex, MutexGuard},
};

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
    /// The server's request to the thread, while one is out (R2d). At most
    /// one at a time, as the C++ server's `RequestLock`: a second
    /// requester waits for it to end.
    request: Option<PendingRequest>,
    /// The ticket of the next request.
    next_ticket: u64,
    /// The `wait_for_objects` calls watching the thread (`select_infos`).
    selectors: Selectors,
}

/// The largest request the server sends a thread. The server builds every
/// request itself; the bound keeps the size a guest's `request_ack` is told
/// to allocate small whatever a future request becomes.
pub const MAX_REQUEST_SIZE: usize = 256;

/// A request out to a thread.
#[derive(Debug)]
struct PendingRequest {
    ticket: RequestTicket,
    /// The request's bytes, as `request_read` copies them into the guest.
    args: Vec<u8>,
    /// The answer, once given: the guest's reply word, or why there is
    /// none (the connection that took the request ended without one).
    answer: Option<Result<i64, Status>>,
}

/// Names one request, so that an answer meant for an earlier, abandoned
/// request (one that timed out) cannot be taken for the current one's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestTicket(u64);

/// One thread's waits: suspension, `block_thread` and its one-message
/// mailbox.
#[derive(Debug, Default)]
pub struct ThreadEvents {
    state: Mutex<ThreadState>,
    changed: Condvar,
}

/// Waits on `changed` until `done` holds, the deadline passes, or `how` is
/// interrupted, with the worker slot given back. Returns the lock, and
/// whether the wait was interrupted (checked under the lock, after `done`).
fn wait<'a, S>(
    mutex: &'a Mutex<S>,
    changed: &Condvar,
    mut state: MutexGuard<'a, S>,
    deadline: Option<Instant>,
    how: Wait<'_>,
    done: impl Fn(&S) -> bool,
) -> (MutexGuard<'a, S>, bool) {
    let workers = how.workers();
    loop {
        if done(&state) {
            return (state, false);
        }
        if how.interrupted() {
            return (state, true);
        }
        let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
        if left.is_some_and(|left| left.is_zero()) {
            return (state, false);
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

impl Wake for ThreadEvents {
    fn wake(&self) {
        let _state = self.lock();
        self.changed.notify_all();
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
    /// waiting on it, or for it, as the C++ `UnregisterThread` does. A
    /// request the thread has answered stays for its requester to take, as
    /// the C++ requester's future keeps a reply already given (antipattern
    /// pass 31); one still unanswered is withdrawn.
    pub fn remove(&self) {
        let mut state = self.lock();
        state.gone = true;
        state.suspended = false;
        state.mail = None;
        state.request.take_if(|r| r.answer.is_none());
        // `thread_exit` notifies the select infos with B_EVENT_INVALID.
        state.selectors.notify_and_clear(EVENT_INVALID);
        self.changed.notify_all();
    }

    /// Files entry `index` of `selection` (`thread.cpp:select_thread`: a
    /// thread only reports its end).
    ///
    /// # Errors
    ///
    /// `B_BAD_THREAD_ID` when the thread is gone.
    pub fn select(&self, selection: &Arc<Selection>, index: usize) -> Result<(), Status> {
        let mut state = self.lock();
        if state.gone {
            return Err(Status::BAD_THREAD_ID);
        }
        state.selectors.add(selection, index, 0);
        Ok(())
    }

    /// Takes `selection` out (`deselect_thread`).
    pub fn deselect(&self, selection: &Arc<Selection>) {
        self.lock().selectors.remove(selection);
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
    /// it is resumed or removed, or `how` is interrupted (a suspended
    /// thread that is killed wakes: `signal.cpp:send_signal_to_thread_locked`,
    /// `SIGKILLTHR`).
    ///
    /// # Errors
    ///
    /// `B_INTERRUPTED` when interrupted while suspended.
    pub fn wait_for_resume<'w>(self: &Arc<Self>, how: impl Into<Wait<'w>>) -> Result<(), Status> {
        let how = how.into();
        let _watch = how.watch(Arc::clone(self) as Arc<dyn Wake>);
        let state = self.lock();
        let (state, interrupted) = wait(&self.state, &self.changed, state, None, how, |s| {
            s.gone || !s.suspended
        });
        drop(state);
        if interrupted {
            Err(Status::INTERRUPTED)
        } else {
            Ok(())
        }
    }

    /// `block_thread`: `read` gives the guest's `wait_status` word, and a
    /// value of 0 or less is returned at once (the guest was unblocked
    /// already). Otherwise waits for [`ThreadEvents::unblock`] or the
    /// timeout (then the status is `B_TIMED_OUT`), and `write` stores the
    /// status back into the guest's word. `read` and `write` run under the
    /// thread's lock, as in the C++ server and the system's kernel, so an
    /// unblock cannot come between the check and the wait.
    ///
    /// An interruption of `how` ends the wait with `B_INTERRUPTED` and
    /// leaves the guest's word as it is, still armed, unless an unblock came
    /// first (`thread.cpp:_user_block_thread`: "An interruption leaves the
    /// wait armed", and a wake-up by another thread is favoured).
    ///
    /// # Errors
    ///
    /// What `read` or `write` return (a bad guest address); `B_BAD_THREAD_ID`
    /// when the thread is removed while it waits; `B_INTERRUPTED`.
    pub fn block<'w>(
        self: &Arc<Self>,
        timeout: Timeout,
        how: impl Into<Wait<'w>>,
        read: impl FnOnce() -> Result<i32, Status>,
        write: impl FnOnce(i32) -> Result<(), Status>,
    ) -> Result<i32, Status> {
        let how = how.into();
        let _watch = how.watch(Arc::clone(self) as Arc<dyn Wake>);
        let mut state = self.lock();
        let current = read()?;
        if current <= 0 {
            return Ok(current);
        }
        state.blocked = true;
        let interrupted;
        (state, interrupted) = wait(
            &self.state,
            &self.changed,
            state,
            timeout.deadline(),
            how,
            |s| s.gone || !s.blocked,
        );
        if state.gone {
            return Err(Status::BAD_THREAD_ID);
        }
        if interrupted {
            state.blocked = false;
            return Err(Status::INTERRUPTED);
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
    /// `B_BAD_THREAD_ID` when the thread is, or becomes, gone;
    /// `B_INTERRUPTED` when `how` (the sender's call) is interrupted while
    /// it waits.
    pub fn send<'w>(self: &Arc<Self>, mail: Mail, how: impl Into<Wait<'w>>) -> Result<(), Status> {
        let how = how.into();
        let _watch = how.watch(Arc::clone(self) as Arc<dyn Wake>);
        let state = self.lock();
        let (mut state, interrupted) = wait(&self.state, &self.changed, state, None, how, |s| {
            s.gone || s.mail.is_none()
        });
        if state.gone {
            return Err(Status::BAD_THREAD_ID);
        }
        if interrupted {
            return Err(Status::INTERRUPTED);
        }
        state.mail = Some(mail);
        self.changed.notify_all();
        Ok(())
    }

    /// `receive_data`: takes the thread's message, waiting for one.
    ///
    /// # Errors
    ///
    /// `B_BAD_THREAD_ID` when the thread is, or becomes, gone;
    /// `B_INTERRUPTED` when `how` is interrupted first.
    pub fn receive<'w>(self: &Arc<Self>, how: impl Into<Wait<'w>>) -> Result<Mail, Status> {
        let how = how.into();
        let _watch = how.watch(Arc::clone(self) as Arc<dyn Wake>);
        let state = self.lock();
        let (mut state, interrupted) = wait(&self.state, &self.changed, state, None, how, |s| {
            s.gone || s.mail.is_some()
        });
        if state.gone {
            return Err(Status::BAD_THREAD_ID);
        }
        if interrupted {
            return Err(Status::INTERRUPTED);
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

    /// Sends the thread a request (R2d, the C++ `Thread::SendRequest`) and
    /// waits for its answer: waits for an earlier request to end, files
    /// `args`, calls `notify` (which signals the thread) without the lock
    /// held, then waits for [`ThreadEvents::answer_request`]. Every wait
    /// gives the worker slot back, holds no lock, and ends at `timeout`,
    /// or when the thread is removed.
    ///
    /// # Errors
    ///
    /// `B_BAD_VALUE` for arguments above [`MAX_REQUEST_SIZE`];
    /// `B_BAD_THREAD_ID` when the thread is, or becomes, gone;
    /// `B_TIMED_OUT` when no answer came in time (the request is withdrawn:
    /// a later `request_ack` finds nothing); what `notify` returns; the
    /// error an abandoned answer carries.
    pub fn request(
        &self,
        args: Vec<u8>,
        timeout: Timeout,
        workers: &crate::Workers,
        notify: impl FnOnce() -> Result<(), Status>,
    ) -> Result<i64, Status> {
        if args.len() > MAX_REQUEST_SIZE {
            return Err(Status::BAD_VALUE);
        }
        let deadline = timeout.deadline();
        let state = self.lock();
        let (mut state, _) = wait(
            &self.state,
            &self.changed,
            state,
            deadline,
            workers.into(),
            |s| s.gone || s.request.is_none(),
        );
        if state.gone {
            return Err(Status::BAD_THREAD_ID);
        }
        if state.request.is_some() {
            return Err(Status::TIMED_OUT);
        }
        let ticket = RequestTicket(state.next_ticket);
        state.next_ticket = state.next_ticket.wrapping_add(1);
        state.request = Some(PendingRequest {
            ticket,
            args,
            answer: None,
        });
        drop(state);

        let notified = notify();
        let state = self.lock();
        let mut state = match notified {
            Ok(()) => {
                wait(
                    &self.state,
                    &self.changed,
                    state,
                    deadline,
                    workers.into(),
                    |s| {
                        s.gone
                            || s.request
                                .as_ref()
                                .is_none_or(|r| r.ticket != ticket || r.answer.is_some())
                    },
                )
                .0
            }
            Err(_) => state,
        };
        // Withdrawn whatever happened: answered, failed or timed out.
        let request = state.request.take_if(|r| r.ticket == ticket);
        // A requester waiting for this one to end may go on.
        self.changed.notify_all();
        notified?;
        match request {
            // Answered: the answer counts even if the thread has gone since
            // (`remove` leaves an answered request in place).
            Some(PendingRequest {
                answer: Some(answer),
                ..
            }) => answer,
            _ if state.gone => Err(Status::BAD_THREAD_ID),
            Some(_) => Err(Status::TIMED_OUT),
            None => Err(Status::BAD_THREAD_ID),
        }
    }

    /// `request_ack`: the thread takes its pending request. Returns the
    /// request's ticket and size. (The C++ server lets a request be
    /// acknowledged more than once; so does this. Only one answer counts.)
    ///
    /// # Errors
    ///
    /// `B_BAD_VALUE` when no request is pending, or it was answered.
    pub fn acknowledge_request(&self) -> Result<(RequestTicket, usize), Status> {
        let state = self.lock();
        match &state.request {
            Some(request) if request.answer.is_none() => Ok((request.ticket, request.args.len())),
            _ => Err(Status::BAD_VALUE),
        }
    }

    /// `request_read`: a copy of the bytes of the request `ticket`.
    ///
    /// # Errors
    ///
    /// `B_BAD_VALUE` when that request is no longer pending.
    pub fn request_args(&self, ticket: RequestTicket) -> Result<Vec<u8>, Status> {
        let state = self.lock();
        match &state.request {
            Some(request) if request.ticket == ticket && request.answer.is_none() => {
                Ok(request.args.clone())
            }
            _ => Err(Status::BAD_VALUE),
        }
    }

    /// `request_reply`, or its absence: answers the request `ticket` and
    /// wakes its requester.
    ///
    /// # Errors
    ///
    /// `B_BAD_VALUE` when that request is no longer pending or has its
    /// answer already.
    pub fn answer_request(
        &self,
        ticket: RequestTicket,
        answer: Result<i64, Status>,
    ) -> Result<(), Status> {
        let mut state = self.lock();
        match &mut state.request {
            Some(request) if request.ticket == ticket && request.answer.is_none() => {
                request.answer = Some(answer);
                self.changed.notify_all();
                Ok(())
            }
            _ => Err(Status::BAD_VALUE),
        }
    }

    /// Whether a request is out to the thread (for tests).
    #[must_use]
    pub fn has_request(&self) -> bool {
        self.lock().request.is_some()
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
    pub fn wait_for_fork_unlock(&self, workers: &crate::Workers) -> Result<(), Status> {
        let state = self.lock();
        let (state, _) = wait(
            &self.state,
            &self.changed,
            state,
            None,
            workers.into(),
            |s| s.gone || s.fork_unlocked,
        );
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
    pub fn wait_for_exec(&self, timeout: Timeout, workers: &crate::Workers) -> bool {
        let state = self.lock();
        let (state, _) = wait(
            &self.state,
            &self.changed,
            state,
            timeout.deadline(),
            workers.into(),
            |s| s.gone || !s.exec,
        );
        !state.exec
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, thread, time::Duration};

    use super::{MAX_REQUEST_SIZE, Mail, TeamEvents, ThreadEvents};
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
        resumer.join().unwrap().unwrap();
        // Gone: sends fail at once.
        assert_eq!(
            workers.run(|| events.send(mail(3), &workers)),
            Err(Status::BAD_THREAD_ID)
        );
    }

    #[test]
    fn block_returns_at_once_when_already_unblocked_and_times_out_otherwise() {
        let events = Arc::new(ThreadEvents::new());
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

    /// Waits until `events` has a request out.
    fn wait_for_request(events: &ThreadEvents) {
        for _ in 0..500 {
            if events.has_request() {
                return;
            }
            thread::sleep(Duration::from_millis(2));
        }
        panic!("no request came");
    }

    #[test]
    fn a_request_is_answered_once_and_then_withdrawn() {
        let events = Arc::new(ThreadEvents::new());
        let workers = Workers::new(1);
        assert_eq!(events.acknowledge_request(), Err(Status::BAD_VALUE));
        let requester = {
            let (events, workers) = (Arc::clone(&events), workers.clone());
            thread::spawn(move || {
                workers.run(|| {
                    events.request(
                        vec![1, 2, 3],
                        Timeout::After(Duration::from_secs(10)),
                        &workers,
                        || Ok(()),
                    )
                })
            })
        };
        wait_for_request(&events);
        // One slot: the waiting requester has given it back.
        let (ticket, size) = workers.run(|| events.acknowledge_request()).unwrap();
        assert_eq!(size, 3);
        assert_eq!(events.request_args(ticket), Ok(vec![1, 2, 3]));
        workers
            .run(|| events.answer_request(ticket, Ok(42)))
            .unwrap();
        assert_eq!(
            events.answer_request(ticket, Ok(43)),
            Err(Status::BAD_VALUE)
        );
        assert_eq!(requester.join().unwrap(), Ok(42));
        assert!(!events.has_request());
        assert_eq!(events.request_args(ticket), Err(Status::BAD_VALUE));
    }

    #[test]
    fn an_unanswered_request_times_out_and_its_ticket_goes_stale() {
        let events = Arc::new(ThreadEvents::new());
        let workers = Workers::new(1);
        let ticket = std::sync::Mutex::new(None);
        let result = workers.run(|| {
            events.request(
                vec![9],
                Timeout::After(Duration::from_millis(30)),
                &workers,
                || {
                    *ticket.lock().unwrap() = Some(events.acknowledge_request().unwrap().0);
                    Ok(())
                },
            )
        });
        assert_eq!(result, Err(Status::TIMED_OUT));
        let stale = ticket.lock().unwrap().unwrap();
        assert_eq!(events.answer_request(stale, Ok(1)), Err(Status::BAD_VALUE));
        assert_eq!(events.acknowledge_request(), Err(Status::BAD_VALUE));

        // A new request gets a new ticket: the stale one cannot answer it.
        let requester = {
            let (events, workers) = (Arc::clone(&events), workers.clone());
            thread::spawn(move || {
                workers.run(|| events.request(vec![8], Timeout::Never, &workers, || Ok(())))
            })
        };
        wait_for_request(&events);
        assert_eq!(events.answer_request(stale, Ok(1)), Err(Status::BAD_VALUE));
        let (fresh, _) = events.acknowledge_request().unwrap();
        events
            .answer_request(fresh, Err(Status::NO_MEMORY))
            .unwrap();
        assert_eq!(requester.join().unwrap(), Err(Status::NO_MEMORY));
    }

    #[test]
    fn requests_take_turns_and_removal_ends_them() {
        let events = Arc::new(ThreadEvents::new());
        let workers = Workers::new(1);
        let spawn_requester = |byte: u8| {
            let (events, workers) = (Arc::clone(&events), workers.clone());
            thread::spawn(move || {
                workers.run(|| events.request(vec![byte], Timeout::Never, &workers, || Ok(())))
            })
        };
        let first = spawn_requester(1);
        wait_for_request(&events);
        let second = spawn_requester(2);
        thread::sleep(Duration::from_millis(30));
        let (ticket, _) = events.acknowledge_request().unwrap();
        let args = events.request_args(ticket).unwrap();
        // Whichever came first is pending; the other waits its turn.
        events
            .answer_request(ticket, Ok(i64::from(args[0])))
            .unwrap();
        let mut later = None;
        for _ in 0..500 {
            if let Ok((ticket, _)) = events.acknowledge_request() {
                later = Some(ticket);
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
        assert!(later.is_some(), "the second request never came");
        events.remove();
        let mut results = [first.join().unwrap(), second.join().unwrap()];
        results.sort_by_key(|r| r.is_err());
        assert_eq!(results[1], Err(Status::BAD_THREAD_ID));
        assert!(matches!(results[0], Ok(1 | 2)));

        // Gone: a request fails at once; an oversized one is refused.
        assert_eq!(
            workers.run(|| events.request(vec![], Timeout::Never, &workers, || Ok(()))),
            Err(Status::BAD_THREAD_ID)
        );
        let fresh = Arc::new(ThreadEvents::new());
        assert_eq!(
            workers.run(|| fresh.request(
                vec![0; MAX_REQUEST_SIZE + 1],
                Timeout::Never,
                &workers,
                || Ok(())
            )),
            Err(Status::BAD_VALUE)
        );
    }

    #[test]
    fn a_failed_notification_withdraws_the_request() {
        let events = ThreadEvents::new();
        let workers = Workers::new(1);
        let result = workers.run(|| {
            events.request(vec![1], Timeout::Never, &workers, || {
                Err(Status::BAD_THREAD_ID)
            })
        });
        assert_eq!(result, Err(Status::BAD_THREAD_ID));
        assert!(!events.has_request());
    }
}
