//! hyclone-auth against real processes: this test process, a forked child, a
//! process that is not a child, and a child that has exited.

use std::{
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    sync::atomic::{AtomicU8, Ordering},
    time::{Duration, Instant},
};

use hyclone_auth::{AttachResult, AuthError, Peer, Registry, RemotePtr};

/// A buffer at the same address in this process and in a forked child.
static CANARY: [AtomicU8; 64] = [const { AtomicU8::new(0x41) }; 64];

fn gettid() -> i32 {
    // SAFETY: gettid has no preconditions.
    unsafe { libc::gettid() }
}

/// How long a test waits for a thread's pidfd event before it fails.
const END_TIMEOUT: Duration = Duration::from_secs(10);

/// A thread pidfd (`PIDFD_THREAD`, Linux 6.9) for `tid`, taken while the
/// thread is alive. The test's own way to see a thread end, independent of
/// the code under test.
fn thread_pidfd(tid: i32) -> OwnedFd {
    // `PIDFD_THREAD` is `O_EXCL` (pidfd_open(2)).
    let flags = libc::O_EXCL.cast_unsigned();
    // SAFETY: pidfd_open takes a thread id and flags and returns a new
    // descriptor or -1; no memory is passed.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, tid, flags) };
    assert!(
        fd >= 0,
        "pidfd_open({tid}): {}",
        std::io::Error::last_os_error()
    );
    // SAFETY: `fd` is a new descriptor that nothing else owns.
    unsafe { OwnedFd::from_raw_fd(i32::try_from(fd).unwrap()) }
}

/// Waits, up to `timeout`, for a thread pidfd to become readable: the
/// thread has exited (pidfd_open(2): "With PIDFD_THREAD, the file
/// descriptor becomes readable when the task exits"). Returns whether it
/// did.
fn wait_readable(fd: &OwnedFd, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let millis = i32::try_from(left.as_millis()).unwrap_or(i32::MAX);
        let mut poll = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll reads and writes one pollfd, which lives on the
        // stack for the call.
        let ready = unsafe { libc::poll(&raw mut poll, 1, millis) };
        if ready > 0 {
            return poll.revents & (libc::POLLIN | libc::POLLHUP) != 0;
        }
        if ready == 0 {
            return false;
        }
        let error = std::io::Error::last_os_error();
        assert_eq!(error.raw_os_error(), Some(libc::EINTR), "poll: {error}");
    }
}

/// Starts a thread that reports its tid and then waits for a word to end.
fn parked_thread() -> (
    i32,
    std::sync::mpsc::Sender<()>,
    std::thread::JoinHandle<()>,
) {
    let (tx, rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let thread = std::thread::spawn(move || {
        tx.send(gettid()).unwrap();
        // An error means the sender is gone: end as well.
        let _ = done_rx.recv();
    });
    (rx.recv().unwrap(), done_tx, thread)
}

fn pipe() -> (i32, i32) {
    let mut fds = [0; 2];
    // SAFETY: pipe writes two descriptors into `fds`.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    (fds[0], fds[1])
}

/// A forked child that waits for one byte, then sends back its canary and
/// exits. Between fork and exit it only uses async-signal-safe calls.
struct Child {
    pid: i32,
    to_child: i32,
    from_child: i32,
}

impl Child {
    fn fork() -> Self {
        let (down_read, down_write) = pipe();
        let (up_read, up_write) = pipe();
        // SAFETY: the child only calls read, write and _exit (async-signal-
        // safe) and touches atomics in static memory.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            let mut go = 0u8;
            let mut copy = [0u8; 64];
            // SAFETY: valid descriptors and buffers of the given sizes.
            unsafe {
                libc::read(down_read, (&raw mut go).cast(), 1);
                for (byte, cell) in copy.iter_mut().zip(&CANARY) {
                    *byte = cell.load(Ordering::SeqCst);
                }
                libc::write(up_write, copy.as_ptr().cast(), copy.len());
                libc::_exit(0);
            }
        }
        // SAFETY: closing the child's ends in the parent.
        unsafe {
            libc::close(down_read);
            libc::close(up_write);
        }
        Self {
            pid,
            to_child: down_write,
            from_child: up_read,
        }
    }

    /// Lets the child report its canary and exit; reaps it.
    fn finish(self) -> [u8; 64] {
        let go = 1u8;
        let mut copy = [0u8; 64];
        let mut status = 0;
        // SAFETY: valid descriptors and buffers; waitpid on our own child.
        unsafe {
            libc::write(self.to_child, (&raw const go).cast(), 1);
            let got = libc::read(self.from_child, copy.as_mut_ptr().cast(), copy.len());
            assert_eq!(got, 64);
            libc::waitpid(self.pid, &raw mut status, 0);
            libc::close(self.to_child);
            libc::close(self.from_child);
        }
        copy
    }
}

/// This process, authenticated as a peer through a socket pair, as the
/// server authenticates a client.
fn this_process(registry: &Registry) -> Peer {
    let (a, _b) = UnixStream::pair().unwrap();
    let peer = Peer::of(&a).unwrap();
    registry.attach(&peer).unwrap();
    peer
}

#[test]
fn peer_credentials_come_from_the_kernel() {
    let (a, _b) = UnixStream::pair().unwrap();
    let peer = Peer::of(&a).unwrap();
    assert_eq!(peer.pid(), i32::try_from(std::process::id()).unwrap());
    // SAFETY: getuid has no preconditions.
    assert_eq!(peer.uid(), unsafe { libc::getuid() });
    assert!(peer.pidfd().is_alive());
    assert!(peer.owns_thread(gettid()));

    let child = Child::fork();
    assert!(!peer.owns_thread(child.pid), "another process's thread");
    assert!(!peer.owns_thread(0));
    assert!(!peer.owns_thread(-1));
    child.finish();
}

#[test]
fn only_attached_processes_get_handles() {
    let registry = Registry::new();
    let pid = i32::try_from(std::process::id()).unwrap();
    assert!(matches!(
        registry.handle(pid),
        Err(AuthError::NotAuthenticated(_))
    ));

    let (a, _b) = UnixStream::pair().unwrap();
    let peer = Peer::of(&a).unwrap();
    assert_eq!(registry.attach(&peer).unwrap(), AttachResult::New);
    assert_eq!(registry.attach(&peer).unwrap(), AttachResult::Same);
    assert_eq!(registry.handle(pid).unwrap().pid(), pid);

    let ids = registry.ids(pid).unwrap();
    // SAFETY: getuid/geteuid have no preconditions.
    assert_eq!((ids.uid, ids.euid), unsafe {
        (libc::getuid(), libc::geteuid())
    });

    registry.detach(pid);
    assert!(registry.handle(pid).is_err());
}

#[test]
fn a_child_is_accepted_only_if_it_is_one() {
    let registry = Registry::new();
    let me = this_process(&registry).pid();

    let child = Child::fork();
    // Not our child: our own parent.
    // SAFETY: getppid has no preconditions.
    let parent = unsafe { libc::getppid() };
    assert!(registry.attach_child(parent, me).is_err());
    // A real child, but the claimed parent is not authenticated.
    assert!(matches!(
        registry.attach_child(child.pid, 1),
        Err(AuthError::NotAuthenticated(1))
    ));
    // A real child of an authenticated parent.
    assert_eq!(
        registry.attach_child(child.pid, me).unwrap(),
        AttachResult::New
    );
    assert!(registry.handle(child.pid).is_ok());
    child.finish();
}

#[test]
fn remote_memory_goes_through_the_handle() {
    let registry = Registry::new();
    let me = this_process(&registry).pid();
    let child = Child::fork();
    registry.attach_child(child.pid, me).unwrap();
    let handle = registry.handle(child.pid).unwrap();

    let canary = RemotePtr::<[u8; 64]>::new(CANARY.as_ptr().addr());
    assert_eq!(handle.read(canary).unwrap(), [0x41; 64]);
    handle.write(canary, &[0x5a; 64]).unwrap();
    assert_eq!(handle.read(canary).unwrap(), [0x5a; 64]);

    // The child sees the write; this process's own copy is untouched.
    assert_eq!(child.finish(), [0x5a; 64]);
    assert!(CANARY.iter().all(|c| c.load(Ordering::SeqCst) == 0x41));
}

#[test]
fn a_dead_process_is_refused() {
    let registry = Registry::new();
    let me = this_process(&registry).pid();
    let child = Child::fork();
    let pid = child.pid;
    registry.attach_child(pid, me).unwrap();
    let handle = registry.handle(pid).unwrap();
    child.finish();

    assert!(!handle.is_alive());
    let canary = RemotePtr::<[u8; 64]>::new(CANARY.as_ptr().addr());
    assert!(matches!(
        handle.write(canary, &[0; 64]),
        Err(AuthError::NotAuthenticated(_))
    ));
    assert!(matches!(
        registry.handle(pid),
        Err(AuthError::NotAuthenticated(_))
    ));
}

#[test]
fn unreadable_addresses_are_errors() {
    let registry = Registry::new();
    let me = this_process(&registry).pid();
    let handle = registry.handle(me).unwrap();
    assert!(handle.read(RemotePtr::<u64>::new(8)).is_err());
}

#[test]
fn a_sweep_forgets_the_dead_and_keeps_the_living() {
    let registry = Registry::new();
    let me = this_process(&registry).pid();
    // Children held as a fork would hold them, then gone without detaching.
    let mut dead: Vec<i32> = (0..64)
        .map(|_| {
            let child = Child::fork();
            let pid = child.pid;
            registry.attach_child(pid, me).unwrap();
            child.finish();
            pid
        })
        .collect();
    assert_eq!(registry.len(), 65);

    let mut swept = registry.sweep();
    swept.sort_unstable();
    dead.sort_unstable();
    assert_eq!(swept, dead);
    assert_eq!(registry.len(), 1);
    assert!(registry.handle(me).is_ok());
    // Below the next sweep's size, nothing is looked at.
    assert!(registry.sweep().is_empty());
}

/// A thread signal reaches only the process's own live threads: this
/// thread, or another thread of this process, but not another process's
/// thread, nor a thread that has ended.
#[test]
fn thread_signals_go_only_to_the_processs_own_threads() {
    let registry = Registry::new();
    let me = this_process(&registry).pid();
    let handle = registry.handle(me).unwrap();
    // Signal 0 only checks.
    handle.signal_thread(gettid(), 0).unwrap();

    let (other_tid, done_tx, other) = parked_thread();
    let other_pidfd = thread_pidfd(other_tid);
    handle.signal_thread(other_tid, 0).unwrap();
    done_tx.send(()).unwrap();
    other.join().unwrap();
    // The thread has ended once its pidfd is readable. `join` returns
    // earlier, when the thread clears its tid on the way out, and the
    // thread can still be signalled then: this test used to signal right
    // after `join` and failed about once in ten runs
    // (docs/rust/architecture-thread-end-fix.md).
    assert!(wait_readable(&other_pidfd, END_TIMEOUT));
    assert!(handle.signal_thread(other_tid, 0).is_err());

    let child = Child::fork();
    assert!(matches!(
        handle.signal_thread(child.pid, 0),
        Err(AuthError::Refused(_))
    ));
    child.finish();
    assert!(handle.signal_thread(0, 0).is_err());
    assert!(handle.signal_thread(-1, 0).is_err());
}

/// Once a thread's pidfd is readable, the thread has ended, and both the
/// claim check and the thread signal refuse it, every time. 2000 rounds:
/// the window between a thread's `join` and its end is short.
#[test]
fn an_ended_thread_is_refused_every_time() {
    const ROUNDS: usize = 2000;
    let registry = Registry::new();
    let peer = this_process(&registry);
    let handle = registry.handle(peer.pid()).unwrap();
    let mut signalled = Vec::new();
    let mut owned = Vec::new();
    for round in 0..ROUNDS {
        let (tid, done_tx, thread) = parked_thread();
        let pidfd = thread_pidfd(tid);
        done_tx.send(()).unwrap();
        thread.join().unwrap();
        assert!(
            wait_readable(&pidfd, END_TIMEOUT),
            "round {round}: thread {tid} not ended after {END_TIMEOUT:?}"
        );
        if handle.signal_thread(tid, 0).is_ok() {
            signalled.push(round);
        }
        if peer.owns_thread(tid) {
            owned.push(round);
        }
    }
    assert!(
        signalled.is_empty() && owned.is_empty(),
        "of {ROUNDS} ended threads, signalled in rounds {signalled:?}, \
         claimed in rounds {owned:?}"
    );
}

/// A thread handle names one thread, not a tid: once its thread has ended,
/// it signals nothing, even when a new thread of the same process has
/// taken the tid. Linux hands tids out in a cycle up to `pid_max`
/// (`alloc_pid`, `idr_alloc_cyclic`), so threads are started until one
/// gets the old tid, at most twice around the cycle (over a minute
/// per cycle of 4194304 tids here).
#[test]
fn a_thread_handle_never_reaches_a_thread_that_reuses_its_tid() {
    use std::sync::{
        Arc, Barrier,
        atomic::{AtomicBool, AtomicUsize},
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
    done_tx.send(()).unwrap();
    thread.join().unwrap();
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
    let mut failures = Vec::new();
    if reused {
        // The tid now names a live thread of this process...
        if process.signal_thread(tid, 0).is_err() {
            failures.push("the new thread with the old tid cannot be signalled by tid");
        }
        // ...which the old handle must not reach.
        if old.send_signal(0).is_ok() {
            failures.push("the old handle signalled the thread that reuses its tid");
        }
        if !old.ended().unwrap() {
            failures.push("the old handle no longer says its thread ended");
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

/// A thread handle opens only on a live thread of its own process, signals
/// that thread while it lives, and refuses everything once it has ended.
#[test]
fn thread_handles_open_only_on_live_threads_of_the_process() {
    let registry = Registry::new();
    let peer = this_process(&registry);
    let process = registry.handle(peer.pid()).unwrap();

    for tid in [0, -1, i32::MIN] {
        assert!(
            matches!(process.thread(tid), Err(AuthError::Refused(_))),
            "tid {tid}"
        );
        assert!(
            matches!(peer.thread(tid), Err(AuthError::Refused(_))),
            "tid {tid}"
        );
    }

    // Another process's (main) thread.
    let child = Child::fork();
    assert!(matches!(
        process.thread(child.pid),
        Err(AuthError::Refused(_))
    ));
    assert!(matches!(peer.thread(child.pid), Err(AuthError::Refused(_))));
    child.finish();

    // This thread, and another live thread, then that thread once ended.
    let me = peer.thread(gettid()).unwrap();
    assert_eq!((me.tid(), me.pid()), (gettid(), peer.pid()));
    me.send_signal(0).unwrap();
    assert!(!me.ended().unwrap());

    let (tid, done_tx, thread) = parked_thread();
    let other = process.thread(tid).unwrap();
    other.send_signal(0).unwrap();
    assert!(!other.ended().unwrap());
    assert!(!other.wait_ended(Duration::from_millis(1)).unwrap());
    done_tx.send(()).unwrap();
    thread.join().unwrap();
    assert!(other.wait_ended(END_TIMEOUT).unwrap());
    assert!(other.ended().unwrap());
    assert!(matches!(other.send_signal(0), Err(AuthError::Refused(_))));
    // Its tid, if it is still around, cannot be opened again.
    assert!(process.thread(tid).is_err());
    assert!(peer.thread(tid).is_err());
}
