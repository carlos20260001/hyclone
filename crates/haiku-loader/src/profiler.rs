//! The profiler's samples (`debug/user_debugger.cpp`: `profiling_event`,
//! `profiling_do_sample`): each profiled thread has a slot here, filled by
//! its sampling timer's signal handler with the interrupted instruction
//! pointer and the return addresses of the frames above it.
//!
//! The handler runs on the profiled thread, at any point of its guest
//! code (the loader's own code blocks the signal, `sys::signals::Blocked`),
//! so it touches only these static slots, through atomics, and reads the
//! stack with the host kernel's copy (`sys::guest`): no lock, no
//! allocation. The nub thread hands a slot out, takes its samples and
//! gives it back; a slot's `state` says who may touch its samples:
//!
//! - `FREE`: nobody (the handler finds no live slot for its thread);
//! - `ACTIVE`: the handler may claim it (`ACTIVE` → `WRITING` → `ACTIVE`);
//! - `WRITING`: the handler is adding a sample;
//! - `TAKING`: the nub is setting it up or reading it.
//!
//! The nub moves `ACTIVE` → `TAKING` only between two samples (it waits
//! while the state is `WRITING`, which lasts a few system calls), so the
//! two never touch the samples at once.
//!
//! The kernel writes the samples into the debugger's sample area, which it
//! clones into itself. A team's loader cannot map its debugger's memory,
//! so the nub copies them there through the server (`write_debugger_area`)
//! when the profile stops; samples that do not fit in a slot are counted
//! as dropped ticks, as the kernel counts those that do not fit in the
//! area (no `B_DEBUGGER_MESSAGE_PROFILER_UPDATE` is sent while a profile
//! runs: docs/rust/LOADER.md §7).

use std::{
    ffi::c_int,
    sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering},
};

use crate::sys::{guest, proc, profile};

/// How many threads can be sampled at once (the system's profiler,
/// `profile`, follows a team's threads; the kernel-behaviour suite profiles
/// at most 64).
pub const SLOTS: usize = 64;

/// The samples a slot holds (`addr_t` each): 32 KiB.
pub const CAPACITY: usize = 4096;

/// `B_DEBUG_STACK_TRACE_DEPTH` (`headers/private/kernel/user_debugger.h`).
pub const MAX_STACK_DEPTH: usize = 128;

const FREE: u32 = 0;
const ACTIVE: u32 = 1;
const WRITING: u32 = 2;
const TAKING: u32 = 3;

/// One thread's samples.
struct Slot {
    state: AtomicU32,
    /// The profiled thread.
    tid: AtomicI32,
    /// Entries per hit (with the count's, for a variable depth).
    depth: AtomicUsize,
    variable: AtomicBool,
    /// How many entries may be used (the area's size, at most
    /// [`CAPACITY`]).
    limit: AtomicUsize,
    count: AtomicUsize,
    dropped: AtomicU32,
    samples: [AtomicU64; CAPACITY],
}

impl Slot {
    const fn new() -> Self {
        Self {
            state: AtomicU32::new(FREE),
            tid: AtomicI32::new(-1),
            depth: AtomicUsize::new(1),
            variable: AtomicBool::new(false),
            limit: AtomicUsize::new(0),
            count: AtomicUsize::new(0),
            dropped: AtomicU32::new(0),
            samples: [const { AtomicU64::new(0) }; CAPACITY],
        }
    }

    /// Claims the slot for the nub: waits while a sample is being added,
    /// a few system calls' time, but not for ever: a thread stopped by the
    /// host in its handler (`SIGSTOP`, a tracer) would hold the slot
    /// `WRITING`. False when it gave up (after about 100 ms): the slot is
    /// then the handler's until it finishes, and is taken back by a later
    /// [`Sampler::start`] (its thread is set to -1, so the handler finds it
    /// no longer its own).
    fn take(&self) -> bool {
        for attempt in 0..200u32 {
            match self
                .state
                .compare_exchange(ACTIVE, TAKING, Ordering::Acquire, Ordering::Relaxed)
            {
                Err(WRITING) if attempt < 100 => std::thread::yield_now(),
                Err(WRITING) => std::thread::sleep(std::time::Duration::from_millis(1)),
                // TAKING already, or FREE: only the nub moves a slot out of
                // FREE, and it holds the slot it asks for (see `Sampler`).
                _ => return true,
            }
        }
        false
    }
}

static TABLE: [Slot; SLOTS] = [const { Slot::new() }; SLOTS];

/// What a stopped profile collected.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Collected {
    /// The entries, as the kernel lays them out in the sample area.
    pub samples: Vec<u64>,
    /// Hits that found no room.
    pub dropped: u32,
}

/// A thread's sampling: its slot and its timer. Owned by the nub's profile
/// table; dropping it stops the timer and frees the slot.
#[derive(Debug)]
pub struct Sampler {
    slot: usize,
    timer: Option<profile::Timer>,
}

/// The profiler's signal: `SIGRTMIN + 4`, the fifth of the realtime
/// signals the loader keeps (`shared_headers/extended_signal.h`).
pub fn signal() -> c_int {
    libc::SIGRTMIN().saturating_add(4)
}

impl Sampler {
    /// Starts sampling thread `tid` every `interval` microseconds of its CPU
    /// time, `depth` entries per hit (`variable`: the first is the count),
    /// into at most `area_size` bytes. `None` when no slot is free or the
    /// host gives no timer.
    pub fn start(
        tid: i32,
        interval: i64,
        depth: usize,
        variable: bool,
        area_size: usize,
    ) -> Option<Self> {
        // A free slot, or one given up while its handler wrote (no thread,
        // and `ACTIVE` again once that handler finished).
        let slot = TABLE.iter().position(|s| {
            s.state
                .compare_exchange(FREE, TAKING, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
                || (s.tid.load(Ordering::Relaxed) == -1
                    && s.state
                        .compare_exchange(ACTIVE, TAKING, Ordering::Acquire, Ordering::Relaxed)
                        .is_ok())
        })?;
        let s = TABLE.get(slot)?;
        s.tid.store(tid, Ordering::Relaxed);
        s.depth
            .store(depth.clamp(1, MAX_STACK_DEPTH + 1), Ordering::Relaxed);
        s.variable.store(variable, Ordering::Relaxed);
        s.limit.store(
            (area_size / size_of::<u64>()).min(CAPACITY),
            Ordering::Relaxed,
        );
        s.count.store(0, Ordering::Relaxed);
        s.dropped.store(0, Ordering::Relaxed);
        s.state.store(ACTIVE, Ordering::Release);
        let mut sampler = Self { slot, timer: None };
        sampler.timer = Some(profile::Timer::start(tid, signal(), interval)?);
        Some(sampler)
    }

    /// Stops the timer and takes what was collected.
    pub fn stop(mut self) -> Collected {
        self.timer = None;
        let Some(s) = TABLE.get(self.slot) else {
            return Collected::default();
        };
        if !s.take() {
            return Collected::default();
        }
        let count = s.count.load(Ordering::Relaxed).min(CAPACITY);
        let samples = s
            .samples
            .iter()
            .take(count)
            .map(|v| v.load(Ordering::Relaxed))
            .collect();
        Collected {
            samples,
            dropped: s.dropped.load(Ordering::Relaxed),
        }
        // `self` drops here and frees the slot.
    }

    /// In a forked child: the timer is the parent's (timers are not
    /// inherited); the slot is freed by [`reset_after_fork`], without
    /// waiting (a thread of the parent may have been adding a sample, and
    /// is not in the child).
    pub fn forget(mut self) {
        if let Some(timer) = self.timer.take() {
            timer.forget();
        }
        std::mem::forget(self);
    }
}

/// In a forked child, whose only thread is the one that forked: no slot is
/// in use, whatever state the parent's threads left it in.
pub fn reset_after_fork() {
    for s in &TABLE {
        s.tid.store(-1, Ordering::Relaxed);
        s.state.store(FREE, Ordering::Release);
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        self.timer = None;
        if let Some(s) = TABLE.get(self.slot) {
            let taken = s.take();
            s.tid.store(-1, Ordering::Relaxed);
            if taken {
                s.state.store(FREE, Ordering::Release);
            }
        }
    }
}

/// The return addresses of the interrupted code: its instruction pointer,
/// then the frames' return addresses along the frame-pointer chain, while
/// it climbs the stack. At most `out.len()`; returns how many.
fn stack_trace(pc: usize, mut frame: usize, out: &mut [u64]) -> usize {
    let Some((first, rest)) = out.split_first_mut() else {
        return 0;
    };
    *first = u64::try_from(pc).unwrap_or(0);
    let mut n = 1;
    for entry in rest {
        if frame == 0 || !frame.is_multiple_of(size_of::<usize>()) {
            break;
        }
        // A frame is the caller's frame pointer, then the return address.
        let next = guest::read(std::ptr::with_exposed_provenance::<i64>(frame));
        let ret = frame
            .checked_add(size_of::<usize>())
            .and_then(|at| guest::read(std::ptr::with_exposed_provenance::<i64>(at)));
        let (Some(next), Some(ret)) = (next, ret) else {
            break;
        };
        let (next, ret) = (next.cast_unsigned(), ret.cast_unsigned());
        if ret == 0 {
            break;
        }
        *entry = ret;
        n += 1;
        match usize::try_from(next) {
            Ok(next) if next > frame => frame = next,
            _ => break,
        }
    }
    n
}

/// Adds one hit to `s`, as `profiling_do_sample` does: a fixed depth
/// fills `depth` entries (zeros past the trace), a variable one writes the
/// count and then the trace; a hit that does not fit is a dropped tick.
fn sample(s: &Slot, pc: usize, fp: usize) {
    let depth = s.depth.load(Ordering::Relaxed);
    let variable = s.variable.load(Ordering::Relaxed);
    let count = s.count.load(Ordering::Relaxed);
    let limit = s.limit.load(Ordering::Relaxed);
    if limit.saturating_sub(count) < depth {
        s.dropped.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let mut trace = [0u64; MAX_STACK_DEPTH + 1];
    let room = if variable {
        depth.saturating_sub(1)
    } else {
        depth
    };
    let n = trace.get_mut(..room).map_or(0, |t| stack_trace(pc, fp, t));
    let put = |at: usize, value: u64| {
        if let Some(cell) = s.samples.get(count.saturating_add(at)) {
            cell.store(value, Ordering::Relaxed);
        }
    };
    let used = if variable {
        put(0, u64::try_from(n).unwrap_or(0));
        for (i, &v) in trace.iter().take(n).enumerate() {
            put(i.saturating_add(1), v);
        }
        n.saturating_add(1)
    } else {
        for (i, &v) in trace.iter().take(depth).enumerate() {
            put(i, v);
        }
        depth
    };
    s.count.store(count.saturating_add(used), Ordering::Relaxed);
}

/// A sampling timer's hit on this thread (`profiling_event`), in its signal
/// handler. Async-signal-safe: atomics, `gettid` and `process_vm_readv`
/// only.
fn on_hit(pc: usize, fp: usize) {
    let tid = proc::tid();
    for s in &TABLE {
        if s.tid.load(Ordering::Relaxed) != tid {
            continue;
        }
        if s.state
            .compare_exchange(ACTIVE, WRITING, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            continue;
        }
        // The slot may have been given to another thread between the two
        // loads above; it is this thread's only if the id still matches.
        if s.tid.load(Ordering::Relaxed) == tid {
            sample(s, pc, fp);
        }
        s.state.store(ACTIVE, Ordering::Release);
        return;
    }
}

/// Installs the timers' handler (at start-up, and kept across `fork`). It
/// has `SA_RESTART`, though a user-time timer never interrupts a call
/// (`sys::profile`).
pub fn init() -> bool {
    profile::install(signal(), on_hit)
}
