//! Server-to-client requests over a real socket (R2d): this test process is
//! the guest. It answers the request signal as the loader does
//! (`loader_requests.cpp`): a handler, running on the signalled thread,
//! opens a new connection, acknowledges, reads the request, makes a
//! servercall as the target thread, and replies. Other tests take the
//! signal only as a notice and drive the protocol by hand from another
//! thread of the process.
//!
//! Every server here has one worker slot: a requester waiting for its
//! answer must give its slot back, or the handler could never be served.

use std::{
    io::{Read, Write},
    os::unix::{ffi::OsStrExt, net::UnixStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Once,
        atomic::{AtomicI32, AtomicI64, AtomicU8, AtomicU32, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use haiku_abi::{
    B_BAD_THREAD_ID, B_BAD_VALUE, B_CLONEABLE_AREA, B_ERROR, B_NOT_ALLOWED, B_READ_AREA,
    B_TIMED_OUT, B_WRITE_AREA, haiku_area_info,
};
use hyclone_proto::{REPLY_SIZE, REQUEST_SIZE, Request, ServercallId as Call, decode_reply};
use hyclone_server_core::{RuntimeDir, SHM, Server, request_signal};

const RW: u32 = (B_READ_AREA | B_WRITE_AREA).cast_unsigned();
const SHAREABLE: u32 = RW | B_CLONEABLE_AREA.cast_unsigned();

/// The request timeout of the servers here.
const TIMEOUT: Duration = Duration::from_secs(2);

// ---------------------------------------------------------------------------
// The signal handler and what each thread asks of it.
// ---------------------------------------------------------------------------

/// What the handler does on a thread.
const IGNORE: u8 = 0;
/// Counts the signal only.
const NOTIFY: u8 = 1;
/// Answers the request as the loader does.
const ANSWER: u8 = 2;

/// The longest socket path a slot holds (`sun_path`).
const PATH_MAX: usize = 108;

/// One thread's arrangement with the handler, in static memory so the
/// handler reads it with atomics only.
struct Slot {
    tid: AtomicI32,
    mode: AtomicU8,
    signals: AtomicU32,
    /// The server's socket path, NUL-terminated.
    path: [AtomicU8; PATH_MAX],
    /// The handler's reply word.
    reply: AtomicI64,
    /// What the handler saw: the request's size, its three 8-byte words,
    /// and the status of its own servercall on the secondary connection.
    size: AtomicI64,
    words: [AtomicI64; 3],
    extra: AtomicI64,
}

impl Slot {
    const fn new() -> Self {
        Self {
            tid: AtomicI32::new(0),
            mode: AtomicU8::new(IGNORE),
            signals: AtomicU32::new(0),
            path: [const { AtomicU8::new(0) }; PATH_MAX],
            reply: AtomicI64::new(0),
            size: AtomicI64::new(0),
            words: [const { AtomicI64::new(0) }; 3],
            extra: AtomicI64::new(1),
        }
    }
}

static SLOTS: [Slot; 32] = [const { Slot::new() }; 32];

/// The slot of the current thread, held until dropped.
struct Armed(&'static Slot);

impl Armed {
    /// Arms the current thread: `mode`, answering `reply` to the server at
    /// `path`.
    fn new(path: &Path, mode: u8, reply: i64) -> Self {
        install_handler();
        let me = gettid();
        let slot = SLOTS
            .iter()
            .find(|slot| {
                slot.tid
                    .compare_exchange(0, -1, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            })
            .expect("a free slot");
        let bytes = path.as_os_str().as_bytes();
        assert!(bytes.len() < PATH_MAX);
        for (cell, byte) in slot.path.iter().zip(bytes.iter().chain([&0])) {
            cell.store(*byte, Ordering::Relaxed);
        }
        slot.mode.store(mode, Ordering::Relaxed);
        slot.signals.store(0, Ordering::Relaxed);
        slot.reply.store(reply, Ordering::Relaxed);
        slot.size.store(0, Ordering::Relaxed);
        slot.extra.store(1, Ordering::Relaxed);
        slot.tid.store(me, Ordering::Release);
        Self(slot)
    }

    fn signals(&self) -> u32 {
        self.0.signals.load(Ordering::Acquire)
    }
}

impl Drop for Armed {
    fn drop(&mut self) {
        self.0.tid.store(0, Ordering::Release);
    }
}

fn install_handler() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: a zeroed sigaction is valid; the handler only uses
        // async-signal-safe calls and atomics; SA_RESTART lets the
        // interrupted servercall's read go on, as the loader's does.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_request as *const () as usize;
            action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
            libc::sigfillset(&raw mut action.sa_mask);
            assert_eq!(
                libc::sigaction(request_signal(), &raw const action, std::ptr::null_mut()),
                0
            );
        }
    });
}

extern "C" fn on_request(_: libc::c_int, _: *mut libc::siginfo_t, _: *mut libc::c_void) {
    let me = gettid();
    let Some(slot) = SLOTS
        .iter()
        .find(|slot| slot.tid.load(Ordering::Acquire) == me)
    else {
        return;
    };
    slot.signals.fetch_add(1, Ordering::AcqRel);
    if slot.mode.load(Ordering::Acquire) == ANSWER {
        answer(slot, me);
    }
}

/// The loader's `RequestContext`, with system calls only.
fn answer(slot: &Slot, me: i32) {
    let Some(fd) = raw_connect(&slot.path) else {
        return;
    };
    let pid = i64::from(std::process::id());
    let size = raw_call(fd, Call::RequestAck, [pid, i64::from(me), 0, 0, 0, 0]);
    slot.size.store(size.unwrap_or(-1), Ordering::Release);
    let mut args = [0i64; 3];
    if size == Some(24) {
        let status = raw_call(
            fd,
            Call::RequestRead,
            [address_mut(&mut args), 0, 0, 0, 0, 0],
        );
        if status == Some(0) {
            for (cell, word) in slot.words.iter().zip(args) {
                cell.store(word, Ordering::Release);
            }
            // A servercall as the target thread, as the loader's
            // `get_area_info` of the base area.
            let [b0, b1, b2, b3, ..] = args[1].to_ne_bytes();
            let base = i64::from(i32::from_ne_bytes([b0, b1, b2, b3]));
            let mut info = [0u8; size_of::<haiku_area_info>()];
            let extra = raw_call(
                fd,
                Call::GetAreaInfo,
                [base, address_mut(&mut info), 0, 0, 0, 0],
            );
            slot.extra.store(extra.unwrap_or(-1), Ordering::Release);
        }
        let reply = slot.reply.load(Ordering::Acquire);
        let _ = raw_call(fd, Call::RequestReply, [reply, 0, 0, 0, 0, 0]);
    }
    let _ = raw_call(fd, Call::Disconnect, [0; 6]);
    // SAFETY: closes the descriptor raw_connect opened.
    unsafe { libc::close(fd) };
}

/// A new connection to the socket at `path` (NUL-terminated), with system
/// calls only.
fn raw_connect(path: &[AtomicU8; PATH_MAX]) -> Option<i32> {
    // SAFETY: a zeroed sockaddr_un is valid.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX.try_into().ok()?;
    for (to, from) in addr.sun_path.iter_mut().zip(path) {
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

/// One servercall on a raw descriptor, with system calls only.
fn raw_call(fd: i32, call: Call, args: [i64; 6]) -> Option<i64> {
    let request = Request::new(call, args).encode();
    let mut sent = 0;
    while sent < REQUEST_SIZE {
        // SAFETY: writes from the live buffer's remaining bytes.
        let n = unsafe { libc::write(fd, request[sent..].as_ptr().cast(), REQUEST_SIZE - sent) };
        if n <= 0 {
            if n < 0 && errno() == libc::EINTR {
                continue;
            }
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
            if n < 0 && errno() == libc::EINTR {
                continue;
            }
            return None;
        }
        got += usize::try_from(n).ok()?;
    }
    Some(decode_reply(reply))
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

// ---------------------------------------------------------------------------
// The server and ordinary clients.
// ---------------------------------------------------------------------------

/// A server with one worker slot and shared memory, on a fresh socket.
struct Harness {
    dir: PathBuf,
    path: PathBuf,
}

impl Harness {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hcreq-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let runtime = RuntimeDir::open(&dir.join("run")).unwrap();
        let shm = runtime.path().join(SHM);
        let listener = runtime.listen().unwrap();
        let server = Arc::new(
            Server::new(1)
                .with_shared_memory(runtime.prepare_shm().unwrap(), &shm)
                .with_request_timeout(TIMEOUT),
        );
        thread::spawn(move || server.serve(&listener));
        let path = runtime.path().join(hyclone_server_core::SOCKET);
        Self { dir, path }
    }

    fn client(&self) -> Client {
        let mut client = self.unconnected();
        assert_eq!(client.call(Call::Connect, &[pid(), tid()]), 0);
        client
    }

    fn unconnected(&self) -> Client {
        Client(UnixStream::connect(&self.path).unwrap())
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

    fn register(&mut self, name: &[u8], at: usize, protection: u32) -> i64 {
        // SAFETY: integers and a raw pointer: all zeros is a valid value.
        let mut info: haiku_area_info = unsafe { std::mem::zeroed() };
        for (to, from) in info.name.iter_mut().zip(name) {
            *to = i8::from_ne_bytes([*from]);
        }
        info.size = 0x1000;
        info.protection = protection;
        info.address = std::ptr::without_provenance_mut(at);
        let id = self.call(Call::RegisterArea, &[address(&info), 0]);
        assert!(id > 0, "register_area: {id}");
        id
    }

    /// A shared area to transfer, a base area, and the area a handler
    /// "clones" (at 0x5000_0000).
    fn areas(&mut self) -> (i64, i64, i64) {
        let shared = self.register(b"shared", 0x2000_0000, SHAREABLE);
        let mut path = [0u8; 512];
        assert_eq!(
            self.call(
                Call::ShareArea,
                &[shared, -1, 0, address_mut(&mut path), 512]
            ),
            0
        );
        let base = self.register(b"base", 0x3000_0000, RW);
        let clone = self.register(b"clone", 0x5000_0000, SHAREABLE);
        (shared, base, clone)
    }

    /// `transfer_area` of `shared` to `target`; the reply and the address
    /// written back.
    fn transfer(&mut self, (shared, base): (i64, i64), target: i64) -> (i64, u64) {
        let mut at = 0x1234u64;
        let reply = self.call(
            Call::TransferArea,
            &[shared, address_mut(&mut at), 7, base, target],
        );
        (reply, at)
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

fn address<T: ?Sized>(value: &T) -> i64 {
    i64::try_from(std::ptr::from_ref(value).cast::<u8>().expose_provenance()).unwrap()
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

/// The request's words as the handler read them: id and area, base and
/// address spec, address.
fn request_words(transferred: i64, base: i64, spec: u32, address: u64) -> [i64; 3] {
    let pack = |low: i64, high: i64| {
        let mut bytes = [0u8; 8];
        bytes[..4].copy_from_slice(&i32::try_from(low).unwrap().to_ne_bytes());
        bytes[4..].copy_from_slice(&i32::try_from(high).unwrap().to_ne_bytes());
        i64::from_ne_bytes(bytes)
    };
    [
        pack(0, transferred),
        pack(base, i64::from(spec.cast_signed())),
        address.cast_signed(),
    ]
}

// ---------------------------------------------------------------------------
// Tests.
// ---------------------------------------------------------------------------

/// The cycle at its tightest: a thread asks the server to transfer an area
/// to itself, so the server waits for the very thread blocked in the call.
/// The signal interrupts the call; the handler answers on its own
/// connection (with a servercall of its own on the way); the call goes on.
#[test]
fn a_thread_answers_a_request_while_blocked_in_the_call_that_sent_it() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let (shared, base, clone) = guest.areas();
    let armed = Armed::new(&harness.path, ANSWER, clone);

    let (reply, at) = guest.transfer((shared, base), tid());
    assert_eq!(reply, clone);
    assert_eq!(at, 0x5000_0000, "the clone's address is written back");
    assert_eq!(armed.signals(), 1);
    let slot = armed.0;
    assert_eq!(slot.size.load(Ordering::Acquire), 24);
    let words: Vec<i64> = slot
        .words
        .iter()
        .map(|w| w.load(Ordering::Acquire))
        .collect();
    assert_eq!(words, request_words(shared, base, 7, 0x1234));
    assert_eq!(slot.extra.load(Ordering::Acquire), 0, "get_area_info");
}

/// The cycle with two threads: thread A is blocked in a servercall
/// (`receive_data`, with its slot given back) when B's transfer needs A.
#[test]
fn a_thread_blocked_in_another_servercall_answers() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let (shared, base, clone) = guest.areas();

    let (tx, rx) = mpsc::channel();
    let blocked = {
        let path = harness.path.clone();
        thread::spawn(move || {
            let armed = Armed::new(&path, ANSWER, clone);
            let mut client = Client(UnixStream::connect(&path).unwrap());
            assert_eq!(client.call(Call::Connect, &[pid(), tid()]), 0);
            tx.send(tid()).unwrap();
            let mut sender = 0i32;
            let mut buffer = [0u8; 8];
            let code = client.call(
                Call::ReceiveData,
                &[address_mut(&mut sender), address_mut(&mut buffer), 8],
            );
            (code, armed.signals())
        })
    };
    let a = rx.recv().unwrap();
    // Let A enter receive_data.
    thread::sleep(Duration::from_millis(50));

    let (reply, at) = guest.transfer((shared, base), a);
    assert_eq!(reply, clone);
    assert_eq!(at, 0x5000_0000);

    // A's call is still there, and still works.
    let data = [1u8; 4];
    assert_eq!(guest.call(Call::SendData, &[a, 99, address(&data), 4]), 0);
    assert_eq!(blocked.join().unwrap(), (99, 1));
}

/// The protocol by hand: the signal reaches the target thread only; the
/// acknowledgement must claim that thread from its own process, on a fresh
/// connection; the request reads back as sent; one answer counts.
#[test]
fn the_protocol_checks_claims_and_takes_one_answer() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let (shared, base, clone) = guest.areas();

    let (tx, rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let target = {
        let path = harness.path.clone();
        thread::spawn(move || {
            let armed = Armed::new(&path, NOTIFY, 0);
            let mut client = Client(UnixStream::connect(&path).unwrap());
            assert_eq!(client.call(Call::Connect, &[pid(), tid()]), 0);
            tx.send((tid(), armed.0)).unwrap();
            // Waits in short sleeps, not in `recv`: a channel blocks in a
            // raw futex call, where ThreadSanitizer holds a signal back
            // until the thread enters a call it intercepts (a sleep is
            // one), so under it the handler would never run.
            while done_rx.try_recv().is_err() {
                thread::sleep(Duration::from_millis(5));
            }
            drop(client);
        })
    };
    let (a, slot) = rx.recv().unwrap();

    // Nothing pending yet.
    let mut early = harness.unconnected();
    assert_eq!(early.call(Call::RequestAck, &[pid(), a]), err(B_BAD_VALUE));

    let requester = {
        let path = harness.path.clone();
        thread::spawn(move || {
            let mut client = Client(UnixStream::connect(&path).unwrap());
            assert_eq!(client.call(Call::Connect, &[pid(), tid()]), 0);
            client.transfer((shared, base), a)
        })
    };
    wait_for("the signal", || slot.signals.load(Ordering::Acquire) == 1);

    // Claims: another process, a thread not this process's.
    let mut other = harness.unconnected();
    assert_eq!(other.call(Call::RequestAck, &[1, a]), err(B_NOT_ALLOWED));
    assert_eq!(
        other.call(Call::RequestAck, &[pid(), 1]),
        err(B_NOT_ALLOWED)
    );
    // An established connection cannot take another thread's request.
    assert_eq!(
        guest.call(Call::RequestAck, &[pid(), a]),
        err(B_NOT_ALLOWED)
    );
    // Reading or replying before acknowledging.
    let mut fresh = harness.unconnected();
    let mut buffer = [0i64; 3];
    assert_eq!(
        fresh.call(Call::RequestRead, &[address_mut(&mut buffer)]),
        err(B_BAD_VALUE)
    );
    assert_eq!(fresh.call(Call::RequestReply, &[clone]), err(B_BAD_VALUE));
    // A connection that is a thread's but acknowledged nothing.
    assert_eq!(
        guest.call(Call::RequestRead, &[address_mut(&mut buffer)]),
        err(B_BAD_VALUE)
    );

    // The real thing, from a thread other than A (one of A's process).
    let mut handler = harness.unconnected();
    assert_eq!(handler.call(Call::RequestAck, &[pid(), a]), 24);
    assert_eq!(
        handler.call(Call::RequestRead, &[8]),
        err(haiku_abi::B_BAD_ADDRESS)
    );
    assert_eq!(
        handler.call(Call::RequestRead, &[address_mut(&mut buffer)]),
        0
    );
    assert_eq!(buffer, request_words(shared, base, 7, 0x1234));
    assert_eq!(handler.call(Call::RequestReply, &[clone]), 0);
    assert_eq!(handler.call(Call::RequestReply, &[clone]), err(B_BAD_VALUE));
    assert_eq!(requester.join().unwrap(), (clone, 0x5000_0000));

    // Answered: nothing left to acknowledge.
    let mut late = harness.unconnected();
    assert_eq!(late.call(Call::RequestAck, &[pid(), a]), err(B_BAD_VALUE));
    // Only A was signalled.
    assert_eq!(slot.signals.load(Ordering::Acquire), 1);
    done_tx.send(()).unwrap();
    target.join().unwrap();
}

/// An answer that is an error, or names an area not of the target's team,
/// fails the transfer and writes nothing back.
#[test]
fn a_bad_answer_fails_the_transfer() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let (shared, base, _) = guest.areas();
    let armed = Armed::new(&harness.path, ANSWER, err(haiku_abi::B_NO_MEMORY));
    assert_eq!(
        guest.transfer((shared, base), tid()),
        (err(haiku_abi::B_NO_MEMORY), 0x1234)
    );
    armed.0.reply.store(999_999, Ordering::Release);
    assert_eq!(
        guest.transfer((shared, base), tid()),
        (err(B_BAD_VALUE), 0x1234)
    );
    armed.0.reply.store(i64::MAX, Ordering::Release);
    assert_eq!(
        guest.transfer((shared, base), tid()),
        (err(B_BAD_VALUE), 0x1234)
    );
}

/// A thread that never answers costs its requester the timeout, and the
/// requester's worker slot (the server's only one) is free meanwhile. A
/// late acknowledgement finds nothing.
#[test]
fn an_unanswered_request_times_out_and_gives_its_slot_back() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let (shared, base, _) = guest.areas();

    let (tx, rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let target = {
        let path = harness.path.clone();
        thread::spawn(move || {
            let armed = Armed::new(&path, IGNORE, 0);
            let mut client = Client(UnixStream::connect(&path).unwrap());
            assert_eq!(client.call(Call::Connect, &[pid(), tid()]), 0);
            tx.send(tid()).unwrap();
            done_rx.recv().unwrap();
            armed.signals()
        })
    };
    let a = rx.recv().unwrap();

    let started = Instant::now();
    let requester = {
        let path = harness.path.clone();
        thread::spawn(move || {
            let mut client = Client(UnixStream::connect(&path).unwrap());
            assert_eq!(client.call(Call::Connect, &[pid(), tid()]), 0);
            client.transfer((shared, base), a)
        })
    };
    thread::sleep(Duration::from_millis(100));
    // One slot, held by nobody while the requester waits.
    let quick = Instant::now();
    assert_eq!(guest.call(Call::GetServerPid, &[]), pid());
    assert!(quick.elapsed() < TIMEOUT / 2);

    assert_eq!(requester.join().unwrap(), (err(B_TIMED_OUT), 0x1234));
    assert!(started.elapsed() >= TIMEOUT);
    let mut late = harness.unconnected();
    assert_eq!(late.call(Call::RequestAck, &[pid(), a]), err(B_BAD_VALUE));
    done_tx.send(()).unwrap();
    assert_eq!(target.join().unwrap(), 1);
}

/// A handler whose connection ends before it answers fails the request at
/// once, not at the timeout.
#[test]
fn a_handler_that_disconnects_without_answering_fails_the_request() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let (shared, base, _) = guest.areas();
    let _armed = Armed::new(&harness.path, NOTIFY, 0);
    let me = tid();

    let started = Instant::now();
    let requester = {
        let path = harness.path.clone();
        thread::spawn(move || {
            let mut client = Client(UnixStream::connect(&path).unwrap());
            assert_eq!(client.call(Call::Connect, &[pid(), tid()]), 0);
            client.transfer((shared, base), me)
        })
    };
    let mut handler = harness.unconnected();
    wait_for("the request", || {
        handler.call(Call::RequestAck, &[pid(), me]) == 24
    });
    drop(handler);
    assert_eq!(requester.join().unwrap(), (err(B_ERROR), 0x1234));
    assert!(started.elapsed() < TIMEOUT);
}

/// The target thread's connection ends (its thread is gone) while the
/// server waits for it: the wait ends then, not at the timeout.
#[test]
fn the_end_of_the_target_thread_ends_the_wait() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let (shared, base, _) = guest.areas();

    let (tx, rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let target = {
        let path = harness.path.clone();
        thread::spawn(move || {
            let armed = Armed::new(&path, IGNORE, 0);
            let mut client = Client(UnixStream::connect(&path).unwrap());
            assert_eq!(client.call(Call::Connect, &[pid(), tid()]), 0);
            tx.send(tid()).unwrap();
            done_rx.recv().unwrap();
            drop(client);
            armed.signals()
        })
    };
    let a = rx.recv().unwrap();
    let started = Instant::now();
    let requester = {
        let path = harness.path.clone();
        thread::spawn(move || {
            let mut client = Client(UnixStream::connect(&path).unwrap());
            assert_eq!(client.call(Call::Connect, &[pid(), tid()]), 0);
            client.transfer((shared, base), a)
        })
    };
    thread::sleep(Duration::from_millis(100));
    done_tx.send(()).unwrap();
    assert_eq!(target.join().unwrap(), 1);
    assert_eq!(requester.join().unwrap(), (err(B_BAD_THREAD_ID), 0x1234));
    assert!(started.elapsed() < TIMEOUT);
}

/// A target process that dies while the server waits for it: its socket
/// closes, its team goes, and the wait ends with it.
#[test]
fn a_dead_client_ends_the_wait() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let (shared, base, _) = guest.areas();

    // Everything the child uses is prepared before the fork.
    let path: [AtomicU8; PATH_MAX] = [const { AtomicU8::new(0) }; PATH_MAX];
    for (cell, byte) in path.iter().zip(harness.path.as_os_str().as_bytes()) {
        cell.store(*byte, Ordering::Relaxed);
    }
    let mut ready = [0; 2];
    // SAFETY: pipe writes two descriptors into `ready`.
    assert_eq!(unsafe { libc::pipe(ready.as_mut_ptr()) }, 0);
    let signal = request_signal();
    // SAFETY: the child only makes system calls (async-signal-safe) on
    // memory prepared before the fork, and never returns.
    let child = unsafe { libc::fork() };
    assert!(child >= 0);
    if child == 0 {
        // SAFETY: as above; the child ignores the request signal, connects
        // as its own main thread, reports, and waits to be killed.
        unsafe {
            libc::signal(signal, libc::SIG_IGN);
            let me = libc::getpid();
            let connected = raw_connect(&path)
                .and_then(|fd| raw_call(fd, Call::Connect, [me.into(), me.into(), 0, 0, 0, 0]));
            let byte = u8::from(connected == Some(0));
            libc::write(ready[1], (&raw const byte).cast(), 1);
            loop {
                libc::pause();
            }
        }
    }
    let mut byte = 0u8;
    // SAFETY: reads one byte from the pipe into a live byte.
    let got = unsafe { libc::read(ready[0], (&raw mut byte).cast(), 1) };
    assert_eq!(got, 1);
    assert_eq!(byte, 1, "the child connected");

    let started = Instant::now();
    let requester = {
        let path = harness.path.clone();
        thread::spawn(move || {
            let mut client = Client(UnixStream::connect(&path).unwrap());
            assert_eq!(client.call(Call::Connect, &[pid(), tid()]), 0);
            client.transfer((shared, base), i64::from(child))
        })
    };
    thread::sleep(Duration::from_millis(100));
    // SAFETY: kills and reaps our own child; closes our pipe ends.
    unsafe {
        libc::kill(child, libc::SIGKILL);
        libc::waitpid(child, std::ptr::null_mut(), 0);
        libc::close(ready[0]);
        libc::close(ready[1]);
    }
    assert_eq!(requester.join().unwrap(), (err(B_BAD_THREAD_ID), 0x1234));
    assert!(started.elapsed() < TIMEOUT);
}

/// Set to `1`, the golden transcript is rewritten from this run instead of
/// compared with it.
const UPDATE: &str = "HYCLONE_UPDATE_GOLDEN";

/// The golden transcript of [`the_request_protocol_matches_its_golden_transcript`].
fn golden_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/transcripts/request_protocol.txt")
}

/// The request protocol as a handler sees it, step by step, compared with
/// a golden transcript first recorded from the Rust server, compared once
/// with the C++ server (whose only difference was the address written
/// back), and reviewed against the kernel. `HYCLONE_UPDATE_GOLDEN=1`
/// rewrites it instead; its diff is then reviewed like the first
/// recording. Ids are named: `shared`, `base` and `clone`.
#[test]
fn the_request_protocol_matches_its_golden_transcript() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let (shared, base, clone) = guest.areas();
    let armed = Armed::new(&harness.path, ANSWER, clone);

    let (reply, at) = guest.transfer((shared, base), tid());
    let name = |id: i64| match id {
        id if id == shared => "shared".to_owned(),
        id if id == base => "base".to_owned(),
        id if id == clone => "clone".to_owned(),
        id => format!("{id:#x}"),
    };
    let slot = armed.0;
    let halves: Vec<String> = slot
        .words
        .iter()
        .take(2)
        .flat_map(|w| {
            let [a, b, c, d, e, f, g, h] = w.load(Ordering::Acquire).to_ne_bytes();
            [
                i64::from(i32::from_ne_bytes([a, b, c, d])),
                i64::from(i32::from_ne_bytes([e, f, g, h])),
            ]
        })
        .collect::<Vec<i64>>()
        .chunks(2)
        .map(|pair| format!("{} {}", name(pair[0]), name(pair[1])))
        .collect();
    let steps = [
        ("transfer_area: reply", name(reply)),
        ("transfer_area: address written back", format!("{at:#x}")),
        ("handler: signals", armed.signals().to_string()),
        (
            "handler: request size",
            slot.size.load(Ordering::Acquire).to_string(),
        ),
        (
            "handler: request words",
            format!(
                "{}; address {:#x}",
                halves.join("; "),
                slot.words[2].load(Ordering::Acquire)
            ),
        ),
        (
            "handler: get_area_info as the target thread",
            format!("{:#x}", slot.extra.load(Ordering::Acquire)),
        ),
    ];
    let notes: &[(&str, &str)] = &[
        (
            "transfer_area: reply",
            "vm.cpp:_user_transfer_area returns the new area's id: here the one the\n\
             handler answered, the clone.",
        ),
        (
            "transfer_area: address written back",
            "vm.cpp:_user_transfer_area copies the new area's address back to\n\
             userAddress. C++ server: left it as the guest passed it (0x1234).",
        ),
        (
            "handler: request words",
            "No kernel counterpart (the server asks the guest to map the area):\n\
             0 and the transferred area, the base area and the address spec (7),\n\
             the address the guest passed.",
        ),
    ];
    let mut ours = String::from(
        "# The request protocol as a handler sees it, from the Rust server,\n\
         # reviewed against the kernel sources. Each step is `label => result`.\n\
         # Rewrite with HYCLONE_UPDATE_GOLDEN=1, then review the diff against the\n\
         # kernel before committing it.\n",
    );
    for (label, result) in &steps {
        for (_, note) in notes.iter().filter(|(step, _)| step == label) {
            ours.push_str("#\n");
            for line in note.lines() {
                ours.push_str(&format!("# {}\n", line.trim()));
            }
        }
        ours.push_str(&format!("{label} => {result}\n"));
    }
    for (step, _) in notes {
        assert!(
            steps.iter().any(|(label, _)| label == step),
            "a note names no step: {step}"
        );
    }
    let path = golden_path();
    if std::env::var_os(UPDATE).is_some_and(|v| v == "1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &ours).unwrap();
        return;
    }
    let golden = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "no golden transcript at {} ({e}); record one with {UPDATE}=1",
            path.display()
        )
    });
    let differences: Vec<String> = golden
        .lines()
        .zip(ours.lines())
        .filter(|(want, got)| want != got)
        .map(|(want, got)| format!("  golden {want}\n  now    {got}"))
        .collect();
    assert!(
        golden == ours,
        "the transcript differs from {}:\n{}",
        path.display(),
        if differences.is_empty() {
            "  (a step or note was added or removed)".to_owned()
        } else {
            differences.join("\n")
        }
    );
}
