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

/// `openat` for a regular file to write, never following a final symlink.
pub(crate) fn create_file(
    dir: BorrowedFd<'_>,
    name: &[u8],
    mode: u32,
) -> io::Result<std::fs::File> {
    let name = cstring(name)?;
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: as in open_dir; the mode is passed as the variadic argument.
    let fd = check(unsafe {
        libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, mode as libc::c_uint)
    })?;
    // SAFETY: openat returned a new descriptor this function now owns.
    Ok(std::fs::File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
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

/// The listening socket systemd passed (`sd_listen_fds`: fd 3, announced by
/// `LISTEN_PID` and `LISTEN_FDS`), if any. The variables are removed so
/// children do not inherit them.
pub(crate) fn activation_socket() -> Option<UnixListener> {
    const FIRST: RawFd = 3;
    let pid: u32 = std::env::var("LISTEN_PID").ok()?.parse().ok()?;
    let count: u32 = std::env::var("LISTEN_FDS").ok()?.parse().ok()?;
    if pid != std::process::id() || count < 1 {
        return None;
    }
    // SAFETY: removing variables during single-threaded start-up, before any
    // other thread could read the environment.
    unsafe {
        std::env::remove_var("LISTEN_PID");
        std::env::remove_var("LISTEN_FDS");
        std::env::remove_var("LISTEN_FDNAMES");
    }
    // SAFETY: by the sd_listen_fds protocol, fd 3 is a listening socket
    // handed to this process, which now owns it.
    let listener = unsafe { UnixListener::from_raw_fd(FIRST) };
    // SAFETY: a valid descriptor and flag.
    unsafe { libc::fcntl(FIRST, libc::F_SETFD, libc::FD_CLOEXEC) };
    Some(listener)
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
