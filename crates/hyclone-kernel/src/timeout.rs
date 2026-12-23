use std::time::{Duration, Instant};

/// How long a blocking call may wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timeout {
    /// Do not wait: fail at once with `B_WOULD_BLOCK`.
    Immediate,
    /// Wait at most this long, then fail with `B_TIMED_OUT`.
    After(Duration),
    /// Wait until this moment, then fail with `B_TIMED_OUT`.
    Until(Instant),
    /// Wait as long as it takes.
    Never,
}

impl Timeout {
    /// A guest's relative timeout in microseconds, as the C++ server reads it:
    /// 0 means do not wait, `B_INFINITE_TIMEOUT` (or a value too large to
    /// represent) means wait forever, and a negative value means wait for no
    /// time, which fails with `B_TIMED_OUT` rather than `B_WOULD_BLOCK`.
    #[must_use]
    pub fn relative_micros(micros: i64) -> Self {
        match micros {
            0 => Self::Immediate,
            haiku_abi::B_INFINITE_TIMEOUT => Self::Never,
            m if m < 0 => Self::After(Duration::ZERO),
            m => {
                let duration = Duration::from_micros(m.unsigned_abs());
                match Instant::now().checked_add(duration) {
                    Some(_) => Self::After(duration),
                    None => Self::Never,
                }
            }
        }
    }

    /// A guest's absolute timeout (`B_ABSOLUTE_TIMEOUT`): the moment `at`,
    /// in microseconds on the monotonic clock that `system_time()` reads,
    /// given `now` on the same clock. As the C++ server reads it:
    /// `B_INFINITE_TIMEOUT`, or a moment too far away to represent, waits
    /// forever; a moment already past fails with `B_TIMED_OUT` (never
    /// `B_WOULD_BLOCK`).
    #[must_use]
    pub fn absolute_micros(at: i64, now: i64) -> Self {
        if at == haiku_abi::B_INFINITE_TIMEOUT {
            return Self::Never;
        }
        match at.checked_sub(now) {
            Some(left) if left <= 0 => Self::After(Duration::ZERO),
            Some(left) => {
                let duration = Duration::from_micros(left.unsigned_abs());
                match Instant::now().checked_add(duration) {
                    Some(_) => Self::After(duration),
                    None => Self::Never,
                }
            }
            // `at` is far past or far ahead of `now`.
            None if at < now => Self::After(Duration::ZERO),
            None => Self::Never,
        }
    }

    /// The deadline this timeout gives, measured from now; `None` for
    /// [`Timeout::Never`].
    #[must_use]
    pub fn deadline(self) -> Option<Instant> {
        match self {
            Self::Immediate => Some(Instant::now()),
            Self::After(duration) => Instant::now().checked_add(duration),
            Self::Until(instant) => Some(instant),
            Self::Never => None,
        }
    }
}
