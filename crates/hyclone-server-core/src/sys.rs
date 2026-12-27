//! The system calls the server core needs beyond `std`, as safe functions.
//! This module is the only `unsafe` code in the crate (ARCHITECTURE.md §5.1).

use std::{
    ffi::CString,
    io,
    os::{
        fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
        unix::net::UnixListener,
    },
    path::Path,
};

fn cstring(value: &[u8]) -> io::Result<CString> {
    CString::new(value).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
}

fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

/// Now on Linux clock `clock`, in microseconds. Each clock asked for always
/// exists, so the call cannot fail; were it to, the time is 0.
fn clock_micros(clock: libc::clockid_t) -> i64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid, writable timespec; a failing call leaves
    // it zero.
    unsafe { libc::clock_gettime(clock, &raw mut now) };
    now.tv_sec
        .saturating_mul(1_000_000)
        .saturating_add(now.tv_nsec / 1000)
}

/// Now on the monotonic clock, in microseconds: the clock a guest's
/// `system_time()` reads, so the base of its absolute timeouts.
pub(crate) fn monotonic_micros() -> i64 {
    clock_micros(libc::CLOCK_MONOTONIC)
}

/// Now on the real-time clock, in microseconds since the epoch: the base of
/// a guest's absolute timeouts with `B_TIMEOUT_REAL_TIME_BASE`.
pub(crate) fn realtime_micros() -> i64 {
    clock_micros(libc::CLOCK_REALTIME)
}

/// How far the boot-time clock (the base of `/proc/<pid>/stat`'s
/// `starttime`) is ahead of the monotonic one, in microseconds: the time
/// the system spent suspended.
///
/// The two clocks are read one after the other, so a fresh difference
/// varies by the time between the reads, and a start time moved by it
/// would differ by a microsecond from one call to the next. Linux keeps
/// the difference fixed between suspends (`offs_boot`), so the first one
/// read is kept until a fresh one is more than a millisecond away from it,
/// which only a suspend does.
pub(crate) fn suspended_micros() -> i64 {
    use std::sync::atomic::{AtomicI64, Ordering};
    /// The difference kept; `i64::MIN` until the first read.
    static KEPT: AtomicI64 = AtomicI64::new(i64::MIN);
    let fresh = clock_micros(libc::CLOCK_BOOTTIME).saturating_sub(monotonic_micros());
    let kept = KEPT.load(Ordering::Relaxed);
    if kept != i64::MIN && fresh.abs_diff(kept) <= 1000 {
        return kept;
    }
    KEPT.store(fresh, Ordering::Relaxed);
    fresh
}

/// A Linux scheduling policy [`set_scheduler`] can set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Policy {
    /// `SCHED_OTHER` (priority 0).
    Other,
    /// `SCHED_RR` with a real-time priority.
    RoundRobin(i32),
}

/// `sched_setscheduler(tid, policy)`: Linux checks the permission (same
/// user; real-time only within `RLIMIT_RTPRIO`, the server has no
/// `CAP_SYS_NICE`).
pub(crate) fn set_scheduler(tid: i32, policy: Policy) -> io::Result<()> {
    let (policy, priority) = match policy {
        Policy::Other => (libc::SCHED_OTHER, 0),
        Policy::RoundRobin(priority) => (libc::SCHED_RR, priority),
    };
    let param = libc::sched_param {
        sched_priority: priority,
    };
    // SAFETY: `param` is a valid sched_param that outlives the call, and
    // the call touches no memory of ours besides reading it. (Which thread
    // it reaches is not a memory-safety matter: a tid of another of the
    // user's processes is allowed by the kernel; the caller must check the
    // tid names a thread it means, see HARDENING.md R2c.)
    check(unsafe { libc::sched_setscheduler(tid, policy, &raw const param) }).map(drop)
}

/// The soft `RLIMIT_RTPRIO` of thread `tid`'s process (`prlimit`, which
/// only reads it): the highest real-time priority Linux lets that process
/// set without `CAP_SYS_NICE`. 0 when it cannot be read (another user's
/// process), so nothing real-time is asked for it.
pub(crate) fn rt_priority_limit(tid: i32) -> u64 {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: prlimit with no new limit only writes the old one into the
    // local `limit`, which outlives the call.
    let read = unsafe { libc::prlimit(tid, libc::RLIMIT_RTPRIO, std::ptr::null(), &raw mut limit) };
    if read != 0 {
        return 0;
    }
    limit.rlim_cur
}

/// Raises this process's soft limit on open files (`RLIMIT_NOFILE`) to its
/// hard limit, and returns the soft limit now in force. Each guest thread
/// costs the server three descriptors: its connection's socket, the peer's
/// pidfd and the thread's own pidfd (the thread table's handle), so the
/// usual soft limit of 1024 is reached at a few hundred threads.
///
/// # Errors
///
/// The limit cannot be read or set.
pub fn raise_open_files_limit() -> io::Result<u64> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit writes the one rlimit passed, which lives on this
    // stack frame for the call.
    check(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) })?;
    if limit.rlim_cur < limit.rlim_max {
        limit.rlim_cur = limit.rlim_max;
        // SAFETY: setrlimit reads the one rlimit passed, which lives on this
        // stack frame for the call.
        check(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit) })?;
    }
    Ok(limit.rlim_cur)
}

/// `openat(dir, name, flags)` for a directory, never following a final
/// symlink when `nofollow` is set. `dir` `None` means the working directory.
pub(crate) fn open_dir(
    dir: Option<BorrowedFd<'_>>,
    name: &[u8],
    nofollow: bool,
) -> io::Result<OwnedFd> {
    let name = cstring(name)?;
    let mut flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
    if nofollow {
        flags |= libc::O_NOFOLLOW;
    }
    let dir = dir.map_or(libc::AT_FDCWD, |d| d.as_raw_fd());
    // SAFETY: `name` is a NUL-terminated string that outlives the call;
    // `dir` is a valid descriptor or AT_FDCWD.
    let fd = check(unsafe { libc::openat(dir, name.as_ptr(), flags) })?;
    // SAFETY: openat returned a new descriptor this function now owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// `mkdirat(dir, name, mode)`; an existing entry is not an error.
pub(crate) fn make_dir(dir: BorrowedFd<'_>, name: &[u8], mode: u32) -> io::Result<()> {
    let name = cstring(name)?;
    // SAFETY: `name` is NUL-terminated and outlives the call.
    match check(unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), mode) }) {
        Err(e) if e.raw_os_error() == Some(libc::EEXIST) => Ok(()),
        other => other.map(drop),
    }
}

/// How [`open_file_at`] opens a file in a directory, never following a
/// final symlink.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpenAt {
    /// An existing file, read-only.
    Read,
    /// A new file, read-write, mode 0600; an existing name is an error
    /// (`O_EXCL`), so nothing already there is ever truncated.
    CreateNew,
}

/// `openat(dir, name, …)` for a regular file, close-on-exec, without
/// following a final symlink.
pub(crate) fn open_file_at(dir: BorrowedFd<'_>, name: &[u8], how: OpenAt) -> io::Result<OwnedFd> {
    let name = cstring(name)?;
    let flags = libc::O_CLOEXEC
        | libc::O_NOFOLLOW
        | match how {
            OpenAt::Read => libc::O_RDONLY,
            OpenAt::CreateNew => libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
        };
    let mode: libc::c_uint = 0o600;
    // SAFETY: `name` is NUL-terminated and outlives the call; `dir` is a
    // valid descriptor; the mode is passed as the variadic third argument,
    // as openat expects with O_CREAT (and ignores without it).
    let fd = check(unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, mode) })?;
    // SAFETY: openat returned a new descriptor this function now owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// `daemon(0, 1)`, then standard input and output on `/dev/null`: the
/// process forks, the parent exits, and the child becomes a session leader
/// with its working directory at `/`; its standard error stream is kept.
///
/// Must be called while the process has one thread: only the calling
/// thread exists in the child.
pub(crate) fn daemonize() -> io::Result<()> {
    // SAFETY: daemon touches no memory of ours; the caller guarantees the
    // process is single-threaded, so the child is a consistent copy.
    check(unsafe { libc::daemon(0, 1) })?;
    let null = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")?;
    for target in [libc::STDIN_FILENO, libc::STDOUT_FILENO] {
        // SAFETY: dup2 onto a standard stream number replaces that
        // descriptor atomically; `null` stays open until the call returns.
        check(unsafe { libc::dup2(null.as_raw_fd(), target) })?;
    }
    Ok(())
}

/// Whether this process may open the file behind `fd` for reading, and for
/// writing too if `write`: `faccessat` on its `/proc/self/fd` link with the
/// effective ids. It checks what an `open` through that link would, without
/// opening the file (no side effects of opening a device or a FIFO).
pub(crate) fn may_open(fd: BorrowedFd<'_>, write: bool) -> bool {
    let Ok(path) = cstring(format!("/proc/self/fd/{}", fd.as_raw_fd()).as_bytes()) else {
        return false;
    };
    let mode = if write {
        libc::R_OK | libc::W_OK
    } else {
        libc::R_OK
    };
    // SAFETY: `path` is NUL-terminated and outlives the call.
    unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), mode, libc::AT_EACCESS) == 0 }
}

/// The next stretch of data in `fd` at or after `from`, skipping holes
/// (`SEEK_DATA`, `SEEK_HOLE`): `(start, end)`, or `None` past the last.
pub(crate) fn next_data(fd: BorrowedFd<'_>, from: u64) -> io::Result<Option<(u64, u64)>> {
    let from =
        libc::off_t::try_from(from).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: lseek on a valid descriptor has no memory effects.
    let start = unsafe { libc::lseek(fd.as_raw_fd(), from, libc::SEEK_DATA) };
    if start < 0 {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(libc::ENXIO) {
            Ok(None)
        } else {
            Err(error)
        };
    }
    // SAFETY: as above.
    let end = unsafe { libc::lseek(fd.as_raw_fd(), start, libc::SEEK_HOLE) };
    if end < 0 {
        return Err(io::Error::last_os_error());
    }
    let unsigned = |offset: libc::off_t| {
        u64::try_from(offset).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))
    };
    Ok(Some((unsigned(start)?, unsigned(end)?)))
}

/// The owner and permission bits of an open file.
pub(crate) fn owner_and_mode(fd: BorrowedFd<'_>) -> io::Result<(u32, u32)> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: fstat fills the stat buffer, which is large enough.
    check(unsafe { libc::fstat(fd.as_raw_fd(), st.as_mut_ptr()) })?;
    // SAFETY: fstat succeeded, so the buffer is initialised.
    let st = unsafe { st.assume_init() };
    Ok((st.st_uid, st.st_mode & 0o7777))
}

/// `fchmod`.
pub(crate) fn set_mode(fd: BorrowedFd<'_>, mode: u32) -> io::Result<()> {
    // SAFETY: a valid descriptor and a mode.
    check(unsafe { libc::fchmod(fd.as_raw_fd(), mode) }).map(drop)
}

/// What `name` in `dir` is, without following a symlink: `None` if absent,
/// otherwise whether it is a socket.
pub(crate) fn is_socket_at(dir: BorrowedFd<'_>, name: &[u8]) -> io::Result<Option<bool>> {
    let name = cstring(name)?;
    let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: as in owner_and_mode; `name` is NUL-terminated.
    let result = unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            st.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if result < 0 {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(libc::ENOENT) {
            Ok(None)
        } else {
            Err(error)
        };
    }
    // SAFETY: fstatat succeeded.
    let st = unsafe { st.assume_init() };
    Ok(Some(st.st_mode & libc::S_IFMT == libc::S_IFSOCK))
}

/// What [`unlink_at`] removes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unlink {
    /// A file, socket or link.
    File,
    /// An empty directory (`AT_REMOVEDIR`).
    Directory,
}

/// A new anonymous memory file of `size` bytes whose size can never change
/// again: sealed with `F_SEAL_SHRINK` and `F_SEAL_GROW`, then
/// `F_SEAL_SEAL`, so no process that reaches it (through
/// `/proc/<pid>/fd`) can shrink it under a mapping, which would make the
/// next access past the new end fault. It stays writable.
pub(crate) fn sealed_memory_file(name: &[u8], size: u64) -> io::Result<std::fs::File> {
    let name = cstring(name)?;
    // SAFETY: `name` is NUL-terminated and outlives the call.
    let fd = check(unsafe {
        libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING)
    })?;
    // SAFETY: memfd_create returned a new descriptor that nothing else owns.
    let file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    file.set_len(size)?;
    // SAFETY: fcntl on a descriptor this function owns, with an integer
    // argument: no memory is passed.
    check(unsafe {
        libc::fcntl(
            file.as_raw_fd(),
            libc::F_ADD_SEALS,
            libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL,
        )
    })?;
    Ok(file)
}

/// `symlinkat(target, dir, name)`: creates the symbolic link `name` in
/// `dir`, pointing at `target`; an existing name is an error.
pub(crate) fn symlink_at(target: &[u8], dir: BorrowedFd<'_>, name: &[u8]) -> io::Result<()> {
    let target = cstring(target)?;
    let name = cstring(name)?;
    // SAFETY: both strings are NUL-terminated and outlive the call; `dir` is
    // a descriptor the caller keeps open for it.
    check(unsafe { libc::symlinkat(target.as_ptr(), dir.as_raw_fd(), name.as_ptr()) }).map(drop)
}

/// `unlinkat(dir, name, flags)`.
pub(crate) fn unlink_at(dir: BorrowedFd<'_>, name: &[u8], what: Unlink) -> io::Result<()> {
    let name = cstring(name)?;
    let flags = match what {
        Unlink::File => 0,
        Unlink::Directory => libc::AT_REMOVEDIR,
    };
    // SAFETY: `name` is NUL-terminated and outlives the call.
    check(unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) }).map(drop)
}

/// The names in the directory open as `dir` (not `.` or `..`). Read through
/// `/proc/self/fd`, so the listing is of that directory even if its path
/// changes meanwhile.
pub(crate) fn list_dir(dir: BorrowedFd<'_>) -> io::Result<Vec<Vec<u8>>> {
    use std::os::unix::ffi::OsStrExt;
    let mut names = Vec::new();
    for entry in std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))? {
        names.push(entry?.file_name().as_bytes().to_vec());
    }
    Ok(names)
}

/// Binds and listens on `path` with the process umask set to 077, so the
/// socket is accessible to its owner only.
pub(crate) fn listen_private(path: &Path) -> io::Result<UnixListener> {
    // SAFETY: umask has no preconditions.
    let old = unsafe { libc::umask(0o077) };
    let result = UnixListener::bind(path);
    // SAFETY: as above.
    unsafe { libc::umask(old) };
    result
}

/// How many descriptors systemd's socket-activation variables pass to this
/// process (`sd_listen_fds`): `LISTEN_FDS`, if `LISTEN_PID` is our pid and
/// the count is at least 1.
fn activation_count(listen_pid: Option<&str>, listen_fds: Option<&str>, me: u32) -> Option<u32> {
    let pid = listen_pid.and_then(|p| p.parse::<u32>().ok());
    let count = listen_fds.and_then(|c| c.parse::<u32>().ok());
    count.filter(|&c| pid == Some(me) && c >= 1)
}

/// `getsockopt(fd, SOL_SOCKET, option)` as an int, if it succeeds.
fn socket_option(fd: RawFd, option: libc::c_int) -> Option<libc::c_int> {
    let mut value: libc::c_int = 0;
    let mut length = INT_LENGTH;
    // SAFETY: getsockopt writes at most `length` bytes into `value`, an int
    // of exactly that size; a bad descriptor only makes it fail.
    let result = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            option,
            (&raw mut value).cast(),
            &raw mut length,
        )
    };
    (result == 0 && length == INT_LENGTH).then_some(value)
}

/// `size_of::<c_int>()` as a `socklen_t`, checked at compile time.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the assert above the cast proves it fits"
)]
const INT_LENGTH: libc::socklen_t = {
    assert!(size_of::<libc::c_int>() <= libc::socklen_t::MAX as usize);
    size_of::<libc::c_int>() as libc::socklen_t
};

/// Whether `fd` is a listening Unix stream socket, as the activation
/// protocol promises (`sd_is_socket_unix`).
fn is_listening_unix_stream(fd: RawFd) -> bool {
    socket_option(fd, libc::SO_DOMAIN) == Some(libc::AF_UNIX)
        && socket_option(fd, libc::SO_TYPE) == Some(libc::SOCK_STREAM)
        && socket_option(fd, libc::SO_ACCEPTCONN) == Some(1)
}

/// The listening socket systemd passed (`sd_listen_fds`: fd 3, announced by
/// `LISTEN_PID` and `LISTEN_FDS`), if any and if it really is a listening
/// Unix stream socket; otherwise the server makes its own. The variables
/// are removed so children do not inherit them.
pub(crate) fn activation_socket() -> Option<UnixListener> {
    const FIRST: RawFd = 3;
    let count = activation_count(
        std::env::var("LISTEN_PID").ok().as_deref(),
        std::env::var("LISTEN_FDS").ok().as_deref(),
        std::process::id(),
    )?;
    // SAFETY: removing variables during single-threaded start-up, before any
    // other thread could read the environment.
    unsafe {
        std::env::remove_var("LISTEN_PID");
        std::env::remove_var("LISTEN_FDS");
        std::env::remove_var("LISTEN_FDNAMES");
    }
    // Every passed descriptor (3 and up) is closed on exec, as
    // sd_listen_fds does, so none reaches a process the server starts; only
    // the first is used.
    for offset in 0..count {
        let Ok(fd) = RawFd::try_from(u64::from(offset) + 3) else {
            break;
        };
        // SAFETY: fcntl on a descriptor number has no memory effects; one
        // that is not open just fails.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    if !is_listening_unix_stream(FIRST) {
        eprintln!("Socket activation: fd {FIRST} is not a listening Unix socket; not using it");
        return None;
    }
    // SAFETY: by the sd_listen_fds protocol, fd 3 is a listening socket
    // handed to this process, which now owns it; checked just above.
    Some(unsafe { UnixListener::from_raw_fd(FIRST) })
}

/// What [`serve`](crate::Server::serve) does after a failed `accept`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AcceptFailure {
    /// Interrupted or a connection gone before it was accepted: try again.
    Retry,
    /// Out of descriptors or memory: wait a little, then try again, rather
    /// than spin.
    Backoff,
    /// The listening socket itself is unusable: stop serving.
    Fatal,
}

/// Classifies an `accept` error.
pub(crate) fn accept_failure(error: &io::Error) -> AcceptFailure {
    match error.raw_os_error() {
        Some(libc::EBADF | libc::ENOTSOCK | libc::EINVAL | libc::EOPNOTSUPP) => {
            AcceptFailure::Fatal
        }
        Some(libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM) => AcceptFailure::Backoff,
        _ => AcceptFailure::Retry,
    }
}

/// The user and group the server runs as.
pub(crate) fn user() -> (u32, u32) {
    // SAFETY: getuid and getgid have no preconditions.
    unsafe { (libc::getuid(), libc::getgid()) }
}

/// Clock ticks per second, for `/proc` times.
pub(crate) fn clock_ticks() -> u64 {
    // SAFETY: sysconf has no preconditions.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    u64::try_from(ticks).ok().filter(|&t| t > 0).unwrap_or(100)
}

/// The host's page size, or `None` if the system does not say.
pub(crate) fn page_size() -> Option<usize> {
    // SAFETY: sysconf has no preconditions.
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    usize::try_from(size).ok().filter(|&s| s > 0)
}

/// A file mapped shared into the server (a messaging area), `len` bytes,
/// read and written word by word with atomic operations, since the guest
/// that maps the same file (the registrar) reads and writes it at the same
/// time. Every access is bounds-checked: one outside the mapping or a
/// misaligned word does nothing (and reads 0). Unmapped on drop.
#[derive(Debug)]
pub(crate) struct SharedMapping {
    base: std::ptr::NonNull<u8>,
    len: usize,
}

// SAFETY: the mapping is plain shared memory owned by this value; every
// access is an atomic operation on a word of it (copies too), and no
// reference to its bytes is ever made, so moving it to another thread, or
// sharing it, cannot cause a data race in this process's memory model.
unsafe impl Send for SharedMapping {}
// SAFETY: as above: `&self` methods only perform atomic accesses.
unsafe impl Sync for SharedMapping {}

impl SharedMapping {
    /// Maps the first `len` bytes of `fd` (a regular file at least that
    /// long), readable and writable, shared.
    pub(crate) fn map(fd: BorrowedFd<'_>, len: usize) -> io::Result<Self> {
        if len == 0 {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        // SAFETY: a new mapping chosen by the kernel (no address given), of
        // a descriptor this call borrows; no existing memory is touched.
        let address = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if address == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let base = std::ptr::NonNull::new(address.cast::<u8>())
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
        Ok(Self { base, len })
    }

    /// The atomic word at `offset`, if it lies in the mapping and is
    /// aligned.
    fn word(&self, offset: usize) -> Option<&std::sync::atomic::AtomicI32> {
        if !offset.is_multiple_of(4) || offset.checked_add(4)? > self.len {
            return None;
        }
        // SAFETY: `offset + 4 <= len`, so the 4 bytes lie in the mapping,
        // which lives as long as `self`; the mapping is page-aligned and
        // `offset` a multiple of 4, so the pointer is aligned for an
        // `AtomicI32`; the memory is only ever accessed atomically by this
        // process (the guest's accesses are another process's).
        Some(unsafe {
            std::sync::atomic::AtomicI32::from_ptr(self.base.as_ptr().add(offset).cast::<i32>())
        })
    }

    /// The word at `offset` (0 outside the mapping).
    pub(crate) fn load(&self, offset: usize) -> i32 {
        self.word(offset)
            .map_or(0, |w| w.load(std::sync::atomic::Ordering::SeqCst))
    }

    /// Stores `value` at `offset` (nothing outside the mapping).
    pub(crate) fn store(&self, offset: usize, value: i32) {
        if let Some(w) = self.word(offset) {
            w.store(value, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Adds `delta` to the word at `offset` and returns its old value
    /// (`None` outside the mapping).
    pub(crate) fn fetch_add(&self, offset: usize, delta: i32) -> Option<i32> {
        self.word(offset)
            .map(|w| w.fetch_add(delta, std::sync::atomic::Ordering::SeqCst))
    }

    /// Copies `bytes` to `offset`, a word at a time with atomic stores (the
    /// last word padded with the bytes already there), if it all lies in
    /// the mapping and `offset` is aligned.
    pub(crate) fn copy_in(&self, offset: usize, bytes: &[u8]) {
        let Some(end) = offset.checked_add(bytes.len()) else {
            return;
        };
        if end > self.len || !offset.is_multiple_of(4) {
            return;
        }
        for (index, chunk) in bytes.chunks(4).enumerate() {
            let at = offset + index * 4;
            let mut value = self.load(at).to_ne_bytes();
            value[..chunk.len()].copy_from_slice(chunk);
            self.store(at, i32::from_ne_bytes(value));
        }
    }
}

impl Drop for SharedMapping {
    fn drop(&mut self) {
        // SAFETY: `base` and `len` are the mapping `map` made, unmapped
        // once, here; no reference into it outlives `self`.
        unsafe { libc::munmap(self.base.as_ptr().cast(), self.len) };
    }
}

/// An inotify instance, non-blocking and close-on-exec.
pub(crate) fn inotify_init() -> io::Result<OwnedFd> {
    // SAFETY: no arguments but flags.
    let fd = check(unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) })?;
    // SAFETY: a new descriptor this function now owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Watches the node `node` (an `O_PATH` descriptor) for `mask`, through
/// its `/proc/self/fd` link, so no name is looked up again: the watch is
/// on the node the descriptor holds. Returns the watch descriptor.
pub(crate) fn inotify_watch(
    inotify: BorrowedFd<'_>,
    node: BorrowedFd<'_>,
    mask: u32,
) -> io::Result<i32> {
    let path = cstring(format!("/proc/self/fd/{}", node.as_raw_fd()).as_bytes())?;
    // SAFETY: `path` is NUL-terminated and outlives the call; the
    // descriptors are valid.
    check(unsafe { libc::inotify_add_watch(inotify.as_raw_fd(), path.as_ptr(), mask) })
}

/// Removes the watch `wd`.
pub(crate) fn inotify_unwatch(inotify: BorrowedFd<'_>, wd: i32) {
    // SAFETY: a valid descriptor and a watch number; an unknown one fails.
    unsafe { libc::inotify_rm_watch(inotify.as_raw_fd(), wd) };
}

/// An event counter for waking a thread blocked in [`poll_two`],
/// non-blocking and close-on-exec.
pub(crate) fn eventfd() -> io::Result<OwnedFd> {
    // SAFETY: no arguments but an initial count and flags.
    let fd = check(unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) })?;
    // SAFETY: a new descriptor this function now owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Adds one to the event counter `fd`, waking its poller.
pub(crate) fn eventfd_signal(fd: BorrowedFd<'_>) {
    let one = 1u64.to_ne_bytes();
    // SAFETY: an 8-byte buffer that outlives the call; a failed write (the
    // counter at its maximum) still leaves it readable.
    unsafe { libc::write(fd.as_raw_fd(), one.as_ptr().cast(), one.len()) };
}

/// Waits until `first` or `second` is readable, or `timeout_ms` passes
/// (-1: no limit). Returns whether each is readable.
pub(crate) fn poll_two(
    first: BorrowedFd<'_>,
    second: BorrowedFd<'_>,
    timeout_ms: i32,
) -> io::Result<(bool, bool)> {
    let mut fds = [
        libc::pollfd {
            fd: first.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: second.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    // SAFETY: `fds` is a valid array of two pollfd, writable, outliving the
    // call; its length is passed.
    check(unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout_ms) })?;
    let ready = |p: &libc::pollfd| p.revents != 0;
    Ok((ready(&fds[0]), ready(&fds[1])))
}

/// Reads what is there from a non-blocking descriptor into `buffer`: the
/// byte count, 0 when nothing is waiting.
pub(crate) fn read_some(fd: BorrowedFd<'_>, buffer: &mut [u8]) -> io::Result<usize> {
    // SAFETY: `buffer` is writable for its length, which is passed.
    let n = unsafe { libc::read(fd.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
    if n < 0 {
        let error = io::Error::last_os_error();
        return if error.kind() == io::ErrorKind::WouldBlock {
            Ok(0)
        } else {
            Err(error)
        };
    }
    usize::try_from(n).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))
}

/// The bytes of a plain value, for simulated guests' memory (only in the
/// crate's tests and fuzz builds, see `simulated`).
#[cfg(any(test, fuzzing))]
pub(crate) fn plain_bytes<T: hyclone_auth::Plain>(value: &T) -> &[u8] {
    // SAFETY: `value` is a valid T of size_of::<T>() bytes, borrowed for
    // the slice's lifetime, and `T: Plain` has no padding, so every byte
    // is initialised.
    unsafe { std::slice::from_raw_parts(std::ptr::from_ref(value).cast::<u8>(), size_of::<T>()) }
}

/// The plain value whose bytes are `bytes`, if there are exactly as many
/// as it has (only in the crate's tests and fuzz builds, see `simulated`).
#[cfg(any(test, fuzzing))]
pub(crate) fn plain_from<T: hyclone_auth::Plain>(bytes: &[u8]) -> Option<T> {
    if bytes.len() != size_of::<T>() {
        return None;
    }
    // SAFETY: `bytes` has size_of::<T>() readable bytes (checked above),
    // `read_unaligned` needs no alignment, and `T: Plain` accepts every
    // bit pattern.
    Some(unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<T>()) })
}

/// A new event counter (`eventfd`), non-blocking and closed on exec: the
/// bell a `wait_for_objects` wait on host descriptors also polls.
pub(crate) fn event_fd() -> io::Result<OwnedFd> {
    // SAFETY: eventfd takes no memory.
    let fd = check(unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) })?;
    // SAFETY: `fd` was just returned by eventfd and is owned by no one
    // else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Adds 1 to the event counter `fd`. A full counter, or a closed one,
/// changes nothing a waiter would miss: it is readable either way.
pub(crate) fn ring(fd: BorrowedFd<'_>) {
    let one: u64 = 1;
    // SAFETY: writes the 8 bytes of a live local value.
    let _ = unsafe { libc::write(fd.as_raw_fd(), (&raw const one).cast(), size_of::<u64>()) };
}

/// Resets the event counter `fd` (a read of its value).
pub(crate) fn drain(fd: BorrowedFd<'_>) {
    let mut value: u64 = 0;
    // SAFETY: reads at most 8 bytes into a live local value.
    let _ = unsafe { libc::read(fd.as_raw_fd(), (&raw mut value).cast(), size_of::<u64>()) };
}

/// `poll` on `fds` for at most `timeout_ms` (-1: no limit). Returns how
/// many have events; an interrupted poll counts as none.
pub(crate) fn poll(fds: &mut [libc::pollfd], timeout_ms: libc::c_int) -> io::Result<usize> {
    let count = libc::nfds_t::try_from(fds.len())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: `fds` is a live slice of `count` pollfd entries, which poll
    // only writes `revents` of.
    match check(unsafe { libc::poll(fds.as_mut_ptr(), count, timeout_ms) }) {
        Ok(ready) => Ok(usize::try_from(ready).unwrap_or(0)),
        Err(e) if e.raw_os_error() == Some(libc::EINTR) => Ok(0),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io,
        os::{fd::AsRawFd, unix::net::UnixListener},
    };

    use super::{AcceptFailure, accept_failure, activation_count, is_listening_unix_stream};

    #[test]
    fn activation_needs_our_pid_and_a_descriptor() {
        assert_eq!(activation_count(Some("42"), Some("1"), 42), Some(1));
        assert_eq!(activation_count(Some("42"), Some("3"), 42), Some(3));
        assert_eq!(activation_count(Some("41"), Some("1"), 42), None);
        assert_eq!(activation_count(Some("42"), Some("0"), 42), None);
        assert_eq!(activation_count(Some("42"), None, 42), None);
        assert_eq!(activation_count(None, Some("1"), 42), None);
        assert_eq!(activation_count(Some("x"), Some("1"), 42), None);
        assert_eq!(activation_count(Some("42"), Some("-1"), 42), None);
    }

    #[test]
    fn only_a_listening_unix_stream_socket_is_taken() {
        let dir = std::env::temp_dir().join(format!("hcact-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        assert!(is_listening_unix_stream(listener.as_raw_fd()));
        // A connected socket is not listening; a file is not a socket.
        let (a, _b) = std::os::unix::net::UnixStream::pair().unwrap();
        assert!(!is_listening_unix_stream(a.as_raw_fd()));
        let file = std::fs::File::open("/proc/self/stat").unwrap();
        assert!(!is_listening_unix_stream(file.as_raw_fd()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn accept_errors_are_classified() {
        let os = io::Error::from_raw_os_error;
        assert_eq!(accept_failure(&os(libc::EMFILE)), AcceptFailure::Backoff);
        assert_eq!(accept_failure(&os(libc::ENOTSOCK)), AcceptFailure::Fatal);
        assert_eq!(accept_failure(&os(libc::EINTR)), AcceptFailure::Retry);
        assert_eq!(
            accept_failure(&os(libc::ECONNABORTED)),
            AcceptFailure::Retry
        );
    }

    /// The soft limit goes up to the hard one. (Lowered first by one, which
    /// leaves the other tests of this process their descriptors.)
    #[test]
    fn the_open_files_limit_is_raised_to_the_hard_limit() {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: getrlimit writes the one rlimit passed, which lives for
        // the call.
        let read = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) };
        assert_eq!(read, 0);
        limit.rlim_cur = limit.rlim_cur.min(limit.rlim_max).saturating_sub(1);
        // SAFETY: setrlimit reads the one rlimit passed, which lives for
        // the call.
        let lowered = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit) };
        assert_eq!(lowered, 0);
        assert_eq!(super::raise_open_files_limit().unwrap(), limit.rlim_max);
    }
}
