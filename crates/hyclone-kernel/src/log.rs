//! Bounded logging (HARDENING.md, the common S item "no unbounded
//! logging"; ANTIPATTERNS.md pass 33).
//!
//! The server logs to its standard error stream, which is a terminal, the
//! journal or `server.log` in the runtime directory. Anything a guest can
//! trigger per call, per message or per retry must not log without bound:
//! a guest calling in a loop would fill the disk. A [`RateLimit`] lets a
//! burst through, then at most a few messages per window, and counts what
//! it dropped; the next message let through says how many were dropped.
//! [`shown`] bounds what a message shows of guest-controlled bytes and
//! escapes anything not printable.
//!
//! A message that repeats unchanged (a guest reporting the same missing
//! call at every start) is written the first time only: [`Repeats`]
//! remembers what was written (bounded) and counts the repeats, with one
//! summary line per window.
//!
//! A condition that persists (the server out of threads, a peer that keeps
//! failing) is a [`Condition`]: it is logged when it appears and when it
//! clears, never on each observation in between.
//!
//! The limiter's lock is a leaf held for a few instructions: the message
//! is written after it is released.

use std::{
    collections::HashSet,
    fmt,
    hash::{BuildHasher, RandomState},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// What a [`RateLimit`] decided for one message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Write the message; `suppressed` messages were dropped since the last
    /// one written (say so first when it is not 0).
    Write {
        /// How many messages were dropped before this one.
        suppressed: u64,
    },
    /// Drop the message (it is counted).
    Drop,
}

#[derive(Debug)]
struct State {
    burst_left: u32,
    window_start: Option<Instant>,
    in_window: u32,
    suppressed: u64,
}

/// A message budget: `burst` messages, then at most `per_window` messages
/// per `window`. The dropped count saturates, so it is bounded too.
#[derive(Debug)]
pub struct RateLimit {
    name: &'static str,
    per_window: u32,
    window: Duration,
    state: Mutex<State>,
}

impl RateLimit {
    /// A budget named `name` (shown in the dropped-count line).
    #[must_use]
    pub const fn new(name: &'static str, burst: u32, per_window: u32, window: Duration) -> Self {
        Self {
            name,
            per_window,
            window,
            state: Mutex::new(State {
                burst_left: burst,
                window_start: None,
                in_window: 0,
                suppressed: 0,
            }),
        }
    }

    /// The decision for one message at `now`.
    pub fn check_at(&self, now: Instant) -> Verdict {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.burst_left > 0 {
            state.burst_left -= 1;
            return Verdict::Write {
                suppressed: std::mem::take(&mut state.suppressed),
            };
        }
        let expired = state
            .window_start
            .is_none_or(|start| now.saturating_duration_since(start) >= self.window);
        if expired {
            state.window_start = Some(now);
            state.in_window = 0;
        }
        if state.in_window < self.per_window {
            state.in_window += 1;
            Verdict::Write {
                suppressed: std::mem::take(&mut state.suppressed),
            }
        } else {
            state.suppressed = state.suppressed.saturating_add(1);
            Verdict::Drop
        }
    }

    /// Writes `message` to the standard error stream if the budget allows,
    /// preceded by the dropped count when there is one.
    pub fn log(&self, message: fmt::Arguments<'_>) {
        if let Verdict::Write { suppressed } = self.check_at(Instant::now()) {
            if suppressed > 0 {
                eprintln!("({}: {suppressed} messages suppressed)", self.name);
            }
            eprintln!("{message}");
        }
    }
}

/// A condition logged on its transitions only: [`Condition::observe`]
/// writes when it appears, [`Condition::clear`] when it goes, with how
/// many times it was seen; nothing in between. One per condition and per
/// object; it starts clear, so nothing is carried over from an earlier run.
#[derive(Debug, Default)]
pub struct Condition {
    present: AtomicBool,
    seen: AtomicU64,
}

impl Condition {
    /// A clear condition.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            present: AtomicBool::new(false),
            seen: AtomicU64::new(0),
        }
    }

    /// The condition was seen; returns whether this is its appearance (and
    /// so whether `message` was written).
    pub fn observe(&self, message: fmt::Arguments<'_>) -> bool {
        // Saturating: a condition seen forever cannot wrap the count.
        let _ = self
            .seen
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1));
        let appeared = !self.present.swap(true, Ordering::AcqRel);
        if appeared {
            eprintln!("{message}");
        }
        appeared
    }

    /// The condition no longer holds; returns how many times it was seen
    /// if it was present (and the line, which `message` gets the count
    /// for, was written), or `None` if it was clear.
    pub fn clear(&self, message: impl FnOnce(u64) -> String) -> Option<u64> {
        if !self.present.swap(false, Ordering::AcqRel) {
            return None;
        }
        let seen = self.seen.swap(0, Ordering::Relaxed);
        eprintln!("{}", message(seen));
        Some(seen)
    }
}

/// What [`Repeats::check`] decided for one message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Repeat {
    /// Not seen before: write it.
    New,
    /// Written before: do not write it again. `summary` is the number of
    /// repeats dropped since the last summary when one is due (at most one
    /// per window), to be written as one line.
    Again {
        /// The repeats to report now, if a summary is due.
        summary: Option<u64>,
    },
}

#[derive(Debug)]
struct Seen {
    /// Made at the first message (`RandomState::new` is not const). The
    /// hash only tells messages apart: a collision hides one line.
    hasher: RandomState,
    hashes: HashSet<u64>,
    dropped: u64,
    last_summary: Option<Instant>,
}

/// The messages already written in this run, by a hash of their bytes, at
/// most `capacity` of them (beyond, new messages are written but not
/// remembered); repeats are counted, saturating.
#[derive(Debug)]
pub struct Repeats {
    capacity: usize,
    window: Duration,
    seen: Mutex<Option<Seen>>,
}

impl Repeats {
    /// Remembers up to `capacity` messages; one summary per `window`.
    #[must_use]
    pub const fn new(capacity: usize, window: Duration) -> Self {
        Self {
            capacity,
            window,
            seen: Mutex::new(None),
        }
    }

    /// The decision for `message` at `now`.
    pub fn check(&self, message: &[u8], now: Instant) -> Repeat {
        let mut guard = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        let seen = guard.get_or_insert_with(|| Seen {
            hasher: RandomState::new(),
            hashes: HashSet::new(),
            dropped: 0,
            last_summary: None,
        });
        let hash = seen.hasher.hash_one(message);
        if !seen.hashes.contains(&hash) {
            if seen.hashes.len() < self.capacity {
                seen.hashes.insert(hash);
            }
            return Repeat::New;
        }
        seen.dropped = seen.dropped.saturating_add(1);
        let due = seen
            .last_summary
            .is_none_or(|last| now.saturating_duration_since(last) >= self.window);
        if due {
            seen.last_summary = Some(now);
            Repeat::Again {
                summary: Some(std::mem::take(&mut seen.dropped)),
            }
        } else {
            Repeat::Again { summary: None }
        }
    }
}

/// At most `max` bytes of `bytes`, printable ASCII as is and every other
/// byte escaped (`\n`, `\xff`), with the number of bytes left out.
#[must_use]
pub fn shown(bytes: &[u8], max: usize) -> String {
    let head = bytes.get(..max).unwrap_or(bytes);
    let mut text = head.escape_ascii().to_string();
    if bytes.len() > head.len() {
        text.push_str(&format!("...[{} more bytes]", bytes.len() - head.len()));
    }
    text
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{Condition, RateLimit, Repeat, Repeats, Verdict, shown};

    #[test]
    fn repeats_are_written_once_and_summarised_per_window() {
        let repeats = Repeats::new(2, Duration::from_secs(60));
        let now = Instant::now();
        assert_eq!(repeats.check(b"stub: x", now), Repeat::New);
        assert_eq!(
            repeats.check(b"stub: x", now),
            Repeat::Again { summary: Some(1) }
        );
        // The same message on every pass of a loop: no line, no summary
        // until the window ends.
        for _ in 0..1000 {
            assert_eq!(
                repeats.check(b"stub: x", now),
                Repeat::Again { summary: None }
            );
        }
        assert_eq!(
            repeats.check(b"stub: x", now + Duration::from_secs(61)),
            Repeat::Again {
                summary: Some(1001)
            }
        );
        // Bounded: beyond the capacity, new messages are written but not
        // remembered.
        assert_eq!(repeats.check(b"b", now), Repeat::New);
        assert_eq!(repeats.check(b"c", now), Repeat::New);
        assert_eq!(repeats.check(b"c", now), Repeat::New);
    }

    #[test]
    fn a_condition_is_logged_when_it_appears_and_clears_only() {
        let condition = Condition::new();
        assert_eq!(condition.clear(|_| String::new()), None);
        // A persistent condition seen on every pass of a loop.
        let appearances = (0..10_000)
            .filter(|_| condition.observe(format_args!("down")))
            .count();
        assert_eq!(appearances, 1);
        assert_eq!(condition.clear(|n| format!("up after {n}")), Some(10_000));
        assert_eq!(condition.clear(|_| String::new()), None);
        // It can appear again, counted afresh.
        assert!(condition.observe(format_args!("down")));
        assert!(!condition.observe(format_args!("down")));
        assert_eq!(condition.clear(|n| format!("up after {n}")), Some(2));
    }

    #[test]
    fn a_burst_then_a_few_per_window_and_the_dropped_count() {
        let limit = RateLimit::new("test", 3, 2, Duration::from_secs(60));
        let start = Instant::now();
        let written = |verdicts: &[Verdict]| {
            verdicts
                .iter()
                .filter(|v| matches!(v, Verdict::Write { .. }))
                .count()
        };
        // A guest calling in a loop: 1000 messages in one instant.
        let first: Vec<Verdict> = (0..1000).map(|_| limit.check_at(start)).collect();
        assert_eq!(written(&first), 5);
        // Within the same window: nothing more.
        assert_eq!(
            limit.check_at(start + Duration::from_secs(30)),
            Verdict::Drop
        );
        // The next window lets two through, the first saying how many went.
        let later = start + Duration::from_secs(61);
        assert_eq!(limit.check_at(later), Verdict::Write { suppressed: 996 });
        assert_eq!(limit.check_at(later), Verdict::Write { suppressed: 0 });
        assert_eq!(limit.check_at(later), Verdict::Drop);
        // An hour of one message per millisecond: at most two per minute.
        let mut count = 0;
        for ms in 0..3_600_000u64 {
            if matches!(
                limit.check_at(later + Duration::from_millis(ms)),
                Verdict::Write { .. }
            ) {
                count += 1;
            }
        }
        assert!(count <= 2 * 61, "{count}");
    }

    #[test]
    fn shown_bounds_and_escapes() {
        assert_eq!(shown(b"plain", 10), "plain");
        assert_eq!(shown(b"a\nb\xff", 10), "a\\nb\\xff");
        assert_eq!(shown(&[b'x'; 100], 4), "xxxx...[96 more bytes]");
        assert_eq!(shown(b"", 4), "");
    }
}
