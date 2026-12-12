use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use crate::AuthError;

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
