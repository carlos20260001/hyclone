//! The HyClone server in Rust (docs/rust/ARCHITECTURE.md §4.3, §16): the
//! runtime directory, authenticated connections, and the servercall
//! dispatcher. It speaks the same protocol as the C++ server
//! (`hyclone-proto`), so the C++ loader and monika can use it unchanged.
//!
//! Ported so far: the runtime directory and socket (with the fork's phase 1
//! checks), peer authentication, `connect`, `disconnect`, `get_server_pid`,
//! `fork`, `get_thread_info`, the port and semaphore calls (R2a, `ipc`),
//! the area calls (R2b, `area`), the image, team and thread calls (R2c,
//! `image`, `team_calls`), and requests to guest threads with
//! `request_ack`, `request_read` and `request_reply` (R2d, `requests`),
//! the file-system calls over `hyclone-vfs` (R2e, `fs_calls`), and the
//! messaging service, notifications, node monitoring and debugger calls
//! (R2f, `messaging`, `notify`, `node_monitor`, `debug`), interrupted
//! calls (`interrupt_call`), `kill_thread` and `wait_for_objects`
//! (ARCHITECTURE.md §25, `wait_objects`). Every other call returns
//! `ENOSYS`.

mod area;
mod debug;
mod dispatch;
#[cfg(any(test, fuzzing))]
mod driver;
mod fs_calls;
mod guest;
mod ids;
mod image;
mod ipc;
mod kmessage;
mod lineage;
mod messaging;
mod node_monitor;
mod notify;
mod requests;
mod runtime;
mod server;
#[cfg(any(test, fuzzing))]
mod simulated;
mod sys;
mod team_calls;
mod thread_info;
mod wait_objects;

pub use debug::MAX_OUTPUT as MAX_DEBUG_OUTPUT;
pub use fs_calls::{MAX_DIRENT, MAX_FDS, MAX_IOCTL_BUFFER};
pub use image::APP_LOAD_TIMEOUT;
pub use ipc::MAX_MESSAGE_SIZE;
pub use requests::{REQUEST_TIMEOUT, request_signal};
pub use runtime::{RAMFS, RuntimeDir, SHM, SOCKET, default_path};
pub use server::{MAX_CONNECTIONS, REAP_INTERVAL, Server};
pub use sys::raise_open_files_limit;
pub use team_calls::{EXEC_WAIT, MAX_DATA_SIZE, kill_signal};
pub use thread_info::ThreadInfo;
pub use wait_objects::{MAX_WAIT_DESCRIPTORS, MAX_WAIT_OBJECTS};

/// Entry points for the fuzz targets in `fuzz/`; not part of the API.
#[doc(hidden)]
pub mod fuzzing {
    #[cfg(any(test, fuzzing))]
    pub use crate::driver::{BASE, MAX_OPS, MEMORY, Servercalls};

    /// Whether this build has simulated guests (`cfg(test)` or
    /// `cfg(fuzzing)`): never in a build the server binary links, which
    /// asserts it.
    pub const SIMULATED_GUESTS: bool = cfg!(any(test, fuzzing));

    /// The names of the changes `PACKAGE_FS_OPERATION_CHANGE_ACTIVATION`'s
    /// parser accepts from the request `buffer` the guest placed at
    /// `address`, or the status it refuses the request with.
    ///
    /// # Errors
    ///
    /// The parser's status code, as the guest would get it.
    pub fn activation_changes(buffer: &[u8], address: i64) -> Result<Vec<Vec<u8>>, i32> {
        crate::fs_calls::activation_changes(buffer, address)
            .map(|changes| changes.into_iter().map(|(_, name)| name).collect())
            .map_err(|status| status.code())
    }
}

use std::{io, path::PathBuf};

/// Why the server could not start.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ServerError {
    /// A system call on the runtime directory failed.
    #[error("cannot {action} {}: {source}", path.display())]
    Io {
        /// What was being done ("open", "create", "bind", …).
        action: &'static str,
        /// The path it was done to.
        path: PathBuf,
        /// The system's error.
        #[source]
        source: io::Error,
    },
    /// The runtime directory, or something in it, is not safe to use.
    #[error("refusing to use {}: {reason}", path.display())]
    Refused {
        /// The path refused.
        path: PathBuf,
        /// Why.
        reason: Refusal,
    },
}

/// Why a path in the runtime directory is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Refusal {
    /// The path has no final name (`/`, `..`).
    #[error("it has no name")]
    NoName,
    /// It is not a directory, or a symlink (they are not followed).
    #[error("not a directory (symlinks are not followed)")]
    NotADirectory,
    /// It belongs to another user, or others may access it.
    #[error("it must be owned by uid {uid} with mode 0700")]
    OwnerOrMode {
        /// The user the server runs as.
        uid: u32,
    },
    /// Something other than a socket is at the socket's name.
    #[error("it exists and is not a socket")]
    NotASocket,
}

impl ServerError {
    pub(crate) fn io(
        action: &'static str,
        path: impl Into<PathBuf>,
    ) -> impl FnOnce(io::Error) -> Self {
        let path = path.into();
        move |source| Self::Io {
            action,
            path,
            source,
        }
    }

    pub(crate) fn refused(path: impl Into<PathBuf>, reason: Refusal) -> Self {
        Self::Refused {
            path: path.into(),
            reason,
        }
    }
}
