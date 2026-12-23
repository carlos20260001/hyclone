//! Host directory streams for the guest's `readdir` (`loader_readdir.cpp`).
//!
//! A stream reads a duplicate of the guest's descriptor that the loader
//! owns (sharing its offset, as the guest's own stream would), so closing a
//! stream never closes a number the guest or another thread may hold.

use std::{
    ffi::CStr,
    os::fd::{IntoRawFd, OwnedFd},
};

/// An open host directory stream over a loader-owned descriptor.
#[derive(Debug)]
pub struct Dir(*mut libc::DIR);

// SAFETY: a DIR is used by one thread at a time: the directory table hands
// a stream out to one caller (`dirs.rs`).
unsafe impl Send for Dir {}

/// An entry read from a stream: its name and the position before it.
#[derive(Debug)]
pub struct Entry {
    /// The name.
    pub name: Vec<u8>,
    /// The position to go back to if the entry does not fit.
    pub before: libc::c_long,
}

/// A duplicate of the guest's descriptor `fd` in the loader's range (above
/// the guest's descriptors), close-on-exec; `None` if `fd` is not open.
/// Duplicating any number is harmless: the copy is the loader's own.
pub fn duplicate(fd: i32) -> Option<OwnedFd> {
    // SAFETY: sysconf has no preconditions.
    let max = i32::try_from(unsafe { libc::sysconf(libc::_SC_OPEN_MAX) }).unwrap_or(1024);
    let floor = max.saturating_sub(1024).max(64);
    // SAFETY: F_DUPFD_CLOEXEC creates a new descriptor, owned from here.
    let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, floor) };
    // SAFETY: `copy` is a new descriptor nothing else owns.
    (copy >= 0).then(|| unsafe { <OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(copy) })
}

impl Dir {
    /// `fdopendir` over `fd`, which the stream then owns; `None` if it is
    /// not a directory.
    pub fn open(fd: OwnedFd) -> Option<Self> {
        let raw = fd.into_raw_fd();
        // SAFETY: fdopendir takes the descriptor, owned (given up by `fd`);
        // on failure it stays open and is closed here.
        let dir = unsafe { libc::fdopendir(raw) };
        if dir.is_null() {
            // SAFETY: `raw` was given up by `fd` and fdopendir did not take
            // it.
            unsafe { libc::close(raw) };
            return None;
        }
        Some(Self(dir))
    }

    /// The next entry, or `None` at the end.
    pub fn read(&mut self) -> Option<Entry> {
        // SAFETY: `self.0` is a live stream; readdir's entry is valid until
        // the next call on it, and its name is copied at once.
        unsafe {
            let before = libc::telldir(self.0);
            let entry = libc::readdir(self.0);
            if entry.is_null() {
                return None;
            }
            Some(Entry {
                name: CStr::from_ptr((*entry).d_name.as_ptr()).to_bytes().to_vec(),
                before,
            })
        }
    }

    /// Goes back to `position` (from [`Entry::before`]).
    pub fn seek(&mut self, position: libc::c_long) {
        // SAFETY: a live stream and a position telldir gave for it.
        unsafe { libc::seekdir(self.0, position) };
    }

    /// Back to the first entry.
    pub fn rewind(&mut self) {
        // SAFETY: a live stream.
        unsafe { libc::rewinddir(self.0) };
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        // SAFETY: the stream is live and dropped once; closedir closes the
        // loader's own duplicate.
        unsafe { libc::closedir(self.0) };
    }
}

/// Closes the guest's descriptor `fd`, as monika's `close` asks when it had
/// a stream (`closedir` closed it in the C++ loader). The number is the
/// guest's: closing it is the guest's own request, and the loader's
/// descriptors are refused (they are in the protected range, `limit`).
pub fn close_guest(fd: i32, limit: i32) -> bool {
    if fd < 0 || fd >= limit {
        return false;
    }
    // SAFETY: a guest descriptor below the loader's range, closed on the
    // guest's request; no loader object owns it.
    unsafe { libc::close(fd) == 0 }
}
