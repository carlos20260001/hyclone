//! hyclone-auth against real processes: this test process, a forked child, a
//! process that is not a child, and a child that has exited.

use std::{
    os::unix::net::UnixStream,
    sync::atomic::{AtomicU8, Ordering},
};

use hyclone_auth::{AttachResult, AuthError, Peer, Registry, RemotePtr};

/// A buffer at the same address in this process and in a forked child.
static CANARY: [AtomicU8; 64] = [const { AtomicU8::new(0x41) }; 64];

fn gettid() -> i32 {
    // SAFETY: gettid has no preconditions.
    unsafe { libc::gettid() }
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

    let (tx, rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let other = std::thread::spawn(move || {
        tx.send(gettid()).unwrap();
        done_rx.recv().unwrap();
    });
    let other_tid = rx.recv().unwrap();
    handle.signal_thread(other_tid, 0).unwrap();
    done_tx.send(()).unwrap();
    other.join().unwrap();
    // Joined: the thread has ended.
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
