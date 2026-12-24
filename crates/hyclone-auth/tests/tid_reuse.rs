//! A thread handle against a reused tid, in a test binary of its own.
//!
//! The test has to go around Linux's tid cycle once (`pid_max` tids, about
//! a minute for 4194304), so it is kept apart from `tests/auth.rs`, which
//! stays fast. It runs with every `cargo test` of the workspace or of
//! hyclone-auth, and alone with `cargo test -p hyclone-auth --test
//! tid_reuse`.
//!
//! A deterministic reuse (`clone3` with `set_tid` in a new pid namespace,
//! or `ns_last_pid`) is not used: rootless podman gives `set_tid` inside
//! `unshare -Ur --pid`, but only `clone3` itself can create a thread with a
//! chosen tid, and its child would start on a new stack inside Rust code,
//! which has no sound wrapper; `/proc/sys` is read-only there and a new
//! `/proc` cannot be mounted.

use std::os::fd::{AsFd, AsRawFd, BorrowedFd};

use hyclone_auth::{Registry, ThreadHandle};

mod common;
use common::{END_TIMEOUT, gettid, parked_thread, this_process};

/// `PIDFD_SIGNAL_THREAD` (pidfd_send_signal(2)).
const PIDFD_SIGNAL_THREAD: u32 = 1;

/// The `Pid:` field of a pidfd's `/proc/self/fdinfo` entry: the task's id
/// in this pid namespace, or -1 once the task has been reaped
/// (`pidfd_show_fdinfo`, fs/pidfs.c).
fn fdinfo_pid(fd: BorrowedFd<'_>) -> i32 {
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", fd.as_raw_fd())).unwrap();
    info.lines()
        .find_map(|line| line.strip_prefix("Pid:"))
        .expect("a pidfd's fdinfo has a Pid: line")
        .trim()
        .parse()
        .unwrap()
}

/// `pidfd_send_signal` straight on the handle's own descriptor, past
/// [`ThreadHandle::ended`]: what the pidfd itself reaches.
fn raw_thread_signal(thread: &ThreadHandle, signal: i32) -> std::io::Result<()> {
    // SAFETY: pidfd_send_signal takes a descriptor, open while `thread`
    // is borrowed, a signal number, a null siginfo (allowed) and flags; no
    // memory is passed.
    let result = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            thread.as_fd().as_raw_fd(),
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            PIDFD_SIGNAL_THREAD,
        )
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// A thread handle names one thread, not a tid: once its thread has ended
/// and been reaped, its pidfd names no task, and a signal through it
/// reaches nothing, even while a new thread of the same process has the
/// tid. Linux hands tids out in a cycle up to `pid_max` (`alloc_pid`,
/// `idr_alloc_cyclic`), so threads are started until one gets the old tid,
/// at most twice around the cycle.
#[test]
fn a_thread_handle_never_reaches_a_thread_that_reuses_its_tid() {
    use std::sync::{
        Arc, Barrier,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    };

    const SPAWNERS: usize = 4;
    let registry = Registry::new();
    let me = this_process(&registry).pid();
    let process = registry.handle(me).unwrap();

    // Once the cycle has wrapped, Linux starts it again at RESERVED_PIDS
    // (300), not at 1 (`alloc_pid`), so a lower tid never comes back: the
    // old thread is one with a tid at or above it. In a new pid namespace,
    // as in a container, the first tids are below it.
    const RESERVED_PIDS: i32 = 300;
    let (tid, done_tx, thread) = (0..=RESERVED_PIDS)
        .map(|_| parked_thread())
        .find(|(tid, _, _)| *tid >= RESERVED_PIDS)
        .expect("one in 301 new threads has a tid of 300 or more");
    let old = process.thread(tid).unwrap();
    old.send_signal(0).unwrap();
    raw_thread_signal(&old, 0).unwrap();
    assert_eq!(fdinfo_pid(old.as_fd()), tid, "the live thread's pidfd");
    done_tx.send(()).unwrap();
    assert!(thread.join().unwrap(), "the thread got the word to end");
    assert!(
        old.wait_ended(END_TIMEOUT).unwrap(),
        "thread {tid} not ended"
    );

    let pid_max: usize = std::fs::read_to_string("/proc/sys/kernel/pid_max")
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let bound = pid_max.saturating_mul(2);
    let started = Arc::new(AtomicUsize::new(0));
    let found = Arc::new(AtomicBool::new(false));
    let (hit_tx, hit_rx) = mpsc::channel::<()>();
    let release = Arc::new(Barrier::new(2));
    let spawners: Vec<_> = (0..SPAWNERS)
        .map(|_| {
            let (started, found) = (Arc::clone(&started), Arc::clone(&found));
            let (hit_tx, release) = (hit_tx.clone(), Arc::clone(&release));
            std::thread::spawn(move || {
                while !found.load(Ordering::SeqCst)
                    && started.fetch_add(1, Ordering::SeqCst) < bound
                {
                    let (hit_tx, release) = (hit_tx.clone(), Arc::clone(&release));
                    let found = Arc::clone(&found);
                    std::thread::spawn(move || {
                        if gettid() == tid {
                            found.store(true, Ordering::SeqCst);
                            hit_tx.send(()).unwrap();
                            // Stays alive until the main thread has checked.
                            release.wait();
                        }
                    })
                    .join()
                    .unwrap();
                }
            })
        })
        .collect();
    drop(hit_tx);
    let reused = hit_rx.recv().is_ok();
    let tries = started.load(Ordering::SeqCst);
    let mut failures: Vec<String> = Vec::new();
    if reused {
        // The tid now names a live thread of this process...
        if process.signal_thread(tid, 0).is_err() {
            failures.push("the new thread with the old tid cannot be signalled by tid".into());
        }
        // ...which the old pidfd does not name: it names the reaped thread,
        let named = fdinfo_pid(old.as_fd());
        if named != -1 {
            failures.push(format!("the old pidfd names task {named}, not -1"));
        }
        // ...and the signal through it reaches nothing, checked on the
        // descriptor itself and not only through `ended()`.
        match raw_thread_signal(&old, 0) {
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => {}
            other => failures.push(format!("pidfd_send_signal on the old pidfd: {other:?}")),
        }
        if old.send_signal(0).is_ok() {
            failures.push("the old handle signalled the thread that reuses its tid".into());
        }
        if !old.ended().unwrap() {
            failures.push("the old handle no longer says its thread ended".into());
        }
        release.wait();
    }
    for spawner in spawners {
        spawner.join().unwrap();
    }
    assert!(
        reused,
        "no thread got tid {tid} back in {tries} tries (bound {bound})"
    );
    assert!(
        failures.is_empty(),
        "tid {tid} after {tries} tries: {failures:?}"
    );
}
