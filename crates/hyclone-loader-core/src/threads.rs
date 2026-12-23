//! Guest threads' ends and who reclaims them (`wait_for_thread`,
//! `thread.cpp:wait_for_thread_etc`).
//!
//! The system lets any number of threads wait for one thread; each gets
//! its exit status. The host lets exactly one `pthread_join` a thread, after
//! which its descriptor (on the thread's stack) is gone. So waiters wait on
//! the thread's [`Exit`], which the thread sets as it ends, and the record
//! holding the host thread and its stack is taken out of the table once,
//! by whichever waiter gets there first: only that one joins and unmaps.

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicI32, AtomicU32, Ordering},
    },
};

/// A thread's end: [`Exit::done`] becomes 1 once [`Exit::value`] is set.
/// `done` is a futex word.
#[derive(Debug, Default)]
pub struct Exit {
    /// 0 while the thread runs, 1 once it has ended.
    pub done: AtomicU32,
    value: AtomicI32,
}

impl Exit {
    /// The thread ended with `value`. Async-signal-safe (two stores).
    pub fn finish(&self, value: i32) {
        self.value.store(value, Ordering::Relaxed);
        self.done.store(1, Ordering::Release);
    }

    /// The exit value, once the thread has ended.
    pub fn value(&self) -> Option<i32> {
        (self.done.load(Ordering::Acquire) == 1).then(|| self.value.load(Ordering::Relaxed))
    }
}

/// The threads not reclaimed yet: each one's [`Exit`] and what reclaiming
/// it needs (`R`: the host thread and the stack the loader allocated).
#[derive(Debug)]
pub struct Table<R> {
    threads: HashMap<i32, (Arc<Exit>, R)>,
}

impl<R> Default for Table<R> {
    fn default() -> Self {
        Self {
            threads: HashMap::new(),
        }
    }
}

impl<R> Table<R> {
    /// Files thread `tid`.
    pub fn insert(&mut self, tid: i32, exit: Arc<Exit>, record: R) {
        self.threads.insert(tid, (exit, record));
    }

    /// Thread `tid`'s end, for a waiter to wait on.
    pub fn exit_of(&self, tid: i32) -> Option<Arc<Exit>> {
        self.threads.get(&tid).map(|(exit, _)| Arc::clone(exit))
    }

    /// Takes thread `tid`'s record out, once it has ended: `Some` for one
    /// caller only.
    pub fn take_ended(&mut self, tid: i32) -> Option<R> {
        self.threads.get(&tid)?.0.value()?;
        self.threads.remove(&tid).map(|(_, record)| record)
    }

    /// Forgets every thread (in a forked child, where they do not exist).
    pub fn clear(&mut self) {
        self.threads.clear();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, atomic::AtomicUsize};

    use super::*;

    /// Two threads wait for one thread: both get its value, one reclaims it.
    #[test]
    fn two_waiters_one_reclaim() {
        let table = Arc::new(Mutex::new(Table::<&'static str>::default()));
        let exit = Arc::new(Exit::default());
        table
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(7, Arc::clone(&exit), "stack");
        let reclaimed = Arc::new(AtomicUsize::new(0));
        let waiters: Vec<_> = (0..2)
            .map(|_| {
                let table = Arc::clone(&table);
                let reclaimed = Arc::clone(&reclaimed);
                std::thread::spawn(move || {
                    let exit = table
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .exit_of(7);
                    let exit = exit?;
                    let value = loop {
                        if let Some(v) = exit.value() {
                            break v;
                        }
                        std::thread::yield_now();
                    };
                    if table
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take_ended(7)
                        .is_some()
                    {
                        reclaimed.fetch_add(1, Ordering::SeqCst);
                    }
                    Some(value)
                })
            })
            .collect();
        // Both waiters must have the exit before it is set, as two threads
        // waiting at once do.
        // The test, the table and the two waiters.
        while Arc::strong_count(&exit) < 4 {
            std::thread::yield_now();
        }
        assert!(
            table
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take_ended(7)
                .is_none()
        );
        exit.finish(42);
        let values: Vec<_> = waiters
            .into_iter()
            .map(|w| w.join().ok().flatten())
            .collect();
        assert_eq!(values, vec![Some(42), Some(42)]);
        assert_eq!(reclaimed.load(Ordering::SeqCst), 1);
    }
}
