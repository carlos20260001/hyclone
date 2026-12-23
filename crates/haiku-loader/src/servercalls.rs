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
    static SOCKET: Cell<RawFd> = const { Cell::new(-1) };
    static CALLS: Cell<u64> = const { Cell::new(0) };
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

static ADDR: OnceLock<sock::Addr> = OnceLock::new();

/// The lowest descriptor number the loader keeps for itself
/// (`loader_is_protected_fd`): its connections sit at the top of the table.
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

/// Marks descriptors from `fd` up as the loader's own.
pub fn note_protected(fd: RawFd) {
    MIN_PROTECTED.fetch_min(fd, Ordering::Relaxed);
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
        sock::send_all(self.fd, bytes)
    }

    fn receive(&mut self, buf: &mut [u8]) -> Received {
        let fd = self.fd;
        signals::wait(|| sock::receive(fd, buf))
    }

    fn interrupt(&mut self, call: u64, kill: bool) {
        interrupt(call, kill);
    }
}

/// Sends `interrupt_call` for this thread's call `call` on a connection of
/// its own and waits for the answer. Async-signal-safe: system calls and
/// the address built before any thread ran.
fn interrupt(call: u64, kill: bool) {
    let Some(fd) = ADDR.get().and_then(sock::connect) else {
        return;
    };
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
    sock::close(fd);
}

fn forget(fd: RawFd) {
    let _ = MIN_PROTECTED.compare_exchange(
        fd,
        fd.saturating_add(1),
        Ordering::Relaxed,
        Ordering::Relaxed,
    );
    sock::close(fd);
}

/// One call on the thread's connection, which must exist.
fn raw_call(id: ServercallId, args: &[i64]) -> Option<i64> {
    let fd = SOCKET.get();
    if fd < 0 {
        return None;
    }
    // The call's number is this thread's before the request goes out: the
    // kill handler names it (`abandon`) while the call is in progress.
    let before = CALLS.get();
    CALLS.set(before.saturating_add(1));
    let mut calls = Calls(before);
    protocol::call(&mut Thread { fd }, &mut calls, &protocol::request(id, args))
}

/// Connects the calling thread (`ServerConnection::Connect`): a new socket
/// at the top of the descriptor table, `connect` with the thread's ids,
/// and the server named as ptracer.
fn connect() -> bool {
    let Some(fd) = addr().and_then(sock::connect) else {
        return false;
    };
    let fd = sock::move_high(fd);
    MIN_PROTECTED.fetch_min(fd, Ordering::Relaxed);
    SOCKET.set(fd);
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
        SOCKET.set(-1);
        forget(fd);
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
    if SOCKET.get() < 0 || BUSY.get() {
        return;
    }
    let _ = raw_call(ServercallId::Disconnect, &[]);
    let fd = SOCKET.replace(-1);
    forget(fd);
}

static NESTED_REPORTED: AtomicBool = AtomicBool::new(false);

/// A servercall from the loader or the guest.
pub fn call(id: ServercallId, args: &[i64]) -> i64 {
    let _blocked = signals::Blocked::new();
    if BUSY.get() {
        // A handler's servercall while this thread waits for a reply.
        if !NESTED_REPORTED.swap(true, Ordering::Relaxed) {
            eprintln!(
                "haiku_loader: a signal handler made a servercall while its thread waited for one; refused with B_WOULD_BLOCK (reported once)"
            );
        }
        return i64::from(haiku_abi::B_WOULD_BLOCK);
    }
    if SOCKET.get() < 0 && !connect() {
        return NO_SERVER;
    }
    BUSY.set(true);
    let result = raw_call(id, args);
    BUSY.set(false);
    result.unwrap_or_else(|| {
        let fd = SOCKET.replace(-1);
        if fd >= 0 {
            forget(fd);
        }
        NO_SERVER
    })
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
/// kill and its connection closed without a reply read, so the server sees
/// it gone (`ServerConnection::Abandon`). Async-signal-safe.
pub fn abandon() {
    let fd = SOCKET.replace(-1);
    if fd < 0 {
        return;
    }
    interrupt(CALLS.get(), true);
    forget(fd);
}

/// A request handler's connection, used by this thread's servercalls while
/// it handles the request (`loader_hserver_use_socket`): the server counts
/// `request_ack` and `request_read` as its first two calls.
pub fn use_socket(fd: RawFd) -> (RawFd, u64) {
    (SOCKET.replace(fd), CALLS.replace(2))
}

/// Puts back what [`use_socket`] replaced.
pub fn restore_socket((fd, calls): (RawFd, u64)) {
    SOCKET.set(fd);
    CALLS.set(calls);
}

/// In a forked child: a connection of its own (the parent's copy is
/// closed), then `wait_for_fork_unlock`.
pub fn child_after_fork() -> bool {
    let old = SOCKET.replace(-1);
    if old >= 0 {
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
