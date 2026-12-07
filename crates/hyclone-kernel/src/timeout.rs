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

    /// The deadline this timeout gives, measured from now; `None` for
    /// [`Timeout::Never`].
    pub(crate) fn deadline(self) -> Option<Instant> {
        match self {
            Self::Immediate => Some(Instant::now()),
            Self::After(duration) => Instant::now().checked_add(duration),
            Self::Until(instant) => Some(instant),
            Self::Never => None,
        }
    }
}
