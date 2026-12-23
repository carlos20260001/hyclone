//! The per-thread connection to the server and the servercalls over it
//! (`loader_servercalls.cpp`; the protocol is `hyclone_loader_core::
//! protocol`'s).
//!
//! Each thread connects on its first call, names the server as its
//! ptracer, and keeps its connection until it ends. A call blocks the
//! guest's signals except while it waits for the reply; a handler that
//! interrupts that wait without `SA_RESTART` makes the call tell the server
//! (`interrupt_call`, ARCHITECTURE.md §25).
//!
//! A guest handler that runs during that wait and makes calls of its own
//! makes them on a secondary connection of the thread
//! (`connect_secondary`), one level above the waiting call, while that
//! call goes on waiting on its own connection (docs/rust/LOADER.md §1.3,
//! rule 4): when the handler returns, the wait restarts (`SA_RESTART`) or
//! ends as interrupted, as the kernel restarts or ends an interrupted call
//! (`signal.cpp:handle_signals`). A call is a handler's when it runs below
//! the waiting call's frame on the stack, or on the alternate signal
//! stack; one above it comes after a handler jumped out of the wait, which
//! is abandoned (interrupted, and its connection replaced).

use std::{
    cell::Cell,
    os::fd::RawFd,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicI32, Ordering},
    },
};

use hyclone_loader_core::protocol::{self, Calls, NO_SERVER, Received, Transport};
use hyclone_proto::ServercallId;

use crate::sys::{proc, signals, sock};

/// The levels of calls that may wait on top of each other on a thread:
/// the primary connection's (0), and a signal handler's on each secondary
/// connection above it.
const LEVELS: usize = sock::secondary::LEVELS;

thread_local! {
    /// Each level's call count, which an interruption names.
    static CALLS: [Cell<u64>; LEVELS] = const { [const { Cell::new(0) }; LEVELS] };
    /// Each level's call in progress: the stack address of its frame, 0
    /// for none.
    static WAITING: [Cell<usize>; LEVELS] = const { [const { Cell::new(0) }; LEVELS] };
    /// The level of the innermost call in progress.
    static LEVEL: Cell<usize> = const { Cell::new(0) };
}

fn cell_get(cells: &'static std::thread::LocalKey<[Cell<u64>; LEVELS]>, level: usize) -> u64 {
    cells.with(|c| c.get(level).map_or(0, Cell::get))
}

fn cell_set(cells: &'static std::thread::LocalKey<[Cell<u64>; LEVELS]>, level: usize, v: u64) {
    cells.with(|c| {
        if let Some(cell) = c.get(level) {
            cell.set(v);
        }
    });
}

fn waiting(level: usize) -> usize {
    WAITING.with(|w| w.get(level).map_or(0, Cell::get))
}

fn set_waiting(level: usize, frame: usize) {
    WAITING.with(|w| {
        if let Some(cell) = w.get(level) {
            cell.set(frame);
        }
    });
}

/// The connection of `level`.
fn level_fd(level: usize) -> Option<RawFd> {
    if level == 0 {
        sock::slot::get()
    } else {
        sock::secondary::get(level)
    }
}

static ADDR: OnceLock<sock::Addr> = OnceLock::new();

/// The lowest descriptor number the loader keeps for itself
/// (`loader_is_protected_fd`): the floor of its range at the top of the
/// table (`sys::sock::floor`), fixed at start-up.
static MIN_PROTECTED: AtomicI32 = AtomicI32::new(i32::MAX);

/// The runtime directory (`hyclone_paths.h`): `HYCLONE_RUNTIME_DIR` when
/// absolute, else `/run/user/<uid>/hyclone`.
pub fn runtime_dir() -> Vec<u8> {
    match std::env::var_os("HYCLONE_RUNTIME_DIR") {
        Some(dir) if dir.as_encoded_bytes().first() == Some(&b'/') => dir.into_encoded_bytes(),
        _ => format!("/run/user/{}/hyclone", proc::ids().0).into_bytes(),
    }
}

/// The server's address (built on first use).
pub fn server_addr() -> Option<&'static sock::Addr> {
    addr()
}

fn addr() -> Option<&'static sock::Addr> {
    if let Some(addr) = ADDR.get() {
        return Some(addr);
    }
    let mut path = runtime_dir();
    path.extend_from_slice(b"/server.sock");
    let addr = sock::Addr::new(&path)?;
    Some(ADDR.get_or_init(|| addr))
}

/// One of the thread's connections, as the protocol's transport.
struct Thread {
    fd: RawFd,
    level: usize,
}

impl Transport for Thread {
    fn send(&mut self, bytes: &[u8]) -> bool {
        sock::send_all(self.fd, bytes)
    }

    fn receive(&mut self, buf: &mut [u8]) -> Received {
        let fd = self.fd;
        signals::wait(|| sock::receive(fd, buf))
    }

    fn interrupt(&mut self, call: u64, kill: bool) {
        interrupt(self.level, call, kill);
    }
}

/// Sends `interrupt_call` for call `call` of this thread's connection at
/// `level` on a connection of its own and waits for the answer.
/// Async-signal-safe: system calls and the address built before any thread
/// ran.
fn interrupt(level: usize, call: u64, kill: bool) {
    let Some(conn) = ADDR.get().and_then(sock::connect) else {
        return;
    };
    let fd = conn.raw();
    let level = u8::try_from(level).unwrap_or(u8::MAX);
    let request = protocol::interrupt_request(proc::pid(), proc::tid(), call, kill, level);
    if sock::send_all(fd, &request.encode()) {
        let mut reply = [0u8; hyclone_proto::REPLY_SIZE];
        let mut got = 0usize;
        while let Some(rest) = reply.get_mut(got..).filter(|r| !r.is_empty()) {
            match sock::receive(fd, rest) {
                Received::Bytes(n) if n > 0 => got = got.saturating_add(n),
                Received::Interrupted => {}
                _ => break,
            }
        }
    }
    conn.close();
}

/// One call on the thread's connection at `level`, which must exist.
fn raw_call(level: usize, id: ServercallId, args: &[i64]) -> Option<i64> {
    let fd = level_fd(level)?;
    // The call's number is this thread's before the request goes out: the
    // kill handler names it (`abandon`) while the call is in progress.
    let before = cell_get(&CALLS, level);
    cell_set(&CALLS, level, before.saturating_add(1));
    let mut calls = Calls(before);
    protocol::call(
        &mut Thread { fd, level },
        &mut calls,
        &protocol::request(id, args),
    )
}

/// Which level a call made at stack address `frame` runs at: the primary
/// connection's when no call is in progress; one above the innermost call
/// in progress when this call is a signal handler's on top of it (below
/// its frame on the stack, or on the alternate signal stack). A call in
/// progress whose frame is at or below `frame` was left by a handler's
/// jump out of its wait: it is abandoned, and the next one down is looked
/// at. `None` when every level is taken.
fn level_for(frame: usize) -> Option<usize> {
    loop {
        let Some(top) = (0..LEVELS).rev().find(|&l| waiting(l) != 0) else {
            return Some(0);
        };
        if frame < waiting(top) || signals::on_altstack() {
            let next = top.saturating_add(1);
            return (next < LEVELS).then_some(next);
        }
        abandon_level(top);
    }
}

/// The call at `level` was left by a handler's jump out of its wait: it is
/// interrupted (its wait ends, as the kernel's did before the handler
/// ran), and its connection, which still has its reply to come, is
/// replaced: a secondary one is closed (the next handler opens another),
/// the primary one reconnected.
fn abandon_level(level: usize) {
    set_waiting(level, 0);
    interrupt(level, cell_get(&CALLS, level), false);
    if level == 0 {
        reconnect();
    } else if let Some(old) = sock::secondary::replace(level, None) {
        forget(old);
    }
}

/// A new primary connection for this thread, made before the old one is
/// closed: the server makes the new one the thread's (as after `exec`), so
/// the old one's end does not end the thread.
fn reconnect() {
    let Some(conn) = addr().and_then(sock::connect) else {
        return;
    };
    let old = sock::slot::replace(Some(conn));
    let saved = cell_get(&CALLS, 0);
    cell_set(&CALLS, 0, 0);
    let (uid, gid, euid, egid) = proc::ids();
    let ok = raw_call(
        0,
        ServercallId::Connect,
        &[
            proc::pid().into(),
            proc::tid().into(),
            uid.into(),
            gid.into(),
            euid.into(),
            egid.into(),
        ],
    ) == Some(0);
    if ok {
        if let Some(old) = old {
            forget(old);
        }
    } else {
        // The old connection still speaks for the thread, but its next
        // reply is the abandoned call's: it cannot be used either. The
        // next call connects anew.
        cell_set(&CALLS, 0, saved);
        if let Some(new) = sock::slot::replace(None) {
            forget(new);
        }
        if let Some(old) = old {
            forget(old);
        }
    }
}

/// A secondary connection for `level` (`connect_secondary`), if there is
/// none.
fn connect_secondary(level: usize) -> bool {
    if sock::secondary::get(level).is_some() {
        return true;
    }
    let Some(conn) = addr().and_then(sock::connect) else {
        return false;
    };
    if let Some(old) = sock::secondary::replace(level, Some(conn)) {
        forget(old);
    }
    cell_set(&CALLS, level, 0);
    let ok = raw_call(
        level,
        ServercallId::ConnectSecondary,
        &[
            proc::pid().into(),
            proc::tid().into(),
            i64::try_from(level).unwrap_or(i64::MAX),
        ],
    ) == Some(0);
    if !ok && let Some(conn) = sock::secondary::replace(level, None) {
        forget(conn);
    }
    ok
}

fn forget(conn: sock::Conn) {
    conn.close();
}

/// Connects the calling thread (`ServerConnection::Connect`): a new socket
/// at the top of the descriptor table, `connect` with the thread's ids,
/// and the server named as ptracer.
fn connect() -> bool {
    let Some(conn) = addr().and_then(sock::connect) else {
        return false;
    };
    if let Some(old) = sock::slot::replace(Some(conn)) {
        forget(old);
    }
    cell_set(&CALLS, 0, 0);
    let (uid, gid, euid, egid) = proc::ids();
    let ok = raw_call(
        0,
        ServercallId::Connect,
        &[
            proc::pid().into(),
            proc::tid().into(),
            uid.into(),
            gid.into(),
            euid.into(),
            egid.into(),
        ],
    ) == Some(0);
    if !ok {
        if let Some(conn) = sock::slot::take() {
            forget(conn);
        }
        return false;
    }
    // The server has no CAP_SYS_PTRACE: with Yama's ptrace_scope 1 it reaches
    // this process's memory only as its named ptracer. Only the server's pid,
    // never "any".
    if let Some(server) = raw_call(0, ServercallId::GetServerPid, &[]).filter(|&p| p > 0) {
        proc::set_ptracer(server);
    }
    true
}

/// Forgets every call in progress and closes the secondary connections
/// (at a thread's end, after a kill, in a forked child).
fn close_secondaries() {
    for level in 0..LEVELS {
        set_waiting(level, 0);
        if let Some(conn) = sock::secondary::replace(level, None) {
            forget(conn);
        }
    }
    LEVEL.set(0);
}

/// Closes the thread's connection after a `disconnect` call.
pub fn disconnect() {
    let _blocked = signals::Blocked::new();
    // At a thread's end: a call still marked as waiting was left by a
    // handler's jump; nothing waits for it any more.
    close_secondaries();
    if sock::slot::get().is_none() {
        return;
    }
    let _ = raw_call(0, ServercallId::Disconnect, &[]);
    if let Some(conn) = sock::slot::take() {
        forget(conn);
    }
}

/// Closes a killed thread's connections, which `abandon` shut down.
pub fn close_after_kill() {
    close_secondaries();
    if let Some(conn) = sock::slot::take() {
        forget(conn);
    }
}

static REFUSED_REPORTED: AtomicBool = AtomicBool::new(false);

/// A servercall from the loader or the guest.
pub fn call(id: ServercallId, args: &[i64]) -> i64 {
    let _blocked = signals::Blocked::new();
    let marker = 0u8;
    let frame = (&raw const marker).addr();
    let Some(level) = level_for(frame) else {
        if !REFUSED_REPORTED.swap(true, Ordering::Relaxed) {
            eprintln!(
                "haiku_loader: a servercall on top of {} waiting ones was refused with B_WOULD_BLOCK (reported once)",
                LEVELS
            );
        }
        return i64::from(haiku_abi::B_WOULD_BLOCK);
    };
    let connected = if level == 0 {
        sock::slot::get().is_some() || connect()
    } else {
        connect_secondary(level)
    };
    if !connected {
        return NO_SERVER;
    }
    let outer = LEVEL.replace(level);
    set_waiting(level, frame);
    let result = raw_call(level, id, args);
    set_waiting(level, 0);
    LEVEL.set(outer);
    result.unwrap_or_else(|| {
        let conn = if level == 0 {
            sock::slot::take()
        } else {
            sock::secondary::replace(level, None)
        };
        if let Some(conn) = conn {
            forget(conn);
        }
        NO_SERVER
    })
}

/// A servercall during which only `SIGKILLTHR` can come (a thread waiting
/// to be resumed: at its start, or stopped for the debugger). The guest's
/// handlers do not run there, as a suspended thread runs none.
/// Outside any loader section only; inside one the wait stays blocked.
pub fn call_kill_only(id: ServercallId, args: &[i64]) -> i64 {
    if signals::depth() != 0 {
        return call(id, args);
    }
    let before = signals::guest_mask();
    signals::set_mask(&signals::kill_only());
    let result = call(id, args);
    signals::set_mask(&before);
    result
}

/// The commpage's servercall functions call this.
pub fn guest_call(id: u32, args: [i64; 6]) -> i64 {
    match ServercallId::from_raw(i64::from(id)) {
        Some(call) => self::call(call, &args),
        None => NO_SERVER,
    }
}

/// A pointer as a servercall argument.
pub fn ptr<T>(p: *const T) -> i64 {
    i64::try_from(p.addr()).unwrap_or(0)
}

/// A mutable pointer as a servercall argument.
pub fn ptr_mut<T>(p: *mut T) -> i64 {
    ptr(p.cast_const())
}

/// A size as a servercall argument.
pub fn size(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// The status a servercall returned, as an `i32` (statuses and ids fit).
pub fn status(value: i64) -> i32 {
    i32::try_from(value).unwrap_or(haiku_abi::B_ERROR)
}

/// The thread is being killed: its call in progress is interrupted as a
/// kill and its connection shut down without a reply read, so the server
/// sees it gone (`ServerConnection::Abandon`). The descriptor stays open
/// until the thread closes it ([`close_after_kill`]), so no other thread
/// can be given its number while a read here may still use it.
/// Async-signal-safe.
pub fn abandon() {
    let current = LEVEL.get();
    for level in 0..LEVELS {
        if level_fd(level).is_some() && (level == current || waiting(level) != 0) {
            interrupt(level, cell_get(&CALLS, level), true);
        }
    }
    sock::slot::shutdown();
    sock::secondary::shutdown_all();
}

/// The kill handler in a section that defers kills: the call in progress
/// ends as killed, the connection stays. Async-signal-safe.
pub fn interrupt_for_kill() {
    let level = LEVEL.get();
    interrupt(level, cell_get(&CALLS, level), true);
}

/// A call whose wait only a kill may end, from inside a loader section
/// (the debugger's port write under its write lock): `SIGKILLTHR` is open
/// for the call, the rest stays blocked.
pub fn call_kill_open(id: ServercallId, args: &[i64]) -> i64 {
    let _section = signals::Blocked::new();
    signals::set_mask(&signals::kill_only());
    let result = call(id, args);
    signals::reblock();
    result
}

/// A request handler's connection, used by this thread's servercalls while
/// it handles the request (`loader_hserver_use_socket`): the server counts
/// `request_ack` and `request_read` as its first two calls.
pub fn use_socket(conn: sock::Conn) -> (Option<sock::Conn>, u64) {
    let calls = cell_get(&CALLS, 0);
    cell_set(&CALLS, 0, 2);
    (sock::slot::replace(Some(conn)), calls)
}

/// Puts back what [`use_socket`] replaced; returns the request's
/// connection.
pub fn restore_socket((conn, calls): (Option<sock::Conn>, u64)) -> Option<sock::Conn> {
    cell_set(&CALLS, 0, calls);
    sock::slot::replace(conn)
}

/// In a forked child: a connection of its own (the parent's copy is
/// closed), then `wait_for_fork_unlock`.
pub fn child_after_fork() -> bool {
    if let Some(old) = sock::slot::take() {
        forget(old);
    }
    close_secondaries();
    connect() && call(ServercallId::WaitForForkUnlock, &[]) == 0
}

/// Connects the main thread, starting the server when none answers
/// (`loader_init_servercalls`).
pub fn init() -> bool {
    if connect() {
        return true;
    }
    eprintln!("Attempting to launch HyClone server...");
    let Ok(exe) = std::fs::canonicalize("/proc/self/exe") else {
        return false;
    };
    let server = exe.with_file_name("hyclone_server");
    match std::process::Command::new(server).status() {
        Ok(_) => connect(),
        Err(_) => false,
    }
}

/// The lowest descriptor number of the loader's range.
pub fn protected_floor() -> i32 {
    MIN_PROTECTED.load(Ordering::Relaxed)
}

/// Hostcall `is_protected_fd`.
pub extern "C" fn is_protected_fd(fd: i32) -> bool {
    fd >= MIN_PROTECTED.load(Ordering::Relaxed)
}

/// Sets the protected range's start before any connection exists.
pub fn init_protected(open_max: i64) {
    MIN_PROTECTED.store(
        i32::try_from(open_max).unwrap_or(i32::MAX),
        Ordering::Relaxed,
    );
}

mod shims {
    include!(concat!(env!("OUT_DIR"), "/servercall_shims.rs"));
}

pub(crate) use shims::table;
