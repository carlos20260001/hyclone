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
//! - [`Calls`] and [`Wait`]: interruptible waits, ended by a caught signal
//!   or a kill of the waiting thread (ARCHITECTURE.md §25).
//! - [`Selection`]: one `wait_for_objects` call's entries, which
//!   semaphores, ports and threads report their events to.
//! - [`Areas`]: the records of guest memory areas and the files that back
//!   shared ones.
//! - [`Ring`]: the messaging areas' command ring, and [`Deliveries`], the
//!   bounded queue of notifications waiting for it (R2f).
//!
//! Behaviour follows the system's kernel sources where they and the C++
//! server differ (ARCHITECTURE.md §24.1a): ports and semaphores since C3
//! (ARCHITECTURE.md, "C3: ports, semaphores and waits as the system's
//! kernel"); elsewhere it follows the C++ server.

#![forbid(unsafe_code)]

mod area;
mod deliveries;
mod events;
mod ids;
mod image;
mod interrupt;
mod log;
mod messaging;
mod port;
mod select;
mod semaphore;
mod status;
mod sync;
mod team;
mod timeout;
mod workers;

#[cfg(all(loom, test))]
mod models;

pub use area::{
    AREA_NAME_LENGTH, Area, AreaInfo, Areas, B_KERNEL_READ_AREA, B_KERNEL_WRITE_AREA,
    B_SHARED_AREA, B_USER_AREA_FLAGS, B_USER_PROTECTION, Backing, FileKey, ForkCopy, MAX_AREAS,
    MAX_AREAS_PER_TEAM, MAX_HELD_FILES, MAX_PROTECTION_RUNS, MAX_PROTECTION_RUNS_PER_TEAM,
    PAGE_ACCESS, PAGE_SIZE, PageProtections, REGION_NO_PRIVATE_MAP, REGION_PRIVATE_MAP, Released,
    Share, fix_protection,
};
pub use deliveries::{
    Deliveries, Delivery, MAX_BYTES as MAX_QUEUED_BYTES, MAX_MESSAGES as MAX_QUEUED_MESSAGES,
    PER_TARGET, Target,
};
pub use events::{MAX_REQUEST_SIZE, Mail, RequestTicket, TeamEvents, ThreadEvents};
pub use ids::IdTable;
pub use image::{Image, MAX_IMAGE_NAME, MAX_IMAGES, TeamInfo, image_name};
pub use interrupt::{Calls, Interruptible, Interruption, Running, Wait, Wake, Watch};
pub use log::{Condition, RateLimit, Repeat, Repeats, Verdict, shown};
pub use messaging::{
    AREA_SIZE, AreaMemory, LOCK_COUNTER, Ring, SEND_MESSAGE, fits, init_header, send_message_data,
};
pub use port::{MAX_NAME, MAX_QUEUE_LENGTH, Message, MessageInfo, Port, PortInfo, Slot};
pub use select::{
    ALWAYS_SELECTED, EVENT_ACQUIRE_SEMAPHORE, EVENT_DISCONNECTED, EVENT_ERROR,
    EVENT_HIGH_PRIORITY_READ, EVENT_HIGH_PRIORITY_WRITE, EVENT_INVALID, EVENT_PRIORITY_READ,
    EVENT_PRIORITY_WRITE, EVENT_READ, EVENT_WRITE, Selection,
};
pub use semaphore::{Semaphore, SemaphoreInfo};
pub use status::{Status, status_word};
pub use team::{GuestIds, HostThread, Team, TeamId, Teams, Thread, ThreadId};
pub use timeout::Timeout;
pub use workers::Workers;
