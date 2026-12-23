//! The server's socket and the request pipe, with system calls only: these
//! run in signal handlers too (`interrupt_call` from the kill handler), so
//! nothing here allocates or locks.
//!
//! Descriptors the loader opens are [`Conn`]s, owned values (not `Clone`)
//! that only [`Conn::close`] closes, or the calling thread's connection
//! slot ([`slot`]), which owns the one it holds. Both live at the top of the
//! descriptor table (the loader's protected range).

use std::{cell::Cell, os::fd::RawFd};

use hyclone_loader_core::protocol::Received;

/// The server's address, built once.
#[derive(Clone, Copy)]
pub struct Addr(libc::sockaddr_un);

impl std::fmt::Debug for Addr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Addr")
    }
}

impl Addr {
    /// The address of the socket at `path`; `None` if it does not fit.
    pub fn new(path: &[u8]) -> Option<Self> {
        // SAFETY: sockaddr_un is plain integers; all zero is a valid value.
        let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        addr.sun_family = libc::sa_family_t::try_from(libc::AF_UNIX).ok()?;
        if path.len() >= addr.sun_path.len() {
            return None;
        }
        for (slot, &byte) in addr.sun_path.iter_mut().zip(path) {
            *slot = libc::c_char::from_ne_bytes([byte]);
        }
        Some(Self(addr))
    }
}

/// A descriptor the loader opened and owns. Not `Clone`; never closed
/// implicitly (no `Drop`, so a thread-local slot needs no destructor).
#[derive(Debug)]
pub struct Conn(RawFd);

impl Conn {
    /// The descriptor number, for reads and writes.
    pub fn raw(&self) -> RawFd {
        self.0
    }

    /// Closes it.
    pub fn close(self) {
        // SAFETY: the loader's own descriptor, owned by `self`, which is
        // consumed: nothing uses the number after.
        unsafe { libc::close(self.0) };
    }
}

/// The share of the descriptor table kept for the loader, at its top: one
/// eighth (128 of the usual 1024). The guest has the rest; monika refuses
/// `close` and `dup2` on numbers from the floor up (`is_protected_fd`).
const LOADER_SHARE: RawFd = 8;

static FLOOR: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// The lowest number of the loader's range (`F_DUPFD_CLOEXEC` from here):
/// the top eighth of the table as the soft limit was at the first call
/// (start-up), so it does not move if the guest changes the limit.
pub fn floor() -> RawFd {
    let known = FLOOR.load(std::sync::atomic::Ordering::Relaxed);
    if known >= 0 {
        return known;
    }
    // SAFETY: sysconf has no preconditions.
    let max = RawFd::try_from(unsafe { libc::sysconf(libc::_SC_OPEN_MAX) }).unwrap_or(1024);
    let floor = max.saturating_sub(max / LOADER_SHARE).max(3);
    FLOOR.store(floor, std::sync::atomic::Ordering::Relaxed);
    floor
}

/// A new descriptor for the open file of `fd` in the loader's range,
/// close-on-exec, or -1 when the range is full or `fd` is not open. One
/// `fcntl`: no other thread can take the number between a probe and the
/// move.
pub(super) fn dup_high(fd: RawFd) -> RawFd {
    // SAFETY: F_DUPFD_CLOEXEC creates a new descriptor (owned by the
    // caller) or fails; it touches no memory.
    unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, floor()) }
}

/// Moves a descriptor this function owns to the loader's range
/// (close-on-exec), closing the original; the original if no number is
/// free there. One `fcntl`, so no other thread can take the number between
/// a probe and the move.
fn adopt(fd: RawFd) -> Conn {
    let high = dup_high(fd);
    if high < 0 {
        return Conn(fd);
    }
    // SAFETY: `fd` is the caller's, handed over and replaced by `high`.
    unsafe { libc::close(fd) };
    Conn(high)
}

/// A new connected stream socket to `addr`, in the loader's range, or
/// `None`. Async-signal-safe.
pub fn connect(addr: &Addr) -> Option<Conn> {
    // SAFETY: socket creates a new descriptor this function owns; connect
    // reads the address for the call; on failure the descriptor is closed.
    unsafe {
        let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return None;
        }
        loop {
            let size = libc::socklen_t::try_from(size_of::<libc::sockaddr_un>()).unwrap_or(0);
            let r = libc::connect(fd, (&raw const addr.0).cast(), size);
            if r == 0 {
                return Some(adopt(fd));
            }
            if super::errno() != libc::EINTR {
                libc::close(fd);
                return None;
            }
        }
    }
}

/// Writes all of `bytes` to `fd`, retrying after interruptions.
pub fn send_all(fd: RawFd, bytes: &[u8]) -> bool {
    let mut sent = 0usize;
    while let Some(rest) = bytes.get(sent..).filter(|r| !r.is_empty()) {
        // SAFETY: `rest` is a live buffer for the call.
        let n = unsafe { libc::write(fd, rest.as_ptr().cast(), rest.len()) };
        match usize::try_from(n) {
            Ok(n) if n > 0 => sent = sent.saturating_add(n),
            _ if n < 0 && super::errno() == libc::EINTR => {}
            _ => return false,
        }
    }
    true
}

/// One read from `fd` into `buf`.
pub fn receive(fd: RawFd, buf: &mut [u8]) -> Received {
    // SAFETY: `buf` is a live, writable buffer for the call.
    let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
    match usize::try_from(n) {
        Ok(n) => Received::Bytes(n),
        Err(_) if super::errno() == libc::EINTR => Received::Interrupted,
        Err(_) => Received::Failed,
    }
}

/// A pipe in the loader's range (close-on-exec): (read end, write end).
pub fn pipe() -> Option<(Conn, Conn)> {
    let mut fds = [-1 as RawFd; 2];
    // SAFETY: pipe2 writes two new descriptors, owned from here, into the
    // local array.
    let r = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
    (r == 0).then(|| (adopt(fds[0]), adopt(fds[1])))
}

/// The calling thread's server connection: the slot owns the descriptor it
/// holds (-1: none).
///
/// A call made while another is waiting for its reply on the same thread
/// (a guest handler's, or one after a handler jumped out of the wait)
/// *steals* the connection ([`slot::steal`]): the waiting call's reply is
/// read now and put in a pipe that takes the connection's number, and the
/// socket itself moves to a number of its own. A waiting call that comes
/// back reads its reply from the pipe and puts the socket back
/// ([`slot::restore`]); one that never comes back leaves the swap in
/// place, and later calls use the moved socket.
pub mod slot {
    use super::{Cell, Conn, RawFd};

    thread_local! {
        static FD: Cell<RawFd> = const { Cell::new(-1) };
        /// While stolen: the socket's own number (the slot's number is the
        /// pipe's then).
        static MOVED: Cell<RawFd> = const { Cell::new(-1) };
    }

    /// The connection's number, if there is one: the socket's, also while
    /// stolen.
    pub fn get() -> Option<RawFd> {
        let moved = MOVED.get();
        if moved >= 0 {
            return Some(moved);
        }
        let fd = FD.get();
        (fd >= 0).then_some(fd)
    }

    /// Whether the connection is stolen.
    pub fn stolen() -> bool {
        MOVED.get() >= 0
    }

    /// Puts `conn` in the slot; returns what was there (the socket, the
    /// pipe closed, if it was stolen).
    pub fn replace(conn: Option<Conn>) -> Option<Conn> {
        let moved = MOVED.replace(-1);
        let old = FD.replace(conn.map_or(-1, |c| c.0));
        if moved >= 0 {
            if old >= 0 {
                Conn(old).close();
            }
            return Some(Conn(moved));
        }
        (old >= 0).then_some(Conn(old))
    }

    /// Takes the connection out.
    pub fn take() -> Option<Conn> {
        replace(None)
    }

    /// Steals the connection for a call made while another waits on it:
    /// `rest` (the waiting call's unread reply bytes) goes into a pipe that
    /// replaces the connection's number, and the socket moves to a number
    /// of its own. False if it cannot (the connection is left as it was).
    pub fn steal(rest: &[u8]) -> bool {
        let fd = FD.get();
        if fd < 0 || MOVED.get() >= 0 {
            return MOVED.get() >= 0;
        }
        let moved = super::dup_high(fd);
        if moved < 0 {
            return false;
        }
        let mut pipe = [-1 as RawFd; 2];
        // SAFETY: pipe2 writes two new descriptors into the local array;
        // the write end gets the bytes and is closed; dup3 puts the read
        // end over the connection's number (the socket stays open as
        // `moved`), then the read end's own number is closed. Only this
        // thread uses these numbers (its own slot).
        unsafe {
            if libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
                libc::close(moved);
                return false;
            }
            let written = super::send_all(pipe[1], rest);
            libc::close(pipe[1]);
            if !written || libc::dup3(pipe[0], fd, libc::O_CLOEXEC) < 0 {
                libc::close(pipe[0]);
                libc::close(moved);
                return false;
            }
            libc::close(pipe[0]);
        }
        MOVED.set(moved);
        true
    }

    /// The waiting call came back and read its reply: the socket takes its
    /// number again.
    pub fn restore() {
        let moved = MOVED.replace(-1);
        let fd = FD.get();
        if moved < 0 || fd < 0 {
            return;
        }
        // SAFETY: dup3 puts the socket back over the pipe's number (closing
        // the pipe), then the socket's temporary number is closed; both are
        // this thread's slot's own.
        unsafe {
            libc::dup3(moved, fd, libc::O_CLOEXEC);
            libc::close(moved);
        }
    }

    /// Shuts the connection down in both directions without closing it:
    /// the server sees it end, and a read in progress on this thread ends
    /// (no other descriptor can take its number, since it stays open until
    /// its owner closes it). Async-signal-safe.
    pub fn shutdown() {
        if let Some(fd) = get() {
            // SAFETY: shutdown acts on the slot's own socket and touches no
            // memory.
            unsafe { libc::shutdown(fd, libc::SHUT_RDWR) };
        }
    }
}
