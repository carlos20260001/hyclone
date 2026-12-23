//! A `#![no_main]` binary with a C `main`, as the loader is: the standard
//! library is linked, but its start-up (`std::rt::lang_start`, which
//! ignores `SIGPIPE` and installs the stack-overflow handlers) never runs.

#![no_main]

use std::ffi::{c_char, c_int};

/// The C entry point.
#[unsafe(no_mangle)]
pub extern "C" fn main(_argc: c_int, _argv: *const *const c_char) -> c_int {
    // `args_os` works without `lang_start`: on glibc the standard library
    // reads the arguments from an `.init_array` function.
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    hyclone_loader_spikes::run(&args)
}
