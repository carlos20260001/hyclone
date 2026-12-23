//! Futex waits on loader-owned words (user mutex waiters, thread start).

use std::sync::atomic::AtomicU32;

/// How a wait ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wake {
    /// Woken, or the word was not `expected` any more.
    Woken,
    /// The timeout passed.
    TimedOut,
    /// A signal handler ran.
    Interrupted,
}

/// Waits while `word` holds `expected`, at most `timeout_us` microseconds
/// (`None`: no limit).
pub fn wait(word: &AtomicU32, expected: u32, timeout_us: Option<i64>) -> Wake {
    let timeout = timeout_us.map(|us| libc::timespec {
        tv_sec: us.max(0) / 1_000_000,
        tv_nsec: (us.max(0) % 1_000_000) * 1000,
    });
    let timeout_ptr = timeout
        .as_ref()
        .map_or(std::ptr::null(), std::ptr::from_ref);
    // SAFETY: `word` is a live AtomicU32 (a u32 in memory) for the call; the
    // timeout, if any, is a local timespec.
    let r = unsafe {
        libc::syscall(
            libc::SYS_futex,
            word.as_ptr(),
            libc::FUTEX_WAIT | libc::FUTEX_PRIVATE_FLAG,
            expected,
            timeout_ptr,
        )
    };
    if r == 0 {
        return Wake::Woken;
    }
    match super::errno() {
        libc::ETIMEDOUT => Wake::TimedOut,
        libc::EINTR => Wake::Interrupted,
        _ => Wake::Woken,
    }
}

/// Wakes up to `count` waiters on the futex word at `address`, which may
/// be gone by now (the kernel only compares addresses; nothing is read).
pub fn wake_address(address: usize, count: i32) {
    // SAFETY: FUTEX_WAKE takes the address as a key and reads no memory.
    unsafe {
        libc::syscall(
            libc::SYS_futex,
            address,
            libc::FUTEX_WAKE | libc::FUTEX_PRIVATE_FLAG,
            count,
        );
    }
}

/// Wakes up to `count` waiters on `word`.
pub fn wake(word: &AtomicU32, count: i32) {
    // SAFETY: `word` is a live AtomicU32 for the call; FUTEX_WAKE reads
    // nothing else.
    unsafe {
        libc::syscall(
            libc::SYS_futex,
            word.as_ptr(),
            libc::FUTEX_WAKE | libc::FUTEX_PRIVATE_FLAG,
            count,
        );
    }
}

/// The calling thread's user mutex wait, if it is in one: the mutex's
/// address and a reference to its waiter, owned by the slot. A wait that
/// is left without its code running (a kill, a guest handler jumping out)
/// leaves the slot set, still owning its reference, so the waiter stays
/// allocated until the next call takes it out ([`take`]).
pub mod wait_slot {
    use std::{cell::Cell, marker::PhantomData, sync::Arc};

    use hyclone_loader_core::usermutex::Waiter;

    thread_local! {
        static SLOT: Cell<(usize, *const Waiter)> = const { Cell::new((0, std::ptr::null())) };
    }

    /// A wait in progress; dropping it ends the wait's hold on the slot.
    #[derive(Debug)]
    pub struct Guard {
        _thread: PhantomData<*const ()>,
    }

    /// Records the wait for `waiter` on the mutex at `address`; the slot
    /// holds a reference of its own. A wait recorded before is replaced
    /// (the caller takes it out first).
    pub fn enter(address: usize, waiter: &Arc<Waiter>) -> Guard {
        let old = SLOT.replace((address, Arc::into_raw(Arc::clone(waiter))));
        if !old.1.is_null() {
            // SAFETY: the slot owned this reference (from Arc::into_raw).
            drop(unsafe { Arc::from_raw(old.1) });
        }
        Guard {
            _thread: PhantomData,
        }
    }

    /// Takes the recorded wait out, with the slot's reference.
    pub fn take() -> Option<(usize, Arc<Waiter>)> {
        let (address, waiter) = SLOT.replace((0, std::ptr::null()));
        // SAFETY: a non-null pointer in the slot is a reference the slot
        // owns (from Arc::into_raw in `enter`), handed over here once.
        (!waiter.is_null()).then(|| (address, unsafe { Arc::from_raw(waiter) }))
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            drop(take());
        }
    }

    /// For the kill handler: the recorded waiter, if any, is marked gone
    /// unless it was handed the mutex (`Waiter::leave`). Async-signal-safe:
    /// one atomic operation; nothing is freed.
    pub fn leave() {
        let (_, waiter) = SLOT.get();
        if !waiter.is_null() {
            // SAFETY: the slot owns a reference to this waiter (see
            // `enter`), so it is allocated; the handler runs on this thread,
            // whose normal code cannot be dropping it meanwhile (signals are
            // blocked except inside the wait).
            unsafe { (*waiter).leave() };
        }
    }
}
