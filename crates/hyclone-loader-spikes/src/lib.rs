//! Two small programs and what they report, for docs/rust/LOADER.md §1
//! (the three first tests of docs/goals/specs/R3-loader.md).
//!
//! `std-main` is an ordinary Rust binary (`fn main`, so the standard
//! library's runtime start-up runs). `no-main` is `#![no_main]` with a C
//! `main`, as the loader is: the standard library is linked and usable,
//! but its start-up code (`std::rt::lang_start`) never runs. Both run the
//! same [`run`] on their arguments:
//!
//! - `report`: the dispositions of `SIGPIPE`, `SIGSEGV` and `SIGBUS`, and
//!   whether the main thread, a `std::thread` and a plain `pthread_create`
//!   thread (as guest threads are) have an alternate signal stack.
//! - `exec <program> [args]`: replaces the process with `program`, as the
//!   loader execs host programs and itself.
//! - `guest-segv main|pthread`: installs a `SIGSEGV` handler as a guest
//!   would (through `sigaction`), then faults on a `PROT_NONE` page on the
//!   main thread or on a `pthread_create` thread. The handler writes
//!   `guest handler` and exits with 42.

mod sys;

use std::ffi::{CString, OsString};

/// What `report` prints for a signal's disposition.
fn disposition(signal: i32) -> &'static str {
    match sys::disposition(signal) {
        sys::Disposition::Default => "default",
        sys::Disposition::Ignore => "ignore",
        sys::Disposition::Handler => "handler",
    }
}

fn on(flag: bool) -> &'static str {
    if flag { "on" } else { "off" }
}

/// Runs the mode named by `args` (without the program name) and returns the
/// exit status.
#[must_use]
pub fn run(args: &[OsString]) -> i32 {
    let mode = args.first().and_then(|a| a.to_str()).unwrap_or("");
    match mode {
        "report" => {
            let std_thread = std::thread::spawn(sys::has_altstack)
                .join()
                .unwrap_or(false);
            println!(
                "sigpipe={} sigsegv={} sigbus={} main_altstack={} std_thread_altstack={} pthread_altstack={}",
                disposition(libc::SIGPIPE),
                disposition(libc::SIGSEGV),
                disposition(libc::SIGBUS),
                on(sys::has_altstack()),
                on(std_thread),
                on(sys::pthread_has_altstack()),
            );
            0
        }
        "exec" => {
            let Some(program) = args.get(1) else {
                return 2;
            };
            let mut argv = Vec::new();
            for arg in args.get(1..).unwrap_or_default() {
                match CString::new(arg.as_encoded_bytes()) {
                    Ok(arg) => argv.push(arg),
                    Err(_) => return 2,
                }
            }
            let Ok(path) = CString::new(program.as_encoded_bytes()) else {
                return 2;
            };
            sys::execv(&path, &argv);
            eprintln!("exec failed");
            127
        }
        "guest-segv" => {
            sys::install_guest_segv_handler();
            match args.get(1).and_then(|a| a.to_str()) {
                Some("main") => sys::fault(),
                Some("pthread") => sys::fault_on_pthread(),
                _ => return 2,
            }
            // Not reached: the handler exits.
            1
        }
        _ => 2,
    }
}
