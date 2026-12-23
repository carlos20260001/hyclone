//! The per-thread connection to the server and the servercalls over it
//! (`loader_servercalls.cpp`; the protocol is `hyclone_loader_core::
//! protocol`'s).
//!
//! Each thread connects on its first call, names the server as its
//! ptracer, and keeps its connection until it ends. A call blocks the
//! guest's signals except while it waits for the reply; a handler that
//! interrupts that wait without `SA_RESTART` makes the call tell the server
//! (`interrupt_call`, ARCHITECTURE.md §25). A handler's own servercall
//! while the thread waits is refused (docs/rust/LOADER.md §1.3, rule 4).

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

thread_local! {
    static CALLS: Cell<u64> = const { Cell::new(0) };
    static BUSY: Cell<bool> = const { Cell::new(false) };
    /// While `BUSY`: the number the waiting call reads its reply from, and
    /// how much of the reply came in.
    static WAIT_FD: Cell<RawFd> = const { Cell::new(-1) };
    static REPLY_GOT: Cell<usize> = const { Cell::new(0) };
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

/// The thread's connection, as the protocol's transport.
struct Thread {
    fd: RawFd,
}

impl Transport for Thread {
    fn send(&mut self, bytes: &[u8]) -> bool {
        REPLY_GOT.set(0);
        sock::send_all(self.fd, bytes)
    }

    fn receive(&mut self, buf: &mut [u8]) -> Received {
        let fd = self.fd;
        let received = signals::wait(|| sock::receive(fd, buf));
        if let Received::Bytes(n) = received {
            REPLY_GOT.set(REPLY_GOT.get().saturating_add(n));
        }
        received
    }

    fn interrupt(&mut self, call: u64, kill: bool) {
        interrupt(call, kill);
    }
}

/// Sends `interrupt_call` for this thread's call `call` on a connection of
/// its own and waits for the answer. Async-signal-safe: system calls and
/// the address built before any thread ran.
fn interrupt(call: u64, kill: bool) {
    let Some(conn) = ADDR.get().and_then(sock::connect) else {
        return;
    };
    let fd = conn.raw();
    let request = protocol::interrupt_request(proc::pid(), proc::tid(), call, kill);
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

/// One call on the thread's connection, which must exist.
fn raw_call(id: ServercallId, args: &[i64]) -> Option<i64> {
    let fd = sock::slot::get()?;
    WAIT_FD.set(fd);
    // The call's number is this thread's before the request goes out: the
    // kill handler names it (`abandon`) while the call is in progress.
    let before = CALLS.get();
    CALLS.set(before.saturating_add(1));
    let mut calls = Calls(before);
    protocol::call(&mut Thread { fd }, &mut calls, &protocol::request(id, args))
}

/// A call while another call of this thread waits for its reply: a
/// guest handler's, or the next one after a handler jumped out of the wait
/// (the two cannot be told apart without the handler's own help, and need
/// not be). The waiting call is interrupted, as the kernel ends an
/// interrupted call before the handler runs (it ends at its next
/// interruptible wait; one that cannot be interrupted is waited for), its
/// reply is read now, and the connection is stolen (`sock::slot::steal`):
/// a waiting call that comes back reads that reply from a pipe; one that
/// never comes back costs nothing more. False if the reply cannot be read
/// or a third call would be needed on top of the two (refused).
fn steal_waiting_call() -> bool {
    let Some(socket) = sock::slot::get() else {
        return false;
    };
    if sock::slot::stolen() {
        // Stolen already: the waiting call reads the pipe, unless the call
        // that waits is itself on the moved socket (a third level).
        return WAIT_FD.get() != socket;
    }
    interrupt(CALLS.get(), false);
    let mut reply = [0u8; hyclone_proto::REPLY_SIZE];
    let mut got = REPLY_GOT.get().min(reply.len());
    let start = got;
    while let Some(rest) = reply.get_mut(got..).filter(|r| !r.is_empty()) {
        match sock::receive(socket, rest) {
            Received::Bytes(n) if n > 0 => got = got.saturating_add(n),
            Received::Interrupted => {}
            _ => return false,
        }
    }
    sock::slot::steal(reply.get(start..).unwrap_or_default())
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
    CALLS.set(0);
    let (uid, gid, euid, egid) = proc::ids();
    let ok = raw_call(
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
    if let Some(server) = raw_call(ServercallId::GetServerPid, &[]).filter(|&p| p > 0) {
        proc::set_ptracer(server);
    }
    true
}

/// Closes the thread's connection after a `disconnect` call.
pub fn disconnect() {
    let _blocked = signals::Blocked::new();
    // At a thread's end: a call still marked as waiting was left by a
    // handler's jump; nothing waits for it any more.
    BUSY.set(false);
    if sock::slot::get().is_none() {
        return;
    }
    let _ = raw_call(ServercallId::Disconnect, &[]);
    if let Some(conn) = sock::slot::take() {
        forget(conn);
    }
}

/// Closes a killed thread's connection, which `abandon` shut down.
pub fn close_after_kill() {
    BUSY.set(false);
    if let Some(conn) = sock::slot::take() {
        forget(conn);
    }
}

static REFUSED_REPORTED: AtomicBool = AtomicBool::new(false);

/// A servercall from the loader or the guest.
pub fn call(id: ServercallId, args: &[i64]) -> i64 {
    let _blocked = signals::Blocked::new();
    let outer = BUSY.get().then(|| (WAIT_FD.get(), REPLY_GOT.get()));
    if outer.is_some() && !steal_waiting_call() {
        if !REFUSED_REPORTED.swap(true, Ordering::Relaxed) {
            eprintln!(
                "haiku_loader: a servercall on top of two waiting ones was refused with B_WOULD_BLOCK (reported once)"
            );
        }
        return i64::from(haiku_abi::B_WOULD_BLOCK);
    }
    if sock::slot::get().is_none() && !connect() {
        return NO_SERVER;
    }
    BUSY.set(true);
    let result = raw_call(id, args);
    match outer {
        // The waiting call's state comes back for it.
        Some((fd, got)) => {
            WAIT_FD.set(fd);
            REPLY_GOT.set(got);
        }
        None => {
            BUSY.set(false);
            // This call waited, and a call on top of it stole the
            // connection: the socket takes its number again.
            sock::slot::restore();
        }
    }
    result.unwrap_or_else(|| {
        if let Some(conn) = sock::slot::take() {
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
    if sock::slot::get().is_none() {
        return;
    }
    interrupt(CALLS.get(), true);
    sock::slot::shutdown();
}

/// The kill handler in a section that defers kills: the call in progress
/// ends as killed, the connection stays. Async-signal-safe.
pub fn interrupt_for_kill() {
    interrupt(CALLS.get(), true);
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
    (sock::slot::replace(Some(conn)), CALLS.replace(2))
}

/// Puts back what [`use_socket`] replaced; returns the request's
/// connection.
pub fn restore_socket((conn, calls): (Option<sock::Conn>, u64)) -> Option<sock::Conn> {
    CALLS.set(calls);
    sock::slot::replace(conn)
}

/// In a forked child: a connection of its own (the parent's copy is
/// closed), then `wait_for_fork_unlock`.
pub fn child_after_fork() -> bool {
    if let Some(old) = sock::slot::take() {
        forget(old);
    }
    BUSY.set(false);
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
