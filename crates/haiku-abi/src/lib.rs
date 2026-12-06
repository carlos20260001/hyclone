//! The guest ABI as HyClone's C headers define it (`shared_headers/`).
//!
//! Generated, not written: `src/generated.rs` comes from bindgen and
//! `src/errors.rs` from the C++ compiler, both through `xtask/run.sh bindgen`.
//! CI runs `xtask/run.sh bindgen --check` so the files cannot drift from the
//! headers (docs/rust/ARCHITECTURE.md §5.7). The layout of every generated
//! struct is asserted at compile time.

#![no_std]

#[allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    missing_debug_implementations,
    clippy::all,
    clippy::pedantic
)]
mod generated {
    include!("generated.rs");
}

#[allow(clippy::all)]
mod errors {
    include!("errors.rs");
}

pub use errors::*;
pub use generated::*;

/// A guest status code: `B_OK` (0) or a negative error such as `B_BAD_VALUE`.
#[allow(non_camel_case_types)]
pub type status_t = i32;
