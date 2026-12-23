//! Host directory streams for the guest's `readdir` (`loader_readdir.cpp`).

use std::{ffi::CStr, os::fd::RawFd};

/// An open host directory stream over a guest descriptor. The stream owns
/// the descriptor once opened (closing it closes the descriptor), as
/// `fdopendir` does.
#[derive(Debug)]
pub struct Dir(*mut libc::DIR);

// SAFETY: a DIR is only used under the directory table's lock, one thread
// at a time.
unsafe impl Send for Dir {}

/// An entry read from a stream: its name and the position before it.
#[derive(Debug)]
pub struct Entry {
    /// The name.
    pub name: Vec<u8>,
    /// The position to go back to if the entry does not fit.
    pub before: libc::c_long,
}

impl Dir {
    /// `fdopendir(fd)`; `None` if `fd` is not a directory.
    pub fn open(fd: RawFd) -> Option<Self> {
        // SAFETY: fdopendir takes the descriptor; null on failure.
        let dir = unsafe { libc::fdopendir(fd) };
        (!dir.is_null()).then_some(Self(dir))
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
        // SAFETY: the stream is live and dropped once; closedir also closes
        // its descriptor, as the C++ loader's table did.
        unsafe { libc::closedir(self.0) };
    }
}

/// `dup(fd)`.
pub fn dup(fd: RawFd) -> RawFd {
    // SAFETY: dup creates a new descriptor or fails.
    unsafe { libc::dup(fd) }
}

/// `dup2(from, to)`.
pub fn dup2(from: RawFd, to: RawFd) {
    // SAFETY: dup2 replaces `to` with a copy of `from`; both are the
    // guest's numbers, as in the C++ loader's dupdir.
    unsafe { libc::dup2(from, to) };
}
