use std::{
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    sync::Arc,
};

use crate::{AuthError, Ids, PidFd, ThreadHandle, pidfd, procfs};

/// The option lengths `getsockopt` takes, checked at compile time to fit a
/// `socklen_t`.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the assert above the cast proves it fits"
)]
const UCRED_LENGTH: libc::socklen_t = {
    assert!(size_of::<libc::ucred>() <= libc::socklen_t::MAX as usize);
    size_of::<libc::ucred>() as libc::socklen_t
};
#[expect(
    clippy::cast_possible_truncation,
    reason = "the assert above the cast proves it fits"
)]
const INT_LENGTH: libc::socklen_t = {
    assert!(size_of::<libc::c_int>() <= libc::socklen_t::MAX as usize);
    size_of::<libc::c_int>() as libc::socklen_t
};

/// `SO_PEERPIDFD` (Linux 6.5): a pidfd for the process that connected.
const SO_PEERPIDFD: libc::c_int = 77;

/// The process at the other end of a connection, as the kernel reports it.
#[derive(Debug, Clone)]
pub struct Peer {
    pid: i32,
    uid: u32,
    gid: u32,
    pidfd: Arc<PidFd>,
}

impl Peer {
    /// Authenticates the peer of `stream`: its credentials from
    /// `SO_PEERCRED`, a pidfd from `SO_PEERPIDFD` (or `pidfd_open` on kernels
    /// before 6.5), and a check that it belongs to the user running the
    /// server.
    ///
    /// # Errors
    ///
    /// The credentials cannot be read, or the peer is another user.
    pub fn of(stream: &UnixStream) -> Result<Self, AuthError> {
        let fd = stream.as_raw_fd();

        let mut cred = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut length = UCRED_LENGTH;
        // SAFETY: getsockopt writes at most `length` bytes into `cred`, a
        // ucred of exactly that size, and updates `length`.
        let result = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&raw mut cred).cast(),
                &raw mut length,
            )
        };
        if result != 0 || length != UCRED_LENGTH {
            return Err(AuthError::last_os("getsockopt(SO_PEERCRED)"));
        }

        // SAFETY: getuid has no preconditions.
        let server_uid = unsafe { libc::getuid() };
        if cred.uid != server_uid {
            return Err(AuthError::OtherUser {
                peer: cred.uid,
                server: server_uid,
            });
        }

        let pidfd = Self::peer_pidfd(fd, cred.pid)?;
        Ok(Self {
            pid: cred.pid,
            uid: cred.uid,
            gid: cred.gid,
            pidfd: Arc::new(pidfd),
        })
    }

    fn peer_pidfd(fd: i32, pid: i32) -> Result<PidFd, AuthError> {
        let mut raw: libc::c_int = -1;
        let mut length = INT_LENGTH;
        // SAFETY: getsockopt writes at most `length` bytes into `raw`, an int
        // of exactly that size.
        let result = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                SO_PEERPIDFD,
                (&raw mut raw).cast(),
                &raw mut length,
            )
        };
        if result == 0 && raw >= 0 {
            // SAFETY: the kernel returned a new descriptor that we now own.
            return Ok(PidFd::from_owned(unsafe { OwnedFd::from_raw_fd(raw) }, pid));
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ENOPROTOOPT) {
            return Err(AuthError::Os {
                call: "getsockopt(SO_PEERPIDFD)",
                source: error,
            });
        }
        // Kernels before 6.5. The peer may have exited and its PID been
        // reused by now; without capabilities, the kernel's ptrace check
        // still limits the damage to processes of the same user.
        PidFd::open(pid)
    }

    /// The peer's process id.
    #[must_use]
    pub fn pid(&self) -> i32 {
        self.pid
    }

    /// The peer's user id.
    #[must_use]
    pub fn uid(&self) -> u32 {
        self.uid
    }

    /// The peer's group id.
    #[must_use]
    pub fn gid(&self) -> u32 {
        self.gid
    }

    /// The pidfd naming the peer's process.
    #[must_use]
    pub fn pidfd(&self) -> &Arc<PidFd> {
        &self.pidfd
    }

    /// The peer's real and effective ids, read from the kernel (claims from
    /// the client are never used).
    ///
    /// # Errors
    ///
    /// The ids cannot be read, or the peer died meanwhile (so the read may
    /// have been of another process).
    pub fn ids(&self) -> Result<Ids, AuthError> {
        let ids =
            procfs::ids(self.pid).ok_or(AuthError::Refused("cannot read the process's ids"))?;
        if !self.pidfd.is_alive() {
            return Err(AuthError::Refused("the peer has exited"));
        }
        Ok(ids)
    }

    /// Whether `tid` is a live thread of the peer's process. A claimed TID is
    /// only accepted if this holds. A thread that has ended (its thread
    /// pidfd is readable) is refused, though `/proc` may still list it
    /// ([`ThreadHandle`]).
    ///
    /// Kernels without thread pidfds (before 6.9) get the `/proc` check
    /// alone, which is weaker: it cannot tell a thread that has exited but
    /// is not yet reaped from a live one, and it accepts a tid that a new
    /// thread of the peer has reused.
    #[must_use]
    pub fn owns_thread(&self, tid: i32) -> bool {
        match ThreadHandle::open(&self.pidfd, tid) {
            Ok(_) => true,
            // Kernels before 6.9. The task directory belonged to the peer if
            // the peer is still alive afterwards: its PID cannot have been
            // reused in between.
            Err(error) if pidfd::is_unsupported(&error) => {
                procfs::has_thread(self.pid, tid) && self.pidfd.is_alive()
            }
            Err(_) => false,
        }
    }

    /// A handle on `tid`, a live thread of the peer's process, to keep for
    /// the thread's life ([`ThreadHandle`]).
    ///
    /// # Errors
    ///
    /// `tid` is not a live thread of the peer, or the kernel has no thread
    /// pidfds (before 6.9).
    pub fn thread(&self, tid: i32) -> Result<ThreadHandle, AuthError> {
        ThreadHandle::open(&self.pidfd, tid)
    }
}
