//! `wait_for_objects` over a real socket (ARCHITECTURE.md §25), with this
//! test process as the guest, on servers with one worker slot: a waiting
//! call must give its slot back for the call that wakes it.

use std::{
    io::{Read, Write},
    os::{fd::AsRawFd, unix::net::UnixStream},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use haiku_abi::{B_BAD_VALUE, B_INTERRUPTED, B_RELATIVE_TIMEOUT, B_TIMED_OUT, B_WOULD_BLOCK};
use hyclone_proto::{REPLY_SIZE, Request, ServercallId as Call, decode_reply};
use hyclone_server_core::{MAX_WAIT_OBJECTS, RuntimeDir, Server};

const FD: u16 = 0;
const SEMAPHORE: u16 = 1;
const PORT: u16 = 2;
const THREAD: u16 = 3;
const READ: u16 = 0x0001;
const WRITE: u16 = 0x0002;
const ACQUIRE: u16 = 0x0001;
const INVALID: u16 = 0x1000;

/// `object_wait_info`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Info {
    object: i32,
    kind: u16,
    events: u16,
}

fn info(object: i64, kind: u16, events: u16) -> Info {
    Info {
        object: i32::try_from(object).unwrap(),
        kind,
        events,
    }
}

struct Harness {
    dir: PathBuf,
    path: PathBuf,
}

impl Harness {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hcwfo-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let runtime = RuntimeDir::open(&dir.join("run")).unwrap();
        let listener = runtime.listen().unwrap();
        let server = Arc::new(Server::new(1));
        thread::spawn(move || server.serve(&listener));
        let path = runtime.path().join(hyclone_server_core::SOCKET);
        Self { dir, path }
    }

    fn client(&self) -> Client {
        let mut client = Client(UnixStream::connect(&self.path).unwrap());
        assert_eq!(client.call(Call::Connect, &[pid(), tid()]), 0);
        client
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct Client(UnixStream);

impl Client {
    fn call(&mut self, call: Call, args: &[i64]) -> i64 {
        let mut words = [0i64; 6];
        words[..args.len()].copy_from_slice(args);
        self.0
            .write_all(&Request::new(call, words).encode())
            .unwrap();
        let mut reply = [0u8; REPLY_SIZE];
        self.0.read_exact(&mut reply).unwrap();
        decode_reply(reply)
    }

    /// `wait_for_objects` on `infos`, `B_RELATIVE_TIMEOUT` of `timeout`
    /// microseconds (none when `None`).
    fn wait(&mut self, infos: &mut [Info], timeout: Option<i64>) -> i64 {
        let (flags, timeout) = match timeout {
            Some(timeout) => (i64::from(B_RELATIVE_TIMEOUT), timeout),
            None => (0, 0),
        };
        let count = i64::try_from(infos.len()).unwrap();
        self.call(
            Call::WaitForObjects,
            &[address_mut(infos), count, flags, timeout],
        )
    }
}

fn pid() -> i64 {
    i64::from(std::process::id())
}

fn tid() -> i64 {
    // SAFETY: gettid has no preconditions.
    i64::from(unsafe { libc::gettid() })
}

fn address_mut<T: ?Sized>(value: &mut T) -> i64 {
    i64::try_from(std::ptr::from_mut(value).cast::<u8>().expose_provenance()).unwrap()
}

fn err(code: i32) -> i64 {
    i64::from(code)
}

/// What is true at once is reported at once: a port with room is
/// writable; the counts and events are written back.
#[test]
fn ready_objects_are_reported_at_once() {
    let harness = Harness::new();
    let mut client = harness.client();
    let sem = client.call(Call::CreateSem, &[0, 0, 0]);
    let port = client.call(Call::CreatePort, &[1, 0, 0]);
    let mut infos = [
        info(sem, SEMAPHORE, ACQUIRE),
        info(port, PORT, READ),
        info(port, PORT, WRITE),
    ];
    assert_eq!(client.wait(&mut infos, Some(0)), 1);
    assert_eq!(infos.map(|i| i.events), [0, 0, WRITE]);
    // Nothing ready and no time to wait: `B_WOULD_BLOCK`, entries as
    // they were.
    let mut infos = [info(sem, SEMAPHORE, ACQUIRE)];
    assert_eq!(client.wait(&mut infos, Some(0)), err(B_WOULD_BLOCK));
    assert_eq!(infos[0].events, ACQUIRE);
    assert_eq!(client.wait(&mut infos, Some(10_000)), err(B_TIMED_OUT));
}

/// A wait on one slot ends when another call releases the semaphore.
#[test]
fn a_release_ends_the_wait() {
    let harness = Harness::new();
    let mut client = harness.client();
    let sem = client.call(Call::CreateSem, &[0, 0, 0]);
    let port = client.call(Call::CreatePort, &[1, 0, 0]);
    let path = harness.path.clone();
    let (done, result) = mpsc::channel();
    thread::spawn(move || {
        let mut waiter = Client(UnixStream::connect(&path).unwrap());
        assert_eq!(waiter.call(Call::Connect, &[pid(), tid()]), 0);
        let mut infos = [info(sem, SEMAPHORE, ACQUIRE), info(port, PORT, READ)];
        let count = waiter.wait(&mut infos, None);
        done.send((count, infos)).unwrap();
    });
    thread::sleep(Duration::from_millis(50));
    assert!(result.try_recv().is_err());
    assert_eq!(client.call(Call::ReleaseSem, &[sem]), 0);
    let (count, infos) = result.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(count, 1);
    assert_eq!(infos.map(|i| i.events), [ACQUIRE, 0]);
}

/// An object that cannot be selected is `B_EVENT_INVALID` and ends the
/// call at once; so does a thread that goes while waited on.
#[test]
fn invalid_objects_and_threads_that_end() {
    let harness = Harness::new();
    let mut client = harness.client();
    let sem = client.call(Call::CreateSem, &[0, 0, 0]);
    let mut infos = [info(sem, SEMAPHORE, ACQUIRE), info(-5, PORT, READ)];
    assert_eq!(client.wait(&mut infos, None), 1);
    assert_eq!(infos.map(|i| i.events), [0, INVALID]);

    // A thread whose connection ends: the server removes it.
    let path = harness.path.clone();
    let (started, thread_id) = mpsc::channel();
    let (finish, finished) = mpsc::channel::<()>();
    let other = thread::spawn(move || {
        let mut other = Client(UnixStream::connect(&path).unwrap());
        assert_eq!(other.call(Call::Connect, &[pid(), tid()]), 0);
        started.send(tid()).unwrap();
        finished.recv().unwrap();
    });
    let other_tid = thread_id.recv().unwrap();
    let path = harness.path.clone();
    let (done, result) = mpsc::channel();
    thread::spawn(move || {
        let mut waiter = Client(UnixStream::connect(&path).unwrap());
        assert_eq!(waiter.call(Call::Connect, &[pid(), tid()]), 0);
        let mut infos = [info(other_tid, THREAD, INVALID)];
        let count = waiter.wait(&mut infos, None);
        done.send((count, infos)).unwrap();
    });
    thread::sleep(Duration::from_millis(50));
    finish.send(()).unwrap();
    other.join().unwrap();
    let (count, infos) = result.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(count, 1);
    assert_eq!(infos[0].events, INVALID);
}

/// A descriptor of the guest's and a semaphore in one wait: data written
/// to the pipe ends it.
#[test]
fn descriptors_and_server_objects_in_one_wait() {
    let harness = Harness::new();
    let mut client = harness.client();
    let sem = client.call(Call::CreateSem, &[0, 0, 0]);
    let (reader, mut writer) = UnixStream::pair().unwrap();
    let fd = i64::from(reader.as_raw_fd());
    let path = harness.path.clone();
    let (done, result) = mpsc::channel();
    thread::spawn(move || {
        let mut waiter = Client(UnixStream::connect(&path).unwrap());
        assert_eq!(waiter.call(Call::Connect, &[pid(), tid()]), 0);
        let mut infos = [info(sem, SEMAPHORE, ACQUIRE), info(fd, FD, READ)];
        let count = waiter.wait(&mut infos, Some(5_000_000));
        done.send((count, infos)).unwrap();
    });
    thread::sleep(Duration::from_millis(50));
    assert!(result.try_recv().is_err());
    writer.write_all(b"x").unwrap();
    let (count, infos) = result.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(count, 1);
    assert_eq!(infos.map(|i| i.events), [0, READ]);
    // A bad descriptor is invalid.
    let mut infos = [info(-1, FD, READ)];
    assert_eq!(client.wait(&mut infos, None), 1);
    assert_eq!(infos[0].events, INVALID);
    drop(reader);
}

/// The wait is interruptible (`B_CAN_INTERRUPT`), with descriptors or
/// without; the caller's entries stay as they were.
#[test]
fn an_interruption_ends_the_wait() {
    for with_descriptor in [false, true] {
        let harness = Harness::new();
        let mut client = harness.client();
        let sem = client.call(Call::CreateSem, &[0, 0, 0]);
        let (reader, _writer) = UnixStream::pair().unwrap();
        let fd = i64::from(reader.as_raw_fd());
        let path = harness.path.clone();
        let (done, result) = mpsc::channel();
        let (tids, waiter_tid) = mpsc::channel();
        thread::spawn(move || {
            let mut waiter = Client(UnixStream::connect(&path).unwrap());
            assert_eq!(waiter.call(Call::Connect, &[pid(), tid()]), 0);
            tids.send(tid()).unwrap();
            let mut infos = vec![info(sem, SEMAPHORE, ACQUIRE)];
            if with_descriptor {
                infos.push(info(fd, FD, READ));
            }
            // Call 2 of the connection.
            let count = waiter.wait(&mut infos, None);
            done.send((count, infos)).unwrap();
        });
        let waiter_tid = waiter_tid.recv().unwrap();
        thread::sleep(Duration::from_millis(50));
        let mut interrupter = Client(UnixStream::connect(&harness.path).unwrap());
        assert_eq!(
            interrupter.call(Call::InterruptCall, &[pid(), waiter_tid, 2, 0]),
            0
        );
        let (count, infos) = result.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(count, err(B_INTERRUPTED), "descriptor: {with_descriptor}");
        assert_eq!(infos[0].events, ACQUIRE);
        drop(reader);
    }
}

/// Counts: none waits for the timeout; a negative or too large count is
/// refused.
#[test]
fn counts_are_checked() {
    let harness = Harness::new();
    let mut client = harness.client();
    assert_eq!(client.wait(&mut [], Some(0)), err(B_WOULD_BLOCK));
    assert_eq!(client.wait(&mut [], Some(1000)), err(B_TIMED_OUT));
    let too_many = i64::try_from(MAX_WAIT_OBJECTS + 1).unwrap();
    assert_eq!(
        client.call(Call::WaitForObjects, &[0x1000, -1, 0, 0]),
        err(B_BAD_VALUE)
    );
    assert_eq!(
        client.call(Call::WaitForObjects, &[0x1000, too_many, 0, 0]),
        err(B_BAD_VALUE)
    );
}
