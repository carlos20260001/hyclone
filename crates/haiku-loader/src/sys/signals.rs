//! Signal masks and handlers (docs/rust/LOADER.md §1.3, rules 1 and 2).
//!
//! Loader code runs with the catchable asynchronous signals blocked, as a
//! kernel call does: [`Blocked`] counts nested sections per thread; the
//! outermost saves the guest's mask and the last one restores it. Only
//! [`wait`] at the outermost level lets the guest's handlers run, for the
//! duration of a wait that holds nothing.

use std::{cell::Cell, ffi::c_int, marker::PhantomData};

// SAFETY: sigset_t is an array of integers; all zero bits is the empty set
// (what sigemptyset writes on Linux).
const EMPTY: libc::sigset_t = unsafe { std::mem::zeroed() };

thread_local! {
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    static SAVED: Cell<libc::sigset_t> = const { Cell::new(EMPTY) };
}

/// The synchronous signals a fault raises; blocking them would turn a
/// fault into the default action, so they stay deliverable.
const SYNCHRONOUS: [c_int; 5] = [
    libc::SIGSEGV,
    libc::SIGBUS,
    libc::SIGILL,
    libc::SIGFPE,
    libc::SIGTRAP,
];

/// Every signal but the synchronous ones.
fn blockable() -> libc::sigset_t {
    let mut set = EMPTY;
    // SAFETY: `set` is a local sigset_t; sigfillset and sigdelset only
    // write into it.
    unsafe {
        libc::sigfillset(&raw mut set);
        for signal in SYNCHRONOUS {
            libc::sigdelset(&raw mut set, signal);
        }
    }
    set
}

/// `set` without `signal`.
fn without(mut set: libc::sigset_t, signal: c_int) -> libc::sigset_t {
    // SAFETY: `set` is a local sigset_t; sigdelset only writes into it.
    unsafe { libc::sigdelset(&raw mut set, signal) };
    set
}

/// Every blockable signal but `SIGKILLTHR` (`SIGRTMIN + 0`): the mask of a
/// thread waiting to be resumed, which only a kill may end.
pub fn kill_only() -> libc::sigset_t {
    without(blockable(), libc::SIGRTMIN())
}

/// The mask of a thread stopped by the server (`requests`): every blockable
/// signal but `SIGKILLTHR` and `open`, the request signal that continues
/// it. A suspended thread runs no handler of the guest's until it is
/// resumed (`signal.cpp:handle_signals`).
pub fn stopped(open: c_int) -> libc::sigset_t {
    without(kill_only(), open)
}

/// The value a queued signal (`SI_QUEUE`, `sigqueue(3)`) carries, from the
/// siginfo the kernel passed an `SA_SIGINFO` handler; `None` for any other
/// signal. Async-signal-safe.
pub fn queued_value(info: *const libc::siginfo_t) -> Option<usize> {
    // SAFETY: the kernel passes an `SA_SIGINFO` handler a valid siginfo,
    // or none.
    let info = unsafe { info.as_ref() }?;
    if info.si_code != libc::SI_QUEUE {
        return None;
    }
    // SAFETY: for `SI_QUEUE` the kernel filled the queued-signal fields,
    // `si_value` among them.
    Some(unsafe { info.si_value() }.sival_ptr.addr())
}

/// Waits for a signal with `mask` in force, and returns once a handler
/// has run (`sigsuspend`). Async-signal-safe.
pub fn suspend(mask: &libc::sigset_t) {
    // SAFETY: `mask` is a valid sigset_t for the call; sigsuspend only
    // reads it, and always returns -1 with EINTR once a handler has run.
    unsafe { libc::sigsuspend(mask) };
}

/// The set loader sections block (for `jump::enter`'s epilogue).
pub fn blocked_set() -> libc::sigset_t {
    blockable()
}

/// glibc's internal signals (`SIGCANCEL` 32, `SIGSETXID` 33): never left
/// blocked by a raw mask, or `setuid` across threads and cancellation
/// would hang. glibc's own `pthread_sigmask` drops them from any set it is
/// given; the raw `rt_sigprocmask` of `jump::enter` does not, so its mask
/// is cleaned first.
pub fn without_internal(mut set: libc::sigset_t) -> libc::sigset_t {
    // SAFETY: `set` is a local sigset_t; sigdelset only writes into it.
    unsafe {
        libc::sigdelset(&raw mut set, 32);
        libc::sigdelset(&raw mut set, 33);
    }
    set
}

/// How many loader sections the calling thread is in.
pub fn depth() -> u32 {
    DEPTH.get()
}

/// Blocks `set` and returns the mask before.
fn block(set: &libc::sigset_t) -> libc::sigset_t {
    let mut old = EMPTY;
    // SAFETY: both pointers are to live locals or the caller's set for the
    // call; pthread_sigmask cannot fail with SIG_BLOCK and valid pointers.
    unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, set, &raw mut old) };
    old
}

/// Sets the calling thread's mask to `set`.
pub fn set_mask(set: &libc::sigset_t) {
    // SAFETY: `set` is a valid sigset_t for the call; no old mask is asked.
    unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, set, std::ptr::null_mut()) };
}

/// Enters a blocked section (see [`Blocked`]) without a guard, for a lock
/// held across hostcalls (the reserved-range lock); [`release`] leaves it.
pub fn hold() {
    let depth = DEPTH.get();
    if depth == 0 {
        SAVED.set(block(&blockable()));
    }
    DEPTH.set(depth.saturating_add(1));
}

/// Leaves a section [`hold`] entered.
pub fn release() {
    let depth = DEPTH.get();
    if depth == 0 {
        return;
    }
    DEPTH.set(depth.saturating_sub(1));
    if depth == 1 {
        set_mask(&SAVED.get());
    }
}

/// A section of loader code with the guest's signals blocked. Not `Send`:
/// it belongs to its thread.
#[derive(Debug)]
pub struct Blocked {
    _thread: PhantomData<*const ()>,
}

impl Blocked {
    /// Enters a section.
    pub fn new() -> Self {
        hold();
        Self {
            _thread: PhantomData,
        }
    }
}

impl Drop for Blocked {
    fn drop(&mut self) {
        release();
    }
}

/// Runs `wait`, a blocking wait, with the guest's mask back if this is the
/// outermost section (nothing else held), so that handlers can run and
/// interrupt it; inside a nested section it stays blocked.
pub fn wait<R>(wait: impl FnOnce() -> R) -> R {
    if DEPTH.get() != 1 {
        return wait();
    }
    DEPTH.set(0);
    set_mask(&SAVED.get());
    let result = wait();
    SAVED.set(block(&blockable()));
    DEPTH.set(1);
    result
}

/// Runs `wait`, a wait that only a kill may end, with `SIGKILLTHR` and the
/// loader's signal `open` (its request signal, whose handler only writes a
/// pipe) open if this is the outermost section; every guest handler waits
/// until the section ends. The kernel leaves a wait without
/// `B_CAN_INTERRUPT` to its object or a kill (`thread.h:
/// thread_is_interrupted`) and runs the handlers of the signals that came
/// meanwhile once the call returns (`signal.cpp:handle_signals`). Inside a
/// nested section it stays blocked. Async-signal-safe.
pub fn wait_for_kill<R>(open: c_int, wait: impl FnOnce() -> R) -> R {
    if DEPTH.get() != 1 {
        return wait();
    }
    set_mask(&without(kill_only(), open));
    let result = wait();
    reblock();
    result
}

/// The guest's mask: the saved one inside a section, else the current one.
pub fn guest_mask() -> libc::sigset_t {
    if DEPTH.get() > 0 {
        return SAVED.get();
    }
    let mut old = EMPTY;
    // SAFETY: a null set only reads the mask into the local `old`.
    unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), &raw mut old) };
    old
}

/// Whether the calling thread runs on its alternate signal stack (in a
/// handler installed with `SA_ONSTACK`). Async-signal-safe.
pub fn on_altstack() -> bool {
    // SAFETY: a zeroed stack_t is a valid value; sigaltstack with no new
    // stack only writes the current one into the local.
    unsafe {
        let mut current: libc::stack_t = std::mem::zeroed();
        libc::sigaltstack(std::ptr::null(), &raw mut current) == 0
            && current.ss_flags & libc::SS_ONSTACK != 0
    }
}

/// A `SA_SIGINFO` handler.
pub type Handler = extern "C" fn(c_int, *mut libc::siginfo_t, *mut libc::c_void);

/// Installs `handler` for `signal` with `flags` (plus `SA_SIGINFO`), every
/// signal blocked while it runs. Checks nothing about `handler`, which
/// must be async-signal-safe.
pub fn install(signal: c_int, handler: Handler, flags: c_int) -> bool {
    // SAFETY: the action is fully initialised (zeroed, then the handler, a
    // full mask and the flags); sigaction copies it.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handler as usize;
        action.sa_flags = flags | libc::SA_SIGINFO;
        libc::sigfillset(&raw mut action.sa_mask);
        libc::sigaction(signal, &raw const action, std::ptr::null_mut()) == 0
    }
}

/// Ends the process with `signal`'s default action: resets the handler,
/// unblocks the signal and sends it to the calling thread; `_exit(1)` if
/// the process survives. Async-signal-safe.
pub fn die_by(signal: c_int) -> ! {
    // SAFETY: sigaction with a zeroed action (SIG_DFL, no flags) and a
    // local set; tgkill to this thread; _exit never returns.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = libc::SIG_DFL;
        libc::sigaction(signal, &raw const action, std::ptr::null_mut());
        let mut set = EMPTY;
        libc::sigaddset(&raw mut set, signal);
        libc::pthread_sigmask(libc::SIG_UNBLOCK, &raw const set, std::ptr::null_mut());
        libc::syscall(
            libc::SYS_tgkill,
            libc::getpid(),
            libc::syscall(libc::SYS_gettid),
            signal,
        );
        libc::_exit(1)
    }
}

/// After [`super::jump::leave`] abandoned the frames that held sections:
/// no section is open any more, and the thread, which runs no guest code
/// again, keeps every signal blocked.
pub fn reset_after_leave() {
    let _ = block(&blockable());
    DEPTH.set(0);
}

/// Blocks the blockable signals again inside a section, after code that
/// had to set the guest's mask and came back (a failed `execve`).
pub fn reblock() {
    let _ = block(&blockable());
}
