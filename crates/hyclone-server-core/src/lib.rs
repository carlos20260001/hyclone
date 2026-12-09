//! The HyClone server in Rust (docs/rust/ARCHITECTURE.md §4.3, §16): the
//! runtime directory, authenticated connections, and the servercall
//! dispatcher. It speaks the same protocol as the C++ server
//! (`hyclone-proto`), so the C++ loader and monika can use it unchanged.
//!
//! Ported so far: the runtime directory and socket (with the fork's phase 1
//! checks), peer authentication, `connect`, `disconnect`, `request_ack`'s
//! claim check, `get_server_pid`, `fork`, and `get_thread_info`. Every other
//! call returns `ENOSYS`.

mod dispatch;
mod runtime;
mod server;
mod sys;
mod thread_info;

pub use runtime::{LOG, RuntimeDir, SHM, SOCKET, default_path};
pub use server::{MAX_CONNECTIONS, Server};
pub use thread_info::ThreadInfo;

/// Why the server could not start.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ServerError {
    /// The runtime directory or something in it could not be used.
    #[error("{0}")]
    Runtime(String),
}
