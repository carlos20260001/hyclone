//! `haiku_thread_info` as the server writes it into a guest, and how it is
//! filled from `/proc` (`server_fill_thread_info`).

use std::mem::offset_of;

use hyclone_auth::Plain;
use hyclone_kernel::Thread;

/// The guest's `haiku_thread_info`, with the two pointers as plain integers
/// (they are guest addresses) and the padding the C layout has made explicit,
/// so it can be copied into another process.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadInfo {
    /// Thread id.
    pub thread: i32,
    /// Team id.
    pub team: i32,
    /// Name, NUL-terminated.
    pub name: [u8; 32],
    /// `B_THREAD_RUNNING` and so on.
    pub state: u32,
    /// Priority.
    pub priority: i32,
    /// Semaphore the thread waits on, if any.
    pub sem: i32,
    padding: u32,
    /// User time, in microseconds.
    pub user_time: i64,
    /// Kernel time, in microseconds.
    pub kernel_time: i64,
    /// Lowest stack address.
    pub stack_base: u64,
    /// Highest stack address.
    pub stack_end: u64,
}

// The layout must be the C structure's, field by field.
const _: () = {
    use haiku_abi::haiku_thread_info as C;
    assert!(size_of::<ThreadInfo>() == size_of::<C>());
    assert!(offset_of!(ThreadInfo, thread) == offset_of!(C, thread));
    assert!(offset_of!(ThreadInfo, team) == offset_of!(C, team));
    assert!(offset_of!(ThreadInfo, name) == offset_of!(C, name));
    assert!(offset_of!(ThreadInfo, state) == offset_of!(C, state));
    assert!(offset_of!(ThreadInfo, priority) == offset_of!(C, priority));
    assert!(offset_of!(ThreadInfo, sem) == offset_of!(C, sem));
    assert!(offset_of!(ThreadInfo, user_time) == offset_of!(C, user_time));
    assert!(offset_of!(ThreadInfo, kernel_time) == offset_of!(C, kernel_time));
    assert!(offset_of!(ThreadInfo, stack_base) == offset_of!(C, stack_base));
    assert!(offset_of!(ThreadInfo, stack_end) == offset_of!(C, stack_end));
};

// SAFETY: integers and a byte array only, with the one padding gap made an
// explicit field: no padding bytes, no pointers, every bit pattern valid.
unsafe impl Plain for ThreadInfo {}

impl ThreadInfo {
    /// The information for `thread`, from the server's record and
    /// `/proc/<tid>/stat`.
    ///
    /// As the C++ server does: the state comes from the Linux state letter
    /// and the priority from `rt_priority` (so a normal thread reports 0).
    /// The stack bounds are those the loader registered; only without them
    /// `startstack` and `kstkesp`. Unlike it, CPU times are
    /// real: the C++ code truncates the tick ratio to 0 and always reports 0
    /// (ARCHITECTURE.md §16).
    #[must_use]
    pub fn of(thread: &Thread) -> Self {
        let mut name = [0u8; 32];
        let length = thread.name.len().min(name.len() - 1);
        name[..length].copy_from_slice(&thread.name[..length]);

        // What the thread registered first, as the C++ server starts from
        // its record; /proc then overrides the state, times, stack and
        // priority.
        let mut info = Self {
            thread: thread.id().0,
            team: thread.team().0,
            name,
            state: haiku_abi::haiku_thread_state_B_THREAD_RUNNING,
            priority: thread.priority,
            sem: thread.sem,
            padding: 0,
            user_time: 0,
            kernel_time: 0,
            stack_base: thread.stack_base,
            stack_end: thread.stack_end,
        };
        if let Ok(stat) = std::fs::read_to_string(format!("/proc/{}/stat", thread.id())) {
            info.fill_from_stat(&stat, crate::sys::clock_ticks());
        }
        // Once set_thread_priority has set it, the priority is the
        // kernel's own (`thread.cpp:fill_thread_info`), not Linux's.
        if thread.priority_set {
            info.priority = thread.priority;
        }
        if thread.events.is_suspended() {
            info.state = haiku_abi::haiku_thread_state_B_THREAD_SUSPENDED;
        }
        info
    }

    /// Fills state, times, stack and priority from a `/proc/<tid>/stat` line.
    pub(crate) fn fill_from_stat(&mut self, stat: &str, ticks_per_second: u64) {
        // Fields after the command name, which ends at the last ')': this is
        // field 3 (the state) onwards.
        let Some(close) = stat.rfind(')') else { return };
        let fields: Vec<&str> = stat[close + 1..].split_whitespace().collect();
        let field = |n: usize| fields.get(n - 3).copied();
        let number = |n: usize| field(n).and_then(|f| f.parse::<u64>().ok()).unwrap_or(0);

        self.state = match field(3) {
            Some("R") => haiku_abi::haiku_thread_state_B_THREAD_RUNNING,
            Some("S") => haiku_abi::haiku_thread_state_B_THREAD_ASLEEP,
            Some("D") => haiku_abi::haiku_thread_state_B_THREAD_WAITING,
            _ => haiku_abi::haiku_thread_state_B_THREAD_SUSPENDED,
        };
        let micros = |ticks: u64| {
            i64::try_from(ticks.saturating_mul(1_000_000) / ticks_per_second.max(1))
                .unwrap_or(i64::MAX)
        };
        self.user_time = micros(number(14));
        self.kernel_time = micros(number(15));
        // The stack the loader registered is the thread's own; /proc's
        // fields 28 and 29 are the main thread's start and (on current
        // kernels) 0, so they are only a fallback (antipattern O5; the C++
        // server always takes them).
        if self.stack_base == 0 && self.stack_end == 0 {
            if number(28) != 0 {
                self.stack_base = number(28);
            }
            if number(29) != 0 {
                self.stack_end = number(29);
            }
        }
        self.priority = i32::try_from(number(40)).unwrap_or(0);
    }
}

#[cfg(test)]
mod tests {
    use super::ThreadInfo;

    #[test]
    fn parses_proc_stat() {
        // A /proc/<tid>/stat line whose command contains spaces and ')'.
        let stat = "123 (my (odd) cmd) S 1 123 123 0 -1 4194560 100 0 0 0 250 50 0 0 20 0 1 0 \
                    1000 2000000 300 18446744073709551615 1 1 140720000000000 140720000000100 0 \
                    0 0 0 0 0 0 17 3 0 7";
        let mut thread =
            hyclone_kernel::Thread::new(hyclone_kernel::ThreadId(-1), hyclone_kernel::TeamId(-1));
        thread.name = b"worker".to_vec();
        thread.priority = 10;
        let mut info = ThreadInfo::of(&thread);
        info.fill_from_stat(stat, 100);
        assert_eq!(info.state, haiku_abi::haiku_thread_state_B_THREAD_ASLEEP);
        assert_eq!((info.user_time, info.kernel_time), (2_500_000, 500_000));
        assert_eq!(
            (info.stack_base, info.stack_end),
            (140_720_000_000_000, 140_720_000_000_100)
        );
        assert_eq!(info.priority, 7);
        assert_eq!(&info.name[..7], b"worker\0");

        // A registered stack is kept (antipattern O5).
        thread.stack_base = 0x1000;
        thread.stack_end = 0x2000;
        let mut info = ThreadInfo::of(&thread);
        info.fill_from_stat(stat, 100);
        assert_eq!((info.stack_base, info.stack_end), (0x1000, 0x2000));
    }
}
