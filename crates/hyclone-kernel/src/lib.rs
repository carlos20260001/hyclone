//! The kernel objects the HyClone server emulates for guest programs
//! (docs/rust/ARCHITECTURE.md §4.3), ported from the C++ server:
//!
//! - [`Port`]: a bounded message queue (`port.cpp`).
//! - [`Semaphore`]: a counting semaphore (`hsemaphore.cpp`).
//! - [`Workers`]: the limit on concurrently running servercalls, which a call
//!   gives back while it blocks (`server_workers.h`).
//! - [`IdTable`]: the id allocation the server's registries use.
//! - [`Teams`]: teams (guest processes) and their threads, with the images
//!   each team registered ([`Image`]) and what it said about itself
//!   ([`TeamInfo`]).
//! - [`ThreadEvents`], [`TeamEvents`]: what a thread or team waits for
//!   (suspension, `block_thread`, `send_data`, the fork unlock, `exec`).
//!
//! Behaviour follows the C++ server, including the quirks listed in
//! ARCHITECTURE.md §15, so a Rust server can replace it without changing what
//! guest programs see. Areas follow.

#![forbid(unsafe_code)]

mod events;
mod ids;
mod image;
mod port;
mod semaphore;
mod status;
mod team;
mod timeout;
mod workers;

pub use events::{Mail, TeamEvents, ThreadEvents};
pub use ids::IdTable;
pub use image::{Image, MAX_IMAGE_NAME, MAX_IMAGES, TeamInfo, image_name};
pub use port::{MAX_NAME, MAX_QUEUE_LENGTH, Message, MessageInfo, Port, PortInfo};
pub use semaphore::{Semaphore, SemaphoreInfo};
pub use status::{Status, status_word};
pub use team::{GuestIds, Team, TeamId, Teams, Thread, ThreadId};
pub use timeout::Timeout;
pub use workers::Workers;
