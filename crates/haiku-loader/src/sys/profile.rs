//! The profiler's sampling timers (`debug/user_debugger.cpp`:
//! `schedule_profiling_timer`, `profiling_event`): a POSIX timer on a
//! thread's own user-time clock, which signals that thread, and the
//! interrupted registers its handler samples.
//!
//! The kernel arms a thread's timer while the thread runs on a CPU and
//! cancels it when it leaves (`user_debug_thread_scheduled`,
//! `user_debug_thread_unscheduled`), so the interval is CPU time. The
//! host's per-thread user-time clock (`CPUCLOCK_VIRT`) advances only while
//! the thread runs its own code, and its timers expire at the tick that
//! finds the thread there, so the signal comes on the way back to user
//! code, never in the middle of a system call: no call is interrupted
//! (the scheduler clock, `CPUCLOCK_SCHED`, also counts time in the kernel,
//! and would end non-restartable host waits, `poll` or `nanosleep`, with
//! `EINTR`). The price is the tick's resolution: at most one sample per
//! tick, whatever the interval.

use std::{
    ffi::{c_int, c_void},
    sync::OnceLock,
};

/// The user-time clock of thread `tid`: the host kernel's encoding
/// (`MAKE_THREAD_CPUCLOCK(tid, CPUCLOCK_VIRT)` in
/// `include/linux/posix-timers.h`: the complemented id shifted by three,
/// with the per-thread bit 4 and the user-time clock 1).
fn thread_cpu_clock(tid: i32) -> libc::clockid_t {
    (!tid).wrapping_shl(3) | 5
}

/// A timer that sends `signal` to one thread each `interval` of its CPU
/// time; deleted when dropped.
#[derive(Debug)]
pub struct Timer(libc::timer_t);

// SAFETY: a timer_t is the host kernel's timer id, which any thread of
// the process may arm or delete; the loader uses each from one thread at a
// time (the nub thread, under the profile table's lock).
unsafe impl Send for Timer {}

impl Timer {
    /// A timer for thread `tid`, armed to fire every `interval_us`
    /// microseconds of that thread's CPU time. `None` when the host refuses
    /// (the thread is gone, or no timer is left).
    pub fn start(tid: i32, signal: c_int, interval_us: i64) -> Option<Self> {
        // SAFETY: an all-zero sigevent is a valid value (integers and a
        // union of an integer and a pointer).
        let mut event: libc::sigevent = unsafe { std::mem::zeroed() };
        event.sigev_notify = libc::SIGEV_THREAD_ID;
        event.sigev_signo = signal;
        event.sigev_notify_thread_id = tid;
        let mut id: libc::timer_t = std::ptr::null_mut();
        // SAFETY: both pointers are to live locals for the call;
        // timer_create writes the new timer's id into `id`.
        if unsafe { libc::timer_create(thread_cpu_clock(tid), &raw mut event, &raw mut id) } != 0 {
            return None;
        }
        let timer = Self(id);
        let interval = libc::timespec {
            tv_sec: interval_us.div_euclid(1_000_000),
            tv_nsec: interval_us.rem_euclid(1_000_000).saturating_mul(1000),
        };
        let spec = libc::itimerspec {
            it_interval: interval,
            it_value: interval,
        };
        // SAFETY: `timer.0` is the timer just created; `spec` is a live
        // local; no old value is asked for.
        let armed =
            unsafe { libc::timer_settime(timer.0, 0, &raw const spec, std::ptr::null_mut()) };
        (armed == 0).then_some(timer)
    }

    /// Gives up the timer without deleting it: in a forked child, which
    /// does not inherit the parent's timers.
    pub fn forget(self) {
        std::mem::forget(self);
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        // SAFETY: the timer is this value's own, deleted once here; a
        // signal it already queued is still delivered, which the handler
        // tolerates (it samples only a thread whose profile is live).
        unsafe { libc::timer_delete(self.0) };
    }
}

/// What a hit does with the interrupted instruction and frame pointers;
/// called in the signal handler, so it must be async-signal-safe.
pub type OnHit = fn(pc: usize, fp: usize);

static ON_HIT: OnceLock<OnHit> = OnceLock::new();

/// The timer signal's handler: hands the interrupted registers to the
/// function [`install`] was given.
extern "C" fn handler(_signal: c_int, _info: *mut libc::siginfo_t, context: *mut c_void) {
    if let Some(on_hit) = ON_HIT.get() {
        // SAFETY: `context` is the ucontext_t the host kernel passed to
        // this SA_SIGINFO handler, which is running.
        let (pc, fp) = unsafe { interrupted(context) };
        on_hit(pc, fp);
    }
}

/// Installs the handler of `signal` for the sampling timers, calling
/// `on_hit` for each hit (`SA_RESTART`: an interrupted call goes on). The
/// first `on_hit` given stays.
pub fn install(signal: c_int, on_hit: OnHit) -> bool {
    let _ = ON_HIT.set(on_hit);
    super::signals::install(signal, handler, libc::SA_RESTART)
}

/// The instruction pointer and frame pointer of the code a signal
/// interrupted, from the handler's third argument.
///
/// # Safety
///
/// `context` is the `ucontext_t` the host kernel passed to an `SA_SIGINFO`
/// handler that is still running.
unsafe fn interrupted(context: *mut c_void) -> (usize, usize) {
    let context = context.cast::<libc::ucontext_t>().cast_const();
    if context.is_null() {
        return (0, 0);
    }
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: the caller's contract: a live ucontext_t, whose gregs
        // the kernel filled for the interrupted code.
        let gregs = unsafe { (*context).uc_mcontext.gregs };
        let at = |index: c_int| {
            usize::try_from(index)
                .ok()
                .and_then(|i| gregs.get(i))
                .and_then(|&value| usize::try_from(value.cast_unsigned()).ok())
                .unwrap_or(0)
        };
        (at(libc::REG_RIP), at(libc::REG_RBP))
    }
    #[cfg(target_arch = "aarch64")]
    {
        // SAFETY: the caller's contract: a live ucontext_t, whose
        // mcontext the kernel filled for the interrupted code; x29 is the
        // frame pointer (AAPCS64).
        let (pc, regs) = unsafe { ((*context).uc_mcontext.pc, (*context).uc_mcontext.regs) };
        let fp = regs.get(29).copied().unwrap_or(0);
        (
            usize::try_from(pc).unwrap_or(0),
            usize::try_from(fp).unwrap_or(0),
        )
    }
}
