use std::{
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
    time::{Duration, Instant},
};

use crate::{AuthError, ThreadHandle, procfs};

/// `pidfd_open(2)`: a new pidfd for `id`, owned.
fn pidfd_open(id: i32, flags: u32) -> Result<OwnedFd, AuthError> {
    // SAFETY: pidfd_open takes an id and flags and returns a new file
    // descriptor or -1; no memory is passed.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, id, flags) };
    if fd < 0 {
        return Err(AuthError::last_os("pidfd_open"));
    }
    let fd = i32::try_from(fd).map_err(|_| AuthError::Refused("file descriptor out of range"))?;
    // SAFETY: `fd` is a new descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// `pidfd_send_signal(2)` with no siginfo.
pub(crate) fn pidfd_send_signal(
    fd: BorrowedFd<'_>,
    signal: i32,
    flags: u32,
) -> Result<(), AuthError> {
    // SAFETY: pidfd_send_signal takes a descriptor, open for the borrow, a
    // signal number, a null siginfo (allowed) and flags; no memory is
    // passed.
    let result = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            fd.as_raw_fd(),
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            flags,
        )
    };
    if result != 0 {
        return Err(AuthError::last_os("pidfd_send_signal"));
    }
    Ok(())
}

/// The head of the kernel's `siginfo_t` for a queued signal (`SI_QUEUE`,
/// the `_rt` member of its `_sifields` union): `repr(C)` puts the union at
/// the alignment of a pointer, as the C layout does.
#[repr(C)]
#[derive(Clone, Copy)]
struct QueuedHead {
    signo: i32,
    errno: i32,
    code: i32,
    rt: QueuedFields,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct QueuedFields {
    pid: i32,
    uid: u32,
    value: usize,
}

/// A whole `siginfo_t` (128 bytes on Linux) holding a [`QueuedHead`].
#[repr(C)]
#[derive(Clone, Copy)]
struct QueuedInfo {
    head: QueuedHead,
    tail: [u8; 128 - size_of::<QueuedHead>()],
}

const _: () = assert!(size_of::<QueuedInfo>() == size_of::<libc::siginfo_t>());

impl QueuedInfo {
    /// What `sigqueue(3)` would send: `SI_QUEUE` from this process, with
    /// `value` as the signal's `sival_ptr`.
    fn new(signal: i32, value: usize) -> Self {
        Self {
            head: QueuedHead {
                signo: signal,
                errno: 0,
                code: libc::SI_QUEUE,
                rt: QueuedFields {
                    pid: i32::try_from(std::process::id()).unwrap_or(0),
                    // SAFETY: getuid has no preconditions and cannot fail.
                    uid: unsafe { libc::getuid() },
                    value,
                },
            },
            tail: [0; 128 - size_of::<QueuedHead>()],
        }
    }
}

/// `pidfd_send_signal(2)` of `signal` with `value` (`SI_QUEUE`, as
/// `sigqueue(3)`): the receiver's `SA_SIGINFO` handler reads `value` from
/// `si_value`. Linux lets a process send another one a siginfo whose
/// `si_code` is negative only (`SI_QUEUE` is -1), and checks the same
/// permissions as for a plain signal.
pub(crate) fn pidfd_send_signal_value(
    fd: BorrowedFd<'_>,
    signal: i32,
    value: usize,
    flags: u32,
) -> Result<(), AuthError> {
    let info = QueuedInfo::new(signal, value);
    // SAFETY: pidfd_send_signal takes a descriptor, open for the borrow, a
    // signal number, a siginfo it only reads (a live local of the size of
    // `siginfo_t`) and flags.
    let result = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            fd.as_raw_fd(),
            signal,
            (&raw const info).cast::<libc::siginfo_t>(),
            flags,
        )
    };
    if result != 0 {
        return Err(AuthError::last_os("pidfd_send_signal"));
    }
    Ok(())
}

/// `rt_tgsigqueueinfo(2)` of `signal` with `value` to thread `tid` of
/// process `pid`: [`pidfd_send_signal_value`] for kernels without thread
/// pidfds.
fn tgsigqueue(pid: i32, tid: i32, signal: i32, value: usize) -> Result<(), AuthError> {
    let info = QueuedInfo::new(signal, value);
    // SAFETY: rt_tgsigqueueinfo takes two ids, a signal number and a
    // siginfo it only reads (a live local of the size of `siginfo_t`).
    let result = unsafe {
        libc::syscall(
            libc::SYS_rt_tgsigqueueinfo,
            pid,
            tid,
            signal,
            (&raw const info).cast::<libc::siginfo_t>(),
        )
    };
    if result != 0 {
        return Err(AuthError::last_os("rt_tgsigqueueinfo"));
    }
    Ok(())
}

/// Waits up to `timeout` (not at all for [`Duration::ZERO`]) for a pidfd
/// to become readable, and returns whether it did. `POLLERR` or `POLLNVAL`
/// is an error, never "not readable". A pidfd is readable once
/// what it names has exited; a thread pidfd once that thread has exited
/// and become a zombie, and it reports a hangup once the task is reaped
/// (pidfd_open(2), "Use cases for PID file descriptors").
pub(crate) fn wait_readable(fd: BorrowedFd<'_>, timeout: Duration) -> Result<bool, AuthError> {
    let deadline = Instant::now().checked_add(timeout);
    loop {
        let left = deadline.map_or(timeout, |d| d.saturating_duration_since(Instant::now()));
        // Rounded up, so that a wait shorter than a millisecond still waits;
        // past `c_int::MAX` milliseconds the loop waits again.
        let millis =
            libc::c_int::try_from(left.as_nanos().div_ceil(1_000_000)).unwrap_or(libc::c_int::MAX);
        let mut entry = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll reads and writes the one pollfd passed, which lives
        // on this stack frame for the call; the descriptor is open for the
        // borrow.
        let ready = unsafe { libc::poll(&raw mut entry, 1, millis) };
        if ready > 0 {
            // An error or an invalid descriptor says nothing about the task:
            // refuse rather than read it as "not ended".
            if entry.revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
                return Err(AuthError::Refused("poll reported an error on the pidfd"));
            }
            return Ok(entry.revents & (libc::POLLIN | libc::POLLHUP) != 0);
        }
        if ready == 0 {
            // Timed out; with a deadline past `c_int::MAX` milliseconds (or
            // too far to name), wait for the rest.
            if deadline.is_none_or(|d| Instant::now() < d) {
                continue;
            }
            return Ok(false);
        }
        let error = std::io::Error::last_os_error();
        // Interrupted by a signal: wait again for what is left.
        if error.raw_os_error() != Some(libc::EINTR) {
            return Err(AuthError::Os {
                call: "poll",
                source: error,
            });
        }
    }
}

/// `PIDFD_THREAD` (Linux 6.9): `pidfd_open` names one thread, not a process.
/// The kernel defines it as `O_EXCL`.
const PIDFD_THREAD: u32 = libc::O_EXCL.cast_unsigned();

/// `PIDFD_SIGNAL_THREAD`: `pidfd_send_signal` delivers to the thread itself.
pub(crate) const PIDFD_SIGNAL_THREAD: u32 = 1;

/// A thread pidfd (`PIDFD_THREAD`) for `tid`. On kernels before 6.9 this
/// fails with `EINVAL`.
pub(crate) fn open_thread(tid: i32) -> Result<OwnedFd, AuthError> {
    pidfd_open(tid, PIDFD_THREAD)
}

/// Whether `error` says the kernel has no thread pidfds (before 6.9): an
/// unknown `pidfd_open` flag is `EINVAL`.
pub(crate) fn is_unsupported(error: &AuthError) -> bool {
    matches!(error, AuthError::Os { call: "pidfd_open", source }
        if source.raw_os_error() == Some(libc::EINVAL))
}

/// A pidfd: a reference to one process that stays valid, and keeps naming
/// that process, even after its PID is reused.
#[derive(Debug)]
pub struct PidFd {
    fd: OwnedFd,
    pid: i32,
}

impl PidFd {
    /// Opens a pidfd for `pid`.
    ///
    /// # Errors
    ///
    /// The process does not exist or cannot be referenced.
    pub fn open(pid: i32) -> Result<Self, AuthError> {
        if pid <= 0 {
            return Err(AuthError::Refused("not a process id"));
        }
        let fd = pidfd_open(pid, 0)?;
        Ok(Self { fd, pid })
    }

    /// Takes ownership of a pidfd the kernel gave (`SO_PEERPIDFD`).
    pub(crate) fn from_owned(fd: OwnedFd, pid: i32) -> Self {
        Self { fd, pid }
    }

    /// The process id this pidfd was opened for.
    #[must_use]
    pub fn pid(&self) -> i32 {
        self.pid
    }

    /// Sends `signal` (0 only checks) to the process.
    ///
    /// # Errors
    ///
    /// The process has exited, or the signal is not permitted.
    pub fn send_signal(&self, signal: i32) -> Result<(), AuthError> {
        pidfd_send_signal(self.fd.as_fd(), signal, 0)
    }

    /// Sends `signal` to `tid`, one of this process's threads, and to no
    /// other thread: the server's requests go to the thread they name
    /// (`SIGREQUEST`, R2d).
    ///
    /// The signal goes through a [`ThreadHandle`] opened for the call, so
    /// it is refused for a thread that is not this process's or that has
    /// ended (its pidfd is readable), and cannot reach a later thread that
    /// reused the tid. Kernels without thread pidfds (before 6.9) get
    /// `tgkill` after the `/proc` check alone: the kernel then checks that
    /// `tid` is in this pid's thread group, which can only be another
    /// process's if this one died and its pid was reused between the check
    /// and the call. They cannot tell an ended thread from a live one
    /// before it is reaped.
    ///
    /// # Errors
    ///
    /// `tid` is not a live thread of this live process, or the signal is
    /// not permitted.
    pub fn send_thread_signal(&self, tid: i32, signal: i32) -> Result<(), AuthError> {
        match ThreadHandle::open(self, tid) {
            Ok(thread) => thread.send_signal(signal),
            Err(error) if is_unsupported(&error) => {
                if !procfs::has_thread(self.pid, tid) || !self.is_alive() {
                    return Err(AuthError::Refused("not a thread of the process"));
                }
                // SAFETY: tgkill takes two ids and a signal number; no
                // memory is passed.
                let result = unsafe { libc::syscall(libc::SYS_tgkill, self.pid, tid, signal) };
                if result != 0 {
                    return Err(AuthError::last_os("tgkill"));
                }
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// [`send_thread_signal`](Self::send_thread_signal) with `value` as
    /// the signal's `si_value` (`SI_QUEUE`).
    ///
    /// # Errors
    ///
    /// As [`send_thread_signal`](Self::send_thread_signal).
    pub fn send_thread_signal_value(
        &self,
        tid: i32,
        signal: i32,
        value: usize,
    ) -> Result<(), AuthError> {
        match ThreadHandle::open(self, tid) {
            Ok(thread) => thread.send_signal_value(signal, value),
            Err(error) if is_unsupported(&error) => {
                if !procfs::has_thread(self.pid, tid) || !self.is_alive() {
                    return Err(AuthError::Refused("not a thread of the process"));
                }
                tgsigqueue(self.pid, tid, signal, value)
            }
            Err(error) => Err(error),
        }
    }

    /// A copy of the process's descriptor `fd` (`pidfd_getfd`), close-on-exec.
    /// The kernel checks, as for `process_vm_readv`, that this process may
    /// trace that one; the pidfd makes sure it is the same process even if
    /// its PID was reused.
    ///
    /// # Errors
    ///
    /// The process has exited, has no such descriptor, or may not be traced.
    pub fn get_fd(&self, fd: i32) -> Result<OwnedFd, AuthError> {
        if fd < 0 {
            return Err(AuthError::Refused("not a file descriptor"));
        }
        // SAFETY: pidfd_getfd takes a descriptor this struct owns, a
        // descriptor number in the other process and flags (0); it returns
        // a new descriptor or -1, and no memory is passed.
        let copy = unsafe { libc::syscall(libc::SYS_pidfd_getfd, self.fd.as_raw_fd(), fd, 0) };
        if copy < 0 {
            return Err(AuthError::last_os("pidfd_getfd"));
        }
        let copy =
            i32::try_from(copy).map_err(|_| AuthError::Refused("file descriptor out of range"))?;
        // SAFETY: `copy` is a new descriptor (close-on-exec, as pidfd_getfd
        // always makes them) that this function now owns.
        Ok(unsafe { OwnedFd::from_raw_fd(copy) })
    }

    /// Whether the process is still running. A live process's PID cannot be
    /// reused, so while this is true, [`pid`](Self::pid) names this process.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.send_signal(0).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use std::{io::Write, os::fd::AsFd, time::Duration};

    use super::wait_readable;
    use crate::AuthError;

    #[test]
    fn a_poll_error_is_an_error_not_a_live_task() {
        let (reader, writer) = std::io::pipe().unwrap();
        // The write end of a pipe whose read end is closed polls POLLERR.
        drop(reader);
        assert!(matches!(
            wait_readable(writer.as_fd(), Duration::ZERO),
            Err(AuthError::Refused(_))
        ));
        assert!(matches!(
            wait_readable(writer.as_fd(), Duration::from_millis(10)),
            Err(AuthError::Refused(_))
        ));
        // A readable descriptor is readable; one with nothing to read is not.
        let (reader, mut other) = std::io::pipe().unwrap();
        assert!(!wait_readable(reader.as_fd(), Duration::from_millis(1)).unwrap());
        other.write_all(b"x").unwrap();
        assert!(wait_readable(reader.as_fd(), Duration::ZERO).unwrap());
    }
}
