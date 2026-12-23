//! The C entry point: the loader is `#![no_main]` (docs/rust/LOADER.md
//! §1), so the C runtime calls this `main`.

use std::ffi::{c_char, c_int};

/// `main(argc, argv, envp)`, called once by the C runtime's start-up.
#[unsafe(no_mangle)]
pub extern "C" fn main(
    argc: c_int,
    argv: *const *const c_char,
    envp: *const *const c_char,
) -> c_int {
    crate::run(argc, argv, envp)
}
