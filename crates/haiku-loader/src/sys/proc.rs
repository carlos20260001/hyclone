//! Process, identity, time and terminal calls: thin wrappers over the C
//! library, each taking and returning plain values.

use std::ffi::{CStr, CString, c_char};

/// The process id.
pub fn pid() -> i32 {
    // SAFETY: getpid has no preconditions.
    unsafe { libc::getpid() }
}

/// The calling thread's id.
pub fn tid() -> i32 {
    // SAFETY: gettid has no preconditions.
    unsafe { libc::gettid() }
}

/// (uid, gid, euid, egid).
pub fn ids() -> (u32, u32, u32, u32) {
    // SAFETY: the id getters have no preconditions.
    unsafe {
        (
            libc::getuid(),
            libc::getgid(),
            libc::geteuid(),
            libc::getegid(),
        )
    }
}

/// The supplementary groups.
pub fn groups() -> Option<Vec<u32>> {
    // SAFETY: getgroups(0, null) returns the count; the second call fills a
    // buffer of that many entries.
    unsafe {
        let n = libc::getgroups(0, std::ptr::null_mut());
        let mut groups = vec![0u32; usize::try_from(n).ok()?];
        let n = libc::getgroups(n, groups.as_mut_ptr());
        groups.truncate(usize::try_from(n).ok()?);
        Some(groups)
    }
}

/// Names `pid` as this process's ptracer (Yama), ignoring a kernel without
/// Yama.
pub fn set_ptracer(pid: i64) {
    let Ok(pid) = libc::c_ulong::try_from(pid) else {
        return;
    };
    // SAFETY: PR_SET_PTRACER takes a pid by value and touches no memory.
    unsafe { libc::prctl(libc::PR_SET_PTRACER, pid, 0, 0, 0) };
}

/// `fork()`: the child's pid in the parent, 0 in the child, or `-errno`.
pub fn fork() -> i32 {
    // SAFETY: the loader forks from a hostcall holding every loader lock
    // (docs/rust/LOADER.md §1.3, rule 6), so the child starts with them in
    // a state it can release; it then only makes system calls and
    // servercalls before returning to the guest, as the C++ loader did.
    let pid = unsafe { libc::fork() };
    if pid < 0 { -super::errno() } else { pid }
}

fn c_strings(list: &[Vec<u8>]) -> Option<Vec<CString>> {
    list.iter().map(|s| CString::new(s.clone()).ok()).collect()
}

fn pointers(list: &[CString]) -> Vec<*const c_char> {
    list.iter()
        .map(|s| s.as_ptr())
        .chain(std::iter::once(std::ptr::null()))
        .collect()
}

/// `execve(path, argv, envp)`; returns the errno when it fails.
pub fn execve(path: &[u8], argv: &[Vec<u8>], envp: &[Vec<u8>]) -> i32 {
    let (Ok(path), Some(argv), Some(envp)) = (CString::new(path), c_strings(argv), c_strings(envp))
    else {
        return libc::EINVAL;
    };
    let (a, e) = (pointers(&argv), pointers(&envp));
    // SAFETY: the path and both null-terminated arrays point into CStrings
    // that live until execve returns or replaces the process.
    unsafe { libc::execve(path.as_ptr(), a.as_ptr(), e.as_ptr()) };
    super::errno()
}

/// `posix_spawn` of `path` with `argv`, `envp`, the signal mask `mask`
/// (the guest's: the hostcall runs with signals blocked) and the
/// scheduling priority; the pid or an errno.
pub fn spawn(
    path: &[u8],
    argv: &[Vec<u8>],
    envp: &[Vec<u8>],
    mask: &libc::sigset_t,
    priority: i32,
) -> Result<i32, i32> {
    let (Ok(path), Some(argv), Some(envp)) = (CString::new(path), c_strings(argv), c_strings(envp))
    else {
        return Err(libc::EINVAL);
    };
    let (a, e) = (pointers(&argv), pointers(&envp));
    // SAFETY: the attributes are initialised and destroyed here; the path
    // and arrays point into live CStrings; pid and mask are live for the
    // call. The priority is recorded but, as in the C++ loader, not applied
    // (no POSIX_SPAWN_SETSCHEDPARAM).
    unsafe {
        let mut attr: libc::posix_spawnattr_t = std::mem::zeroed();
        libc::posix_spawnattr_init(&raw mut attr);
        let mut param: libc::sched_param = std::mem::zeroed();
        param.sched_priority = priority;
        libc::posix_spawnattr_setschedparam(&raw mut attr, &raw const param);
        libc::posix_spawnattr_setsigmask(&raw mut attr, mask);
        libc::posix_spawnattr_setflags(
            &raw mut attr,
            libc::c_short::try_from(libc::POSIX_SPAWN_SETSIGMASK).unwrap_or(0),
        );
        let mut pid: libc::pid_t = 0;
        let status = libc::posix_spawn(
            &raw mut pid,
            path.as_ptr(),
            std::ptr::null(),
            &raw const attr,
            a.as_ptr().cast_mut().cast(),
            e.as_ptr().cast_mut().cast(),
        );
        libc::posix_spawnattr_destroy(&raw mut attr);
        if status == 0 { Ok(pid) } else { Err(status) }
    }
}

/// How a reaped child ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// It exited with this status.
    Exited(i32),
    /// A signal ended it.
    Killed,
}

/// Waits for child `pid` to end and reaps it, retrying after
/// interruptions; an errno if it is not a child.
pub fn reap(pid: i32) -> Result<Ended, i32> {
    loop {
        // SAFETY: a zeroed siginfo_t is valid; waitid fills it.
        let (r, info) = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            let id = libc::id_t::try_from(pid).unwrap_or(0);
            (
                libc::waitid(libc::P_PID, id, &raw mut info, libc::WEXITED),
                info,
            )
        };
        if r == 0 {
            // SAFETY: waitid succeeded for an exited child, so si_status is
            // the field it filled.
            let status = unsafe { info.si_status() };
            return Ok(if info.si_code == libc::CLD_EXITED {
                Ended::Exited(status)
            } else {
                Ended::Killed
            });
        }
        let errno = super::errno();
        if errno != libc::EINTR {
            return Err(errno);
        }
    }
}

/// Waits until `end` (a `monotonic_us` time; `None`: no limit) for process
/// `pid` to end (a pidfd and `poll`, retrying after interruptions with what
/// is left until `end`, as the kernel restarts a wait with what is left of
/// its timeout, `syscall_restart_handle_timeout_pre`): whether it did, or
/// an errno.
pub fn wait_end(pid: i32, end: Option<i64>) -> Result<bool, i32> {
    // Milliseconds until `end`, rounded up; 0 once it passed.
    let left = || {
        end.map_or(-1, |end| {
            let us = end.saturating_sub(monotonic_us()).max(0);
            i32::try_from(us.saturating_add(999) / 1000).unwrap_or(i32::MAX)
        })
    };
    // SAFETY: pidfd_open returns a new descriptor this function owns and
    // closes; poll reads a local pollfd.
    unsafe {
        let fd = libc::syscall(libc::SYS_pidfd_open, pid, 0);
        let Ok(fd) = i32::try_from(fd) else {
            return Err(libc::ESRCH);
        };
        if fd < 0 {
            return Err(super::errno());
        }
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = loop {
            let r = libc::poll(&raw mut pfd, 1, left());
            if r >= 0 || super::errno() != libc::EINTR {
                break r;
            }
        };
        libc::close(fd);
        Ok(ready > 0)
    }
}

fn clock(id: libc::clockid_t) -> (i64, i64) {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime writes the local timespec.
    unsafe { libc::clock_gettime(id, &raw mut ts) };
    (ts.tv_sec, ts.tv_nsec)
}

/// The monotonic clock in microseconds (`system_time`).
pub fn monotonic_us() -> i64 {
    let (s, ns) = clock(libc::CLOCK_MONOTONIC);
    s.saturating_mul(1_000_000).saturating_add(ns / 1000)
}

/// The monotonic clock in nanoseconds.
pub fn monotonic_ns() -> i64 {
    let (s, ns) = clock(libc::CLOCK_MONOTONIC);
    s.saturating_mul(1_000_000_000).saturating_add(ns)
}

/// The real-time clock in microseconds.
pub fn realtime_us() -> i64 {
    let (s, ns) = clock(libc::CLOCK_REALTIME);
    s.saturating_mul(1_000_000).saturating_add(ns / 1000)
}

/// The local time's offset from UTC (seconds) and its zone abbreviation.
pub fn local_zone() -> (i64, Vec<u8>) {
    // SAFETY: time and localtime_r write locals; tm_zone, when set, points
    // to a static string of the C library, copied at once.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&raw const now, &raw mut tm);
        let zone = if tm.tm_zone.is_null() {
            Vec::new()
        } else {
            CStr::from_ptr(tm.tm_zone).to_bytes().to_vec()
        };
        (tm.tm_gmtoff, zone)
    }
}

/// This process's (or its children's) user and system time in
/// microseconds.
pub fn usage(children: bool) -> Option<(i64, i64)> {
    let who = if children {
        libc::RUSAGE_CHILDREN
    } else {
        libc::RUSAGE_SELF
    };
    // SAFETY: getrusage fills the zeroed local.
    unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        if libc::getrusage(who, &raw mut usage) != 0 {
            return None;
        }
        let us = |t: libc::timeval| t.tv_sec.saturating_mul(1_000_000).saturating_add(t.tv_usec);
        Some((us(usage.ru_utime), us(usage.ru_stime)))
    }
}

/// `sysconf(name)`.
pub fn sysconf(name: libc::c_int) -> i64 {
    // SAFETY: sysconf has no preconditions.
    unsafe { libc::sysconf(name) }
}

/// (`get_nprocs`, `get_nprocs_conf`).
pub fn cpus() -> (i64, i64) {
    (
        sysconf(libc::_SC_NPROCESSORS_ONLN),
        sysconf(libc::_SC_NPROCESSORS_CONF),
    )
}

/// `uname`'s machine.
pub fn machine() -> Option<Vec<u8>> {
    // SAFETY: uname fills the zeroed local; the field is terminated.
    unsafe {
        let mut u: libc::utsname = std::mem::zeroed();
        if libc::uname(&raw mut u) != 0 {
            return None;
        }
        Some(CStr::from_ptr(u.machine.as_ptr()).to_bytes().to_vec())
    }
}

/// `cpuid` leaf 1's `eax` (the processor signature), as the C++ loader
/// reported a core's model.
#[cfg(target_arch = "x86_64")]
pub fn cpu_signature() -> u32 {
    std::arch::x86_64::__cpuid(1).eax
}

/// The processor signature: aarch64 has no `cpuid`, and the main ID
/// register is the kernel's to read; 0, as for an unknown model.
#[cfg(not(target_arch = "x86_64"))]
pub fn cpu_signature() -> u32 {
    0
}

/// `sem_open(name, flags, mode, count)`: the semaphore's address or an
/// errno.
pub fn sem_open(name: &[u8], flags: i32, mode: u32, count: u32) -> Result<usize, i32> {
    let name = CString::new(name).map_err(|_| libc::EINVAL)?;
    // SAFETY: a terminated name; sem_open's variadic mode and count are
    // passed as the C library reads them (mode_t and unsigned int).
    let sem = unsafe { libc::sem_open(name.as_ptr(), flags, mode, count) };
    if sem == libc::SEM_FAILED {
        Err(super::errno())
    } else {
        Ok(sem.addr())
    }
}

/// `posix_openpt(flags)`.
pub fn openpt(flags: i32) -> i32 {
    // SAFETY: returns a new descriptor or -1.
    unsafe { libc::posix_openpt(flags) }
}

/// `grantpt(fd)`.
pub fn grantpt(fd: i32) -> i32 {
    // SAFETY: acts on a descriptor number only.
    unsafe { libc::grantpt(fd) }
}

/// `unlockpt(fd)`.
pub fn unlockpt(fd: i32) -> i32 {
    // SAFETY: acts on a descriptor number only.
    unsafe { libc::unlockpt(fd) }
}

/// `ptsname_r(fd)`: the terminal's name, or an errno.
pub fn ptsname(fd: i32) -> Result<Vec<u8>, i32> {
    let mut buf = vec![0u8; 256];
    // SAFETY: ptsname_r writes at most buf.len() bytes, terminated.
    let r = unsafe { libc::ptsname_r(fd, buf.as_mut_ptr().cast(), buf.len()) };
    if r != 0 {
        return Err(r);
    }
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    buf.truncate(len);
    Ok(buf)
}

/// Ends the process with `status` at once (`_exit`): the guest's own exit
/// path ran its handlers already. Async-signal-safe.
pub fn exit(status: i32) -> ! {
    // SAFETY: _exit ends the process; nothing of it runs again.
    unsafe { libc::_exit(status) }
}

// SAFETY: glibc's vdprintf, declared as <stdio.h> does (a va_list is
// passed as `VaList`).
unsafe extern "C" {
    fn vdprintf(fd: libc::c_int, format: *const c_char, args: std::ffi::VaList<'_>) -> libc::c_int;
}

/// Hostcall `printf`: the guest's format to standard error, as the C++
/// loader's `vfprintf(stderr, ...)` (unbuffered). Cannot check the format
/// against the arguments: monika's own calls pass matching ones.
///
/// # Safety
///
/// `format` is a terminated format string whose conversions match the
/// variadic arguments (C's `printf` contract).
// SAFETY: an unsafe function: its contract is the # Safety section above,
// which monika's calls keep.
pub unsafe extern "C" fn printf(format: *const c_char, args: ...) -> libc::c_int {
    if format.is_null() {
        return -1;
    }
    // vdprintf may allocate: no guest handler runs on top of it.
    let _section = super::signals::Blocked::new();
    // SAFETY: the caller's printf contract (above); vdprintf only formats
    // into the descriptor.
    unsafe { vdprintf(2, format, args) }
}
