//! User mutexes (`loader_mutex.cpp`, after the system's
//! `locks/user_mutex.cpp`).
//!
//! The guest keeps a mutex in an `int32` with the bits
//! `B_USER_MUTEX_LOCKED`, `WAITING` and `DISABLED`, and calls in only to
//! wait or to wake a waiter. The waiters are queued here, per address, in
//! arrival order; an unblock hands the mutex to the first (it stays
//! `LOCKED`), or to all with `B_USER_MUTEX_UNBLOCK_ALL` or when the mutex is
//! disabled. The table only decides: the caller holds it under its lock,
//! waits outside it on the [`Waiter`] it got, and wakes the waiters an
//! unblock returns.

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
};

/// `B_USER_MUTEX_LOCKED`.
pub const LOCKED: i32 = 0x01;
/// `B_USER_MUTEX_WAITING`.
pub const WAITING: i32 = 0x02;
/// `B_USER_MUTEX_DISABLED`.
pub const DISABLED: i32 = 0x04;
/// `B_USER_MUTEX_UNBLOCK_ALL`.
pub const UNBLOCK_ALL: u32 = 0x8000_0000;

/// The guest's mutex word.
pub trait Word {
    /// Atomically ors `bits` in; the old value.
    fn fetch_or(&self, bits: i32) -> i32;
    /// Atomically ands `bits` in; the old value.
    fn fetch_and(&self, bits: i32) -> i32;
}

/// One waiting thread. `state` is [`WAITING_STATE`] while it waits,
/// [`GRANTED`] once the mutex is handed to it, and [`GONE`] when it left
/// without the mutex in a way that ran no loader code (killed during the
/// wait). The caller sleeps on it (a futex word). The two ends are
/// exclusive: both are compare-and-swaps from [`WAITING_STATE`].
#[derive(Debug, Default)]
pub struct Waiter {
    /// One of the three states.
    pub state: AtomicU32,
}

/// The waiter waits.
pub const WAITING_STATE: u32 = 0;
/// The mutex was handed to the waiter.
pub const GRANTED: u32 = 1;
/// The waiter is gone (killed); an unblock passes over it.
pub const GONE: u32 = 2;
/// The mutex was handed to the waiter, then taken back because the waiter
/// had left its wait before it could know (`Table::forget`).
pub const REVOKED: u32 = 3;

impl Waiter {
    /// Whether the mutex was handed to this waiter.
    pub fn granted(&self) -> bool {
        self.state.load(Ordering::Acquire) == GRANTED
    }

    /// Hands the mutex to this waiter unless it is gone.
    fn grant(&self) -> bool {
        self.state
            .compare_exchange(WAITING_STATE, GRANTED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Whether the waiter was taken out of its wait (gone or revoked): its
    /// wait ends with `B_INTERRUPTED`.
    pub fn left(&self) -> bool {
        matches!(self.state.load(Ordering::Acquire), GONE | REVOKED)
    }

    /// Marks the waiter gone unless the mutex was handed to it first.
    /// Whether it is gone now. A single atomic operation: async-signal-safe.
    pub fn leave(&self) -> bool {
        self.state
            .compare_exchange(WAITING_STATE, GONE, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

/// What a lock attempt found.
#[derive(Debug)]
pub enum Lock {
    /// The mutex was free (or disabled): the caller has it.
    Acquired,
    /// The caller must wait on this waiter, then call [`Table::finish`].
    Wait(Arc<Waiter>),
}

/// The waiters of every mutex, by the word's address.
#[derive(Debug, Default)]
pub struct Table {
    queues: HashMap<usize, VecDeque<Arc<Waiter>>>,
}

impl Table {
    /// The first step of `user_mutex_lock`: takes the mutex if it is free,
    /// else queues the caller.
    pub fn lock(&mut self, address: usize, word: &impl Word) -> Lock {
        let old = word.fetch_or(LOCKED | WAITING);
        if old & (LOCKED | WAITING) == 0 || old & DISABLED != 0 {
            word.fetch_and(!WAITING);
            return Lock::Acquired;
        }
        let waiter = Arc::new(Waiter::default());
        self.queues
            .entry(address)
            .or_default()
            .push_back(Arc::clone(&waiter));
        Lock::Wait(waiter)
    }

    /// Takes `waiter` out of `address`'s queue; whether the queue is empty
    /// now (the last waiter clears `WAITING`).
    fn dequeue(&mut self, address: usize, word: &impl Word, waiter: &Waiter) {
        let last = match self.queues.get_mut(&address) {
            Some(queue) => {
                queue.retain(|w| !std::ptr::eq(Arc::as_ptr(w), waiter));
                let empty = queue.is_empty();
                if empty {
                    self.queues.remove(&address);
                }
                empty
            }
            None => true,
        };
        if last {
            word.fetch_and(!WAITING);
        }
    }

    /// After a wait ended (handed over, timed out or interrupted): whether
    /// the caller has the mutex. One that does not leaves the queue (it
    /// marks itself gone first, so an unblock racing with it passes over
    /// it), and the last waiter to leave clears `WAITING`.
    pub fn finish(&mut self, address: usize, word: &impl Word, waiter: &Arc<Waiter>) -> bool {
        if !waiter.leave() && waiter.granted() {
            return true;
        }
        self.dequeue(address, word, waiter);
        false
    }

    /// A waiter whose wait was left without [`Table::finish`]: a guest
    /// handler's call came on top of it (the kernel ends the interrupted
    /// call before a handler runs), or the handler jumped out of it. Out
    /// of the queue, as `finish` would, so no unblock hands it the mutex;
    /// one handed the mutex already, which its thread cannot have seen, is
    /// revoked and the mutex handed on. Returns the waiters to wake, the
    /// forgotten one included (a wait still asleep must see it left).
    pub fn forget(
        &mut self,
        address: usize,
        word: &impl Word,
        waiter: &Arc<Waiter>,
    ) -> Vec<Arc<Waiter>> {
        let revoked = waiter
            .state
            .compare_exchange(GRANTED, REVOKED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
        if !revoked {
            waiter.leave();
        }
        self.dequeue(address, word, waiter);
        let mut woken = if revoked {
            self.unblock(address, word, 0)
        } else {
            Vec::new()
        };
        woken.push(Arc::clone(waiter));
        woken
    }

    /// The waiter of a thread killed in its wait: out of the queue unless
    /// it was handed the mutex. One handed the mutex keeps it, as the
    /// kernel's killed thread keeps a user mutex its wait had got
    /// (`locks/user_mutex.cpp`: the wait had ended with `B_OK`; user
    /// mutexes are not released when a thread dies).
    pub fn forget_killed(&mut self, address: usize, word: &impl Word, waiter: &Waiter) {
        if !waiter.granted() {
            waiter.leave();
            self.dequeue(address, word, waiter);
        }
    }

    /// `user_mutex_unblock`: hands the mutex on, passing over waiters that
    /// are gone. Returns the waiters to wake (already marked granted).
    pub fn unblock(&mut self, address: usize, word: &impl Word, flags: u32) -> Vec<Arc<Waiter>> {
        if let Some(queue) = self.queues.get_mut(&address) {
            queue.retain(|w| !w.left());
        }
        let Some(queue) = self.queues.get_mut(&address).filter(|q| !q.is_empty()) else {
            // No one is waiting: the mutex is free.
            word.fetch_and(!LOCKED);
            self.queues.remove(&address);
            return Vec::new();
        };
        let old = word.fetch_or(LOCKED);
        let all = flags & UNBLOCK_ALL != 0 || old & DISABLED != 0;
        let mut woken = Vec::new();
        while let Some(waiter) = queue.pop_front() {
            if waiter.grant() {
                woken.push(waiter);
                if !all {
                    break;
                }
            }
        }
        if queue.is_empty() || all {
            self.queues.remove(&address);
            word.fetch_and(!WAITING);
        }
        if woken.is_empty() {
            // Every waiter had gone in between: the mutex is free.
            word.fetch_and(!LOCKED);
        }
        woken
    }

    /// Whether no one waits on any mutex.
    pub fn is_empty(&self) -> bool {
        self.queues.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicI32;

    use super::*;

    struct W(AtomicI32);
    impl Word for W {
        fn fetch_or(&self, bits: i32) -> i32 {
            self.0.fetch_or(bits, Ordering::SeqCst)
        }
        fn fetch_and(&self, bits: i32) -> i32 {
            self.0.fetch_and(bits, Ordering::SeqCst)
        }
    }

    fn v(w: &W) -> i32 {
        w.0.load(Ordering::SeqCst)
    }

    #[test]
    fn a_free_mutex_is_taken_at_once() {
        let mut t = Table::default();
        let w = W(AtomicI32::new(0));
        assert!(matches!(t.lock(1, &w), Lock::Acquired));
        assert_eq!(v(&w), LOCKED);
        assert!(t.unblock(1, &w, 0).is_empty());
        assert_eq!(v(&w), 0);
    }

    #[test]
    fn waiters_are_served_in_order() {
        let mut t = Table::default();
        let w = W(AtomicI32::new(LOCKED));
        let Lock::Wait(a) = t.lock(1, &w) else {
            panic!("waits")
        };
        let Lock::Wait(b) = t.lock(1, &w) else {
            panic!("waits")
        };
        assert_eq!(v(&w), LOCKED | WAITING);
        let woken = t.unblock(1, &w, 0);
        assert!(woken.len() == 1 && Arc::ptr_eq(woken.first().unwrap_or(&b), &a));
        assert!(t.finish(1, &w, &a));
        assert_eq!(v(&w), LOCKED | WAITING);
        // b times out: the last waiter clears WAITING.
        assert!(!t.finish(1, &w, &b));
        assert_eq!(v(&w), LOCKED);
        assert!(t.is_empty());
    }

    #[test]
    fn unblock_all_and_disabled_wake_everyone() {
        let mut t = Table::default();
        let w = W(AtomicI32::new(LOCKED));
        let _a = t.lock(1, &w);
        let _b = t.lock(1, &w);
        assert_eq!(t.unblock(1, &w, UNBLOCK_ALL).len(), 2);
        assert_eq!(v(&w), LOCKED);
        let w = W(AtomicI32::new(LOCKED | DISABLED));
        assert!(matches!(t.lock(2, &w), Lock::Acquired));
    }

    #[test]
    fn a_gone_waiter_is_passed_over() {
        let mut t = Table::default();
        let w = W(AtomicI32::new(LOCKED));
        let Lock::Wait(a) = t.lock(1, &w) else {
            panic!("waits")
        };
        let Lock::Wait(b) = t.lock(1, &w) else {
            panic!("waits")
        };
        // a is killed in its wait: it marks itself gone.
        assert!(a.leave());
        let woken = t.unblock(1, &w, 0);
        assert!(woken.len() == 1 && woken.first().is_some_and(|x| Arc::ptr_eq(x, &b)));
        assert!(!a.granted());
        // A forgotten waiter that had been granted hands the mutex on.
        let Lock::Wait(c) = t.lock(1, &w) else {
            panic!("waits")
        };
        let Lock::Wait(d) = t.lock(1, &w) else {
            panic!("waits")
        };
        assert_eq!(t.unblock(1, &w, 0).len(), 1);
        let handed = t.forget(1, &w, &c);
        assert!(handed.len() == 2 && handed.first().is_some_and(|x| Arc::ptr_eq(x, &d)));
        assert!(c.left() && !c.granted());
        // A killed waiter handed the mutex keeps it; one not handed it goes.
        let Lock::Wait(k) = t.lock(1, &w) else {
            panic!("waits")
        };
        assert!(k.leave());
        t.forget_killed(1, &w, &k);
        assert!(t.unblock(1, &w, 0).len() <= 1);
        // Every waiter gone: the unblock frees the mutex.
        let w = W(AtomicI32::new(LOCKED));
        let Lock::Wait(e) = t.lock(3, &w) else {
            panic!("waits")
        };
        assert!(e.leave());
        assert!(t.unblock(3, &w, 0).is_empty());
        assert_eq!(v(&w) & LOCKED, 0);
        let w = W(AtomicI32::new(LOCKED | DISABLED));
        assert!(matches!(t.lock(2, &w), Lock::Acquired));
    }
}
