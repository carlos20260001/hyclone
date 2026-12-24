//! The hostcalls of the extended commpage (`extended_commpage.h`): what
//! monika calls in the loader. Each blocks the guest's signals while it
//! runs (docs/rust/LOADER.md §1.3); the TLS, time and descriptor ones,
//! which touch nothing shared, do not.

use std::{
    collections::HashMap,
    ffi::{c_char, c_int, c_void},
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

use haiku_abi::{
    B_BAD_ADDRESS, B_BAD_VALUE, B_OK, haiku_cpu_info, haiku_cpu_topology_core_info,
    haiku_cpu_topology_node_info, haiku_cpu_topology_node_info__bindgen_ty_1,
    haiku_cpu_topology_package_info, haiku_cpu_topology_root_info, haiku_sem_t, hostcalls,
    team_usage_info,
};
use hyclone_loader_core::{
    cbuf,
    idmap::IdMap,
    procfs,
    reserved::Reservations,
    sysinfo,
    timeout::Deadline,
    usermutex::{self, Lock},
    vchroot::{SystemHost, Vchroot},
};

use crate::{
    debugger, dirs,
    locks::{RawLock, SignalMutex},
    process, servercalls,
    sys::{futex, guest, proc, signals, tls},
    threads,
};

/// The longest guest path read (the kernel's `B_PATH_NAME_LENGTH` is 1024;
/// longer ones are cut).
pub const MAX_PATH: usize = 4096;

// ---------------------------------------------------------------- paths

static PREFIX: OnceLock<Vchroot<SystemHost>> = OnceLock::new();

/// Sets the prefix once, at start-up.
pub fn set_prefix(vchroot: Vchroot<SystemHost>) {
    let _ = PREFIX.set(vchroot);
}

/// The prefix (set before any guest code runs).
pub fn prefix() -> Option<&'static Vchroot<SystemHost>> {
    PREFIX.get()
}

/// Writes `bytes` to a guest buffer of `size` as `strncpy` does, except
/// that only one terminator is written; returns `bytes.len()`.
pub fn out(buffer: *mut c_char, size: usize, bytes: &[u8]) -> usize {
    if !buffer.is_null() && size > 0 {
        let n = bytes.len().min(size);
        guest::write_bytes(buffer.cast(), bytes.get(..n).unwrap_or_default());
        if n < size {
            guest::write(buffer.wrapping_add(n), 0);
        }
    }
    bytes.len()
}

fn path_call(
    path: *const c_char,
    f: impl FnOnce(&Vchroot<SystemHost>, &[u8]) -> Vec<u8>,
) -> Option<Vec<u8>> {
    let vchroot = prefix()?;
    let path = guest::cstr(path, MAX_PATH).unwrap_or_default();
    Some(f(vchroot, &path))
}

extern "C" fn vchroot_expand(path: *const c_char, host: *mut c_char, size: usize) -> usize {
    let _b = signals::Blocked::new();
    let r = path_call(path, |v, p| v.expand(p)).unwrap_or_default();
    out(host, size, &r)
}

extern "C" fn vchroot_unexpand(host: *const c_char, path: *mut c_char, size: usize) -> usize {
    let _b = signals::Blocked::new();
    let r = path_call(host, |v, p| v.unexpand(p)).unwrap_or_default();
    out(path, size, &r)
}

extern "C" fn vchroot_expandat(
    fd: c_int,
    path: *const c_char,
    host: *mut c_char,
    size: usize,
) -> usize {
    let _b = signals::Blocked::new();
    let r = path_call(path, |v, p| v.expand_at(fd, p)).unwrap_or_default();
    out(host, size, &r)
}

extern "C" fn vchroot_unexpandat(
    fd: c_int,
    host: *const c_char,
    path: *mut c_char,
    size: usize,
) -> usize {
    let _b = signals::Blocked::new();
    let r = path_call(host, |v, p| v.unexpand_at(fd, p)).unwrap_or_default();
    out(path, size, &r)
}

extern "C" fn vchroot_expandlink(path: *const c_char, host: *mut c_char, size: usize) -> usize {
    let _b = signals::Blocked::new();
    let r = path_call(path, |v, p| v.expand_link(p)).unwrap_or_default();
    out(host, size, &r)
}

extern "C" fn vchroot_expandlinkat(
    fd: c_int,
    path: *const c_char,
    host: *mut c_char,
    size: usize,
) -> usize {
    let _b = signals::Blocked::new();
    let r = path_call(path, |v, p| v.expand_link_at(fd, p)).unwrap_or_default();
    out(host, size, &r)
}

// ---------------------------------------------------------------- system

fn read_text(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

extern "C" fn get_cpu_count() -> i64 {
    proc::cpus().0
}

extern "C" fn get_cpu_info(index: c_int, info: *mut haiku_cpu_info) {
    let _b = signals::Blocked::new();
    let dir = format!("/sys/devices/system/cpu/cpu{index}");
    // Without an `online` file (cpu0, some hosts), the CPU is enabled.
    let enabled = read_text(&format!("{dir}/online")).is_none_or(|t| t.trim() != "0");
    let khz = read_text(&format!("{dir}/cpufreq/cpuinfo_cur_freq"))
        .or_else(|| read_text(&format!("{dir}/cpufreq/cpuinfo_max_freq")))
        .and_then(|t| t.trim().parse::<u64>().ok())
        .unwrap_or(0);
    // No per-CPU active time on the host: the uptime, in microseconds (the
    // C++ loader reported seconds).
    let uptime = read_text("/proc/uptime")
        .and_then(|t| {
            t.split_whitespace()
                .next()
                .and_then(|s| s.split('.').next().map(str::to_owned))
        })
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    guest::write(
        info,
        haiku_cpu_info {
            active_time: uptime.saturating_mul(1_000_000).max(0).cast_unsigned(),
            enabled,
            current_frequency: khz.saturating_mul(1000),
        },
    );
}

struct HostCpus;

impl sysinfo::Cpus for HostCpus {
    fn core_siblings(&self, cpu: u64) -> Option<u64> {
        let text = read_text(&format!(
            "/sys/devices/system/cpu/cpu{cpu}/topology/core_siblings"
        ))?;
        // A comma-separated hexadecimal mask; the lowest 64 CPUs count.
        let last = text.trim().rsplit(',').next()?;
        u64::from_str_radix(last, 16).ok()
    }

    fn cache_line_size(&self, cpu: u64) -> u32 {
        read_text(&format!(
            "/sys/devices/system/cpu/cpu{cpu}/cache/index0/coherency_line_size"
        ))
        .and_then(|t| t.trim().parse().ok())
        .unwrap_or_else(|| {
            u32::try_from(proc::sysconf(libc::_SC_LEVEL1_DCACHE_LINESIZE)).unwrap_or(0)
        })
    }

    fn model(&self, _cpuinfo_model: u64) -> u32 {
        proc::cpu_signature()
    }
}

fn node_info(node: sysinfo::Node) -> haiku_cpu_topology_node_info {
    use haiku_abi::{
        haiku_topology_level_type_B_TOPOLOGY_CORE as CORE,
        haiku_topology_level_type_B_TOPOLOGY_PACKAGE as PACKAGE,
        haiku_topology_level_type_B_TOPOLOGY_ROOT as ROOT,
        haiku_topology_level_type_B_TOPOLOGY_SMT as SMT,
    };
    let none = haiku_cpu_topology_node_info__bindgen_ty_1 {
        core: haiku_cpu_topology_core_info {
            model: 0,
            default_frequency: 0,
        },
    };
    let (id, type_, level, data) = match node {
        sysinfo::Node::Root(platform) => (
            0,
            ROOT,
            3,
            haiku_cpu_topology_node_info__bindgen_ty_1 {
                root: haiku_cpu_topology_root_info { platform },
            },
        ),
        sysinfo::Node::Package {
            id,
            vendor,
            cache_line_size,
        } => (
            id,
            PACKAGE,
            2,
            haiku_cpu_topology_node_info__bindgen_ty_1 {
                package: haiku_cpu_topology_package_info {
                    vendor,
                    cache_line_size,
                },
            },
        ),
        sysinfo::Node::Core {
            id,
            model,
            default_frequency,
        } => (
            id,
            CORE,
            1,
            haiku_cpu_topology_node_info__bindgen_ty_1 {
                core: haiku_cpu_topology_core_info {
                    model,
                    default_frequency,
                },
            },
        ),
        sysinfo::Node::Smt(id) => (id, SMT, 0, none),
    };
    haiku_cpu_topology_node_info {
        id,
        type_,
        level,
        data,
    }
}

extern "C" fn get_cpu_topology_info(
    info: *mut haiku_cpu_topology_node_info,
    count: *mut u32,
) -> c_int {
    let _b = signals::Blocked::new();
    let Some(max) = guest::read(count) else {
        return B_BAD_ADDRESS;
    };
    if max == 0 {
        return B_OK;
    }
    let platform = match proc::machine().as_deref() {
        Some(b"x86_64") => haiku_abi::haiku_cpu_platform_B_CPU_x86_64,
        Some(b"aarch64") => haiku_abi::haiku_cpu_platform_B_CPU_ARM_64,
        _ => haiku_abi::haiku_cpu_platform_B_CPU_UNKNOWN,
    };
    let cpuinfo = read_text("/proc/cpuinfo").unwrap_or_default();
    let Some(nodes) = sysinfo::topology(
        &cpuinfo,
        platform,
        &HostCpus,
        usize::try_from(max).unwrap_or(0),
    ) else {
        return haiku_abi::HAIKU_POSIX_ENOSYS;
    };
    for (i, node) in nodes.iter().enumerate() {
        guest::write(info.wrapping_add(i), node_info(*node));
    }
    guest::write(count, u32::try_from(nodes.len()).unwrap_or(0));
    B_OK
}

extern "C" fn get_cpu_topology_count() -> i64 {
    let _b = signals::Blocked::new();
    sysinfo::topology_count(read_text("/proc/cpuinfo").as_deref(), proc::cpus().1)
}

fn numeric_entries(dir: &str) -> impl Iterator<Item = std::fs::DirEntry> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            e.file_name()
                .as_encoded_bytes()
                .iter()
                .all(u8::is_ascii_digit)
        })
}

extern "C" fn get_thread_count() -> i64 {
    let _b = signals::Blocked::new();
    let n = numeric_entries("/proc")
        .map(|e| std::fs::read_dir(e.path().join("task")).map_or(0, Iterator::count))
        .sum::<usize>();
    i64::try_from(n).unwrap_or(i64::MAX)
}

extern "C" fn get_process_count() -> i64 {
    let _b = signals::Blocked::new();
    i64::try_from(numeric_entries("/proc").count()).unwrap_or(i64::MAX)
}

extern "C" fn get_page_size() -> i64 {
    proc::sysconf(libc::_SC_PAGESIZE)
}

extern "C" fn get_cached_memory_size() -> i64 {
    let _b = signals::Blocked::new();
    read_text("/proc/meminfo").map_or(0, |t| procfs::cached_memory(&t))
}

extern "C" fn get_max_threads() -> i64 {
    let _b = signals::Blocked::new();
    read_text("/proc/sys/kernel/threads-max").map_or(-1, |t| procfs::nth_number(&t, 0))
}

extern "C" fn get_max_sems() -> i64 {
    let _b = signals::Blocked::new();
    read_text("/proc/sys/kernel/sem").map_or(-1, |t| procfs::nth_number(&t, 1))
}

extern "C" fn get_max_procs() -> i64 {
    let _b = signals::Blocked::new();
    read_text("/proc/sys/kernel/pid_max").map_or(-1, |t| procfs::nth_number(&t, 0))
}

/// `B_TEAM_USAGE_CHILDREN`.
const B_TEAM_USAGE_CHILDREN: c_int = -1;

extern "C" fn get_process_usage(pid: c_int, who: c_int, info: *mut team_usage_info) -> c_int {
    let _b = signals::Blocked::new();
    let usage = if pid == 0 {
        match who {
            0 | B_TEAM_USAGE_CHILDREN => proc::usage(who != 0),
            _ => return B_BAD_VALUE,
        }
    } else if who != 0 {
        return B_BAD_VALUE;
    } else {
        let Some(stat) = read_text(&format!("/proc/{pid}/stat")) else {
            return haiku_abi::HAIKU_POSIX_ENOSYS;
        };
        let hz = u64::try_from(proc::sysconf(libc::_SC_CLK_TCK)).unwrap_or(100);
        procfs::stat_times(&stat)
            .map(|(u, s)| (procfs::ticks_to_us(u, hz), procfs::ticks_to_us(s, hz)))
    };
    match usage {
        Some((user_time, kernel_time)) => {
            guest::write(
                info,
                team_usage_info {
                    user_time: user_time.max(0).cast_unsigned(),
                    kernel_time: kernel_time.max(0).cast_unsigned(),
                },
            );
            B_OK
        }
        None => B_BAD_VALUE,
    }
}

// ---------------------------------------------------------------- reservations

/// The reserved-range lock monika holds across its calls.
pub static RESERVED_LOCK: RawLock = RawLock::new();
/// The reservations, used only while [`RESERVED_LOCK`] is held (the inner
/// mutex is for memory safety and is never contended).
pub static RESERVED: SignalMutex<Reservations> = SignalMutex::new(Reservations::new());

extern "C" fn lock_reserved_range_data() {
    // Held across hostcalls, with the guest's signals blocked until the
    // unlock (rule 1: a handler never runs on top of it).
    signals::hold();
    RESERVED_LOCK.lock();
}

extern "C" fn unlock_reserved_range_data() {
    RESERVED_LOCK.unlock();
    signals::release();
}

extern "C" fn register_reserved_range(address: *mut c_void, size: usize) {
    RESERVED.lock().register(address.addr(), size);
}

extern "C" fn unregister_reserved_range(address: *mut c_void, size: usize) {
    RESERVED.lock().unregister(address.addr(), size);
}

extern "C" fn map_reserved_range(address: *mut c_void, size: usize) {
    RESERVED.lock().map(address.addr(), size);
}

extern "C" fn unmap_reserved_range(address: *mut c_void, size: usize) {
    // monika asks `next_reserved_range` for where the reserved part begins.
    RESERVED.lock().give_back(address.addr(), size);
}

extern "C" fn is_in_reserved_range(address: *mut c_void, size: usize) -> bool {
    RESERVED.lock().is_in(address.addr(), size)
}

extern "C" fn collides_with_reserved_range(address: *mut c_void, size: usize) -> bool {
    RESERVED.lock().collides(address.addr(), size)
}

extern "C" fn reserved_range_longest_mappable_from(address: *mut c_void, max: usize) -> usize {
    RESERVED.lock().longest_mappable_from(address.addr(), max)
}

fn next_out(found: Option<(usize, usize)>, next: *mut *mut c_void) -> usize {
    match found {
        Some((start, size)) => {
            guest::write(next, std::ptr::with_exposed_provenance_mut(start));
            size
        }
        None => 0,
    }
}

extern "C" fn next_reserved_range(address: *mut c_void, next: *mut *mut c_void) -> usize {
    let found = RESERVED.lock().next_range(address.addr());
    next_out(found, next)
}

/// In the kernel's model an area inside a reservation is no longer part of
/// it (`core::reserved`), so a reservation has no mappings: always none.
/// Kept in the table, which the C++ loader shares.
extern "C" fn next_reserved_range_mapping(_address: *mut c_void, _next: *mut *mut c_void) -> usize {
    0
}

// ---------------------------------------------------------------- subsystem locks

/// The subsystem locks, by id; never freed (the C++ loader's deque).
pub static SUBSYSTEMS: SignalMutex<Vec<&'static RawLock>> = SignalMutex::new(Vec::new());

/// `HYCLONE_SUBSYSTEM_LOCK_UNINITIALIZED`.
const UNINITIALIZED: c_int = -1;

extern "C" fn lock_subsystem(id: *mut c_int) {
    let lock = {
        let mut table = SUBSYSTEMS.lock();
        let current = guest::read(id).unwrap_or(UNINITIALIZED);
        match usize::try_from(current)
            .ok()
            .and_then(|i| table.get(i).copied())
        {
            Some(lock) => lock,
            None => {
                let lock: &'static RawLock = Box::leak(Box::new(RawLock::new()));
                table.push(lock);
                guest::write(
                    id,
                    c_int::try_from(table.len().saturating_sub(1)).unwrap_or(0),
                );
                lock
            }
        }
    };
    // A guest lock: waited for with the guest's signals as they are.
    lock.lock();
}

extern "C" fn unlock_subsystem(id: c_int) {
    let lock = usize::try_from(id)
        .ok()
        .and_then(|i| SUBSYSTEMS.lock().get(i).copied());
    if let Some(lock) = lock {
        lock.unlock();
    }
}

// ---------------------------------------------------------------- id maps

/// The id maps, by handle (a number the guest sees as a pointer).
pub static IDMAPS: SignalMutex<Option<HashMap<usize, IdMap>>> = SignalMutex::new(None);
static NEXT_IDMAP: AtomicUsize = AtomicUsize::new(1);

extern "C" fn idmap_create() -> *mut c_void {
    let handle = NEXT_IDMAP.fetch_add(1, Ordering::Relaxed);
    IDMAPS
        .lock()
        .get_or_insert_with(HashMap::new)
        .insert(handle, IdMap::default());
    std::ptr::without_provenance_mut(handle)
}

extern "C" fn idmap_destroy(map: *mut c_void) {
    if let Some(maps) = IDMAPS.lock().as_mut() {
        maps.remove(&map.addr());
    }
}

extern "C" fn idmap_add(map: *mut c_void, data: *mut c_void) -> c_int {
    IDMAPS
        .lock()
        .as_mut()
        .and_then(|maps| maps.get_mut(&map.addr()))
        .and_then(|m| m.add(data.expose_provenance()))
        .unwrap_or(-1)
}

extern "C" fn idmap_get(map: *mut c_void, id: c_int) -> *mut c_void {
    let value = IDMAPS
        .lock()
        .as_ref()
        .and_then(|maps| maps.get(&map.addr()))
        .map_or(0, |m| m.get(id));
    std::ptr::with_exposed_provenance_mut(value)
}

extern "C" fn idmap_remove(map: *mut c_void, id: c_int) {
    if let Some(m) = IDMAPS
        .lock()
        .as_mut()
        .and_then(|maps| maps.get_mut(&map.addr()))
    {
        m.remove(id);
    }
}

// ---------------------------------------------------------------- user mutexes

/// The user mutexes' waiters.
pub static MUTEXES: SignalMutex<Option<usermutex::Table>> = SignalMutex::new(None);

/// The kill handler: the thread's user mutex wait, if it is in one, is
/// marked gone, so no unblock hands it the mutex. Async-signal-safe.
pub fn leave_wait() {
    futex::wait_slot::leave();
}

/// A wait that did not come back to `wait_for_mutex`: a guest handler's
/// call on top of it, or one after the handler jumped out (the two need no
/// telling apart: the kernel ends an interrupted wait before the handler
/// runs). The waiter leaves the queue and is woken; a wait still asleep
/// ends with `B_INTERRUPTED`, which libroot retries. `killed`: the thread
/// is ending after a kill in the wait, and keeps a mutex already handed to
/// it, as the kernel's would.
pub fn forget_abandoned_wait(killed: bool) {
    let Some((address, waiter)) = futex::wait_slot::take() else {
        return;
    };
    let Some(word) = guest::Word::new(std::ptr::with_exposed_provenance_mut(address)) else {
        return;
    };
    let mut table = MUTEXES.lock();
    let table = table.get_or_insert_with(usermutex::Table::default);
    if killed {
        table.forget_killed(address, &word, &waiter);
        return;
    }
    for next in table.forget(address, &word, &waiter) {
        futex::wake(&next.state, 1);
    }
}

/// Waits for a queued user mutex lock: unblocked (rule 2), interruptible
/// as the kernel's (`B_CAN_INTERRUPT`: libroot retries `B_INTERRUPTED`).
fn wait_for_mutex(
    address: usize,
    word: guest::Word,
    waiter: &std::sync::Arc<usermutex::Waiter>,
    deadline: Deadline,
) -> c_int {
    let mut status = B_OK;
    let recorded = futex::wait_slot::enter(address, waiter);
    loop {
        if waiter.granted() {
            break;
        }
        if waiter.left() {
            // A call on top of this wait took it out (see
            // `forget_abandoned_wait`).
            drop(recorded);
            return haiku_abi::B_INTERRUPTED;
        }
        let remaining = deadline.remaining(proc::monotonic_us());
        if remaining == Some(0) {
            status = haiku_abi::B_TIMED_OUT;
            break;
        }
        match signals::wait(|| futex::wait(&waiter.state, 0, remaining)) {
            futex::Wake::Interrupted => {
                status = haiku_abi::B_INTERRUPTED;
                break;
            }
            futex::Wake::TimedOut | futex::Wake::Woken => {}
        }
    }
    drop(recorded);
    let mut table = MUTEXES.lock();
    let granted = table
        .get_or_insert_with(usermutex::Table::default)
        .finish(address, &word, waiter);
    if granted { B_OK } else { status }
}

fn mutex_lock_inner(
    mutex: *mut i32,
    flags: u32,
    timeout: i64,
    unblock_first: Option<(guest::Word, usize, u32)>,
) -> c_int {
    forget_abandoned_wait(false);
    let Some(word) = guest::Word::new(mutex) else {
        return B_BAD_ADDRESS;
    };
    let address = mutex.addr();
    let lock = {
        let mut table = MUTEXES.lock();
        let table = table.get_or_insert_with(usermutex::Table::default);
        if let Some((from, from_address, from_flags)) = unblock_first {
            for waiter in table.unblock(from_address, &from, from_flags) {
                futex::wake(&waiter.state, 1);
            }
        }
        table.lock(address, &word)
    };
    match lock {
        Lock::Acquired => B_OK,
        Lock::Wait(waiter) => {
            let deadline = Deadline::new(flags, timeout, proc::monotonic_us());
            wait_for_mutex(address, word, &waiter, deadline)
        }
    }
}

extern "C" fn mutex_lock(mutex: *mut i32, _name: *const c_char, flags: u32, timeout: i64) -> c_int {
    let _b = signals::Blocked::new();
    mutex_lock_inner(mutex, flags, timeout, None)
}

extern "C" fn mutex_unblock(mutex: *mut i32, flags: u32) -> c_int {
    let Some(word) = guest::Word::new(mutex) else {
        return B_BAD_ADDRESS;
    };
    let mut table = MUTEXES.lock();
    for waiter in
        table
            .get_or_insert_with(usermutex::Table::default)
            .unblock(mutex.addr(), &word, flags)
    {
        futex::wake(&waiter.state, 1);
    }
    B_OK
}

extern "C" fn mutex_switch_lock(
    from: *mut i32,
    from_flags: u32,
    to: *mut i32,
    _name: *const c_char,
    to_flags: u32,
    timeout: i64,
) -> c_int {
    let _b = signals::Blocked::new();
    let Some(from_word) = guest::Word::new(from) else {
        return B_BAD_ADDRESS;
    };
    mutex_lock_inner(
        to,
        to_flags,
        timeout,
        Some((from_word, from.addr(), from_flags)),
    )
}

// ---------------------------------------------------------------- semaphores, signals

/// Named POSIX semaphores: the host's `sem_t` to the guest's first one.
pub static SEMAPHORES: SignalMutex<Option<HashMap<usize, usize>>> = SignalMutex::new(None);

extern "C" fn realtime_sem_open(
    name: *const c_char,
    flags: c_int,
    mode: haiku_abi::haiku_mode_t,
    count: u32,
    sem: *mut haiku_sem_t,
    used: *mut *mut haiku_sem_t,
) -> c_int {
    let _b = signals::Blocked::new();
    // Errors are host errnos, negated: monika converts them (`LinuxToB`).
    let Some(name) = guest::cstr(name, MAX_PATH) else {
        return -libc::EFAULT;
    };
    let host = match proc::sem_open(&name, flags, mode, count) {
        Ok(host) => host,
        Err(errno) => return -errno,
    };
    let mut table = SEMAPHORES.lock();
    let first = *table
        .get_or_insert_with(HashMap::new)
        .entry(host)
        .or_insert_with(|| sem.expose_provenance());
    drop(table);
    if guest::write(used, std::ptr::with_exposed_provenance_mut(first)) {
        0
    } else {
        -libc::EFAULT
    }
}

extern "C" fn get_sigrtmin() -> c_int {
    libc::SIGRTMIN()
}

extern "C" fn get_sigrtmax() -> c_int {
    libc::SIGRTMAX()
}

// ---------------------------------------------------------------- time

extern "C" fn system_time() -> i64 {
    proc::monotonic_us()
}

extern "C" fn system_time_nsecs() -> i64 {
    proc::monotonic_ns()
}

extern "C" fn system_time_offset() -> i64 {
    proc::realtime_us().saturating_sub(proc::monotonic_us())
}

extern "C" fn system_timezone(offset: *mut c_int, buffer: *mut c_char, size: usize) -> usize {
    let _b = signals::Blocked::new();
    let (gmtoff, abbreviation) = proc::local_zone();
    // /etc/timezone, then the link /etc/localtime, then the abbreviation.
    let name = read_text("/etc/timezone")
        .and_then(|t| t.split_whitespace().next().map(|s| s.as_bytes().to_vec()))
        .or_else(|| {
            std::fs::read_link("/etc/localtime")
                .ok()
                .map(|p| procfs::zone_from_link(p.as_os_str().as_encoded_bytes()))
        })
        .unwrap_or(abbreviation);
    guest::write(offset, c_int::try_from(gmtoff).unwrap_or(0));
    out(buffer, size, &name)
}

// ---------------------------------------------------------------- terminals

extern "C" fn posix_openpt(flags: c_int) -> c_int {
    let mut host = 0;
    if flags & haiku_abi::HAIKU_O_RDWR != 0 {
        host |= libc::O_RDWR;
    }
    if flags & haiku_abi::HAIKU_O_NOCTTY != 0 {
        host |= libc::O_NOCTTY;
    }
    proc::openpt(host)
}

extern "C" fn grantpt(fd: c_int) -> c_int {
    proc::grantpt(fd)
}

extern "C" fn ptsname(fd: c_int, buffer: *mut c_char, size: usize) -> c_int {
    let _b = signals::Blocked::new();
    match proc::ptsname(fd) {
        Ok(name) if name.len() < size => {
            out(buffer, size, &name);
            0
        }
        Ok(_) => libc::ERANGE,
        Err(errno) => errno,
    }
}

extern "C" fn unlockpt(fd: c_int) -> c_int {
    proc::unlockpt(fd)
}

// ---------------------------------------------------------------- exit

extern "C" fn at_exit(value: c_int) {
    proc::exit(value)
}

/// The table, every entry set (the struct literal names them all).
pub fn table() -> hostcalls {
    hostcalls {
        tls_allocate: Some(tls::tls_allocate),
        tls_get: Some(tls::tls_get),
        tls_address: Some(tls::tls_address),
        tls_set: Some(tls::tls_set),
        get_cpu_count: Some(get_cpu_count),
        get_cpu_info: Some(get_cpu_info),
        get_cpu_topology_info: Some(get_cpu_topology_info),
        get_cpu_topology_count: Some(get_cpu_topology_count),
        get_thread_count: Some(get_thread_count),
        get_process_count: Some(get_process_count),
        get_page_size: Some(get_page_size),
        get_cached_memory_size: Some(get_cached_memory_size),
        get_max_threads: Some(get_max_threads),
        get_max_sems: Some(get_max_sems),
        get_max_procs: Some(get_max_procs),
        get_process_usage: Some(get_process_usage),
        lock_reserved_range_data: Some(lock_reserved_range_data),
        unlock_reserved_range_data: Some(unlock_reserved_range_data),
        register_reserved_range: Some(register_reserved_range),
        unregister_reserved_range: Some(unregister_reserved_range),
        map_reserved_range: Some(map_reserved_range),
        unmap_reserved_range: Some(unmap_reserved_range),
        is_in_reserved_range: Some(is_in_reserved_range),
        collides_with_reserved_range: Some(collides_with_reserved_range),
        reserved_range_longest_mappable_from: Some(reserved_range_longest_mappable_from),
        next_reserved_range: Some(next_reserved_range),
        next_reserved_range_mapping: Some(next_reserved_range_mapping),
        lock_subsystem: Some(lock_subsystem),
        unlock_subsystem: Some(unlock_subsystem),
        idmap_create: Some(idmap_create),
        idmap_destroy: Some(idmap_destroy),
        idmap_add: Some(idmap_add),
        idmap_get: Some(idmap_get),
        idmap_remove: Some(idmap_remove),
        fork: Some(process::fork),
        exec: Some(process::exec),
        spawn: Some(process::spawn),
        spawn_thread: Some(threads::spawn_thread),
        exit_thread: Some(threads::exit_thread),
        wait_for_thread: Some(threads::wait_for_thread),
        mutex_lock: Some(mutex_lock),
        mutex_unblock: Some(mutex_unblock),
        mutex_switch_lock: Some(mutex_switch_lock),
        realtime_sem_open: Some(realtime_sem_open),
        get_sigrtmin: Some(get_sigrtmin),
        get_sigrtmax: Some(get_sigrtmax),
        is_debugger_present: Some(debugger::is_debugger_present),
        debugger_pre_syscall: Some(debugger::pre_syscall),
        debugger_post_syscall: Some(debugger::post_syscall),
        opendir: Some(dirs::opendir),
        closedir: Some(dirs::closedir),
        readdir: Some(dirs::readdir),
        rewinddir: Some(dirs::rewinddir),
        dupdir: Some(dirs::dupdir),
        system_time: Some(system_time),
        system_time_nsecs: Some(system_time_nsecs),
        system_time_offset: Some(system_time_offset),
        system_timezone: Some(system_timezone),
        vchroot_expand: Some(vchroot_expand),
        vchroot_unexpand: Some(vchroot_unexpand),
        vchroot_expandat: Some(vchroot_expandat),
        vchroot_unexpandat: Some(vchroot_unexpandat),
        vchroot_expandlink: Some(vchroot_expandlink),
        vchroot_expandlinkat: Some(vchroot_expandlinkat),
        is_protected_fd: Some(servercalls::is_protected_fd),
        posix_openpt: Some(posix_openpt),
        grantpt: Some(grantpt),
        ptsname: Some(ptsname),
        unlockpt: Some(unlockpt),
        at_exit: Some(at_exit),
        printf: Some(crate::sys::proc::printf),
        snprintf: Some(libc::snprintf),
        signal_handler_enter: Some(servercalls::signal_handler_enter),
        signal_handler_leave: Some(servercalls::signal_handler_leave),
    }
}

/// Copies `src` into a fixed `c_char` field.
pub fn set_name(dst: &mut [c_char], src: &[u8]) {
    cbuf::set_c_name(dst, src);
}
