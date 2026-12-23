//! Interruptible waits: a caught signal, or the thread being killed, ends a
//! thread's wait in the server the way the system's kernel ends an
//! interruptible wait (`thread.cpp:thread_block`, a thread blocked with
//! `B_CAN_INTERRUPT` or `B_KILL_CAN_INTERRUPT`; `signal.cpp:handle_signals`
//! then restarts the call or returns `B_INTERRUPTED`; ARCHITECTURE.md §25).
//!
//! The guest thread gets the signal on the host, where the servercall it
//! is blocked in is a read of its connection. When the host interrupts
//! that read (a handler without `SA_RESTART`) or the thread is killed, the
//! thread tells the server on a second connection which of its calls to
//! end (`interrupt_call`), then goes on reading the reply. Its calls are
//! numbered on both sides: the client counts the requests it sends on the
//! connection, the server the requests it reads ([`Calls::begin`]). The
//! number is the interruption's ticket, so a late interruption never ends a
//! later call, and an early one (the server has not read the call yet) ends
//! it as soon as it waits.
//!
//! # Locks and wake-ups
//!
//! [`Calls`] has its own mutex, a leaf: it is taken while an object's lock
//! is held (a waiter checks for an interruption and names what it waits on
//! under its object's lock), never the other way round.
//! [`Calls::interrupt`] records the interruption under it, releases it, and
//! only then wakes the object the call waits on ([`Wake::wake`], which
//! takes that object's lock). A waiter checks for an interruption under
//! its object's lock before every wait, so the wake-up cannot fall between
//! its check and its wait: either the check sees the interruption, or the
//! waker's lock comes after the waiter released the lock to wait.

use std::{fmt, sync::Arc};

use crate::{
    Workers,
    sync::{Mutex, MutexGuard},
};

/// What may end a wait early, as the kernel's blocking flags say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interruptible {
    /// Nothing: no flag, a wait only its object ends.
    Never,
    /// Only killing the thread (`B_KILL_CAN_INTERRUPT`: `send_data`,
    /// `receive_data`, a suspended thread).
    ByKill,
    /// Any caught signal, and killing the thread (`B_CAN_INTERRUPT`: every
    /// semaphore, port and `block_thread` wait of a userland call).
    BySignal,
}

/// Why a call was interrupted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Interruption {
    /// A caught signal whose handler has no `SA_RESTART`.
    Signal,
    /// The thread is being killed (`kill_thread`, `SIGKILLTHR`).
    Kill,
}

impl Interruptible {
    /// Whether `why` ends a wait of this kind
    /// (`thread.cpp:thread_is_interrupted`).
    #[must_use]
    pub fn by(self, why: Interruption) -> bool {
        match self {
            Self::Never => false,
            Self::ByKill => why == Interruption::Kill,
            Self::BySignal => true,
        }
    }
}

/// What a call waits on: woken when the call is interrupted.
pub trait Wake: Send + Sync {
    /// Wakes every thread waiting on the object, taking the object's lock
    /// to do it (so a waiter that checked for an interruption is already
    /// waiting).
    fn wake(&self);
}

#[derive(Default)]
struct CallState {
    /// The number of the latest call begun on the connection.
    current: u64,
    /// Whether that call is still running.
    running: bool,
    /// An interruption and the call it is for.
    pending: Option<(u64, Interruption)>,
    /// What the running call waits on now.
    waiting: Option<Arc<dyn Wake>>,
    /// The connection's team is gone: every call, running or to come, is
    /// interrupted as by a kill ([`Calls::close`]).
    closed: bool,
}

/// The calls of one connection, as far as interrupting them goes.
#[derive(Default)]
pub struct Calls {
    state: Mutex<CallState>,
}

impl fmt::Debug for Calls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.lock();
        f.debug_struct("Calls")
            .field("current", &state.current)
            .field("running", &state.running)
            .field("pending", &state.pending)
            .field("waiting", &state.waiting.is_some())
            .field("closed", &state.closed)
            .finish()
    }
}

/// A call begun with [`Calls::begin`]: ends when dropped.
#[derive(Debug)]
pub struct Running<'a> {
    calls: &'a Calls,
    call: u64,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.calls.end(self.call);
    }
}

impl Running<'_> {
    /// The call's number.
    #[must_use]
    pub fn number(&self) -> u64 {
        self.call
    }
}

impl Calls {
    /// A connection on which `done` calls were made already (`connect` is
    /// the first call of every connection).
    #[must_use]
    pub fn after(done: u64) -> Self {
        Self {
            state: Mutex::new(CallState {
                current: done,
                ..CallState::default()
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, CallState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The next call on the connection begins. An interruption that came
    /// for it before it was read stays; one for an earlier call goes.
    pub fn begin(&self) -> Running<'_> {
        let mut state = self.lock();
        state.current = state.current.wrapping_add(1);
        state.running = true;
        state.waiting = None;
        let current = state.current;
        state.pending.take_if(|(call, _)| *call < current);
        Running {
            calls: self,
            call: current,
        }
    }

    fn end(&self, call: u64) {
        let mut state = self.lock();
        if state.current == call {
            state.running = false;
            state.waiting = None;
            state.pending.take_if(|(for_call, _)| *for_call <= call);
        }
    }

    /// Interrupts call `call` (`interrupt_call`). A call that has ended is
    /// left alone; a call not begun yet is interrupted as soon as it
    /// waits. Returns whether the interruption was recorded.
    pub fn interrupt(&self, call: u64, why: Interruption) -> bool {
        let wake = {
            let mut state = self.lock();
            if call < state.current || (call == state.current && !state.running) {
                return false;
            }
            let why = match state.pending {
                Some((for_call, earlier)) if for_call == call => earlier.max(why),
                _ => why,
            };
            state.pending = Some((call, why));
            if call == state.current {
                state.waiting.clone()
            } else {
                None
            }
        };
        // Without this lock held: the waker takes the object's.
        if let Some(wake) = wake {
            wake.wake();
        }
        true
    }

    /// The connection's team is gone (its process died, or it was
    /// removed): the running call and every later one are interrupted as
    /// by a kill, so a dead guest's waits end at once and give back what
    /// they hold (their slot, copies of its descriptors). The object waited
    /// on is woken after this lock is released.
    pub fn close(&self) {
        let wake = {
            let mut state = self.lock();
            state.closed = true;
            if state.running {
                state.waiting.clone()
            } else {
                None
            }
        };
        if let Some(wake) = wake {
            wake.wake();
        }
    }

    /// The running call's interruption, if one came that ends a wait of
    /// kind `level`.
    #[must_use]
    pub fn interrupted(&self, level: Interruptible) -> Option<Interruption> {
        let state = self.lock();
        if state.closed && state.running && level.by(Interruption::Kill) {
            return Some(Interruption::Kill);
        }
        match state.pending {
            Some((call, why)) if state.running && call == state.current && level.by(why) => {
                Some(why)
            }
            _ => None,
        }
    }

    /// Whether nothing is recorded: no call running, no interruption, no
    /// wait (for tests and the fuzz driver's checks).
    #[must_use]
    pub fn is_idle(&self) -> bool {
        let state = self.lock();
        !state.running && state.waiting.is_none()
    }
}

/// How a call waits: the worker slot it gives back, and what may interrupt
/// it. A plain [`Workers`] converts into a wait nothing interrupts.
#[derive(Debug, Clone, Copy)]
pub struct Wait<'a> {
    workers: &'a Workers,
    calls: Option<&'a Calls>,
    level: Interruptible,
}

impl<'a> From<&'a Workers> for Wait<'a> {
    fn from(workers: &'a Workers) -> Self {
        Self::new(workers)
    }
}

/// A wait's object, named to its call while the wait lasts: forgotten when
/// dropped.
#[derive(Debug)]
pub struct Watch<'a> {
    calls: Option<&'a Calls>,
}

impl Drop for Watch<'_> {
    fn drop(&mut self) {
        if let Some(calls) = self.calls {
            calls.lock().waiting = None;
        }
    }
}

impl<'a> Wait<'a> {
    /// A wait nothing interrupts.
    #[must_use]
    pub fn new(workers: &'a Workers) -> Self {
        Self {
            workers,
            calls: None,
            level: Interruptible::Never,
        }
    }

    /// The same wait, ended by an interruption of the running call of
    /// `calls` that ends waits of kind `level`.
    #[must_use]
    pub fn interruptible(self, calls: &'a Calls, level: Interruptible) -> Self {
        Self {
            calls: Some(calls),
            level,
            ..self
        }
    }

    /// The worker pool whose slot the wait gives back.
    #[must_use]
    pub fn workers(&self) -> &'a Workers {
        self.workers
    }

    /// Whether the call was interrupted in a way that ends this wait.
    /// Checked under the lock of the object waited on.
    #[must_use]
    pub fn interrupted(&self) -> bool {
        match self.calls {
            Some(calls) if self.level != Interruptible::Never => {
                calls.interrupted(self.level).is_some()
            }
            _ => false,
        }
    }

    /// Names `object` as what the call waits on, so an interruption wakes
    /// it, until the returned guard is dropped.
    #[must_use]
    pub fn watch(&self, object: Arc<dyn Wake>) -> Watch<'a> {
        match self.calls {
            Some(calls) if self.level != Interruptible::Never => {
                calls.lock().waiting = Some(object);
                Watch { calls: Some(calls) }
            }
            _ => Watch { calls: None },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Calls, Interruptible, Interruption};

    #[test]
    fn an_interruption_counts_for_its_call_only() {
        let calls = Calls::after(1);
        // Too late: call 1 (the connect) is over.
        assert!(!calls.interrupt(1, Interruption::Signal));
        // Early: call 2 has not begun; it is interrupted when it does.
        assert!(calls.interrupt(2, Interruption::Signal));
        {
            let running = calls.begin();
            assert_eq!(running.number(), 2);
            assert_eq!(
                calls.interrupted(Interruptible::BySignal),
                Some(Interruption::Signal)
            );
            // A signal does not end a wait only a kill ends.
            assert_eq!(calls.interrupted(Interruptible::ByKill), None);
            assert_eq!(calls.interrupted(Interruptible::Never), None);
        }
        // Call 3 starts clean.
        let running = calls.begin();
        assert_eq!(running.number(), 3);
        assert_eq!(calls.interrupted(Interruptible::BySignal), None);
        // A kill wins over a signal for the same call.
        assert!(calls.interrupt(3, Interruption::Signal));
        assert!(calls.interrupt(3, Interruption::Kill));
        assert_eq!(
            calls.interrupted(Interruptible::ByKill),
            Some(Interruption::Kill)
        );
        drop(running);
        assert!(calls.is_idle());
        assert!(!calls.interrupt(3, Interruption::Kill));
    }

    #[test]
    fn a_closed_connection_interrupts_every_call_as_a_kill() {
        let calls = Calls::after(1);
        let running = calls.begin();
        calls.close();
        assert_eq!(
            calls.interrupted(Interruptible::ByKill),
            Some(Interruption::Kill)
        );
        assert_eq!(calls.interrupted(Interruptible::Never), None);
        drop(running);
        let _later = calls.begin();
        assert_eq!(
            calls.interrupted(Interruptible::BySignal),
            Some(Interruption::Kill)
        );
    }

    #[test]
    fn an_interruption_for_a_later_call_waits_for_it() {
        let calls = Calls::after(1);
        assert!(calls.interrupt(3, Interruption::Kill));
        {
            let _two = calls.begin();
            assert_eq!(calls.interrupted(Interruptible::BySignal), None);
        }
        let _three = calls.begin();
        assert_eq!(
            calls.interrupted(Interruptible::BySignal),
            Some(Interruption::Kill)
        );
    }
}
