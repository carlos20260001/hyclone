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
//! - [`Areas`]: the records of guest memory areas and the files that back
//!   shared ones.
//!
//! Behaviour follows the C++ server, including the quirks listed in
//! ARCHITECTURE.md §15, so a Rust server can replace it without changing what
//! guest programs see.

#![forbid(unsafe_code)]

mod area;
mod events;
mod ids;
mod image;
mod port;
mod semaphore;
mod status;
mod sync;
mod team;
mod timeout;
mod workers;

#[cfg(all(loom, test))]
mod models;

pub use area::{
    AREA_NAME_LENGTH, Area, AreaInfo, Areas, Backing, FileKey, ForkCopy, MAX_AREAS,
    MAX_AREAS_PER_TEAM, MAX_HELD_FILES, REGION_PRIVATE_MAP, Released, Share,
};
pub use events::{MAX_REQUEST_SIZE, Mail, RequestTicket, TeamEvents, ThreadEvents};
pub use ids::IdTable;
pub use image::{Image, MAX_IMAGE_NAME, MAX_IMAGES, TeamInfo, image_name};
pub use port::{MAX_NAME, MAX_QUEUE_LENGTH, Message, MessageInfo, Port, PortInfo};
pub use semaphore::{Semaphore, SemaphoreInfo};
pub use status::{Status, status_word};
pub use team::{GuestIds, Team, TeamId, Teams, Thread, ThreadId};
pub use timeout::Timeout;
pub use workers::Workers;
