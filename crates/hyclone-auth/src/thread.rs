use std::{os::fd::OwnedFd, sync::Arc, time::Duration};

use std::os::fd::AsFd;

use crate::{AuthError, PidFd, pidfd, procfs};

/// One thread of an authenticated process, held through its own thread
/// pidfd.
///
/// STUB (M1): signals by tid through the process, as the code before this
/// type did; the next commit signals through the thread pidfd.
#[derive(Debug)]
pub struct ThreadHandle {
    process: Arc<PidFd>,
    fd: OwnedFd,
    tid: i32,
}

impl ThreadHandle {
    /// Opens a handle on `tid`, a live thread of `process`.
    ///
    /// # Errors
    ///
    /// `tid` is not a live thread of the live process.
    pub(crate) fn open(process: &Arc<PidFd>, tid: i32) -> Result<Self, AuthError> {
        if tid <= 0 {
            return Err(AuthError::Refused("not a thread id"));
        }
        let fd = pidfd::open_thread(tid)?;
        if !procfs::has_thread(process.pid(), tid) || !process.is_alive() {
            return Err(AuthError::Refused("not a thread of the process"));
        }
        Ok(Self {
            process: Arc::clone(process),
            fd,
            tid,
        })
    }

    /// The thread's id.
    #[must_use]
    pub fn tid(&self) -> i32 {
        self.tid
    }

    /// Sends `signal` (0 only checks) to the thread.
    ///
    /// # Errors
    ///
    /// The thread has ended, or the signal is not permitted.
    pub fn send_signal(&self, signal: i32) -> Result<(), AuthError> {
        self.process.send_thread_signal(self.tid, signal)
    }

    /// Whether the thread has ended.
    ///
    /// # Errors
    ///
    /// The thread pidfd cannot be polled.
    pub fn ended(&self) -> Result<bool, AuthError> {
        pidfd::wait_readable(self.fd.as_fd(), Duration::ZERO)
    }

    /// Waits up to `timeout` for the thread to end; returns whether it did.
    ///
    /// # Errors
    ///
    /// The thread pidfd cannot be polled.
    pub fn wait_ended(&self, timeout: Duration) -> Result<bool, AuthError> {
        pidfd::wait_readable(self.fd.as_fd(), timeout)
    }
}
