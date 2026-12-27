//! Requests from the server (`loader_requests.cpp`; ARCHITECTURE.md §21).
//!
//! The server signals the target thread with `SIGREQUEST`. The handler
//! only writes the thread's id into a pipe (async-signal-safe); the
//! request thread, a loader thread that never runs guest code, reads it,
//! acknowledges the request for that thread on a connection of its own,
//! handles it and answers. The C++ loader did all of it in the handler:
//! it allocated, threw, and took the reserved-range lock the interrupted
//! thread could hold (docs/rust/LOADER.md §1.3, rule 5).
//!
//! The same signal, queued with a value (`SI_QUEUE`), stops or continues
//! the thread itself ([`hyclone_proto::stop`]): `suspend_thread` of
//! another thread. A stop waits in the handler, on the stopped thread,
//! holding nothing, until the continue for it comes.
//!
//! Who queued a stop cannot be told: `si_pid` is what the sender wrote
//! (`rt_sigqueueinfo`), so any process of the same host user can forge a
//! stop or a continue. It gains nothing, since such a process can already
//! `SIGSTOP` or `SIGKILL` the whole process; and stops do not pile up
//! (HARDENING.md R2d).

use std::{
    cell::Cell,
    ffi::{CString, c_int, c_void},
    os::fd::RawFd,
    sync::atomic::{AtomicI32, Ordering},
};

use haiku_abi::haiku_area_info;
use hyclone_loader_core::protocol::{self, LoaderRequest, MAX_LOADER_REQUEST, Received};
use hyclone_proto::{
    REPLY_SIZE, ServercallId,
    stop::{self, Order, Stops},
};

use crate::{
    debugger,
    servercalls::{self, ptr_mut},
    sys::{proc, signals, sock, thread, tls},
};

/// The pipe's write end, -1 before `init`.
static WRITE_END: AtomicI32 = AtomicI32::new(-1);
static READ_END: AtomicI32 = AtomicI32::new(-1);

/// `SIGREQUEST` (`SIGRTMIN + 3`).
pub fn request_signal() -> c_int {
    libc::SIGRTMIN().saturating_add(3)
}

thread_local! {
    /// This thread's stops ([`hyclone_proto::stop::Stops`]).
    static STOPS: Cell<Stops> = const { Cell::new(Stops::new()) };
}

/// The stop or continue a signal carries: a queued signal (`SI_QUEUE`)
/// whose value is an order. A plain request comes with none.
/// Async-signal-safe.
fn order(info: *const libc::siginfo_t) -> Option<Order> {
    stop::decode(u64::try_from(signals::queued_value(info)?).ok()?)
}

/// A stop from the server (`suspend_thread` of this thread by another,
/// `thread.cpp:thread_suspend_thread`): the thread waits here, in the
/// handler, until it is continued for `generation` or a later stop. Only
/// the request signal (a continue, or a request for the request thread)
/// and `SIGKILLTHR` are let in meanwhile: a kill ends the thread from here
/// as from anywhere (its handler leaves by `jump::leave`, and this frame
/// holds nothing), and the guest's handlers wait for the resume
/// (`signal.cpp:handle_signals`). A stop that comes while the thread waits
/// already is recorded for that wait and returns at once, so stops never
/// pile up handler frames on the stack. Async-signal-safe.
fn stay_stopped(generation: u64) {
    let mut stops = STOPS.get();
    let wait = stops.stop(generation);
    STOPS.set(stops);
    if !wait {
        return;
    }
    let mask = signals::stopped(request_signal());
    loop {
        let mut stops = STOPS.get();
        let over = stops.wait_over();
        STOPS.set(stops);
        if over {
            return;
        }
        signals::suspend(&mask);
    }
}

extern "C" fn handler(_signal: c_int, info: *mut libc::siginfo_t, _context: *mut c_void) {
    match order(info) {
        Some(Order::Stop(generation)) => return stay_stopped(generation),
        Some(Order::Continue(generation)) => {
            let mut stops = STOPS.get();
            stops.continued(generation);
            STOPS.set(stops);
            return;
        }
        None => {}
    }
    let fd = WRITE_END.load(Ordering::Relaxed);
    if fd >= 0 {
        // Four bytes: one atomic pipe write.
        sock::send_all(fd, &proc::tid().to_ne_bytes());
    }
}

/// Reads one reply word from `fd`.
fn reply(fd: RawFd) -> Option<i64> {
    let mut buf = [0u8; REPLY_SIZE];
    let mut got = 0usize;
    while let Some(rest) = buf.get_mut(got..).filter(|r| !r.is_empty()) {
        match sock::receive(fd, rest) {
            Received::Bytes(n) if n > 0 => got = got.saturating_add(n),
            Received::Interrupted => {}
            _ => return None,
        }
    }
    Some(hyclone_proto::decode_reply(buf))
}

fn send(fd: RawFd, id: ServercallId, args: &[i64]) -> Option<i64> {
    sock::send_all(fd, &protocol::request(id, args).encode()).then_some(())?;
    reply(fd)
}

fn handle(request: LoaderRequest) -> i64 {
    match request {
        LoaderRequest::TransferArea {
            transferred,
            base,
            address_spec,
            address,
        } => {
            let mut info = haiku_area_info {
                area: -1,
                name: [0; 32],
                size: 0,
                lock: 0,
                protection: 0,
                team: 0,
                ram_size: 0,
                copy_count: 0,
                in_count: 0,
                out_count: 0,
                address: std::ptr::null_mut(),
            };
            let status = servercalls::call(
                ServercallId::GetAreaInfo,
                &[base.into(), ptr_mut(&raw mut info)],
            );
            if status != 0 {
                return status;
            }
            let name =
                CString::new(hyclone_loader_core::cbuf::c_name(&info.name)).unwrap_or_default();
            let mut address = address;
            crate::runtime()
                .and_then(|r| {
                    r.clone_area(
                        &name,
                        &mut address,
                        address_spec,
                        info.protection,
                        transferred,
                    )
                })
                .map_or(i64::from(haiku_abi::B_ERROR), i64::from)
        }
        LoaderRequest::InstallTeamDebugger { team, port } => {
            i64::from(debugger::install(team, port))
        }
    }
}

/// Acknowledges, reads, handles and answers the request pending for
/// thread `tid`.
fn serve(tid: i32) {
    let Some(conn) = servercalls::server_addr().and_then(sock::connect) else {
        return;
    };
    let fd = conn.raw();
    let mut conn = Some(conn);
    let length = send(
        fd,
        ServercallId::RequestAck,
        &[proc::pid().into(), tid.into()],
    );
    let length = length
        .and_then(|l| usize::try_from(l).ok())
        .filter(|&l| l > 0 && l <= MAX_LOADER_REQUEST);
    if let Some(length) = length {
        let mut buf = [0u8; MAX_LOADER_REQUEST];
        if send(
            fd,
            ServercallId::RequestRead,
            &[servercalls::ptr_mut(buf.as_mut_ptr())],
        )
        .is_some_and(|r| r >= 0)
        {
            let result = match LoaderRequest::parse(buf.get(..length).unwrap_or_default()) {
                Some(request) => match conn.take() {
                    Some(owned) => {
                        let saved = servercalls::use_socket(owned);
                        let result = handle(request);
                        conn = servercalls::restore_socket(saved);
                        result
                    }
                    None => protocol::NO_SERVER,
                },
                None => protocol::NO_SERVER,
            };
            let _ = send(fd, ServercallId::RequestReply, &[result]);
        }
    }
    sock::send_all(
        fd,
        &protocol::request(ServercallId::Disconnect, &[]).encode(),
    );
    if let Some(conn) = conn {
        conn.close();
    }
}

extern "C" fn request_thread(_arg: *mut c_void) -> *mut c_void {
    // A loader thread: every signal stays blocked (the guest's go to its
    // own threads), and it has guest TLS for the monika code it runs.
    signals::reset_after_leave();
    tls::init(proc::tid(), 0, std::ptr::null_mut());
    let fd = READ_END.load(Ordering::Relaxed);
    loop {
        let mut tid = [0u8; 4];
        let mut got = 0usize;
        while let Some(rest) = tid.get_mut(got..).filter(|r| !r.is_empty()) {
            match sock::receive(fd, rest) {
                Received::Bytes(n) if n > 0 => got = got.saturating_add(n),
                Received::Interrupted => {}
                _ => return std::ptr::null_mut(),
            }
        }
        serve(i32::from_ne_bytes(tid));
    }
}

/// The pipe's two ends, owned; `READ_END` and `WRITE_END` are their
/// numbers for the handler and the request thread.
static PIPE: std::sync::Mutex<Option<(sock::Conn, sock::Conn)>> = std::sync::Mutex::new(None);

fn start() -> bool {
    let Some((read, write)) = sock::pipe() else {
        return false;
    };
    READ_END.store(read.raw(), Ordering::Relaxed);
    WRITE_END.store(write.raw(), Ordering::Relaxed);
    let old = PIPE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .replace((read, write));
    // In a forked child, the parent's pipe (its thread did not come along).
    if let Some((old_read, old_write)) = old {
        old_read.close();
        old_write.close();
    }
    thread::spawn_loader_thread(request_thread, std::ptr::null_mut())
}

/// Starts the request thread and installs the handler
/// (`loader_init_requests`).
pub fn init() -> bool {
    start() && signals::install(request_signal(), handler, libc::SA_RESTART)
}

/// In a forked child: a pipe and a request thread of its own (the parent's
/// thread did not come along, and its pipe is the parent's).
pub fn after_fork() {
    start();
}
