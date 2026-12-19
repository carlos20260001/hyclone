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
//! The limiter's lock is a leaf held for a few instructions: the message
//! is written after it is released.

use std::{
    fmt,
    sync::{Mutex, PoisonError},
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

    use super::{RateLimit, Verdict, shown};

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
