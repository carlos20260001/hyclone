//! The per-thread connection to the server and the servercalls over it
//! (`loader_servercalls.cpp`; the protocol is `hyclone_loader_core::
//! protocol`'s).
//!
//! Each thread connects on its first call, names the server as its
//! ptracer, and keeps its connection until it ends. A call blocks the
//! guest's signals except while it waits for the reply of a call whose wait
//! a signal ends (`protocol::signals_interrupt`; any other call's handlers
//! run once it returns, as the kernel's); a handler that interrupts that
//! wait without `SA_RESTART` makes the call tell the server
//! (`interrupt_call`, ARCHITECTURE.md §25).
//!
//! A guest handler that runs during that wait and makes calls of its own
//! makes them on a secondary connection of the thread
//! (`connect_secondary`), one level above the waiting call, while that
//! call goes on waiting on its own connection (docs/rust/LOADER.md §1.3,
//! rule 4): when the handler returns, the wait restarts (`SA_RESTART`) or
//! ends as interrupted, as the kernel restarts or ends an interrupted call
//! (`signal.cpp:handle_signals`).
//!
//! monika's signal trampolines report each guest handler as it starts
//! (`signal_handler_enter`, with an address in the trampoline's frame) and
//! as it returns (`signal_handler_leave`), so the loader knows how many
//! handlers run on top of each other. A handler that starts while the
//! thread's innermost call waits interrupts that call at once, as the
//! kernel ends an interrupted call before the handler runs; when the
//! handler has `SA_RESTART` and the call comes back interrupted, it is made
//! again. A call made with more handlers running than when the innermost
//! call in progress started is a handler's, on the next level. A handler
//! that jumps out never reports its return: its record is dropped once the
//! thread runs above its trampoline's frame on the same stack (the
//! thread's own, or the alternate signal stack), and the records of every
//! handler on the alternate stack once the thread runs on its own stack
//! (Linux delivers every signal on the alternate stack while the thread is
//! on it, so none of them can still run); a call in progress with no
//! handler above it any more was left by that jump, and is abandoned (its
//! connection replaced; it was interrupted when the handler started).
//! When the stack cannot tell (a handler that switched to a stack of its
//! own), the record stays: the thread's calls then go one level up, and no
//! connection a live frame may still read is ever closed.

use std::{
    cell::Cell,
    os::fd::RawFd,
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicI32, Ordering},
    },
};

use hyclone_loader_core::{
    protocol::{self, Calls, NO_SERVER, Received, Transport},
    timeout,
};
use hyclone_proto::ServercallId;

use crate::{
    requests,
    sys::{proc, signals, sock},
};

/// The levels of calls that may wait on top of each other on a thread:
/// the primary connection's (0), and a signal handler's on each secondary
/// connection above it.
const LEVELS: usize = sock::secondary::LEVELS;

thread_local! {
    /// Each level's call count, which an interruption names.
    static CALLS: [Cell<u64>; LEVELS] = const { [const { Cell::new(0) }; LEVELS] };
    /// Each level's call in progress: one more than the number of guest
    /// handlers that ran when it started, 0 for none.
    static WAITING: [Cell<usize>; LEVELS] = const { [const { Cell::new(0) }; LEVELS] };
    /// Each level's call, interrupted by a handler that started during its
    /// wait: 0 not, 1 by one without `SA_RESTART`, 2 by one with it.
    static RESTART: [Cell<u8>; LEVELS] = const { [const { Cell::new(0) }; LEVELS] };
    /// The level of the innermost call in progress.
    static LEVEL: Cell<usize> = const { Cell::new(0) };
    /// How many guest handlers run on top of each other.
    static HANDLERS: Cell<usize> = const { Cell::new(0) };
    /// The first [`HANDLER_RECORDS`] handlers' trampoline frames, and
    /// whether each runs on the alternate signal stack.
    static HANDLER_FRAMES: [Cell<usize>; HANDLER_RECORDS] =
        const { [const { Cell::new(0) }; HANDLER_RECORDS] };
    static HANDLER_ALT: [Cell<bool>; HANDLER_RECORDS] =
        const { [const { Cell::new(false) }; HANDLER_RECORDS] };
    /// The thread's own stack (start, end), 0s when unknown.
    static STACK: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
    /// How many handlers ran when the first one on the alternate signal
    /// stack started, while one may still run there: that one and every
    /// handler above it run on the alternate stack.
    static ALT_FROM: Cell<Option<usize>> = const { Cell::new(None) };
}

/// How many nested handlers' frames are kept (deeper ones are counted
/// only, and never dropped by the stack test).
const HANDLER_RECORDS: usize = 8;

/// The thread's stack, for telling a handler's frame left by a jump
/// (`register_thread`).
pub fn set_stack(base: usize, size: usize) {
    STACK.set((base, base.saturating_add(size)));
}

fn on_thread_stack(address: usize) -> bool {
    let (start, end) = STACK.get();
    start <= address && address < end
}

/// Drops the records of handlers that jumped out. Async-signal-safe.
///
/// - Linux delivers every signal on the alternate stack while the thread
///   runs on it (`SA_ONSTACK` or not), so the handlers that ran on it run
///   on top of each other from the first one ([`ALT_FROM`]) up. Code on
///   the thread's own stack shows all of them are gone, however many there
///   were: the count goes back to what it was before the first one.
/// - Then, while the innermost recorded handler's trampoline frame lies
///   below `here` on the same stack, that frame is gone.
fn prune(here: usize) {
    let here_alt = signals::on_altstack();
    if let Some(from) = ALT_FROM.get()
        && !here_alt
        && on_thread_stack(here)
    {
        HANDLERS.set(HANDLERS.get().min(from));
        ALT_FROM.set(None);
    }
    let mut alt = Some(here_alt);
    loop {
        let depth = HANDLERS.get();
        let Some(top) = depth.checked_sub(1).filter(|&t| t < HANDLER_RECORDS) else {
            return;
        };
        let frame = HANDLER_FRAMES.with(|f| f.get(top).map_or(0, Cell::get));
        let frame_alt = HANDLER_ALT.with(|f| f.get(top).is_some_and(Cell::get));
        let here_alt = *alt.get_or_insert_with(signals::on_altstack);
        let same_stack = if frame_alt {
            here_alt
        } else {
            !here_alt && on_thread_stack(frame) && on_thread_stack(here)
        };
        if !(same_stack && here > frame) {
            return;
        }
        HANDLERS.set(top);
    }
}

/// Hostcall `signal_handler_enter`: a guest handler starts, with
/// `SA_RESTART` or not, its trampoline's frame at `frame`. The innermost
/// call in progress, when this handler interrupts its wait, is interrupted
/// now (`signal.cpp:handle_signals` ends an interrupted call before the
/// handler runs). Async-signal-safe: thread-locals and system calls.
pub extern "C" fn signal_handler_enter(restart: bool, frame: *mut std::ffi::c_void) {
    let frame = frame.addr();
    prune(frame);
    let depth = HANDLERS.get();
    if let Some(top) = innermost()
        && waiting(top) == depth.saturating_add(1)
        && RESTART.with(|r| r.get(top).is_some_and(|c| c.get() == 0))
    {
        RESTART.with(|r| {
            if let Some(cell) = r.get(top) {
                cell.set(if restart { 2 } else { 1 });
            }
        });
        interrupt(top, cell_get(&CALLS, top), false);
    }
    let alt = signals::on_altstack();
    if alt && ALT_FROM.get().is_none() {
        ALT_FROM.set(Some(depth));
    }
    if depth < HANDLER_RECORDS {
        HANDLER_FRAMES.with(|f| f.get(depth).map(|c| c.set(frame)));
        HANDLER_ALT.with(|f| f.get(depth).map(|c| c.set(alt)));
    }
    HANDLERS.set(depth.saturating_add(1));
}

/// Hostcall `signal_handler_leave`: the innermost guest handler returned.
/// Async-signal-safe.
pub extern "C" fn signal_handler_leave() {
    let depth = HANDLERS.get().saturating_sub(1);
    HANDLERS.set(depth);
    if ALT_FROM.get().is_some_and(|from| depth <= from) {
        ALT_FROM.set(None);
    }
}

/// The innermost level with a call in progress.
fn innermost() -> Option<usize> {
    (0..LEVELS).rev().find(|&l| waiting(l) != 0)
}

fn restart_of(level: usize) -> u8 {
    RESTART.with(|r| r.get(level).map_or(0, Cell::get))
}

fn set_restart(level: usize, value: u8) {
    RESTART.with(|r| {
        if let Some(cell) = r.get(level) {
            cell.set(value);
        }
    });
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
    /// The call's wait is one a signal does not end
    /// ([`protocol::signals_interrupt`]): the guest's handlers wait for it.
    for_kill: bool,
}

impl Transport for Thread {
    fn send(&mut self, bytes: &[u8]) -> bool {
        sock::send_all(self.fd, bytes)
    }

    fn receive(&mut self, buf: &mut [u8]) -> Received {
        let fd = self.fd;
        if self.for_kill {
            signals::wait_for_kill(requests::request_signal(), || sock::receive(fd, buf))
        } else {
            signals::wait(|| sock::receive(fd, buf))
        }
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
        &mut Thread {
            fd,
            level,
            for_kill: !protocol::signals_interrupt(id),
        },
        &mut calls,
        &protocol::request(id, args),
    )
}

/// Which level a call made at stack address `here` runs at: the primary
/// connection's when no call is in progress; one above the innermost call
/// in progress when more handlers run than when that call started (this
/// call is a handler's, on top of it). A call in progress with no handler
/// above it any more was left by a handler's jump out of its wait (the
/// handler's record was dropped by [`prune`]): it is abandoned, and the
/// next one down is looked at. `None` when every level is taken.
fn level_for(here: usize) -> Option<usize> {
    prune(here);
    loop {
        let Some(top) = innermost() else {
            return Some(0);
        };
        if HANDLERS.get().saturating_add(1) > waiting(top) {
            let next = top.saturating_add(1);
            return (next < LEVELS).then_some(next);
        }
        abandon_level(top);
    }
}

/// The call at `level` was left by a handler's jump out of its wait: no
/// frame of it is live (the handler that ran on top of it is gone, so it
/// is too). It was interrupted when that handler started (again here, in
/// case), and its connection, which still has its reply to come, is
/// replaced: a secondary one is closed (the next handler opens another),
/// the primary one reconnected.
fn abandon_level(level: usize) {
    set_waiting(level, 0);
    set_restart(level, 0);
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
    set_waiting(level, HANDLERS.get().saturating_add(1));
    // When the call started, for a relative timeout a restart must keep
    // only what is left of.
    let started = timeout::timeout_arguments(id).map(|_| proc::monotonic_us());
    let mut again: Option<[i64; hyclone_proto::MAX_ARGS]> = None;
    let result = loop {
        set_restart(level, 0);
        let result = match &again {
            Some(restarted) => raw_call(level, id, restarted.as_slice()),
            None => raw_call(level, id, args),
        };
        // Interrupted for a handler with SA_RESTART that returned: the
        // call is made again, as the kernel restarts it, with its relative
        // timeout made absolute (`syscall_restart_handle_timeout_pre`).
        if restart_of(level) == 2 && result == Some(i64::from(haiku_abi::B_INTERRUPTED)) {
            if let Some(started) = started
                && again.is_none()
            {
                again = Some(timeout::restarted(
                    id,
                    protocol::request(id, args).args,
                    started,
                ));
            }
            continue;
        }
        break result;
    };
    set_restart(level, 0);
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

/// The commpage's servercall functions call this. A thread waiting to be
/// resumed (monika's `suspend_thread` of itself) can be killed meanwhile,
/// as a suspended thread is (`signal.cpp:send_signal_to_thread_locked`
/// wakes it for `SIGKILLTHR`), and runs no guest handler.
pub fn guest_call(id: u32, args: [i64; 6]) -> i64 {
    match ServercallId::from_raw(i64::from(id)) {
        Some(ServercallId::WaitForResume) => call_kill_only(ServercallId::WaitForResume, &args),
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
