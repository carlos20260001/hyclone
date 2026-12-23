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

/// Marks the user mutex waiter whose `Arc` is at `waiter` gone, unless the
/// mutex was handed to it first (`usermutex::Waiter::leave`). For the kill
/// handler, on the waiting thread only: that thread's waiting frame owns an
/// `Arc` of the waiter and is abandoned, never dropped, by the kill, so the
/// waiter stays allocated. Async-signal-safe.
pub fn leave_waiter(waiter: usize) {
    // SAFETY: `waiter` is the address of an `Arc<Waiter>`'s value, kept alive
    // as documented above; `leave` is one atomic operation on it.
    let waiter = unsafe {
        &*std::ptr::with_exposed_provenance::<hyclone_loader_core::usermutex::Waiter>(waiter)
    };
    waiter.leave();
}
