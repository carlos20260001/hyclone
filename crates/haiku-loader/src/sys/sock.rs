//! The server's socket, with system calls only: these run in signal
//! handlers too (`interrupt_call` from the kill handler), so nothing here
//! allocates or locks.

use std::os::fd::RawFd;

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

/// A new connected stream socket to `addr` (close-on-exec), or `None`.
/// Async-signal-safe.
pub fn connect(addr: &Addr) -> Option<RawFd> {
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
                return Some(fd);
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

/// Closes `fd`, a descriptor the caller owns.
pub fn close(fd: RawFd) {
    // SAFETY: the caller's own descriptor, not used after this.
    unsafe { libc::close(fd) };
}

/// Moves `fd` to the highest free descriptor number (the loader's
/// protected range, `loader_is_protected_fd`) and marks it close-on-exec.
/// Returns the new number, or `fd` if no higher one is free.
pub fn move_high(fd: RawFd) -> RawFd {
    // SAFETY: sysconf, fcntl(F_GETFD) probe descriptor numbers; dup2 onto a
    // free number creates a new descriptor this function owns, after which
    // the old one (the caller's) is closed.
    unsafe {
        let max = RawFd::try_from(libc::sysconf(libc::_SC_OPEN_MAX)).unwrap_or(1024);
        let mut target = max.saturating_sub(1);
        while target > fd && libc::fcntl(target, libc::F_GETFD) != -1 {
            target = target.saturating_sub(1);
        }
        if target <= fd {
            return fd;
        }
        if libc::dup2(fd, target) < 0 {
            return fd;
        }
        libc::close(fd);
        libc::fcntl(target, libc::F_SETFD, libc::FD_CLOEXEC);
        target
    }
}

/// A pipe (close-on-exec) for the request handler: (read end, write end).
pub fn pipe() -> Option<(RawFd, RawFd)> {
    let mut fds = [-1 as RawFd; 2];
    // SAFETY: pipe2 writes two descriptors into the local array.
    let r = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
    (r == 0).then_some((fds[0], fds[1]))
}
