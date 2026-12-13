use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use crate::{AuthError, procfs};

/// `PIDFD_THREAD` (Linux 6.9): `pidfd_open` names one thread, not a process.
/// The kernel defines it as `O_EXCL`.
const PIDFD_THREAD: u32 = libc::O_EXCL.cast_unsigned();

/// `PIDFD_SIGNAL_THREAD`: `pidfd_send_signal` delivers to the thread itself.
const PIDFD_SIGNAL_THREAD: u32 = 1;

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
        // SAFETY: pidfd_open takes a pid and flags and returns a new file
        // descriptor or -1; no memory is passed.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        if fd < 0 {
            return Err(AuthError::last_os("pidfd_open"));
        }
        let fd =
            i32::try_from(fd).map_err(|_| AuthError::Refused("file descriptor out of range"))?;
        // SAFETY: `fd` is a new descriptor this function now owns.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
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
        // SAFETY: pidfd_send_signal takes a descriptor this struct owns, a
        // signal number, a null siginfo (allowed) and flags.
        let result = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.fd.as_raw_fd(),
                signal,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        if result != 0 {
            return Err(AuthError::last_os("pidfd_send_signal"));
        }
        Ok(())
    }

    /// Sends `signal` to `tid`, one of this process's threads, and to no
    /// other thread: the server's requests go to the thread they name
    /// (`SIGREQUEST`, R2d).
    ///
    /// The thread is taken as a thread pidfd first, then checked to be one
    /// of this process's while the process is alive. A thread pidfd keeps
    /// naming its thread, so if that thread has died (and its id was
    /// reused) by the time of the signal, the signal fails instead of
    /// reaching another thread. Kernels without thread pidfds (before 6.9)
    /// get `tgkill` after the same check: the kernel then checks that `tid`
    /// is in this pid's thread group, which can only be another process's
    /// if this one died and its pid was reused between the check and the
    /// call.
    ///
    /// # Errors
    ///
    /// `tid` is not a live thread of this live process, or the signal is
    /// not permitted.
    pub fn send_thread_signal(&self, tid: i32, signal: i32) -> Result<(), AuthError> {
        if tid <= 0 {
            return Err(AuthError::Refused("not a thread id"));
        }
        // SAFETY: pidfd_open takes a thread id and flags and returns a new
        // file descriptor or -1; no memory is passed.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, tid, PIDFD_THREAD) };
        let unsupported =
            fd < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL);
        if fd < 0 && !unsupported {
            return Err(AuthError::last_os("pidfd_open"));
        }
        let thread = if unsupported {
            None
        } else {
            let fd = i32::try_from(fd)
                .map_err(|_| AuthError::Refused("file descriptor out of range"))?;
            // SAFETY: `fd` is a new descriptor this function now owns.
            Some(unsafe { OwnedFd::from_raw_fd(fd) })
        };
        // After the thread pidfd was taken: see above.
        if !procfs::has_thread(self.pid, tid) || !self.is_alive() {
            return Err(AuthError::Refused("not a thread of the process"));
        }
        let result = match &thread {
            // SAFETY: pidfd_send_signal takes a descriptor owned here, a
            // signal number, a null siginfo (allowed) and flags.
            Some(thread) => unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    thread.as_raw_fd(),
                    signal,
                    std::ptr::null::<libc::siginfo_t>(),
                    PIDFD_SIGNAL_THREAD,
                )
            },
            // SAFETY: tgkill takes two ids and a signal number; no memory
            // is passed.
            None => unsafe { libc::syscall(libc::SYS_tgkill, self.pid, tid, signal) },
        };
        if result != 0 {
            return Err(AuthError::last_os(if thread.is_some() {
                "pidfd_send_signal"
            } else {
                "tgkill"
            }));
        }
        Ok(())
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
