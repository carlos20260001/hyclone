//! Timeouts as the system's calls take them (`B_RELATIVE_TIMEOUT`,
//! `B_ABSOLUTE_TIMEOUT`, microseconds of `system_time`).

use haiku_abi::B_INFINITE_TIMEOUT;

/// `B_RELATIVE_TIMEOUT` (also `B_TIMEOUT`).
pub const B_RELATIVE_TIMEOUT: u32 = 0x8;
/// `B_ABSOLUTE_TIMEOUT`.
pub const B_ABSOLUTE_TIMEOUT: u32 = 0x10;

/// When a wait ends, in `system_time` microseconds (the monotonic clock).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deadline {
    /// Never.
    Never,
    /// At this `system_time`.
    At(i64),
}

impl Deadline {
    /// The deadline for `flags` and `timeout`, at `now`: no timeout flag or
    /// `B_INFINITE_TIMEOUT` waits for ever; an absolute timeout is a
    /// `system_time`; a relative one counts from `now`.
    pub fn new(flags: u32, timeout: i64, now: i64) -> Self {
        if timeout == B_INFINITE_TIMEOUT {
            Self::Never
        } else if flags & B_ABSOLUTE_TIMEOUT != 0 {
            Self::At(timeout)
        } else if flags & B_RELATIVE_TIMEOUT != 0 {
            Self::At(now.saturating_add(timeout))
        } else {
            Self::Never
        }
    }

    /// The time left at `now`, in microseconds (0 once it passed), or
    /// `None` for no deadline.
    pub fn remaining(self, now: i64) -> Option<i64> {
        match self {
            Self::Never => None,
            Self::At(at) => Some(at.saturating_sub(now).max(0)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadlines() {
        assert_eq!(Deadline::new(0, 5, 100), Deadline::Never);
        assert_eq!(Deadline::new(B_RELATIVE_TIMEOUT, 5, 100), Deadline::At(105));
        assert_eq!(Deadline::new(B_ABSOLUTE_TIMEOUT, 5, 100), Deadline::At(5));
        assert_eq!(
            Deadline::new(B_RELATIVE_TIMEOUT, B_INFINITE_TIMEOUT, 100),
            Deadline::Never
        );
        assert_eq!(Deadline::At(5).remaining(100), Some(0));
        assert_eq!(Deadline::At(105).remaining(100), Some(5));
    }
}
