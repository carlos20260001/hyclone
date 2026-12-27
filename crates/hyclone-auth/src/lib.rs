//! Who is talking to the server, and which processes it may touch.
//!
//! The Rust port of the fork's phase 1 security fixes (`server_peer.cpp`,
//! the process-memory functions of `server_native.cpp`;
//! docs/rust/ARCHITECTURE.md §4.3, §5.3):
//!
//! - A connection's identity comes from the kernel ([`Peer::of`]:
//!   `SO_PEERCRED` and `SO_PEERPIDFD`), never from what the client sends.
//!   Peers of another user are refused.
//! - Every process the server reads, writes or signals is held in a
//!   [`Registry`] through a pidfd. Only an authenticated peer, or a verified
//!   child of one, gets in.
//! - Guest addresses are [`RemotePtr`]s. They can only be dereferenced through
//!   a [`ProcessHandle`], which only the registry hands out, and which checks
//!   that its process is still alive.
//!
//! As in the C++ code, `process_vm_readv`/`writev` have no pidfd form: a
//! process can die between the liveness check and the call. The server has no
//! capabilities, so the kernel's ptrace check still limits it to processes of
//! its own user.

mod peer;
mod pidfd;
mod procfs;
mod registry;
mod remote;
mod thread;

use thiserror::Error;

pub use peer::Peer;
pub use pidfd::PidFd;
pub use procfs::{Ids, parent as parent_of, start_time as start_time_of};
pub use registry::{AttachResult, Registry};
pub use remote::{Plain, ProcessHandle, RemotePtr};
pub use thread::ThreadHandle;

/// Why an authentication or a remote access failed.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum AuthError {
    /// A system call failed.
    #[error("{call}: {source}")]
    Os {
        /// The call that failed.
        call: &'static str,
        /// The error it returned.
        source: std::io::Error,
    },
    /// The peer belongs to another user.
    #[error("peer uid {peer} is not the server's uid {server}")]
    OtherUser {
        /// The peer's uid.
        peer: u32,
        /// The server's uid.
        server: u32,
    },
    /// The process is not held by the registry, or has died.
    #[error("process {0} is not an authenticated, live process")]
    NotAuthenticated(i32),
    /// The claimed relationship (thread, child) does not hold.
    #[error("{0}")]
    Refused(&'static str),
    /// A remote read or write moved fewer bytes than asked.
    #[error("remote access moved {done} of {wanted} bytes")]
    Partial {
        /// Bytes moved.
        done: usize,
        /// Bytes asked for.
        wanted: usize,
    },
}

impl AuthError {
    /// Whether this error says the kernel has no thread pidfds (before
    /// Linux 6.9), as opening a [`ThreadHandle`] reports it.
    #[must_use]
    pub fn is_unsupported(&self) -> bool {
        pidfd::is_unsupported(self)
    }

    fn last_os(call: &'static str) -> Self {
        Self::Os {
            call,
            source: std::io::Error::last_os_error(),
        }
    }
}
