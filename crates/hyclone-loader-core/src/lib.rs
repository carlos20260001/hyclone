//! The logic of HyClone's loader (`haiku_loader`), in safe Rust
//! (docs/rust/LOADER.md, docs/rust/ARCHITECTURE.md §4.4).
//!
//! Everything here is testable on the host and runs under Miri: no `unsafe`,
//! no system call other than through `std`'s safe APIs (`std::fs`,
//! `std::env`), and no panic on what a guest or a file can supply. The
//! `haiku-loader` binary holds the system side (its `sys` module) and calls
//! into this crate.

#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects
)]

pub mod abi;
pub mod args;
pub mod cbuf;
pub mod debugger;
pub mod elf;
pub mod exec;
pub mod idmap;
pub mod options;
pub mod procfs;
pub mod protocol;
pub mod reserved;
pub mod sysinfo;
pub mod threads;
pub mod timeout;
pub mod usermutex;
pub mod vchroot;
