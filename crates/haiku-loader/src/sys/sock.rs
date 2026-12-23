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

/// The lowest number the loader's descriptors take (`F_DUPFD_CLOEXEC`
/// from here), so they stay above the guest's.
fn floor() -> RawFd {
    // SAFETY: sysconf has no preconditions.
    let max = RawFd::try_from(unsafe { libc::sysconf(libc::_SC_OPEN_MAX) }).unwrap_or(1024);
    max.saturating_sub(1024).max(64)
}

/// Moves a descriptor this function owns to the loader's range
/// (close-on-exec), closing the original; the original if no number is
/// free there. One `fcntl`, so no other thread can take the number between
/// a probe and the move.
fn adopt(fd: RawFd) -> Conn {
    // SAFETY: `fd` is a descriptor the caller just created and hands over;
    // F_DUPFD_CLOEXEC makes a new one, after which the original is closed.
    unsafe {
        let high = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, floor());
        if high < 0 {
            return Conn(fd);
        }
        libc::close(fd);
        Conn(high)
    }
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
pub mod slot {
    use super::{Cell, Conn, RawFd};

    thread_local! {
        static FD: Cell<RawFd> = const { Cell::new(-1) };
    }

    /// The connection's number, if there is one.
    pub fn get() -> Option<RawFd> {
        let fd = FD.get();
        (fd >= 0).then_some(fd)
    }

    /// Puts `conn` in the slot; returns what was there.
    pub fn replace(conn: Option<Conn>) -> Option<Conn> {
        let old = FD.replace(conn.map_or(-1, |c| c.0));
        (old >= 0).then_some(Conn(old))
    }

    /// Takes the connection out.
    pub fn take() -> Option<Conn> {
        replace(None)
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
