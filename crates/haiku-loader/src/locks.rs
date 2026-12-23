//! The loader's locks (docs/rust/LOADER.md §1.3, rules 1, 2 and 6).
//!
//! [`SignalMutex`] blocks the guest's signals while held, so a guest
//! handler never runs on top of a held lock; [`RawLock`] is a lock the
//! guest holds across calls (a subsystem lock, the reserved-range lock),
//! with no guard. Lock order, outermost first, which `fork` follows:
//! the reserved-range lock, then the reservations, the directory table, the
//! user mutex table, the thread table, the semaphore table, the id maps, the
//! debugger's state, its profiles, the unhandled-message set, the subsystem
//! table. The subsystem locks themselves are the guest's and are not taken
//! (one held by another thread stays held in the child, as a user mutex
//! would). No `SignalMutex` is held across a wait or a servercall; the
//! reserved-range lock is monika's and spans its calls.

use std::sync::{
    Mutex, MutexGuard, PoisonError,
    atomic::{AtomicI32, AtomicU32, Ordering},
};

use crate::sys::{futex, proc, signals::Blocked};

/// A mutex taken with the guest's signals blocked.
#[derive(Debug)]
pub struct SignalMutex<T>(Mutex<T>);

/// A held [`SignalMutex`]: the guard, then the blocked section (dropped
/// in that order: unlock, then unblock).
#[derive(Debug)]
pub struct Held<'a, T> {
    guard: MutexGuard<'a, T>,
    _blocked: Blocked,
}

impl<T> std::ops::Deref for Held<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> std::ops::DerefMut for Held<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

impl<T> SignalMutex<T> {
    /// A new mutex.
    pub const fn new(value: T) -> Self {
        Self(Mutex::new(value))
    }

    /// Blocks signals, then locks. A poisoned lock (impossible with
    /// `panic = "abort"`) is taken as it is.
    pub fn lock(&self) -> Held<'_, T> {
        let blocked = Blocked::new();
        Held {
            guard: self.0.lock().unwrap_or_else(PoisonError::into_inner),
            _blocked: blocked,
        }
    }
}

/// A lock with no guard: `lock` and `unlock` may be separate hostcalls. It
/// records its owner, so `fork` can take it unless the forking thread
/// holds it already.
#[derive(Debug, Default)]
pub struct RawLock {
    /// 0 free, 1 held, 2 held with waiters.
    state: AtomicU32,
    owner: AtomicI32,
}

impl RawLock {
    /// A free lock.
    pub const fn new() -> Self {
        Self {
            state: AtomicU32::new(0),
            owner: AtomicI32::new(0),
        }
    }

    /// Takes the lock, waiting as long as needed (a futex mutex).
    pub fn lock(&self) {
        if self
            .state
            .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            while self.state.swap(2, Ordering::Acquire) != 0 {
                futex::wait(&self.state, 2, None);
            }
        }
        self.owner.store(proc::tid(), Ordering::Relaxed);
    }

    /// Releases the lock (by whoever holds it, as the C++ loader's mutex).
    pub fn unlock(&self) {
        self.owner.store(0, Ordering::Relaxed);
        if self.state.swap(0, Ordering::Release) == 2 {
            futex::wake(&self.state, 1);
        }
    }

    /// In a forked child: a lock the forking thread (`parent`) held is now
    /// held by the child's thread (`child`).
    pub fn rebind(&self, parent: i32, child: i32) {
        let _ = self
            .owner
            .compare_exchange(parent, child, Ordering::Relaxed, Ordering::Relaxed);
    }

    /// Whether the calling thread holds the lock.
    pub fn held_here(&self) -> bool {
        self.state.load(Ordering::Relaxed) != 0 && self.owner.load(Ordering::Relaxed) == proc::tid()
    }
}
