//! Timeouts as the system's calls take them (`B_RELATIVE_TIMEOUT`,
//! `B_ABSOLUTE_TIMEOUT`, microseconds of `system_time`).

use haiku_abi::B_INFINITE_TIMEOUT;
use hyclone_proto::{MAX_ARGS, ServercallId};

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

/// Where a servercall's flags and timeout are, for the calls whose kernel
/// counterpart converts a relative timeout so that a restart keeps what is
/// left of it (`syscall_restart.h:syscall_restart_handle_timeout_pre(flags,
/// timeout)`, called by `sem.cpp:_user_acquire_sem_etc`,
/// `port.cpp:_user_port_buffer_size_etc`, `_user_read_port_etc`,
/// `_user_write_port_etc`, `_user_get_port_message_info_etc`,
/// `thread.cpp:_user_block_thread` and
/// `wait_for_objects.cpp:_user_wait_for_objects`): the indices of the flags
/// and the timeout among the arguments.
pub fn timeout_arguments(call: ServercallId) -> Option<(usize, usize)> {
    use ServercallId as C;
    match call {
        C::BlockThread => Some((0, 1)),
        C::PortBufferSizeEtc => Some((1, 2)),
        C::AcquireSemEtc | C::WaitForObjects => Some((2, 3)),
        C::GetPortMessageInfoEtc => Some((3, 4)),
        C::ReadPortEtc | C::WritePortEtc => Some((4, 5)),
        _ => None,
    }
}

/// The arguments a call that started at `started` (`system_time`) is made
/// again with after an `SA_RESTART` handler, as
/// `syscall_restart_handle_timeout_pre(flags, timeout)` gives them to a
/// restarted call: a relative timeout that waits (above 0, not
/// `B_INFINITE_TIMEOUT`) becomes the absolute time it ends at, so the
/// restarted call waits only for what is left. A relative 0 stays (the call
/// still answers `B_WOULD_BLOCK`, not `B_TIMED_OUT`); an end past the
/// clock's range never comes, as the kernel's overflow to
/// `B_INFINITE_TIMEOUT`. Calls without a timeout ([`timeout_arguments`])
/// keep their arguments.
pub fn restarted(call: ServercallId, mut args: [i64; MAX_ARGS], started: i64) -> [i64; MAX_ARGS] {
    let Some((flags_at, timeout_at)) = timeout_arguments(call) else {
        return args;
    };
    let (Some(&word), Some(&timeout)) = (args.get(flags_at), args.get(timeout_at)) else {
        return args;
    };
    let low = i64::from(u32::MAX);
    let flags = u32::try_from(word & low).unwrap_or(0);
    if flags & B_RELATIVE_TIMEOUT == 0 || timeout <= 0 || timeout == B_INFINITE_TIMEOUT {
        return args;
    }
    let (flags, timeout) = match started.checked_add(timeout) {
        Some(end) => ((flags & !B_RELATIVE_TIMEOUT) | B_ABSOLUTE_TIMEOUT, end),
        None => (flags, B_INFINITE_TIMEOUT),
    };
    if let Some(slot) = args.get_mut(flags_at) {
        *slot = (word & !low) | i64::from(flags);
    }
    if let Some(slot) = args.get_mut(timeout_at) {
        *slot = timeout;
    }
    args
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, reason = "test code")]
mod tests {
    use super::*;

    #[test]
    fn a_restarted_call_waits_for_what_is_left_of_its_timeout() {
        let flags = i64::from(B_RELATIVE_TIMEOUT | 0x1);
        let args = [7, 1, flags, 1_000_000, 0, 0];
        // acquire_sem_etc(sem, 1, B_RELATIVE_TIMEOUT, 1 s), started at 5 s:
        // it ends at 6 s, however often it is restarted.
        let again = restarted(ServercallId::AcquireSemEtc, args, 5_000_000);
        assert_eq!(
            again,
            [7, 1, i64::from(B_ABSOLUTE_TIMEOUT | 0x1), 6_000_000, 0, 0]
        );
        assert_eq!(
            restarted(ServercallId::AcquireSemEtc, again, 5_500_000),
            again
        );
        // read_port_etc and write_port_etc: flags and timeout last.
        let port = [3, 0x100, 0x200, 8, i64::from(B_RELATIVE_TIMEOUT), 10];
        assert_eq!(
            restarted(ServercallId::ReadPortEtc, port, 90)[4..],
            [i64::from(B_ABSOLUTE_TIMEOUT), 100]
        );
        let block = [i64::from(B_RELATIVE_TIMEOUT), 5, 0, 0, 0, 0];
        assert_eq!(
            restarted(ServercallId::BlockThread, block, 1)[..2],
            [i64::from(B_ABSOLUTE_TIMEOUT), 6]
        );
    }

    #[test]
    fn what_the_kernel_leaves_alone_stays() {
        let relative = i64::from(B_RELATIVE_TIMEOUT);
        for args in [
            // A relative 0 still means "do not wait" (B_WOULD_BLOCK).
            [7, 1, relative, 0, 0, 0],
            [7, 1, relative, -5, 0, 0],
            [7, 1, relative, B_INFINITE_TIMEOUT, 0, 0],
            // Absolute already, or no timeout at all.
            [7, 1, i64::from(B_ABSOLUTE_TIMEOUT), 50, 0, 0],
            [7, 1, 0, 50, 0, 0],
        ] {
            assert_eq!(restarted(ServercallId::AcquireSemEtc, args, 100), args);
        }
        // A call with no timeout keeps everything.
        let args = [1, 2, relative, 4, 5, 6];
        assert_eq!(restarted(ServercallId::AcquireSem, args, 100), args);
        // An end beyond the clock's range never comes.
        let far = restarted(
            ServercallId::AcquireSemEtc,
            [7, 1, relative, i64::MAX - 1, 0, 0],
            100,
        );
        assert_eq!(far[2..4], [relative, B_INFINITE_TIMEOUT]);
    }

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
