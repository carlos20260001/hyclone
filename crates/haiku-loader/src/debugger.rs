//! The team debugger and its nub thread (`loader_debugger.cpp`; what each
//! message does is `hyclone_loader_core::debugger`'s, after the system's
//! `debug/user_debugger.cpp`).

use std::{
    cell::Cell,
    collections::{BTreeSet, HashMap},
    ffi::{CString, c_int, c_void},
    sync::atomic::{AtomicBool, AtomicI32, Ordering},
};

use haiku_abi::{B_BAD_ADDRESS, B_NOT_ALLOWED, B_OK, haiku_area_info};
use hyclone_loader_core::{
    abi::{ThreadCreationAttributes, USER_STACK_GUARD_SIZE, USER_STACK_SIZE},
    debugger::{self as core, Info, NubMessage, Origin, Profiles, Tally},
};
use hyclone_proto::ServercallId;

use crate::{
    locks::SignalMutex,
    profiler::Sampler,
    servercalls::{self, ptr, ptr_mut, size},
    sys::proc,
    threads,
};

/// The debugger's state.
pub static STATE: SignalMutex<Option<Info>> = SignalMutex::new(None);
/// The profiles the nub keeps, with each profiled thread's sampler.
#[derive(Debug, Default)]
pub struct NubProfiles {
    table: Profiles,
    samplers: HashMap<i32, Sampler>,
}

impl NubProfiles {
    /// The debugger went (`_user_remove_team_debugger`, the nub's end):
    /// every profile ends, its timer with it (`stop_team_profilers`).
    fn clear(&mut self) {
        self.table.clear();
        self.samplers.clear();
    }
}

/// The profiles (after [`STATE`] in the lock order).
pub static PROFILES: SignalMutex<Option<NubProfiles>> = SignalMutex::new(None);
/// Whether a debugger is installed (read on every syscall, so outside the
/// lock).
static INSTALLED: AtomicBool = AtomicBool::new(false);
static INSTALLING: AtomicBool = AtomicBool::new(false);
static NUB_THREAD: AtomicI32 = AtomicI32::new(-1);

thread_local! {
    /// When the syscall being traced started, -1 if none.
    static SYSCALL_START: Cell<i64> = const { Cell::new(-1) };
}

fn with<R>(f: impl FnOnce(&mut Info) -> R) -> R {
    let mut state = STATE.lock();
    f(state.get_or_insert_with(Info::none))
}

/// Hostcall `is_debugger_present`: whether a host tracer is attached.
pub extern "C" fn is_debugger_present() -> bool {
    let _b = crate::sys::signals::Blocked::new();
    std::fs::read_to_string("/proc/self/status")
        .is_ok_and(|s| hyclone_loader_core::procfs::has_tracer(&s))
}

/// The `--debugger` value for an `exec` from this thread.
pub fn serialize() -> Vec<u8> {
    let tid = proc::tid();
    with(|info| {
        info.installed = INSTALLED.load(Ordering::Relaxed);
        info.serialize(tid)
    })
}

/// In a forked child: no debugger (`loader_debugger_reset`).
pub fn reset() {
    INSTALLED.store(false, Ordering::Relaxed);
    INSTALLING.store(false, Ordering::Relaxed);
    NUB_THREAD.store(-1, Ordering::Relaxed);
    SYSCALL_START.set(-1);
    with(|info| *info = Info::none());
    // The parent's timers are not the child's; its slots are free again.
    let parents = PROFILES.lock().take();
    if let Some(profiles) = parents {
        for (_, sampler) in profiles.samplers {
            sampler.forget();
        }
    }
    crate::profiler::reset_after_fork();
}

/// Sends a debugger message for this thread and waits until the debugger
/// resumes it (`loader_write_debug_message`).
fn report(code: i32, build: impl FnOnce(Origin) -> Vec<u8>) {
    let tid = proc::tid();
    let (port, lock, nub_port) = with(|i| (i.debugger_port, i.write_lock, i.nub_port));
    let message = build(Origin {
        thread: tid,
        team: proc::pid(),
        nub_port,
    });
    // As `debug/user_debugger.cpp:debugger_write`: the lock and the write
    // are waits a kill ends (`B_KILL_CAN_INTERRUPT`); a kill there is acted
    // on once the lock is given back, so it is always released.
    let acquired = threads::with_kill_deferred(|| {
        if servercalls::call_kill_open(ServercallId::AcquireSem, &[lock.into()]) != 0 {
            // The debugger is probably gone.
            return false;
        }
        // Marks the thread suspended; the wait below suspends it.
        servercalls::call(ServercallId::SuspendThread, &[tid.into()]);
        servercalls::call_kill_open(
            ServercallId::WritePortEtc,
            &[
                port.into(),
                code.into(),
                ptr(message.as_ptr()),
                size(message.len()),
                0,
                haiku_abi::B_INFINITE_TIMEOUT,
            ],
        );
        servercalls::call(ServercallId::ReleaseSem, &[lock.into()]);
        true
    });
    if !acquired {
        return;
    }
    // Stopped until the debugger resumes it; a kill still ends the wait
    // when the caller holds no loader section (the syscall reports).
    servercalls::call_kill_only(ServercallId::WaitForResume, &[]);
}

/// The syscall's argument block, for the syscall messages.
fn syscall_args(args: *mut c_void) -> Vec<u8> {
    crate::sys::guest::bytes(args, core::SYSCALL_ARGS).unwrap_or_default()
}

/// Hostcall `debugger_pre_syscall`.
pub extern "C" fn pre_syscall(index: u32, args: *mut c_void) {
    if !INSTALLED.load(Ordering::Relaxed) {
        return;
    }
    let (pre, post, args) = {
        let _section = crate::sys::signals::Blocked::new();
        let (pre, post) = with(|i| i.syscall_flags(proc::tid()));
        (pre, post, if pre { syscall_args(args) } else { Vec::new() })
    };
    if pre {
        report(core::MSG_PRE_SYSCALL, |o| {
            core::pre_syscall(o, index, &args)
        });
    }
    if post {
        SYSCALL_START.set(proc::monotonic_us());
    }
}

/// Hostcall `debugger_post_syscall`.
pub extern "C" fn post_syscall(index: u32, args: *mut c_void, result: u64) {
    if !INSTALLED.load(Ordering::Relaxed) {
        return;
    }
    let start = SYSCALL_START.get();
    let (post, args) = {
        let _section = crate::sys::signals::Blocked::new();
        let (_, post) = with(|i| i.syscall_flags(proc::tid()));
        let report = post && start != -1;
        (
            report,
            if report {
                syscall_args(args)
            } else {
                Vec::new()
            },
        )
    };
    if post {
        SYSCALL_START.set(-1);
        let end = proc::monotonic_us();
        report(core::MSG_POST_SYSCALL, |o| {
            core::post_syscall(o, index, &args, result, start, end)
        });
    }
}

/// A thread was created (`B_TEAM_DEBUG_THREADS`).
pub fn thread_created(tid: i32) {
    if INSTALLED.load(Ordering::Relaxed) && with(|i| i.team_flags & core::B_TEAM_DEBUG_THREADS != 0)
    {
        report(core::MSG_THREAD_CREATED, |o| core::created(o, tid));
    }
}

/// A team was created (`B_TEAM_DEBUG_TEAM_CREATION`).
pub fn team_created(pid: i32) {
    if INSTALLED.load(Ordering::Relaxed)
        && with(|i| i.team_flags & core::B_TEAM_DEBUG_TEAM_CREATION != 0)
    {
        report(core::MSG_TEAM_CREATED, |o| core::created(o, pid));
    }
}

/// Starts the nub thread and resumes it. Its stack is the loader's, freed
/// when the thread is joined (the C++ loader reused one stack, which a nub
/// still leaving it could share with the next).
fn start_nub() -> i32 {
    // The previous nub (its debugger went) is joined first.
    let old = NUB_THREAD.swap(-1, Ordering::Relaxed);
    if old >= 0 {
        threads::wait_for_thread(old, 0, 0, std::ptr::null_mut());
    }
    let name = CString::new(format!("team {} debug task", proc::pid())).unwrap_or_default();
    let mut attributes = ThreadCreationAttributes {
        entry: Some(nub_entry),
        name: name.as_ptr(),
        args1: std::ptr::null_mut(),
        args2: std::ptr::null_mut(),
        stack_address: std::ptr::null_mut(),
        stack_size: USER_STACK_SIZE,
        guard_size: USER_STACK_GUARD_SIZE,
        pthread: std::ptr::null_mut(),
        priority: haiku_abi::B_NORMAL_PRIORITY,
        flags: 0,
    };
    let thread = threads::spawn_thread((&raw mut attributes).cast());
    NUB_THREAD.store(thread, Ordering::Relaxed);
    thread
}

/// Installs a team debugger (the `install_team_debugger` request): the
/// write-lock semaphore, the nub port owned by the debugger's team, the
/// nub thread. Returns the nub port or an error.
pub fn install(debugger_team: i32, debugger_port: i32) -> i32 {
    if INSTALLING.swap(true, Ordering::Relaxed) {
        return B_NOT_ALLOWED;
    }
    if INSTALLED.load(Ordering::Relaxed) {
        INSTALLING.store(false, Ordering::Relaxed);
        return B_NOT_ALLOWED;
    }
    let pid = proc::pid();
    let named = |call, count: i64, name: String| {
        servercalls::status(servercalls::call(
            call,
            &[count, ptr(name.as_ptr()), size(name.len())],
        ))
    };
    let lock = named(
        ServercallId::CreateSem,
        1,
        format!("team {pid} debugger port write"),
    );
    let result = if lock < 0 {
        lock
    } else {
        let nub_port = named(ServercallId::CreatePort, 1, format!("team {pid} debug"));
        let owner = if nub_port < 0 {
            nub_port
        } else {
            servercalls::status(servercalls::call(
                ServercallId::SetPortOwner,
                &[nub_port.into(), debugger_team.into()],
            ))
        };
        if owner < 0 {
            if nub_port >= 0 {
                servercalls::call(ServercallId::DeletePort, &[nub_port.into()]);
            }
            servercalls::call(ServercallId::DeleteSem, &[lock.into()]);
            owner
        } else {
            with(|i| {
                *i = Info::none();
                i.debugger_port = debugger_port;
                i.write_lock = lock;
                i.nub_port = nub_port;
            });
            let thread = start_nub();
            if thread < 0 {
                servercalls::call(ServercallId::DeletePort, &[nub_port.into()]);
                servercalls::call(ServercallId::DeleteSem, &[lock.into()]);
                thread
            } else {
                servercalls::call(
                    ServercallId::RegisterNub,
                    &[nub_port.into(), thread.into(), lock.into()],
                );
                INSTALLED.store(true, Ordering::Relaxed);
                servercalls::call(ServercallId::ResumeThread, &[thread.into()]);
                nub_port
            }
        }
    };
    INSTALLING.store(false, Ordering::Relaxed);
    result
}

/// Takes the state an exec'ing loader passed (`--debugger`), and starts a
/// nub thread for it.
pub fn restore(text: &[u8]) {
    if text.is_empty() {
        return;
    }
    let Some(info) = Info::parse(text, proc::tid()) else {
        return;
    };
    let installed = info.installed;
    with(|i| *i = info);
    INSTALLED.store(installed, Ordering::Relaxed);
    if installed {
        let thread = start_nub();
        if thread >= 0 {
            servercalls::call(ServercallId::ResumeThread, &[thread.into()]);
        }
    }
}

/// Reads this process's memory for the debugger.
struct Memory;

impl core::Memory for Memory {
    fn area_for(&mut self, address: usize) -> i32 {
        servercalls::status(servercalls::call(
            ServercallId::AreaFor,
            &[servercalls::size(address)],
        ))
    }

    fn area(&mut self, id: i32) -> Result<(usize, usize, u32), i32> {
        let mut info = haiku_area_info {
            area: -1,
            name: [0; 32],
            size: 0,
            lock: 0,
            protection: 0,
            team: 0,
            ram_size: 0,
            copy_count: 0,
            in_count: 0,
            out_count: 0,
            address: std::ptr::null_mut(),
        };
        let status = servercalls::status(servercalls::call(
            ServercallId::GetAreaInfo,
            &[id.into(), ptr_mut(&raw mut info)],
        ));
        if status == B_OK {
            Ok((info.address.addr(), info.size, info.protection))
        } else {
            Err(status)
        }
    }

    fn set_protection(&mut self, id: i32, protection: u32) -> i32 {
        crate::runtime()
            .and_then(|r| r.set_area_protection(id, protection))
            .unwrap_or(B_BAD_ADDRESS)
    }

    fn copy(&mut self, address: usize, len: usize) -> Option<Vec<u8>> {
        crate::sys::guest::bytes(std::ptr::with_exposed_provenance(address), len)
    }
}

/// Sends a nub reply.
fn write_reply(port: i32, code: i32, reply: &[u8]) {
    servercalls::call(
        ServercallId::WritePortEtc,
        &[
            port.into(),
            code.into(),
            ptr(reply.as_ptr()),
            size(reply.len()),
            0,
            haiku_abi::B_INFINITE_TIMEOUT,
        ],
    );
}

/// What a profiler message needs to know about `thread` and `area`,
/// asked of the server before the profile table is locked.
fn lookup(thread: i32, area: Option<i32>) -> core::Lookup {
    let mut info = haiku_abi::haiku_thread_info {
        thread: -1,
        team: -1,
        name: [0; 32],
        state: 0,
        priority: 0,
        sem: 0,
        user_time: 0,
        kernel_time: 0,
        stack_base: std::ptr::null_mut(),
        stack_end: std::ptr::null_mut(),
    };
    let status = servercalls::call(
        ServercallId::GetThreadInfo,
        &[thread.into(), ptr_mut(&raw mut info)],
    );
    core::Lookup {
        in_team: status == 0 && info.team == proc::pid(),
        area: area.map_or(B_OK, |a| {
            core::Memory::area(&mut Memory, a).map_or_else(|e| e, |_| B_OK)
        }),
    }
}

/// `B_DEBUG_MESSAGE_START_PROFILER`: the table's answer, and a sampling
/// timer for a thread it accepts (`schedule_profiling_timer`). A thread
/// for which no sampler can be had (all [`crate::profiler::SLOTS`] in use,
/// or no host timer) is profiled without samples.
fn start_profile(
    found: core::Lookup,
    (thread, interval, sample_area): (i32, i64, i32),
    (stack_depth, variable): (i32, bool),
    area_size: usize,
) -> Vec<u8> {
    let mut guard = PROFILES.lock();
    let profiles = guard.get_or_insert_with(NubProfiles::default);
    let reply = profiles
        .table
        .start(found, thread, interval, sample_area, stack_depth, variable);
    let accepted = reply.get(..4) == Some(&B_OK.to_ne_bytes()[..]);
    let mut replaced = None;
    if let Some(profile) = profiles.table.get(thread).filter(|_| accepted) {
        let depth = usize::try_from(profile.stack_depth).unwrap_or(1);
        if let Some(sampler) = Sampler::start(thread, profile.interval, depth, variable, area_size)
        {
            replaced = profiles.samplers.insert(thread, sampler);
        }
    }
    // A sampler is never dropped under the lock: dropping it may wait for
    // its slot (`profiler::Slot::take`).
    drop(guard);
    drop(replaced);
    reply
}

/// `B_DEBUG_MESSAGE_STOP_PROFILER`: the sampler stops, its samples go into
/// the debugger's sample area (through the server: the loader cannot map
/// it), and the reply says how many.
fn stop_profile(found: core::Lookup, origin: Origin, thread: i32) -> Vec<u8> {
    let (sampler, area) = {
        let mut guard = PROFILES.lock();
        let profiles = guard.get_or_insert_with(NubProfiles::default);
        (
            profiles.samplers.remove(&thread),
            profiles.table.get(thread).map(|p| p.sample_area),
        )
    };
    let collected = sampler.map(Sampler::stop).unwrap_or_default();
    let mut tally = Tally {
        sample_count: 0,
        dropped_ticks: i32::try_from(collected.dropped).unwrap_or(i32::MAX),
    };
    if let Some(area) = area.filter(|_| !collected.samples.is_empty() && found.in_team) {
        let bytes: Vec<u8> = collected
            .samples
            .iter()
            .flat_map(|v| v.to_ne_bytes())
            .collect();
        let written = servercalls::call(
            ServercallId::WriteDebuggerArea,
            &[area.into(), 0, ptr(bytes.as_ptr()), size(bytes.len())],
        );
        if written == 0 {
            tally.sample_count = i32::try_from(collected.samples.len()).unwrap_or(i32::MAX);
        }
    }
    PROFILES
        .lock()
        .get_or_insert_with(NubProfiles::default)
        .table
        .stop(found, origin, thread, tally)
}

/// The nub message codes reported unhandled (after [`PROFILES`] in the
/// lock order).
pub static SEEN: SignalMutex<BTreeSet<i32>> = SignalMutex::new(BTreeSet::new());

/// Reports an unhandled nub message once per message code (at most 64
/// codes), as the kernel-behaviour runner looks for the line.
fn unhandled(op: i32) {
    let mut seen = SEEN.lock();
    if seen.len() < 64 && seen.insert(op) {
        eprintln!("Unimplemented nub thread operation: {op}");
    }
}

/// The nub thread (`loader_debugger_nub_thread_entry`): reads the nub port
/// until it is deleted (the debugger gone).
extern "C" fn nub_entry(_a1: *mut c_void, _a2: *mut c_void) -> c_int {
    let mut memory = Memory;
    let nub_port = with(|i| i.nub_port);
    let mut data = vec![0u8; core::NUB_MESSAGE_SIZE];
    loop {
        let mut op: i32 = 0;
        let read = servercalls::call(
            ServercallId::ReadPortEtc,
            &[
                nub_port.into(),
                ptr_mut(&raw mut op),
                ptr_mut(data.as_mut_ptr()),
                size(data.len()),
                0,
                haiku_abi::B_INFINITE_TIMEOUT,
            ],
        );
        if read < 0 {
            // The port is gone: so is the debugger, and its profiles
            // (`_user_remove_team_debugger`).
            INSTALLED.store(false, Ordering::Relaxed);
            let gone = PROFILES.lock().take();
            if let Some(mut profiles) = gone {
                profiles.clear();
            }
            return 0;
        }
        match NubMessage::decode(op, &data) {
            NubMessage::ReadMemory {
                reply_port,
                address,
                size: length,
            } => {
                let reply = core::read_memory(&mut memory, address, length);
                servercalls::call(
                    ServercallId::WritePortEtc,
                    &[
                        reply_port.into(),
                        core::NUB_READ_MEMORY.into(),
                        ptr(reply.as_ptr()),
                        size(reply.len()),
                        0,
                        haiku_abi::B_INFINITE_TIMEOUT,
                    ],
                );
            }
            NubMessage::SetTeamFlags(flags) => with(|i| i.team_flags = flags),
            NubMessage::SetThreadFlags { thread, flags } => with(|i| {
                i.thread_flags.insert(thread, flags);
            }),
            NubMessage::ContinueThread(thread) => {
                servercalls::call(ServercallId::ResumeThread, &[thread.into()]);
            }
            NubMessage::StartProfiler {
                reply_port,
                thread,
                interval,
                sample_area,
                stack_depth,
                variable_stack_depth,
            } => {
                let found = lookup(thread, Some(sample_area));
                let area_size = core::Memory::area(&mut Memory, sample_area).map_or(0, |a| a.1);
                let reply = start_profile(
                    found,
                    (thread, interval, sample_area),
                    (stack_depth, variable_stack_depth),
                    area_size,
                );
                write_reply(reply_port, op, &reply);
            }
            NubMessage::StopProfiler { reply_port, thread } => {
                let origin = Origin {
                    thread,
                    team: proc::pid(),
                    nub_port,
                };
                let found = lookup(thread, None);
                let reply = stop_profile(found, origin, thread);
                write_reply(reply_port, op, &reply);
            }
            NubMessage::Other(_) => unhandled(op),
        }
    }
}
