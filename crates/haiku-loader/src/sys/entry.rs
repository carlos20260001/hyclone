//! The C entry point: the loader is `#![no_main]` (docs/rust/LOADER.md
//! §1), so the C runtime calls this `main`.

use std::ffi::{c_char, c_int};

/// `main(argc, argv, envp)`, called once by the C runtime's start-up.
// SAFETY: the one `main` symbol of the link: the binary is no_main, so the
// standard library defines none.
#[unsafe(no_mangle)]
pub extern "C" fn main(
    argc: c_int,
    argv: *const *const c_char,
    envp: *const *const c_char,
) -> c_int {
    crate::run(argc, argv, envp)
}
