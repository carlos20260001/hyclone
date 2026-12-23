//! Guest memory: what hostcalls read and write through the pointers monika
//! and runtime_loader pass.
//!
//! Every access is a copy by the host kernel (`process_vm_readv` and
//! `process_vm_writev` on this process), as the system's kernel copies user
//! memory with `user_memcpy`: a bad pointer is an error (`None`, `false`;
//! the hostcalls answer `B_BAD_ADDRESS`), never a fault in the loader, and
//! no Rust reference is ever made to memory guest threads may be writing.
//! Only the mutex word ([`Word`]) is used in place, atomically, as the
//! system's user mutexes are.

use std::{
    ffi::{c_char, c_void},
    mem::MaybeUninit,
    sync::atomic::{AtomicI32, Ordering},
};

/// Copies `len` bytes at `address` into `buf`: how many came.
fn read_into(address: usize, buf: *mut u8, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let local = libc::iovec {
        iov_base: buf.cast(),
        iov_len: len,
    };
    let remote = libc::iovec {
        iov_base: std::ptr::with_exposed_provenance_mut(address),
        iov_len: len,
    };
    // SAFETY: the local iovec covers `len` writable bytes at `buf` (the
    // callers' buffers); the kernel reads the remote range through the page
    // tables and stops where it is not readable.
    let n = unsafe {
        libc::process_vm_readv(libc::getpid(), &raw const local, 1, &raw const remote, 1, 0)
    };
    usize::try_from(n).unwrap_or(0)
}

/// Copies `len` bytes from `data` to `address`: how many went.
fn write_from(address: usize, data: *const u8, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let local = libc::iovec {
        iov_base: data.cast_mut().cast(),
        iov_len: len,
    };
    let remote = libc::iovec {
        iov_base: std::ptr::with_exposed_provenance_mut(address),
        iov_len: len,
    };
    // SAFETY: the local iovec covers `len` readable bytes at `data` (the
    // kernel reads them, so padding bytes are fine); the kernel writes the
    // remote range and stops where it is not writable.
    let n = unsafe {
        libc::process_vm_writev(libc::getpid(), &raw const local, 1, &raw const remote, 1, 0)
    };
    usize::try_from(n).unwrap_or(0)
}

/// Whether copies of the process's own memory work here: a seccomp
/// profile that refuses `process_vm_readv` (some container defaults may)
/// would make every guest pointer look bad. Checked once at start-up.
pub fn copies_work() -> bool {
    let probe: u64 = 0x5a5a_5a5a_5a5a_5a5a;
    let mut out = [0u8; 8];
    read_into((&raw const probe).addr(), out.as_mut_ptr(), out.len()) == out.len()
        && u64::from_ne_bytes(out) == probe
}

/// Types valid for any bit pattern, which may be copied in from the guest.
///
/// # Safety
///
/// Every bit pattern of `size_of::<Self>()` bytes is a valid `Self`.
pub unsafe trait Plain: Copy {}

// SAFETY: integers and raw pointers accept every bit pattern.
unsafe impl Plain for i32 {}
// SAFETY: as above.
unsafe impl Plain for u32 {}
// SAFETY: as above.
unsafe impl Plain for i64 {}
// SAFETY: as above.
unsafe impl Plain for *const c_char {}
// SAFETY: plain integers and raw pointers, and an `Option` of a function
// pointer, whose every bit pattern is valid (null is `None`; function
// pointers have no other validity requirement).
unsafe impl Plain for hyclone_loader_core::abi::ThreadCreationAttributes {}

/// Reads a `T` at `ptr`; `None` for null or memory that is not readable.
pub fn read<T: Plain>(ptr: *const T) -> Option<T> {
    if ptr.is_null() {
        return None;
    }
    let mut value = MaybeUninit::<T>::uninit();
    let size = size_of::<T>();
    (read_into(ptr.addr(), value.as_mut_ptr().cast(), size) == size).then(|| {
        // SAFETY: all size_of::<T>() bytes were written by the read, and
        // `T: Plain` accepts any bit pattern.
        unsafe { value.assume_init() }
    })
}

/// Writes `value` at `ptr`; false for null or memory that is not writable.
pub fn write<T: Copy>(ptr: *mut T, value: T) -> bool {
    !ptr.is_null()
        && write_from(ptr.addr(), (&raw const value).cast(), size_of::<T>()) == size_of::<T>()
}

/// Copies `len` bytes at `ptr`; `None` for null with a non-zero length or
/// memory that is not readable.
pub fn bytes(ptr: *const c_void, len: usize) -> Option<Vec<u8>> {
    if len == 0 {
        return Some(Vec::new());
    }
    if ptr.is_null() || isize::try_from(len).is_err() {
        return None;
    }
    let mut out = vec![0u8; len];
    (read_into(ptr.addr(), out.as_mut_ptr(), len) == len).then_some(out)
}

/// Writes `data` at `ptr`; false for null with data to write or memory that
/// is not writable.
pub fn write_bytes(ptr: *mut c_void, data: &[u8]) -> bool {
    data.is_empty()
        || (!ptr.is_null() && write_from(ptr.addr(), data.as_ptr(), data.len()) == data.len())
}

/// The NUL-terminated string at `ptr`, at most `max` bytes (cut there);
/// `None` for null, or memory that ends before the terminator.
pub fn cstr(ptr: *const c_char, max: usize) -> Option<Vec<u8>> {
    if ptr.is_null() {
        return None;
    }
    let mut out = Vec::new();
    let mut at = ptr.addr();
    let mut chunk = [0u8; 256];
    while out.len() < max {
        // Up to the next page boundary, so a string that ends just before
        // an unmapped page is read whole.
        let to_page = 4096usize.saturating_sub(at % 4096);
        let want = chunk.len().min(to_page).min(max.saturating_sub(out.len()));
        let got = read_into(at, chunk.as_mut_ptr(), want);
        if got == 0 {
            return None;
        }
        let part = chunk.get(..got)?;
        if let Some(end) = part.iter().position(|&b| b == 0) {
            out.extend_from_slice(part.get(..end)?);
            return Some(out);
        }
        out.extend_from_slice(part);
        at = at.checked_add(got)?;
    }
    Some(out)
}

/// `count` strings from the pointer array at `ptr`; `None` if the array or
/// an entry cannot be read.
pub fn strings(ptr: *const *const c_char, count: usize, max: usize) -> Option<Vec<Vec<u8>>> {
    (0..count)
        .map(|i| cstr(read(ptr.wrapping_add(i))?, max))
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

/// The guest's `int32` mutex word at an address, used atomically in place
/// (`hyclone_loader_core::usermutex::Word`).
#[derive(Debug, Clone, Copy)]
pub struct Word(*mut i32);

impl Word {
    /// The word at `ptr`: `None` unless non-null, 4-aligned and readable
    /// now. What this cannot check is that the guest keeps the page mapped
    /// and writable while the loader uses the word (between this check and
    /// the operations under the mutex table's lock): the guest's own atomic
    /// operation on the word came just before the call, and a guest that
    /// unmaps it meanwhile faults as it would on the system.
    pub fn new(ptr: *mut i32) -> Option<Self> {
        let aligned = !ptr.is_null() && ptr.addr().is_multiple_of(4);
        (aligned && read(ptr.cast_const()).is_some()).then_some(Self(ptr))
    }

    fn atomic(&self) -> &AtomicI32 {
        // SAFETY: non-null, aligned and mapped (checked by `new`, see there
        // for what it cannot check); the guest's mutex word is only ever
        // accessed atomically by the guest and the loader.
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
