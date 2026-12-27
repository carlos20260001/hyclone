//! The team debugger's state and the debug nub's messages
//! (`loader_debugger.cpp`; the system's `debug/user_debugger.cpp` decides
//! what each message does).
//!
//! Message layouts are the guest ABI's (`haiku_debugger.h`, x86_64): the
//! offsets below were printed by a C++ program compiled against
//! `shared_headers` and are checked by the tests.

use std::collections::HashMap;

/// `B_TEAM_DEBUG_PRE_SYSCALL`.
pub const B_TEAM_DEBUG_PRE_SYSCALL: i32 = 0x0002_0000;
/// `B_TEAM_DEBUG_POST_SYSCALL`.
pub const B_TEAM_DEBUG_POST_SYSCALL: i32 = 0x0004_0000;
/// `B_TEAM_DEBUG_TEAM_CREATION`.
pub const B_TEAM_DEBUG_TEAM_CREATION: i32 = 0x0008_0000;
/// `B_TEAM_DEBUG_THREADS`.
pub const B_TEAM_DEBUG_THREADS: i32 = 0x0010_0000;
/// `B_THREAD_DEBUG_PRE_SYSCALL`.
pub const B_THREAD_DEBUG_PRE_SYSCALL: i32 = 0x0001_0000;
/// `B_THREAD_DEBUG_POST_SYSCALL`.
pub const B_THREAD_DEBUG_POST_SYSCALL: i32 = 0x0002_0000;

/// `B_DEBUG_MESSAGE_READ_MEMORY`.
pub const NUB_READ_MEMORY: i32 = 0;
/// `B_DEBUG_MESSAGE_SET_TEAM_FLAGS`.
pub const NUB_SET_TEAM_FLAGS: i32 = 2;
/// `B_DEBUG_MESSAGE_SET_THREAD_FLAGS`.
pub const NUB_SET_THREAD_FLAGS: i32 = 3;
/// `B_DEBUG_MESSAGE_CONTINUE_THREAD`.
pub const NUB_CONTINUE_THREAD: i32 = 4;
/// `B_DEBUG_MESSAGE_START_PROFILER`, the system's value
/// (`headers/os/kernel/debugger.h`; HyClone's header has an older 16).
pub const NUB_START_PROFILER: i32 = 2000;
/// `B_DEBUG_MESSAGE_STOP_PROFILER`.
pub const NUB_STOP_PROFILER: i32 = 2001;

/// `B_DEBUGGER_MESSAGE_PRE_SYSCALL`.
pub const MSG_PRE_SYSCALL: i32 = 5;
/// `B_DEBUGGER_MESSAGE_POST_SYSCALL`.
pub const MSG_POST_SYSCALL: i32 = 6;
/// `B_DEBUGGER_MESSAGE_TEAM_CREATED`.
pub const MSG_TEAM_CREATED: i32 = 9;
/// `B_DEBUGGER_MESSAGE_THREAD_CREATED`.
pub const MSG_THREAD_CREATED: i32 = 12;
/// `B_DEBUGGER_MESSAGE_PROFILER_UPDATE`.
pub const MSG_PROFILER_UPDATE: i32 = 16;

/// `sizeof(debug_nub_message_data)`.
pub const NUB_MESSAGE_SIZE: usize = 1056;
/// `sizeof(debug_debugger_message_data)`.
pub const DEBUGGER_MESSAGE_SIZE: usize = 1136;
/// `B_MAX_READ_WRITE_MEMORY_SIZE`.
pub const MAX_READ_WRITE: usize = 1024;
/// The size of a syscall's argument block in the syscall messages.
pub const SYSCALL_ARGS: usize = 128;

/// The team's debugger, as the loader knows it, and as `exec` passes it on
/// (`--debugger`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Info {
    /// Whether a debugger is installed.
    pub installed: bool,
    /// The debugger's port.
    pub debugger_port: i32,
    /// The semaphore that orders writes to the debugger port.
    pub write_lock: i32,
    /// The nub's port.
    pub nub_port: i32,
    /// The team's debug flags.
    pub team_flags: i32,
    /// Each thread's debug flags.
    pub thread_flags: HashMap<i32, i32>,
}

impl Info {
    /// No debugger.
    pub fn none() -> Self {
        Self {
            installed: false,
            debugger_port: -1,
            write_lock: -1,
            nub_port: -1,
            team_flags: 0,
            thread_flags: HashMap::new(),
        }
    }

    /// The `--debugger` value for an `exec` from thread `tid`:
    /// `installed,port,lock,nub,team flags,the thread's flags`.
    pub fn serialize(&self, tid: i32) -> Vec<u8> {
        format!(
            "{},{},{},{},{},{}",
            i32::from(self.installed),
            self.debugger_port,
            self.write_lock,
            self.nub_port,
            self.team_flags,
            self.thread_flags.get(&tid).copied().unwrap_or(0)
        )
        .into_bytes()
    }

    /// Reads a `--debugger` value for thread `tid`. `None` when it is not
    /// six numbers.
    pub fn parse(text: &[u8], tid: i32) -> Option<Self> {
        let fields: Vec<i32> = text
            .split(|&b| b == b',')
            .map(|f| crate::options::parse_c_ll(f).and_then(|n| i32::try_from(n).ok()))
            .collect::<Option<_>>()?;
        let [
            installed,
            debugger_port,
            write_lock,
            nub_port,
            team_flags,
            flags,
        ] = fields.as_slice()
        else {
            return None;
        };
        let mut thread_flags = HashMap::new();
        thread_flags.insert(tid, *flags);
        Some(Self {
            installed: *installed != 0,
            debugger_port: *debugger_port,
            write_lock: *write_lock,
            nub_port: *nub_port,
            team_flags: *team_flags,
            thread_flags,
        })
    }

    /// Whether thread `tid` reports syscalls before and after them.
    pub fn syscall_flags(&self, tid: i32) -> (bool, bool) {
        let thread = self.thread_flags.get(&tid).copied().unwrap_or(0);
        (
            (self.team_flags & B_TEAM_DEBUG_PRE_SYSCALL) != 0
                || (thread & B_THREAD_DEBUG_PRE_SYSCALL) != 0,
            (self.team_flags & B_TEAM_DEBUG_POST_SYSCALL) != 0
                || (thread & B_THREAD_DEBUG_POST_SYSCALL) != 0,
        )
    }
}

fn put(buf: &mut [u8], at: usize, bytes: &[u8]) {
    if let Some(end) = at.checked_add(bytes.len())
        && let Some(slot) = buf.get_mut(at..end)
    {
        slot.copy_from_slice(bytes);
    }
}

/// `debug_origin`: the thread, its team and the nub port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Origin {
    /// The thread the event happened on.
    pub thread: i32,
    /// Its team.
    pub team: i32,
    /// The team's nub port.
    pub nub_port: i32,
}

fn message(origin: Origin) -> Vec<u8> {
    let mut buf = vec![0u8; DEBUGGER_MESSAGE_SIZE];
    put(&mut buf, 0, &origin.thread.to_ne_bytes());
    put(&mut buf, 4, &origin.team.to_ne_bytes());
    put(&mut buf, 8, &origin.nub_port.to_ne_bytes());
    buf
}

/// `debug_pre_syscall`.
pub fn pre_syscall(origin: Origin, syscall: u32, args: &[u8]) -> Vec<u8> {
    let mut buf = message(origin);
    put(&mut buf, 12, &syscall.to_ne_bytes());
    put(&mut buf, 16, args.get(..SYSCALL_ARGS).unwrap_or(args));
    buf
}

/// `debug_post_syscall`.
pub fn post_syscall(
    origin: Origin,
    syscall: u32,
    args: &[u8],
    result: u64,
    start: i64,
    end: i64,
) -> Vec<u8> {
    let mut buf = message(origin);
    put(&mut buf, 16, &start.to_ne_bytes());
    put(&mut buf, 24, &end.to_ne_bytes());
    put(&mut buf, 32, &result.to_ne_bytes());
    put(&mut buf, 40, &syscall.to_ne_bytes());
    put(&mut buf, 44, args.get(..SYSCALL_ARGS).unwrap_or(args));
    buf
}

/// `debug_thread_created` or `debug_team_created` (the new id at 12).
pub fn created(origin: Origin, new_id: i32) -> Vec<u8> {
    let mut buf = message(origin);
    put(&mut buf, 12, &new_id.to_ne_bytes());
    buf
}

/// `debug_profiler_update`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProfilerUpdate {
    /// The last image event.
    pub image_event: i32,
    /// Return addresses per tick.
    pub stack_depth: i32,
    /// Samples in the buffer.
    pub sample_count: i32,
    /// Ticks dropped because the buffer was full.
    pub dropped_ticks: i32,
    /// Whether a hit has a variable number of samples.
    pub variable_stack_depth: bool,
    /// Whether profiling stopped.
    pub stopped: bool,
}

/// The size of the system's `debug_profiler_update` (with `last_cpu_time`,
/// which HyClone's header lacks).
pub const PROFILER_UPDATE_SIZE: usize = 40;

/// The bytes of a `B_DEBUGGER_MESSAGE_PROFILER_UPDATE` message, in the
/// system's layout (`headers/os/kernel/debugger.h`).
pub fn profiler_update(origin: Origin, update: &ProfilerUpdate) -> Vec<u8> {
    let mut buf = message(origin);
    put(&mut buf, 12, &update.image_event.to_ne_bytes());
    put(&mut buf, 16, &update.stack_depth.to_ne_bytes());
    put(&mut buf, 20, &update.sample_count.to_ne_bytes());
    put(&mut buf, 24, &update.dropped_ticks.to_ne_bytes());
    put(&mut buf, 28, &[u8::from(update.variable_stack_depth)]);
    put(&mut buf, 29, &[u8::from(update.stopped)]);
    buf.truncate(PROFILER_UPDATE_SIZE);
    buf
}

/// `B_DEBUG_MIN_PROFILE_INTERVAL` (`headers/private/kernel/user_debugger.h`).
pub const MIN_PROFILE_INTERVAL: i64 = 10;

/// `B_DEBUG_STACK_TRACE_DEPTH` (`headers/private/kernel/user_debugger.h`):
/// the most return addresses per hit (the nub clamps the debugger's
/// `stack_depth` to it).
pub const STACK_TRACE_DEPTH: i32 = 128;

/// What a profile collected by the time it stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tally {
    /// Entries written into the sample area.
    pub sample_count: i32,
    /// Hits that found no room.
    pub dropped_ticks: i32,
}

/// One thread's profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Profile {
    /// The sampling interval, microseconds.
    pub interval: i64,
    /// The debugger's sample area.
    pub sample_area: i32,
    /// Return addresses per sample (one more with a variable depth).
    pub stack_depth: i32,
    /// Whether a hit has a variable number of samples.
    pub variable_stack_depth: bool,
    /// The image event when it started.
    pub image_event: i32,
}

/// The team's profiles, by thread (`thread_debug_info::profile`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Profiles(HashMap<i32, Profile>);

/// What the profiler messages found out about the team before the table
/// is locked (the servercalls are made with no lock held).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lookup {
    /// Whether the thread is one of this team's.
    pub in_team: bool,
    /// `get_area_info` of the sample area: a status (only for a start).
    pub area: i32,
}

impl Profiles {
    /// `B_DEBUG_MESSAGE_START_PROFILER`, as the nub does it: returns the
    /// `debug_nub_start_profiler_reply` (error, image event, the interval
    /// used, at least [`MIN_PROFILE_INTERVAL`]). A thread already profiled
    /// is `B_BAD_VALUE`; a thread of another team `B_BAD_THREAD_ID`.
    pub fn start(
        &mut self,
        lookup: Lookup,
        thread: i32,
        interval: i64,
        sample_area: i32,
        stack_depth: i32,
        variable_stack_depth: bool,
    ) -> Vec<u8> {
        let interval = interval.max(MIN_PROFILE_INTERVAL);
        let stack_depth = stack_depth
            .clamp(1, STACK_TRACE_DEPTH)
            .saturating_add(i32::from(variable_stack_depth));
        let image_event = 0;
        let mut result = lookup.area;
        if result == haiku_abi::B_OK {
            result = if lookup.in_team {
                match self.0.entry(thread) {
                    std::collections::hash_map::Entry::Occupied(_) => haiku_abi::B_BAD_VALUE,
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(Profile {
                            interval,
                            sample_area,
                            stack_depth,
                            variable_stack_depth,
                            image_event,
                        });
                        haiku_abi::B_OK
                    }
                }
            } else {
                haiku_abi::B_BAD_THREAD_ID
            };
        }
        let mut reply = vec![0u8; 16];
        put(&mut reply, 0, &result.to_ne_bytes());
        put(&mut reply, 4, &image_event.to_ne_bytes());
        put(&mut reply, 8, &interval.to_ne_bytes());
        reply
    }

    /// `B_DEBUG_MESSAGE_STOP_PROFILER`: the `debug_profiler_update` reply,
    /// `stopped`, with what the profile collected; for a thread not
    /// profiled, the error in `origin.thread`.
    pub fn stop(&mut self, lookup: Lookup, origin: Origin, thread: i32, tally: Tally) -> Vec<u8> {
        let found = if lookup.in_team {
            self.0.remove(&thread).ok_or(haiku_abi::B_BAD_VALUE)
        } else {
            Err(haiku_abi::B_BAD_THREAD_ID)
        };
        match found {
            Ok(profile) => profiler_update(
                Origin { thread, ..origin },
                &ProfilerUpdate {
                    image_event: profile.image_event,
                    stack_depth: profile.stack_depth,
                    sample_count: tally.sample_count,
                    dropped_ticks: tally.dropped_ticks,
                    variable_stack_depth: profile.variable_stack_depth,
                    stopped: true,
                },
            ),
            Err(error) => {
                let mut reply = vec![0u8; PROFILER_UPDATE_SIZE];
                put(&mut reply, 0, &error.to_ne_bytes());
                reply
            }
        }
    }

    /// The debugger went (`_user_remove_team_debugger`, the nub's end):
    /// every profile ends.
    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// Whether `thread` is profiled.
    pub fn is_profiled(&self, thread: i32) -> bool {
        self.0.contains_key(&thread)
    }

    /// `thread`'s profile.
    pub fn get(&self, thread: i32) -> Option<&Profile> {
        self.0.get(&thread)
    }
}

fn i32_at(b: &[u8], at: usize) -> i32 {
    b.get(at..at.saturating_add(4))
        .and_then(|s| s.try_into().ok())
        .map_or(0, i32::from_ne_bytes)
}

fn i64_at(b: &[u8], at: usize) -> i64 {
    b.get(at..at.saturating_add(8))
        .and_then(|s| s.try_into().ok())
        .map_or(0, i64::from_ne_bytes)
}

/// A message to the nub, decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NubMessage {
    /// `debug_nub_read_memory`.
    ReadMemory {
        /// Where to reply.
        reply_port: i32,
        /// What to read.
        address: usize,
        /// How much.
        size: i32,
    },
    /// `debug_nub_set_team_flags`.
    SetTeamFlags(i32),
    /// `debug_nub_set_thread_flags`.
    SetThreadFlags {
        /// The thread.
        thread: i32,
        /// Its flags.
        flags: i32,
    },
    /// `debug_nub_continue_thread`.
    ContinueThread(i32),
    /// `debug_nub_start_profiler`.
    StartProfiler {
        /// Where to reply.
        reply_port: i32,
        /// The thread to profile.
        thread: i32,
        /// The sampling interval, microseconds.
        interval: i64,
        /// The area the samples go to.
        sample_area: i32,
        /// Return addresses per sample.
        stack_depth: i32,
        /// Whether a hit has a variable number of samples.
        variable_stack_depth: bool,
    },
    /// `debug_nub_stop_profiler`.
    StopProfiler {
        /// Where to reply.
        reply_port: i32,
        /// The thread.
        thread: i32,
    },
    /// Any other message.
    Other(i32),
}

impl NubMessage {
    /// Decodes message `op` with data `data` (`debug_nub_message_data`).
    pub fn decode(op: i32, data: &[u8]) -> Self {
        match op {
            NUB_READ_MEMORY => Self::ReadMemory {
                reply_port: i32_at(data, 0),
                address: usize::try_from(i64_at(data, 8)).unwrap_or(0),
                size: i32_at(data, 16),
            },
            NUB_SET_TEAM_FLAGS => Self::SetTeamFlags(i32_at(data, 0)),
            NUB_SET_THREAD_FLAGS => Self::SetThreadFlags {
                thread: i32_at(data, 0),
                flags: i32_at(data, 4),
            },
            NUB_CONTINUE_THREAD => Self::ContinueThread(i32_at(data, 0)),
            NUB_START_PROFILER => Self::StartProfiler {
                reply_port: i32_at(data, 0),
                thread: i32_at(data, 4),
                interval: i64_at(data, 8),
                sample_area: i32_at(data, 16),
                stack_depth: i32_at(data, 20),
                variable_stack_depth: data.get(24).is_some_and(|&b| b != 0),
            },
            NUB_STOP_PROFILER => Self::StopProfiler {
                reply_port: i32_at(data, 0),
                thread: i32_at(data, 4),
            },
            other => Self::Other(other),
        }
    }
}

/// What the nub needs from the process to read its memory.
pub trait Memory {
    /// The area containing `address`, or a negative status.
    fn area_for(&mut self, address: usize) -> i32;
    /// An area's address, size and protection.
    fn area(&mut self, id: i32) -> Result<(usize, usize, u32), i32>;
    /// Changes an area's protection; a status.
    fn set_protection(&mut self, id: i32, protection: u32) -> i32;
    /// Copies `len` bytes at `address` out, or `None` if they cannot be
    /// read.
    fn copy(&mut self, address: usize, len: usize) -> Option<Vec<u8>>;
}

/// `B_READ_AREA`.
const B_READ_AREA: u32 = 1;

/// What `set_area_protection` takes: the user's access (`B_USER_PROTECTION`)
/// and `B_CLONEABLE_AREA`; other bits are `B_BAD_VALUE`
/// (`vm/vm.cpp:_user_set_area_protection`). An area's protection as
/// `get_area_info` gives it to root also has kernel bits.
const SETTABLE: u32 = 0xf | 0x100;

/// The reply to `B_DEBUG_MESSAGE_READ_MEMORY` (`debug_nub_read_memory_reply`,
/// cut after the data read, as the kernel sends it): `size` must be 1 to
/// [`MAX_READ_WRITE`], else `B_BAD_VALUE`; areas without read access are
/// read by giving them read access for the copy, as the C++ loader did.
/// The memory is read as it is first: an area whose pages have their own
/// protections (`set_memory_protection`) has no access bits of its own,
/// and changing its protection would give every page the same one
/// (`vm/vm.cpp:vm_set_area_protection` drops the per-page protections).
pub fn read_memory<M: Memory>(memory: &mut M, address: usize, size: i32) -> Vec<u8> {
    let mut data = Vec::new();
    let mut error = haiku_abi::B_OK;
    let size = usize::try_from(size)
        .ok()
        .filter(|s| (1..=MAX_READ_WRITE).contains(s));
    match size.and_then(|s| address.checked_add(s).map(|end| (s, end))) {
        None => error = haiku_abi::B_BAD_VALUE,
        Some((_, end)) => {
            let mut at = address;
            while at < end {
                let page = at & !(4095usize);
                let id = memory.area_for(page);
                if id < 0 {
                    error = haiku_abi::B_BAD_ADDRESS;
                    break;
                }
                let (start, length, protection) = match memory.area(id) {
                    Ok(area) => area,
                    Err(status) => {
                        error = status;
                        break;
                    }
                };
                let area_end = start
                    .saturating_add(length)
                    .checked_next_multiple_of(4096)
                    .unwrap_or(usize::MAX);
                if area_end <= at {
                    error = haiku_abi::B_BAD_ADDRESS;
                    break;
                }
                let copy_end = area_end.min(end);
                let mut copied = memory.copy(at, copy_end.saturating_sub(at));
                if copied.is_none() && protection & B_READ_AREA == 0 {
                    let status = memory.set_protection(id, (protection | B_READ_AREA) & SETTABLE);
                    if status != haiku_abi::B_OK {
                        error = status;
                        break;
                    }
                    copied = memory.copy(at, copy_end.saturating_sub(at));
                    memory.set_protection(id, protection & SETTABLE);
                }
                match copied {
                    Some(bytes) => data.extend(bytes),
                    None => {
                        error = haiku_abi::B_BAD_ADDRESS;
                        break;
                    }
                }
                at = copy_end;
            }
            if !data.is_empty() {
                error = haiku_abi::B_OK;
            }
        }
    }
    let mut reply = Vec::with_capacity(data.len().saturating_add(8));
    reply.extend_from_slice(&error.to_ne_bytes());
    reply.extend_from_slice(&i32::try_from(data.len()).unwrap_or(0).to_ne_bytes());
    reply.extend(data);
    reply
}

#[cfg(test)]
#[allow(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code"
)]
mod tests {
    use super::*;

    #[test]
    fn info_round_trips_through_exec() {
        let mut info = Info::none();
        info.installed = true;
        info.debugger_port = 5;
        info.write_lock = 6;
        info.nub_port = 7;
        info.team_flags = B_TEAM_DEBUG_THREADS;
        info.thread_flags.insert(9, B_THREAD_DEBUG_POST_SYSCALL);
        let text = info.serialize(9);
        assert_eq!(text, b"1,5,6,7,1048576,131072");
        let back = Info::parse(&text, 9).unwrap_or_else(|| panic!("parses"));
        assert_eq!(back, info);
        assert_eq!(back.syscall_flags(9), (false, true));
        assert!(Info::parse(b"1,2", 9).is_none());
    }

    #[test]
    fn messages_have_the_abi_layout() {
        let o = Origin {
            thread: 1,
            team: 2,
            nub_port: 3,
        };
        let m = post_syscall(o, 77, &[9; 200], 5, 10, 20);
        assert_eq!(m.len(), DEBUGGER_MESSAGE_SIZE);
        assert_eq!(&m[0..12], &[1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0]);
        assert_eq!(i64_at(&m, 16), 10);
        assert_eq!(i32_at(&m, 40), 77);
        assert_eq!(m[44 + 127], 9);
        assert_eq!(m[44 + 128], 0);
        let u = profiler_update(
            o,
            &ProfilerUpdate {
                image_event: 4,
                stack_depth: 5,
                sample_count: 6,
                dropped_ticks: 0,
                variable_stack_depth: false,
                stopped: true,
            },
        );
        assert_eq!(u.len(), PROFILER_UPDATE_SIZE);
        assert_eq!(u[29], 1);
    }

    fn look(thread: i32, area: i32) -> Lookup {
        Lookup {
            in_team: thread < 100,
            area: if area > 0 { 0 } else { haiku_abi::B_BAD_VALUE },
        }
    }

    #[test]
    fn profilers_as_the_nub() {
        let mut p = Profiles::default();
        let o = Origin {
            thread: 1,
            team: 2,
            nub_port: 3,
        };
        let r = p.start(look(5, 7), 5, 1, 7, 0, false);
        assert_eq!((i32_at(&r, 0), i64_at(&r, 8)), (0, MIN_PROFILE_INTERVAL));
        assert_eq!(
            i32_at(&p.start(look(5, 7), 5, 20, 7, 1, false), 0),
            haiku_abi::B_BAD_VALUE
        );
        assert_eq!(
            i32_at(&p.start(look(500, 7), 500, 20, 7, 1, false), 0),
            haiku_abi::B_BAD_THREAD_ID
        );
        assert_eq!(
            i32_at(&p.start(look(6, -1), 6, 20, -1, 1, false), 0),
            haiku_abi::B_BAD_VALUE
        );
        let u = p.stop(
            look(5, 1),
            o,
            5,
            Tally {
                sample_count: 3,
                dropped_ticks: 2,
            },
        );
        assert_eq!((i32_at(&u, 20), i32_at(&u, 24)), (3, 2));
        assert_eq!((i32_at(&u, 0), u[29]), (5, 1));
        assert_eq!(
            i32_at(&p.stop(look(5, 1), o, 5, Tally::default()), 0),
            haiku_abi::B_BAD_VALUE
        );
        // The depth is clamped to B_DEBUG_STACK_TRACE_DEPTH, one more for
        // the count of a variable depth.
        p.start(look(8, 7), 8, 20, 7, 1000, true);
        assert_eq!(p.get(8).map(|x| x.stack_depth), Some(STACK_TRACE_DEPTH + 1));
        p.start(look(6, 7), 6, 20, 7, 1, true);
        p.clear();
        assert!(!p.is_profiled(6));
        assert_eq!(i32_at(&p.start(look(6, 7), 6, 20, 7, 1, false), 0), 0);
    }

    struct Fake {
        mem: Vec<u8>,
        protection: u32,
        changes: u32,
        /// Whether the pages are readable whatever the area's protection
        /// says (they have their own).
        own_pages: bool,
    }

    impl Memory for Fake {
        fn area_for(&mut self, address: usize) -> i32 {
            if address < 8192 { 1 } else { -1 }
        }
        fn area(&mut self, _: i32) -> Result<(usize, usize, u32), i32> {
            Ok((0, 8192, self.protection))
        }
        fn set_protection(&mut self, _: i32, p: u32) -> i32 {
            self.protection = p;
            self.changes += 1;
            0
        }
        fn copy(&mut self, a: usize, l: usize) -> Option<Vec<u8>> {
            if self.protection & B_READ_AREA == 0 && !self.own_pages {
                return None;
            }
            self.mem.get(a..a + l).map(<[u8]>::to_vec)
        }
    }

    #[test]
    fn read_memory_as_the_kernel() {
        let mut f = Fake {
            mem: (0..=255).cycle().take(8192).collect(),
            protection: 0,
            changes: 0,
            own_pages: false,
        };
        let r = read_memory(&mut f, 8190, 4);
        // Two bytes read, then the address past the area: still B_OK.
        assert_eq!(i32_at(&r, 0), 0);
        assert_eq!(i32_at(&r, 4), 2);
        assert_eq!(&r[8..], &[254, 255]);
        assert_eq!((f.protection, f.changes), (0, 2));
        assert_eq!(
            i32_at(&read_memory(&mut f, 0, 0), 0),
            haiku_abi::B_BAD_VALUE
        );
        assert_eq!(
            i32_at(&read_memory(&mut f, 0, 1025), 0),
            haiku_abi::B_BAD_VALUE
        );
        assert_eq!(
            i32_at(&read_memory(&mut f, 9000, 4), 0),
            haiku_abi::B_BAD_ADDRESS
        );
    }

    /// The protection is given back as set_area_protection takes it, the
    /// kernel bits get_area_info shows root left out; an area whose pages
    /// can be read is not changed at all.
    #[test]
    fn read_memory_keeps_page_protections() {
        let mut f = Fake {
            mem: vec![7; 8192],
            protection: 0x2022,
            changes: 0,
            own_pages: false,
        };
        let r = read_memory(&mut f, 0, 4);
        assert_eq!((i32_at(&r, 0), &r[8..]), (0, &[7u8; 4][..]));
        assert_eq!((f.protection, f.changes), (0x2, 2));
        f.protection = 0;
        f.own_pages = true;
        let r = read_memory(&mut f, 4096, 4);
        assert_eq!((i32_at(&r, 0), &r[8..]), (0, &[7u8; 4][..]));
        assert_eq!((f.protection, f.changes), (0, 2));
    }
}
