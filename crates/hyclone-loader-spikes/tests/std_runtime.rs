//! The three first tests of the Rust loader (docs/rust/LOADER.md §1).
//!
//! `std` spawns children with `SIGPIPE` back at its default, so each binary
//! starts as it would from a shell.

use std::{
    io::{BufRead, BufReader},
    os::unix::process::ExitStatusExt,
    process::{Command, Stdio},
};

const STD_MAIN: &str = env!("CARGO_BIN_EXE_std-main");
const NO_MAIN: &str = env!("CARGO_BIN_EXE_no-main");

fn output(program: &str, args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(program).args(args).output().expect("spawn");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Test 1 and 2: what each binary leaves in its own process.
#[test]
fn std_start_up_ignores_sigpipe_and_installs_fault_handlers() {
    let (code, out, _) = output(STD_MAIN, &["report"]);
    assert_eq!(code, Some(0));
    assert_eq!(
        out.trim(),
        "sigpipe=ignore sigsegv=handler sigbus=handler main_altstack=on \
         std_thread_altstack=on pthread_altstack=off"
    );
}

#[test]
fn without_std_start_up_nothing_is_changed() {
    let (code, out, _) = output(NO_MAIN, &["report"]);
    assert_eq!(code, Some(0));
    assert_eq!(
        out.trim(),
        "sigpipe=default sigsegv=default sigbus=default main_altstack=off \
         std_thread_altstack=off pthread_altstack=off"
    );
}

/// Test 1: an ignored `SIGPIPE` stays ignored across `exec`. A std binary
/// that execs passes its own ignore on; a `no_main` one passes on what it
/// was given (here, the ignore it inherited), as the kernel's exec does.
#[test]
fn an_ignored_sigpipe_is_inherited_across_exec() {
    let (code, out, _) = output(STD_MAIN, &["exec", NO_MAIN, "report"]);
    assert_eq!(code, Some(0));
    assert!(out.starts_with("sigpipe=ignore "), "{out}");
    let (code, out, _) = output(NO_MAIN, &["exec", NO_MAIN, "report"]);
    assert_eq!(code, Some(0));
    assert!(out.starts_with("sigpipe=default "), "{out}");
}

/// Runs `yes` exec'd from `launcher`, reads one line and closes the pipe:
/// how `yes` ended.
fn yes_after_head(launcher: &str) -> std::process::ExitStatus {
    let mut child = Command::new(launcher)
        .args(["exec", "/usr/bin/yes"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn");
    let stdout = child.stdout.take().expect("piped");
    let mut line = String::new();
    BufReader::new(stdout).read_line(&mut line).expect("read");
    assert_eq!(line, "y\n");
    // The reader is gone: `yes`'s next write raises SIGPIPE.
    child.wait().expect("wait")
}

/// Test 1, `yes | head`: under a std binary `yes` survives the closed pipe
/// and fails with a write error; under a `no_main` one it is killed by
/// `SIGPIPE`, as from a shell.
#[test]
fn yes_head_needs_the_default_sigpipe() {
    let status = yes_after_head(STD_MAIN);
    assert_eq!((status.signal(), status.code()), (None, Some(1)));
    let status = yes_after_head(NO_MAIN);
    assert_eq!(status.signal(), Some(libc::SIGPIPE));
}

/// Test 2: a guest's `SIGSEGV` handler, installed with `sigaction`, gets
/// the fault on the main thread and on a `pthread_create` thread, with
/// std's handlers installed or not.
#[test]
fn a_guest_fault_handler_replaces_std_s() {
    for program in [STD_MAIN, NO_MAIN] {
        for thread in ["main", "pthread"] {
            let (code, _, err) = output(program, &["guest-segv", thread]);
            assert_eq!(code, Some(42), "{program} {thread}: {err}");
            assert_eq!(err, "guest handler\n");
        }
    }
}
