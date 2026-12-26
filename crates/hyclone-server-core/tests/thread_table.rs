//! The server's thread table against threads that have ended, over a real
//! socket: this test process is the guest (docs/rust/
//! architecture-thread-end-fix.md, M3).
//!
//! A thread connects, its connection is kept open by another thread (so
//! the server has not seen its exit), and it ends. Once its thread pidfd
//! is readable (the event that defines "ended"), the server must treat it
//! as the kernel treats a thread that has left its thread hash: every
//! call on its id answers as for an unknown thread, `kill_thread` with
//! `B_BAD_THREAD_ID` (`signal.cpp:send_signal_to_thread_id`), and no
//! signal reaches a later thread that got its tid.
//!
//! The reuse test goes around Linux's tid cycle once (about a minute for a
//! `pid_max` of 4194304), as `hyclone-auth`'s `tests/tid_reuse.rs` does,
//! so it has a test binary of its own.

use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, Once, PoisonError,
        atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use haiku_abi::{
    B_BAD_THREAD_ID, B_BAD_VALUE, B_CLONEABLE_AREA, B_READ_AREA, B_WRITE_AREA, haiku_area_info,
    haiku_team_info,
};
use hyclone_auth::{Peer, ThreadHandle};
use hyclone_proto::{REPLY_SIZE, Request, ServercallId as Call, decode_reply};
use hyclone_server_core::{RuntimeDir, SHM, Server, kill_signal, request_signal};

const RW: u32 = (B_READ_AREA | B_WRITE_AREA).cast_unsigned();
const SHAREABLE: u32 = RW | B_CLONEABLE_AREA.cast_unsigned();

/// The request timeout of the servers here.
const TIMEOUT: Duration = Duration::from_secs(2);

/// The longest a thread may take to end once told to: a bound on the wait
/// for its pidfd's event, not a pause.
const END_TIMEOUT: Duration = Duration::from_secs(10);

/// An id no thread has.
const UNKNOWN: i64 = 0x7fff_fff0;

/// The tests here run one at a time: they are threads of one team (this
/// process), and one counts the team's threads.
fn serial() -> MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------------------
// The signals a thread that reuses a tid gets.
// ---------------------------------------------------------------------------

/// The thread whose signals are counted (0: none).
static WATCHED: AtomicI32 = AtomicI32::new(0);
static KILLS: AtomicU32 = AtomicU32::new(0);
static REQUESTS: AtomicU32 = AtomicU32::new(0);

extern "C" fn on_signal(signal: libc::c_int) {
    // SAFETY: gettid is a system call with no preconditions, safe in a
    // signal handler; the rest are atomics.
    if unsafe { libc::gettid() } != WATCHED.load(Ordering::Acquire) {
        return;
    }
    if signal == kill_signal() {
        KILLS.fetch_add(1, Ordering::AcqRel);
    } else if signal == request_signal() {
        REQUESTS.fetch_add(1, Ordering::AcqRel);
    }
}

/// Catches the kill and request signals, which would otherwise end the
/// process, and counts them on the watched thread.
fn install_handler() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        for signal in [kill_signal(), request_signal()] {
            // SAFETY: a zeroed sigaction is a valid value to fill in.
            let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
            action.sa_sigaction = on_signal as *const () as usize;
            action.sa_flags = libc::SA_RESTART;
            // SAFETY: the handler only makes a system call and touches
            // atomics; the action lives for the call.
            let installed =
                unsafe { libc::sigaction(signal, &raw const action, std::ptr::null_mut()) };
            assert_eq!(installed, 0);
        }
    });
}

// ---------------------------------------------------------------------------
// The server and its clients.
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
            "hctable-{}-{}",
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
        Client::connect(&self.path)
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct Client(UnixStream);

impl Client {
    /// A connection of the calling thread.
    fn connect(path: &PathBuf) -> Self {
        let mut client = Self(UnixStream::connect(path).unwrap());
        assert_eq!(client.call(Call::Connect, &[pid(), tid()]), 0);
        client
    }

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

    /// A shared area to transfer, and a base area.
    fn areas(&mut self) -> (i64, i64) {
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
        (shared, base)
    }

    /// `transfer_area` of `shared` to `target`: a request to that thread.
    fn transfer(&mut self, (shared, base): (i64, i64), target: i64) -> i64 {
        let mut at = 0x1234u64;
        self.call(
            Call::TransferArea,
            &[shared, address_mut(&mut at), 7, base, target],
        )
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

/// This process, as the kernel names the peer of a socket it holds both
/// ends of.
fn this_process() -> Peer {
    let (one, _other) = UnixStream::pair().unwrap();
    Peer::of(&one).unwrap()
}

/// A thread of this process with a tid of at least `at_least` that
/// connected and then ended, its connection still open here (so the
/// server has not seen the exit): its tid, its connection, and the handle
/// on it, taken while it lived, whose pidfd is readable now.
fn ended_thread(harness: &Harness, me: &Peer, at_least: i32) -> (i32, Client, ThreadHandle) {
    // In a new pid namespace, as in a container, the first tids are low;
    // one in 301 new threads has a tid of 300 or more.
    for _ in 0..=300 {
        let (tid_tx, tid_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel::<bool>();
        let path = harness.path.clone();
        let thread = thread::spawn(move || {
            tid_tx.send(gettid()).unwrap();
            go_rx
                .recv()
                .unwrap()
                .then(|| Client(UnixStream::connect(&path).unwrap()))
                .map(|mut client| (client.call(Call::Connect, &[pid(), tid()]), client))
        });
        let tid = tid_rx.recv().unwrap();
        if tid < at_least {
            go_tx.send(false).unwrap();
            thread.join().unwrap();
            continue;
        }
        // Taken while the thread waits for the word to go on.
        let handle = me.thread(tid).unwrap();
        go_tx.send(true).unwrap();
        let (connected, client) = thread.join().unwrap().expect("told to connect");
        assert_eq!(connected, 0, "thread {tid} connects");
        assert!(
            handle.wait_ended(END_TIMEOUT).unwrap(),
            "thread {tid} not ended"
        );
        return (tid, client, handle);
    }
    panic!("no thread with a tid of {at_least} or more in 301");
}

// ---------------------------------------------------------------------------
// Tests.
// ---------------------------------------------------------------------------

/// What each call on thread `thread` answers.
fn answers(guest: &mut Client, areas: (i64, i64), thread: i64) -> Vec<(&'static str, i64)> {
    let mut info = [0u8; 1024];
    let name = *b"renamed";
    let data = [1u8; 4];
    vec![
        ("kill_thread", guest.call(Call::KillThread, &[thread])),
        (
            "get_thread_info",
            guest.call(Call::GetThreadInfo, &[thread, address_mut(&mut info)]),
        ),
        (
            "set_thread_priority",
            guest.call(Call::SetThreadPriority, &[thread, 10]),
        ),
        (
            "rename_thread",
            guest.call(Call::RenameThread, &[thread, address(&name), 7]),
        ),
        ("suspend_thread", guest.call(Call::SuspendThread, &[thread])),
        ("resume_thread", guest.call(Call::ResumeThread, &[thread])),
        (
            "unblock_thread",
            guest.call(Call::UnblockThread, &[thread, 0]),
        ),
        (
            "send_data",
            guest.call(Call::SendData, &[thread, 7, address(&data), 4]),
        ),
        ("transfer_area", guest.transfer(areas, thread)),
    ]
}

/// A thread that has ended, though the server has not seen its exit, is
/// gone from the thread table as from the kernel's thread hash
/// (`thread.cpp:thread_exit` makes it invisible to `Thread::Get` before
/// it wakes the threads waiting for it): every call on its id answers as
/// for an id no thread has, and `kill_thread` with `B_BAD_THREAD_ID`
/// (`signal.cpp:send_signal_to_thread_id`).
#[test]
fn an_ended_thread_answers_as_an_unknown_one() {
    let _serial = serial();
    install_handler();
    let harness = Harness::new();
    let mut guest = harness.client();
    let areas = guest.areas();
    let me = this_process();
    let (ended, _connection, _handle) = ended_thread(&harness, &me, 1);

    let of_ended = answers(&mut guest, areas, i64::from(ended));
    let of_unknown = answers(&mut guest, areas, UNKNOWN);
    assert_eq!(of_ended, of_unknown, "thread {ended} against an unknown id");
    assert_eq!(
        of_ended.first(),
        Some(&("kill_thread", err(B_BAD_THREAD_ID)))
    );
    // thread.cpp:thread_send_signal: Thread::Get fails, B_BAD_THREAD_ID.
    for call in ["suspend_thread", "resume_thread"] {
        assert!(
            of_ended.contains(&(call, err(B_BAD_THREAD_ID))),
            "{call} of thread {ended}"
        );
    }
}

/// A thread that is told to report the signals it got so far, as the
/// thread [`reuse`] finds is, watched from the start. Its reports come
/// after every signal sent before the command was handled.
fn watched(connect: Option<PathBuf>) -> (i32, mpsc::Sender<Command>, thread::JoinHandle<()>) {
    let (tid_tx, tid_rx) = mpsc::channel();
    let (commands_tx, commands) = mpsc::channel();
    let handle = thread::spawn(move || {
        WATCHED.store(gettid(), Ordering::Release);
        let connection = connect.map(|path| {
            let mut client = Client(UnixStream::connect(&path).unwrap());
            assert_eq!(client.call(Call::Connect, &[pid(), tid()]), 0);
            client
        });
        tid_tx.send(gettid()).unwrap();
        for command in commands {
            if let Command::Report(to) = command {
                to.send((
                    KILLS.load(Ordering::Acquire),
                    REQUESTS.load(Ordering::Acquire),
                ))
                .unwrap();
            }
        }
        WATCHED.store(0, Ordering::Release);
        drop(connection);
    });
    (tid_rx.recv().unwrap(), commands_tx, handle)
}

/// `suspend_thread` and `resume_thread` (thread.cpp:thread_send_signal)
/// reach a thread the server's table has, through the handle its record
/// keeps, and nothing else: a thread of this process that never
/// connected (as the server's own threads are, here and in a real
/// server) and a process that is no guest are `B_BAD_THREAD_ID`
/// (`Thread::Get` fails), and never signalled.
#[test]
fn suspension_reaches_only_guest_threads() {
    let _serial = serial();
    install_handler();
    KILLS.store(0, Ordering::Release);
    REQUESTS.store(0, Ordering::Release);
    let harness = Harness::new();
    let mut guest = harness.client();

    // A host process that is no guest. The request signal would end it;
    // its end by SIGRTMAX, sent last, shows no request signal came first
    // (the lower real-time signal would be delivered first).
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let child_pid = i64::from(child.id());
    assert_eq!(
        guest.call(Call::SuspendThread, &[child_pid]),
        err(B_BAD_THREAD_ID)
    );
    assert_eq!(
        guest.call(Call::ResumeThread, &[child_pid]),
        err(B_BAD_THREAD_ID)
    );
    assert_eq!(
        // SAFETY: kill of the child's pid, which is not reaped yet.
        unsafe { libc::kill(i32::try_from(child_pid).unwrap(), libc::SIGRTMAX()) },
        0
    );
    let status = child.wait().unwrap();
    assert_eq!(
        std::os::unix::process::ExitStatusExt::signal(&status),
        Some(libc::SIGRTMAX())
    );

    // A thread of this process that is not a guest thread.
    let (stranger, commands, handle) = watched(None);
    assert_eq!(
        guest.call(Call::SuspendThread, &[i64::from(stranger)]),
        err(B_BAD_THREAD_ID)
    );
    assert_eq!(
        guest.call(Call::ResumeThread, &[i64::from(stranger)]),
        err(B_BAD_THREAD_ID)
    );
    assert_eq!(report(&commands), (0, 0), "thread {stranger}");
    drop(commands);
    handle.join().unwrap();

    // A guest thread: one stop, then one continue, through its handle.
    let (member, commands, handle) = watched(Some(harness.path.clone()));
    assert_eq!(guest.call(Call::SuspendThread, &[i64::from(member)]), 0);
    assert_eq!(report(&commands), (0, 1), "thread {member}, suspended");
    assert_eq!(guest.call(Call::ResumeThread, &[i64::from(member)]), 0);
    assert_eq!(report(&commands), (0, 2), "thread {member}, resumed");
    // A resume with no stop outstanding sends nothing.
    assert_eq!(guest.call(Call::ResumeThread, &[i64::from(member)]), 0);
    assert_eq!(report(&commands), (0, 2), "thread {member}, resumed again");
    drop(commands);
    handle.join().unwrap();
    // The other tests count from 0.
    KILLS.store(0, Ordering::Release);
    REQUESTS.store(0, Ordering::Release);
}

/// What the thread that reuses a tid is told to do.
enum Command {
    /// Report its kill and request signals so far, once every signal sent
    /// before has been handled.
    Report(mpsc::Sender<(u32, u32)>),
    /// Connect to the server at the path, and report the reply.
    Connect(PathBuf, mpsc::Sender<i64>),
}

/// Starts threads until one gets tid `wanted`, at most twice around the tid cycle
/// (`pid_max`), and returns its commands' sender. Once the cycle has
/// wrapped, Linux starts it again at 300 (`alloc_pid`, `RESERVED_PIDS`),
/// so `wanted` must be at least that. The thread runs until the sender is
/// dropped; then the returned spawners end.
fn reuse(wanted: i32) -> (mpsc::Sender<Command>, Vec<thread::JoinHandle<()>>) {
    const SPAWNERS: usize = 4;
    let pid_max: usize = std::fs::read_to_string("/proc/sys/kernel/pid_max")
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let bound = pid_max.saturating_mul(2);
    let started = Arc::new(AtomicUsize::new(0));
    let found = Arc::new(AtomicBool::new(false));
    let (hit_tx, hit_rx) = mpsc::channel::<mpsc::Sender<Command>>();
    let spawners = (0..SPAWNERS)
        .map(|_| {
            let (started, found, hit_tx) =
                (Arc::clone(&started), Arc::clone(&found), hit_tx.clone());
            thread::spawn(move || {
                while !found.load(Ordering::SeqCst)
                    && started.fetch_add(1, Ordering::SeqCst) < bound
                {
                    let (found, hit_tx) = (Arc::clone(&found), hit_tx.clone());
                    thread::spawn(move || {
                        if gettid() != wanted {
                            return;
                        }
                        found.store(true, Ordering::SeqCst);
                        WATCHED.store(wanted, Ordering::Release);
                        let (commands_tx, commands) = mpsc::channel();
                        hit_tx.send(commands_tx).unwrap();
                        let mut connection = None;
                        // Each command is read after the signals sent before
                        // it were handled: they are delivered before the
                        // thread returns to user code from its wait.
                        for command in commands {
                            match command {
                                Command::Report(to) => to
                                    .send((
                                        KILLS.load(Ordering::Acquire),
                                        REQUESTS.load(Ordering::Acquire),
                                    ))
                                    .unwrap(),
                                Command::Connect(path, to) => {
                                    let mut client = Client(UnixStream::connect(&path).unwrap());
                                    to.send(client.call(Call::Connect, &[pid(), tid()]))
                                        .unwrap();
                                    connection = Some(client);
                                }
                            }
                        }
                        WATCHED.store(0, Ordering::Release);
                        drop(connection);
                    })
                    .join()
                    .unwrap();
                }
            })
        })
        .collect();
    drop(hit_tx);
    let commands = hit_rx.recv().unwrap_or_else(|_| {
        panic!(
            "no thread got tid {wanted} back in {} tries (bound {bound})",
            started.load(Ordering::SeqCst)
        )
    });
    (commands, spawners)
}

fn report(commands: &mpsc::Sender<Command>) -> (u32, u32) {
    let (to, from) = mpsc::channel();
    commands.send(Command::Report(to)).unwrap();
    from.recv().unwrap()
}

/// The record of an ended thread whose exit the server has not seen keeps
/// the thread's own handle, not its tid: when a new thread of the same
/// team gets the tid, neither a kill nor a request meant for the old
/// thread reaches it. Once the new thread connects, its record replaces
/// the stale one, and a kill reaches it through its own handle.
#[test]
fn a_reused_tid_is_not_signalled_through_a_stale_record() {
    const RESERVED_PIDS: i32 = 300;
    let _serial = serial();
    install_handler();
    let harness = Harness::new();
    let mut guest = harness.client();
    let areas = guest.areas();
    let me = this_process();
    let (tid, old_connection, old) = ended_thread(&harness, &me, RESERVED_PIDS);
    let (commands, spawners) = reuse(tid);

    let stale = (
        guest.call(Call::KillThread, &[i64::from(tid)]),
        guest.transfer(areas, i64::from(tid)),
        guest.call(Call::SetThreadPriority, &[i64::from(tid), 10]),
        report(&commands),
    );
    // `transfer_area` answers `B_BAD_VALUE` for a thread it does not know
    // (tests/areas.rs, as the C++ server).
    assert_eq!(
        stale,
        (
            err(B_BAD_THREAD_ID),
            err(B_BAD_VALUE),
            err(B_BAD_THREAD_ID),
            (0, 0)
        ),
        "the old thread {tid} after its tid was reused"
    );

    let (to, from) = mpsc::channel();
    commands
        .send(Command::Connect(harness.path.clone(), to))
        .unwrap();
    let renewed = (
        from.recv().unwrap(),
        guest.call(Call::KillThread, &[i64::from(tid)]),
        report(&commands),
        old.ended().unwrap(),
    );
    assert_eq!(
        renewed,
        (0, 0, (1, 0), true),
        "the new thread {tid}, connected"
    );
    drop(commands);
    for spawner in spawners {
        spawner.join().unwrap();
    }
    drop(old_connection);
}

/// The team's thread count, as `get_team_info` reports it.
fn thread_count(guest: &mut Client) -> i32 {
    // SAFETY: integers and a byte array: all zeros is a valid value.
    let mut info: haiku_team_info = unsafe { std::mem::zeroed() };
    assert_eq!(
        guest.call(Call::GetTeamInfo, &[pid(), address_mut(&mut info)]),
        0
    );
    info.thread_count
}

/// An ended thread no longer counts in its team, though the server has not
/// seen its exit: the kernel takes it out of the team's count
/// (`thread.cpp:remove_thread_from_team`, `num_threads--`) before
/// `thread_exit` makes it invisible, so `get_team_info` after
/// `wait_for_thread` counts the threads that are left.
#[test]
fn an_ended_thread_is_not_counted_in_its_team() {
    let _serial = serial();
    let harness = Harness::new();
    let mut guest = harness.client();
    let me = this_process();
    let alone = thread_count(&mut guest);
    let (ended, _connection, _handle) = ended_thread(&harness, &me, 1);
    let after = thread_count(&mut guest);
    assert_eq!(
        (alone, after),
        (1, 1),
        "the team's count with thread {ended} ended"
    );
}
