//! The host system calls the VFS makes, as safe functions over
//! descriptors. This module is the only `unsafe` code in the crate
//! (ARCHITECTURE.md §5.1).
//!
//! Every file the server touches is reached from a descriptor of a
//! mount's host root, one component at a time ([`open_child`]): a name
//! is never joined to a path and handed to the kernel to resolve. Each
//! step refuses symlinks and magic links (`openat2` with `RESOLVE_BENEATH`,
//! `RESOLVE_NO_SYMLINKS` and `RESOLVE_NO_MAGICLINKS`), so a component
//! swapped for a symlink between the VFS's check and the server's use
//! fails the call instead of leading out of the tree. Changes to a node
//! (mode, owner, times, size) are made on the descriptor of that node,
//! never on its name again.

use std::{
    ffi::CString,
    fs::File,
    io,
    mem::MaybeUninit,
    os::{
        fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
};

use haiku_abi::B_BAD_VALUE;
use hyclone_convert::{LinuxErrno, errno_linux_to_guest};
use hyclone_kernel::Status;

use crate::path::MAX_PATH;

/// The guest status for a host error (`LinuxToB`).
pub(crate) fn status_of(error: &io::Error) -> Status {
    let code = errno_linux_to_guest(LinuxErrno(error.raw_os_error().unwrap_or(libc::EIO))).0;
    Status::new(code).unwrap_or(Status::from_code(B_BAD_VALUE))
}

fn cstring(value: &[u8]) -> io::Result<CString> {
    CString::new(value).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))
}

/// The kernel's `struct open_how` (`libc`'s is not constructible).
#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

const _: () = assert!(size_of::<OpenHow>() == size_of::<libc::open_how>());

/// The resolution every `openat2` here uses: beneath the directory, with
/// no symlink and no magic link followed.
const RESOLVE: u64 =
    libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_MAGICLINKS;

fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

/// The user and group this process runs as.
pub(crate) fn current_user() -> (u32, u32) {
    // SAFETY: getuid and getgid have no preconditions and cannot fail.
    unsafe { (libc::getuid(), libc::getgid()) }
}

/// Whether `name` is one plain component: not empty, `.` or `..`, and
/// without `/` or NUL.
pub(crate) fn is_component(name: &[u8]) -> bool {
    !(name.is_empty() || name == b"." || name == b".." || name.iter().any(|&b| b == b'/' || b == 0))
}

/// Opens the directory at the host `path` with `O_PATH`, following
/// symlinks: only for paths the server chose itself (the prefix, a
/// `systemfs` root), never for a path a guest named.
pub(crate) fn open_root(path: &Path) -> io::Result<OwnedFd> {
    let path = cstring(path.as_os_str().as_bytes())?;
    // SAFETY: `path` is a valid NUL-terminated string; open has no other
    // preconditions and returns a new descriptor or -1.
    let fd = check(unsafe {
        libc::open(
            path.as_ptr(),
            libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    })?;
    // SAFETY: `fd` was just returned by open and is owned by no one else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Opens the child `name` of the directory `dir` with `flags` (plus
/// `O_NOFOLLOW` and `O_CLOEXEC`). `name` must be one component; the
/// kernel resolves it beneath `dir` with no symlink or magic link
/// followed. A symlink opened with `O_PATH` is returned as itself.
pub(crate) fn open_child(dir: BorrowedFd<'_>, name: &[u8], flags: i32) -> io::Result<OwnedFd> {
    if !is_component(name) {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }
    let name = cstring(name)?;
    let flags = flags | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // O_TMPFILE includes O_DIRECTORY's bit: compare the whole value.
    if flags & libc::O_CREAT != 0 || flags & libc::O_TMPFILE == libc::O_TMPFILE {
        // Creation goes through `create_file`, with O_EXCL.
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }
    let how = OpenHow {
        flags: u64::from(flags.cast_unsigned()),
        mode: 0,
        resolve: RESOLVE,
    };
    // SAFETY: `name` is NUL-terminated and `how` a valid open_how of the
    // size passed; openat2 returns a new descriptor or -1.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            dir.as_raw_fd(),
            name.as_ptr(),
            &raw const how,
            size_of::<OpenHow>(),
        )
    };
    let fd = i32::try_from(fd).map_err(|_| io::Error::from_raw_os_error(libc::EBADF))?;
    check(fd)?;
    // SAFETY: `fd` was just returned by openat2 and is owned by no one else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Creates the file `name` in `dir` with `mode`, failing if anything has
/// that name (`O_EXCL`, so not through a symlink either), and opens it
/// for writing.
pub(crate) fn create_file(dir: BorrowedFd<'_>, name: &[u8], mode: u32) -> io::Result<File> {
    if !is_component(name) {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }
    let name = cstring(name)?;
    let how = OpenHow {
        flags: u64::from(
            (libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .cast_unsigned(),
        ),
        mode: u64::from(mode & 0o7777),
        resolve: RESOLVE,
    };
    // SAFETY: as in `open_child`.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            dir.as_raw_fd(),
            name.as_ptr(),
            &raw const how,
            size_of::<OpenHow>(),
        )
    };
    let fd = i32::try_from(fd).map_err(|_| io::Error::from_raw_os_error(libc::EBADF))?;
    check(fd)?;
    // SAFETY: `fd` was just returned by openat2 and is owned by no one else.
    Ok(File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
}

/// Opens an existing regular file `name` in `dir` for reading or writing
/// (`O_NONBLOCK`, so a FIFO put there cannot block the server; anything
/// but a regular file is refused).
pub(crate) fn open_file(dir: BorrowedFd<'_>, name: &[u8], write: bool) -> io::Result<File> {
    let access = if write {
        libc::O_WRONLY
    } else {
        libc::O_RDONLY
    };
    let fd = open_child(dir, name, access | libc::O_NONBLOCK)?;
    let file = File::from(fd);
    if !file.metadata()?.is_file() {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }
    Ok(file)
}

/// `fstat` of any descriptor, `O_PATH` ones included.
pub(crate) fn fstat(fd: BorrowedFd<'_>) -> io::Result<libc::stat> {
    let mut stat = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `stat` is writable for a whole `struct stat`.
    check(unsafe { libc::fstat(fd.as_raw_fd(), stat.as_mut_ptr()) })?;
    // SAFETY: fstat succeeded, so it filled the structure.
    Ok(unsafe { stat.assume_init() })
}

/// `fstatfs` of any descriptor.
pub(crate) fn fstatfs(fd: BorrowedFd<'_>) -> io::Result<libc::statfs> {
    let mut stat = MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: `stat` is writable for a whole `struct statfs`.
    check(unsafe { libc::fstatfs(fd.as_raw_fd(), stat.as_mut_ptr()) })?;
    // SAFETY: fstatfs succeeded, so it filled the structure.
    Ok(unsafe { stat.assume_init() })
}

/// The target of the symlink `fd` (opened with `O_PATH|O_NOFOLLOW`), at
/// most [`MAX_PATH`] bytes (a longer one is `ENAMETOOLONG`).
pub(crate) fn read_link(fd: BorrowedFd<'_>) -> io::Result<Vec<u8>> {
    let mut buffer = vec![0u8; MAX_PATH + 1];
    // SAFETY: the empty path is NUL-terminated; `buffer` is writable for
    // its length. With an empty path readlinkat reads the link `fd` is.
    let length = unsafe {
        libc::readlinkat(
            fd.as_raw_fd(),
            c"".as_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    let length = usize::try_from(length).map_err(|_| io::Error::last_os_error())?;
    if length > MAX_PATH {
        return Err(io::Error::from_raw_os_error(libc::ENAMETOOLONG));
    }
    buffer.truncate(length);
    Ok(buffer)
}

/// `/proc/self/fd/<fd>`: the node `fd` refers to, for the calls that have
/// no descriptor form for an `O_PATH` descriptor. The server's own
/// descriptor, so the magic link leads exactly to the node already
/// checked.
fn proc_path(fd: BorrowedFd<'_>) -> CString {
    let text = format!("/proc/self/fd/{}", fd.as_raw_fd());
    // A decimal number has no NUL.
    CString::new(text).unwrap_or_default()
}

/// Sets the mode of the node `fd`, which must not be a symlink (Linux
/// has no mode on symlinks).
pub(crate) fn chmod_node(fd: BorrowedFd<'_>, mode: u32) -> io::Result<()> {
    let path = proc_path(fd);
    // SAFETY: `path` is a valid NUL-terminated string.
    check(unsafe { libc::chmod(path.as_ptr(), mode & 0o7777) }).map(drop)
}

/// Sets the owner of the node `fd` itself (a symlink is not followed);
/// `u32::MAX` leaves a value unchanged.
pub(crate) fn chown_node(fd: BorrowedFd<'_>, uid: u32, gid: u32) -> io::Result<()> {
    // SAFETY: the empty path is NUL-terminated; with AT_EMPTY_PATH the
    // call acts on `fd` itself.
    check(unsafe {
        libc::fchownat(
            fd.as_raw_fd(),
            c"".as_ptr(),
            uid,
            gid,
            libc::AT_EMPTY_PATH | libc::AT_SYMLINK_NOFOLLOW,
        )
    })
    .map(drop)
}

/// Truncates the regular file `fd` to `size`.
pub(crate) fn truncate_node(fd: BorrowedFd<'_>, size: i64) -> io::Result<()> {
    let path = proc_path(fd);
    // SAFETY: `path` is a valid NUL-terminated string.
    check(unsafe { libc::truncate(path.as_ptr(), size) }).map(drop)
}

/// A time for [`set_times`]: unchanged, now, or a given time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Time {
    /// `UTIME_OMIT`.
    Omit,
    /// `UTIME_NOW`.
    Now,
    /// Seconds and nanoseconds since the epoch.
    At(i64, i64),
}

impl Time {
    fn timespec(self) -> libc::timespec {
        match self {
            Self::Omit => libc::timespec {
                tv_sec: 0,
                tv_nsec: libc::UTIME_OMIT,
            },
            Self::Now => libc::timespec {
                tv_sec: 0,
                tv_nsec: libc::UTIME_NOW,
            },
            Self::At(tv_sec, tv_nsec) => libc::timespec { tv_sec, tv_nsec },
        }
    }
}

/// Sets the access and modification times of the node `fd`. A symlink
/// node must be named instead ([`set_times_at`]): the magic link would
/// lead to it and then on through it.
pub(crate) fn set_times(fd: BorrowedFd<'_>, access: Time, modified: Time) -> io::Result<()> {
    let path = proc_path(fd);
    let times = [access.timespec(), modified.timespec()];
    // SAFETY: `path` is NUL-terminated and `times` two valid timespecs.
    check(unsafe { libc::utimensat(libc::AT_FDCWD, path.as_ptr(), times.as_ptr(), 0) }).map(drop)
}

/// Sets the times of `name` in `dir` without following it.
pub(crate) fn set_times_at(
    dir: BorrowedFd<'_>,
    name: &[u8],
    access: Time,
    modified: Time,
) -> io::Result<()> {
    if !is_component(name) {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }
    let name = cstring(name)?;
    let times = [access.timespec(), modified.timespec()];
    // SAFETY: `name` is NUL-terminated and `times` two valid timespecs.
    check(unsafe {
        libc::utimensat(
            dir.as_raw_fd(),
            name.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    })
    .map(drop)
}

/// Creates the directory `name` in `dir`.
pub(crate) fn mkdir_at(dir: BorrowedFd<'_>, name: &[u8], mode: u32) -> io::Result<()> {
    if !is_component(name) {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }
    let name = cstring(name)?;
    // SAFETY: `name` is NUL-terminated.
    check(unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), mode & 0o7777) }).map(drop)
}

/// Creates the symlink `name` in `dir`, pointing at `target` (any bytes
/// but NUL; never followed by the server).
pub(crate) fn symlink_at(target: &[u8], dir: BorrowedFd<'_>, name: &[u8]) -> io::Result<()> {
    if !is_component(name) {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }
    let name = cstring(name)?;
    let target = cstring(target)?;
    // SAFETY: both strings are NUL-terminated.
    check(unsafe { libc::symlinkat(target.as_ptr(), dir.as_raw_fd(), name.as_ptr()) }).map(drop)
}

/// What [`unlink_at`] removes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unlink {
    /// Anything but a directory.
    File,
    /// An empty directory.
    Directory,
}

/// Removes `name` from `dir` (a symlink itself, never its target).
pub(crate) fn unlink_at(dir: BorrowedFd<'_>, name: &[u8], kind: Unlink) -> io::Result<()> {
    if !is_component(name) {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }
    let name = cstring(name)?;
    let flags = match kind {
        Unlink::File => 0,
        Unlink::Directory => libc::AT_REMOVEDIR,
    };
    // SAFETY: `name` is NUL-terminated.
    check(unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) }).map(drop)
}

/// The most entries [`list_dir`] returns.
pub(crate) const MAX_LISTING: usize = 1 << 20;

/// The names in the directory `dir` (any descriptor of it, `O_PATH` ones
/// included), without `.` and `..`; at most [`MAX_LISTING`] of them
/// (`E2BIG` beyond). The directory is reopened through the server's own
/// descriptor, so it is exactly the directory already reached.
pub(crate) fn list_dir(dir: BorrowedFd<'_>) -> io::Result<Vec<Vec<u8>>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))? {
        if names.len() >= MAX_LISTING {
            return Err(io::Error::from_raw_os_error(libc::E2BIG));
        }
        names.push(entry?.file_name().as_bytes().to_vec());
    }
    Ok(names)
}
