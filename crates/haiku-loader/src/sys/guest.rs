//! Guest memory: what hostcalls read and write through the pointers monika
//! and runtime_loader pass.
//!
//! None of these functions can check that a non-null pointer is valid:
//! the guest's syscall layer passes them, as a program passes pointers to
//! a kernel, and a bad one faults in the guest's thread as it would on the
//! system. They check for null and length overflow, copy once, and keep
//! nothing.

use std::{
    ffi::{c_char, c_void},
    sync::atomic::{AtomicI32, Ordering},
};

/// Reads a `T` at `ptr`; `None` for null. Cannot check that `ptr` points
/// to a live, aligned `T`.
pub fn read<T: Copy>(ptr: *const T) -> Option<T> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: not null; that it is a valid, aligned T is the guest's
    // promise (see the module documentation). The value is copied out.
    Some(unsafe { ptr.read_unaligned() })
}

/// Writes `value` at `ptr`; false for null. Cannot check that `ptr` points
/// to writable memory for a `T`.
pub fn write<T: Copy>(ptr: *mut T, value: T) -> bool {
    if ptr.is_null() {
        return false;
    }
    // SAFETY: not null; the guest promises room for a T there.
    unsafe { ptr.write_unaligned(value) };
    true
}

/// Copies `len` bytes at `ptr`; `None` for null with a non-zero length.
pub fn bytes(ptr: *const c_void, len: usize) -> Option<Vec<u8>> {
    if len == 0 {
        return Some(Vec::new());
    }
    if ptr.is_null() || isize::try_from(len).is_err() {
        return None;
    }
    // SAFETY: not null and len fits an isize; that len bytes are readable
    // there is the guest's promise. The slice lives only for the copy.
    Some(unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) }.to_vec())
}

/// Writes `data` at `ptr`; false for null with data to write.
pub fn write_bytes(ptr: *mut c_void, data: &[u8]) -> bool {
    if data.is_empty() {
        return true;
    }
    if ptr.is_null() {
        return false;
    }
    // SAFETY: not null; the guest promises data.len() writable bytes, which
    // cannot overlap `data` (a loader buffer).
    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.cast::<u8>(), data.len()) };
    true
}

/// The NUL-terminated string at `ptr`, at most `max` bytes (cut there);
/// `None` for null.
pub fn cstr(ptr: *const c_char, max: usize) -> Option<Vec<u8>> {
    if ptr.is_null() {
        return None;
    }
    let mut out = Vec::new();
    let mut at = ptr.cast::<u8>();
    while out.len() < max {
        // SAFETY: not null; the guest promises a terminated string, read one
        // byte at a time up to the terminator or `max`.
        let byte = unsafe { at.read() };
        if byte == 0 {
            break;
        }
        out.push(byte);
        // SAFETY: the next byte of the same string (not past its
        // terminator, which ends the loop).
        at = unsafe { at.add(1) };
    }
    Some(out)
}

/// `count` strings from the pointer array at `ptr`; `None` for null or a
/// null entry.
pub fn strings(ptr: *const *const c_char, count: usize, max: usize) -> Option<Vec<Vec<u8>>> {
    (0..count)
        .map(|i| {
            let entry = read(ptr.wrapping_add(i))?;
            cstr(entry, max)
        })
        .collect()
}

/// The strings of a null-terminated pointer array (an `envp`), at most
/// `limit` of them.
pub fn string_list(ptr: *const *const c_char, limit: usize, max: usize) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    while out.len() < limit {
        match read(ptr.wrapping_add(out.len())) {
            Some(entry) if !entry.is_null() => match cstr(entry, max) {
                Some(s) => out.push(s),
                None => break,
            },
            _ => break,
        }
    }
    out
}

/// The guest's `int32` mutex word at an address, used atomically
/// (`hyclone_loader_core::usermutex::Word`).
#[derive(Debug, Clone, Copy)]
pub struct Word(*mut i32);

impl Word {
    /// The word at `ptr`; `None` unless non-null and 4-aligned. Cannot check
    /// that the guest keeps the memory mapped while it waits on it, which
    /// the system's user mutexes also leave to the program.
    pub fn new(ptr: *mut i32) -> Option<Self> {
        (!ptr.is_null() && ptr.addr().is_multiple_of(4)).then_some(Self(ptr))
    }

    fn atomic(&self) -> &AtomicI32 {
        // SAFETY: non-null and aligned (checked by `new`); the guest's
        // mutex word is only ever accessed atomically by the guest and the
        // loader, as the C++ loader's std::atomic cast assumed.
        unsafe { AtomicI32::from_ptr(self.0) }
    }
}

impl hyclone_loader_core::usermutex::Word for Word {
    fn fetch_or(&self, bits: i32) -> i32 {
        self.atomic().fetch_or(bits, Ordering::SeqCst)
    }

    fn fetch_and(&self, bits: i32) -> i32 {
        self.atomic().fetch_and(bits, Ordering::SeqCst)
    }
}
