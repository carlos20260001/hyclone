//! Interrupted servercalls over a real socket (ARCHITECTURE.md §25): this
//! test process is the guest. A thread blocked in a call is told, on a
//! connection of its own, that the host interrupted it (`interrupt_call`,
//! as the loader sends it after a read of the reply fails with `EINTR`),
//! and `kill_thread` signals the target, whose handler sends the
//! interruption for a kill, as the loader's `SIGKILLTHR` handler does.
//!
//! Every server here has one worker slot: an interrupted waiter must have
//! given its slot back, or the interruption itself could not be served.

use std::{
    io::{Read, Write},
    os::unix::{ffi::OsStrExt, net::UnixStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Once,
        atomic::{AtomicI32, AtomicI64, AtomicU8, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use haiku_abi::{
    B_BAD_THREAD_ID, B_BAD_VALUE, B_INTERRUPTED, B_NOT_ALLOWED, B_OK, B_RELATIVE_TIMEOUT,
    user_thread,
};
use hyclone_proto::{REPLY_SIZE, REQUEST_SIZE, Request, ServercallId as Call, decode_reply};
use hyclone_server_core::{RuntimeDir, Server, kill_signal};

// ---------------------------------------------------------------------------
// The server and its clients.
// ---------------------------------------------------------------------------

/// A server with one worker slot, on a fresh socket.
struct Harness {
    dir: PathBuf,
    path: PathBuf,
}

impl Harness {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hcintr-{}-{}",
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

    /// A connection of the calling thread: its `connect` is call 1.
    fn client(&self) -> Client {
        let mut client = Client(UnixStream::connect(&self.path).unwrap());
        assert_eq!(client.call(Call::Connect, &[pid(), tid()]), 0);
        client
    }

    /// `interrupt_call` for call `call` of thread `tid`, on a new
    /// connection.
    fn interrupt(&self, tid: i64, call: i64, kill: bool) -> i64 {
        let mut client = Client(UnixStream::connect(&self.path).unwrap());
        client.call(Call::InterruptCall, &[pid(), tid, call, i64::from(kill)])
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
}

fn gettid() -> i32 {
    // SAFETY: gettid has no preconditions.
    unsafe { libc::gettid() }
}

fn pid() -> i64 {
    i64::from(std::process::id())
}

fn tid() -> i64 {
    i64::from(gettid())
}

fn address_mut<T: ?Sized>(value: &mut T) -> i64 {
    i64::try_from(std::ptr::from_mut(value).cast::<u8>().expose_provenance()).unwrap()
}

fn err(code: i32) -> i64 {
    i64::from(code)
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting: {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

/// Runs `calls` on a new thread with its own connection; sends its tid
/// first, then the calls' result.
fn on_thread<R: Send + 'static>(
    harness: &Harness,
    calls: impl FnOnce(&mut Client) -> R + Send + 'static,
) -> (i64, mpsc::Receiver<R>) {
    let path = harness.path.clone();
    let (sender, receiver) = mpsc::channel();
    let (tids, tid_of) = mpsc::channel();
    thread::spawn(move || {
        let mut client = Client(UnixStream::connect(&path).unwrap());
        assert_eq!(client.call(Call::Connect, &[pid(), tid()]), 0);
        tids.send(tid()).unwrap();
        let _ = sender.send(calls(&mut client));
    });
    (tid_of.recv().unwrap(), receiver)
}

// ---------------------------------------------------------------------------
// Tests.
// ---------------------------------------------------------------------------

/// The interruption of a blocked `acquire_sem` (call 2 of its connection)
/// ends it with `B_INTERRUPTED` and gives its place up; on one slot, so
/// the waiter gave its slot back.
#[test]
fn an_interruption_ends_a_blocked_acquire() {
    let harness = Harness::new();
    let mut main = harness.client();
    let sem = main.call(Call::CreateSem, &[0, 0, 0]);
    assert!(sem > 0);
    let (waiter, result) = on_thread(&harness, move |client| {
        client.call(Call::AcquireSem, &[sem])
    });
    wait_for("the waiter to queue", || {
        let mut count = 0i32;
        main.call(Call::GetSemCount, &[sem, address_mut(&mut count)]);
        count == -1
    });
    assert_eq!(harness.interrupt(waiter, 2, false), err(B_OK));
    assert_eq!(
        result.recv_timeout(Duration::from_secs(5)),
        Ok(err(B_INTERRUPTED))
    );
    let mut count = -9i32;
    main.call(Call::GetSemCount, &[sem, address_mut(&mut count)]);
    assert_eq!(count, 0);
}

/// A signal handler's calls while its thread's call waits go on a
/// secondary connection (docs/rust/LOADER.md §3.1b): they run as the
/// thread's while the primary call goes on waiting, and an interruption
/// naming the secondary's level ends only the secondary's call.
#[test]
fn a_secondary_connection_serves_a_handlers_calls() {
    let harness = Harness::new();
    let mut main = harness.client();
    let sem = main.call(Call::CreateSem, &[0, 0, 0]);
    let other = main.call(Call::CreateSem, &[0, 0, 0]);
    assert!(sem > 0 && other > 0);
    let me = tid();
    // The primary connection's call 4 waits.
    let primary = thread::spawn(move || main.call(Call::AcquireSem, &[sem]));
    let connect = |level: i64| {
        let mut secondary = Client(UnixStream::connect(&harness.path).unwrap());
        let status = secondary.call(Call::ConnectSecondary, &[pid(), me, level]);
        (secondary, status)
    };
    assert_eq!(connect(0).1, err(B_BAD_VALUE));
    assert_eq!(connect(16).1, err(B_BAD_VALUE));
    let (mut secondary, status) = connect(1);
    assert_eq!(status, err(B_OK));
    // The secondary connection's calls, counted: `connect_secondary` is 1.
    let mut calls = 1i64;
    wait_for("the primary call to queue", || {
        let mut count = 0i32;
        calls += 1;
        secondary.call(Call::GetSemCount, &[sem, address_mut(&mut count)]);
        count == -1
    });
    // The next one waits; the interruption of its number at level 1 ends
    // it and leaves the primary call (of another number) waiting.
    let acquire = calls + 1;
    let blocked = thread::spawn(move || {
        let result = secondary.call(Call::AcquireSem, &[other]);
        (secondary, result)
    });
    thread::sleep(Duration::from_millis(100));
    let mut interrupter = Client(UnixStream::connect(&harness.path).unwrap());
    assert_eq!(
        interrupter.call(Call::InterruptCall, &[pid(), me, acquire, 1 << 8]),
        err(B_OK)
    );
    let (mut secondary, result) = blocked.join().unwrap();
    assert_eq!(result, err(B_INTERRUPTED));
    thread::sleep(Duration::from_millis(50));
    assert!(!primary.is_finished(), "the primary call waits on");
    assert_eq!(secondary.call(Call::ReleaseSem, &[sem]), 0);
    assert_eq!(primary.join().unwrap(), 0);
}

/// An interruption sent before its call ends the call's wait at once; a
/// late one (its call is over) leaves the next call alone.
#[test]
fn an_interruption_counts_for_its_call_only() {
    let harness = Harness::new();
    let mut client = harness.client();
    // Call 2 is create_sem; call 3 will be the acquire.
    let sem = client.call(Call::CreateSem, &[0, 0, 0]);
    assert_eq!(harness.interrupt(tid(), 3, false), err(B_OK));
    assert_eq!(client.call(Call::AcquireSem, &[sem]), err(B_INTERRUPTED));
    // Late for call 3, and call 4 does not wait.
    assert_eq!(harness.interrupt(tid(), 3, true), err(B_OK));
    assert_eq!(client.call(Call::ReleaseSem, &[sem]), 0);
    assert_eq!(client.call(Call::AcquireSem, &[sem]), 0);
}

/// `thread.cpp:_user_block_thread`: an interrupted `block_thread` returns
/// `B_INTERRUPTED` and leaves `wait_status` armed, so the unblock that
/// comes later is not lost.
#[test]
fn an_interrupted_block_stays_armed() {
    let harness = Harness::new();
    let mut client = harness.client();
    // SAFETY: integers and a pointer: all zeros is a valid value.
    let mut user: Box<user_thread> = Box::new(unsafe { std::mem::zeroed() });
    user.wait_status = 1;
    let at = address_mut(&mut *user);
    assert_eq!(client.call(Call::RegisterUserThread, &[at]), 0);
    // Call 3 is the block.
    harness.interrupt(tid(), 3, false);
    assert_eq!(client.call(Call::BlockThread, &[0, 0]), err(B_INTERRUPTED));
    // SAFETY: the server wrote the word, if at all, through this process's
    // memory while the call ran; it is not running now.
    let after = unsafe { std::ptr::read_volatile(&raw const user.wait_status) };
    assert_eq!(after, 1);
    assert_eq!(client.call(Call::UnblockThread, &[tid(), -5]), 0);
    assert_eq!(client.call(Call::BlockThread, &[0, 0]), -5);
}

/// `receive_data` is ended by a kill only (`B_KILL_CAN_INTERRUPT`).
#[test]
fn only_a_kill_ends_receive_data() {
    let harness = Harness::new();
    let (waiter, result) = on_thread(&harness, |client| {
        let mut sender = 0i32;
        let mut buffer = [0u8; 4];
        client.call(
            Call::ReceiveData,
            &[address_mut(&mut sender), address_mut(&mut buffer), 4],
        )
    });
    thread::sleep(Duration::from_millis(50));
    assert_eq!(harness.interrupt(waiter, 2, false), err(B_OK));
    assert!(result.recv_timeout(Duration::from_millis(100)).is_err());
    assert_eq!(harness.interrupt(waiter, 2, true), err(B_OK));
    assert_eq!(
        result.recv_timeout(Duration::from_secs(5)),
        Ok(err(B_INTERRUPTED))
    );
}

/// The claim is checked as `connect`'s: another process, or a thread the
/// server does not know.
#[test]
fn interruptions_are_claimed_as_connections_are() {
    let harness = Harness::new();
    let _client = harness.client();
    let mut other = Client(UnixStream::connect(&harness.path).unwrap());
    assert_eq!(
        other.call(Call::InterruptCall, &[pid() + 1, tid(), 2, 0]),
        err(B_NOT_ALLOWED)
    );
    // A thread of this process that never connected.
    let (sender, unknown) = mpsc::channel();
    let (release, park) = mpsc::channel::<()>();
    let parked = thread::spawn(move || {
        sender.send(tid()).unwrap();
        let _ = park.recv();
    });
    let unknown = unknown.recv().unwrap();
    assert_eq!(harness.interrupt(unknown, 2, false), err(B_BAD_THREAD_ID));
    release.send(()).unwrap();
    parked.join().unwrap();
}

// ---------------------------------------------------------------------------
// kill_thread: the target's handler, as the loader's SIGKILLTHR handler.
// ---------------------------------------------------------------------------

const PATH_MAX: usize = 108;

/// The thread the handler answers for, its call in progress, the socket.
static TARGET: AtomicI32 = AtomicI32::new(0);
static TARGET_CALL: AtomicI64 = AtomicI64::new(0);
static KILLS: AtomicUsize = AtomicUsize::new(0);
static SOCKET_PATH: [AtomicU8; PATH_MAX] = [const { AtomicU8::new(0) }; PATH_MAX];

fn install_kill_handler(path: &Path) {
    let bytes = path.as_os_str().as_bytes();
    assert!(bytes.len() < PATH_MAX);
    for (cell, byte) in SOCKET_PATH.iter().zip(bytes.iter().chain([&0])) {
        cell.store(*byte, Ordering::Relaxed);
    }
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: a zeroed sigaction is valid; the handler only uses
        // async-signal-safe calls and atomics; SA_RESTART lets the
        // interrupted read go on, to take the call's reply.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_kill as *const () as usize;
            action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
            libc::sigfillset(&raw mut action.sa_mask);
            assert_eq!(
                libc::sigaction(kill_signal(), &raw const action, std::ptr::null_mut()),
                0
            );
        }
    });
}

extern "C" fn on_kill(_: libc::c_int, _: *mut libc::siginfo_t, _: *mut libc::c_void) {
    let me = gettid();
    if TARGET.load(Ordering::Acquire) != me {
        return;
    }
    KILLS.fetch_add(1, Ordering::AcqRel);
    let Some(fd) = raw_connect() else {
        return;
    };
    let call = TARGET_CALL.load(Ordering::Acquire);
    let _ = raw_call(
        fd,
        Call::InterruptCall,
        [pid(), i64::from(me), call, 1, 0, 0],
    );
    // SAFETY: closes the descriptor raw_connect opened.
    unsafe { libc::close(fd) };
}

fn raw_connect() -> Option<i32> {
    // SAFETY: a zeroed sockaddr_un is valid.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX.try_into().ok()?;
    for (to, from) in addr.sun_path.iter_mut().zip(&SOCKET_PATH) {
        *to = i8::from_ne_bytes([from.load(Ordering::Relaxed)]);
    }
    // SAFETY: socket takes no memory.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return None;
    }
    let length = u32::try_from(size_of::<libc::sockaddr_un>()).ok()?;
    // SAFETY: `addr` is a valid sockaddr_un of `length` bytes.
    if unsafe { libc::connect(fd, (&raw const addr).cast(), length) } != 0 {
        // SAFETY: closes the descriptor just opened.
        unsafe { libc::close(fd) };
        return None;
    }
    Some(fd)
}

fn raw_call(fd: i32, call: Call, args: [i64; 6]) -> Option<i64> {
    let request = Request::new(call, args).encode();
    let mut sent = 0;
    while sent < REQUEST_SIZE {
        // SAFETY: writes from the live buffer's remaining bytes.
        let n = unsafe { libc::write(fd, request[sent..].as_ptr().cast(), REQUEST_SIZE - sent) };
        if n <= 0 {
            return None;
        }
        sent += usize::try_from(n).ok()?;
    }
    let mut reply = [0u8; REPLY_SIZE];
    let mut got = 0;
    while got < REPLY_SIZE {
        // SAFETY: reads into the live buffer's remaining bytes.
        let n = unsafe { libc::read(fd, reply[got..].as_mut_ptr().cast(), REPLY_SIZE - got) };
        if n <= 0 {
            return None;
        }
        got += usize::try_from(n).ok()?;
    }
    Some(decode_reply(reply))
}

/// `kill_thread` of a thread blocked in `acquire_sem`: the server signals
/// it, its handler interrupts the call for a kill, and the call ends with
/// `B_INTERRUPTED` (the loader then ends the thread). `sem.cpp`: the
/// killed waiter's place goes to the next waiters, as in
/// `sem_acquire_test1`.
#[test]
fn kill_thread_ends_the_targets_call() {
    let harness = Harness::new();
    install_kill_handler(&harness.path);
    let mut main = harness.client();
    let sem = main.call(Call::CreateSem, &[1, 0, 0]);
    let (target, result) = on_thread(&harness, move |client| {
        TARGET.store(gettid(), Ordering::Release);
        TARGET_CALL.store(2, Ordering::Release);
        let first = client.call(Call::AcquireSemEtc, &[sem, 2, 0, 0]);
        TARGET.store(0, Ordering::Release);
        first
    });
    let (next, second) = on_thread(&harness, move |client| {
        client.call(
            Call::AcquireSemEtc,
            &[sem, 1, i64::from(B_RELATIVE_TIMEOUT), 5_000_000],
        )
    });
    wait_for("both waiters to queue", || {
        let mut count = 0i32;
        main.call(Call::GetSemCount, &[sem, address_mut(&mut count)]);
        count == -2
    });
    assert_eq!(main.call(Call::KillThread, &[target]), 0);
    assert_eq!(
        result.recv_timeout(Duration::from_secs(5)),
        Ok(err(B_INTERRUPTED))
    );
    // The killed waiter for 2 held up the waiter for 1, which now has it.
    assert_eq!(second.recv_timeout(Duration::from_secs(5)), Ok(0));
    assert!(KILLS.load(Ordering::Acquire) >= 1);
    assert!(next > 0);
    // `thread_send_signal`: an id at or below 0, an unknown thread.
    assert_eq!(main.call(Call::KillThread, &[0]), err(B_BAD_VALUE));
    assert_eq!(main.call(Call::KillThread, &[1]), err(B_BAD_THREAD_ID));
}
