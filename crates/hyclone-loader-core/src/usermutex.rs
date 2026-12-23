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

/// One waiting thread. `state` is 0 while it waits and 1 once the mutex is
/// handed to it; the caller sleeps on it (a futex word).
#[derive(Debug, Default)]
pub struct Waiter {
    /// 0 waiting, 1 granted.
    pub state: AtomicU32,
}

impl Waiter {
    /// Whether the mutex was handed to this waiter.
    pub fn granted(&self) -> bool {
        self.state.load(Ordering::Acquire) == 1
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

    /// After a wait ended (handed over, timed out or interrupted): whether
    /// the caller has the mutex. One that does not leaves the queue, and the
    /// last waiter to leave clears `WAITING`.
    pub fn finish(&mut self, address: usize, word: &impl Word, waiter: &Arc<Waiter>) -> bool {
        if waiter.granted() {
            return true;
        }
        let last = match self.queues.get_mut(&address) {
            Some(queue) => {
                queue.retain(|w| !Arc::ptr_eq(w, waiter));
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
        false
    }

    /// `user_mutex_unblock`: hands the mutex on. Returns the waiters to
    /// wake (already marked granted).
    pub fn unblock(&mut self, address: usize, word: &impl Word, flags: u32) -> Vec<Arc<Waiter>> {
        let Some(queue) = self.queues.get_mut(&address).filter(|q| !q.is_empty()) else {
            // No one is waiting: the mutex is free.
            word.fetch_and(!LOCKED);
            self.queues.remove(&address);
            return Vec::new();
        };
        let old = word.fetch_or(LOCKED);
        let woken: Vec<Arc<Waiter>> = if flags & UNBLOCK_ALL != 0 || old & DISABLED != 0 {
            let all = queue.drain(..).collect();
            self.queues.remove(&address);
            word.fetch_and(!WAITING);
            all
        } else {
            let first: Vec<_> = queue.pop_front().into_iter().collect();
            if queue.is_empty() {
                self.queues.remove(&address);
                word.fetch_and(!WAITING);
            }
            first
        };
        for waiter in &woken {
            waiter.state.store(1, Ordering::Release);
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
}
