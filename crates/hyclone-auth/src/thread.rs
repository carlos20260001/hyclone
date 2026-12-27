use std::{
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    time::Duration,
};

use crate::{AuthError, PidFd, pidfd, procfs};

/// One thread of an authenticated process, held through its own thread
/// pidfd (`PIDFD_THREAD`, Linux 6.9).
///
/// The handle names the thread, not its tid: Linux reuses a tid soon after
/// its thread is reaped, but a thread pidfd keeps naming the thread it was
/// opened for. A signal through the handle therefore never reaches a later
/// thread that has the same tid.
///
/// The thread has ended once its pidfd is readable (pidfd_open(2): with
/// `PIDFD_THREAD`, "the file descriptor becomes readable when the task
/// exits and becomes a zombie"). That is the event to wait for, not the
/// return of `pthread_join`, which wakes when the thread clears its tid on
/// the way out, before it has exited.
#[derive(Debug)]
pub struct ThreadHandle {
    fd: OwnedFd,
    pid: i32,
    tid: i32,
}

impl ThreadHandle {
    /// Opens a handle on `tid`, a live thread of `process`.
    ///
    /// The thread pidfd is taken first, then the thread is checked to be
    /// one of the process's, then not to have ended. If the thread the
    /// pidfd names has not ended after the `/proc` check, it was alive
    /// during it, so `tid` named that thread then; and if the process is
    /// alive after the check, its pid named this process then. So the
    /// pidfd names a thread of this process.
    ///
    /// # Errors
    ///
    /// `tid` is not a thread id, the thread cannot be referenced (no such
    /// thread, or a kernel without thread pidfds: `EINVAL` from
    /// `pidfd_open`), it is not a thread of the live process, or it has
    /// ended.
    pub(crate) fn open(process: &PidFd, tid: i32) -> Result<Self, AuthError> {
        if tid <= 0 {
            return Err(AuthError::Refused("not a thread id"));
        }
        let thread = Self {
            fd: pidfd::open_thread(tid)?,
            pid: process.pid(),
            tid,
        };
        if !procfs::has_thread(process.pid(), tid) || !process.is_alive() {
            return Err(AuthError::Refused("not a thread of the process"));
        }
        if thread.ended()? {
            return Err(AuthError::Refused("the thread has ended"));
        }
        Ok(thread)
    }

    /// The thread's id.
    #[must_use]
    pub fn tid(&self) -> i32 {
        self.tid
    }

    /// The id of the thread's process.
    #[must_use]
    pub fn pid(&self) -> i32 {
        self.pid
    }

    /// Sends `signal` (0 only checks) to the thread, and to no other.
    ///
    /// A thread that has ended is refused. Between its exit and its reaping
    /// the kernel still delivers to it, but once [`ended`](Self::ended) has
    /// said so, every later signal fails.
    ///
    /// # Errors
    ///
    /// The thread has ended, or the signal is not permitted.
    pub fn send_signal(&self, signal: i32) -> Result<(), AuthError> {
        if self.ended()? {
            return Err(AuthError::Refused("the thread has ended"));
        }
        pidfd::pidfd_send_signal(self.fd.as_fd(), signal, pidfd::PIDFD_SIGNAL_THREAD)
    }

    /// [`send_signal`](Self::send_signal) with `value` as the signal's
    /// `si_value` (`SI_QUEUE`, as `sigqueue(3)`).
    ///
    /// # Errors
    ///
    /// The thread has ended, or the signal is not permitted.
    pub fn send_signal_value(&self, signal: i32, value: usize) -> Result<(), AuthError> {
        if self.ended()? {
            return Err(AuthError::Refused("the thread has ended"));
        }
        pidfd::pidfd_send_signal_value(self.fd.as_fd(), signal, value, pidfd::PIDFD_SIGNAL_THREAD)
    }

    /// Whether the thread has ended: its pidfd is readable now. Once true,
    /// it stays true.
    ///
    /// # Errors
    ///
    /// The thread pidfd cannot be polled.
    pub fn ended(&self) -> Result<bool, AuthError> {
        pidfd::wait_readable(self.fd.as_fd(), Duration::ZERO)
    }

    /// Waits up to `timeout` for the thread to end, and returns whether it
    /// did.
    ///
    /// # Errors
    ///
    /// The thread pidfd cannot be polled.
    pub fn wait_ended(&self, timeout: Duration) -> Result<bool, AuthError> {
        pidfd::wait_readable(self.fd.as_fd(), timeout)
    }
}

/// The thread pidfd, to wait on with other descriptors (`epoll`). It stays
/// owned by the handle.
impl AsFd for ThreadHandle {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}
