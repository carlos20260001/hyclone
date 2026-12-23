//! Memory mappings the loader makes for itself and the guest.

use std::{ffi::c_void, os::fd::AsRawFd};

/// An anonymous private mapping of `len` bytes with `prot`; `None` if it
/// fails. The mapping is the caller's; nothing else knows of it.
pub fn map_anonymous(len: usize, prot: i32, stack: bool) -> Option<*mut c_void> {
    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | if stack { libc::MAP_STACK } else { 0 };
    // SAFETY: a new mapping at an address the kernel chooses; it cannot
    // alias anything the program holds.
    let address = unsafe { libc::mmap(std::ptr::null_mut(), len, prot, flags, -1, 0) };
    (address != libc::MAP_FAILED).then_some(address)
}

/// Changes the protection of `[address, address + len)`. Cannot check that
/// the range is the caller's to change: the loader calls it on mappings it
/// made (the commpage, thread stacks).
pub fn protect(address: *mut c_void, len: usize, prot: i32) -> bool {
    // SAFETY: mprotect only changes page permissions of the caller's own
    // mapping (see above); it does not create or free memory.
    unsafe { libc::mprotect(address, len, prot) == 0 }
}

/// Unmaps `[address, address + len)`, a mapping the caller made and no
/// longer uses (a joined thread's stack). Cannot check that nothing still
/// points into it.
pub fn unmap(address: *mut c_void, len: usize) {
    // SAFETY: the caller's own mapping, unused from now on (see above).
    unsafe { libc::munmap(address, len) };
}

/// Maps `file` shared over `[address, address + len)` with `prot`
/// (`MAP_FIXED`): after `fork`, the child replaces its private copy of a
/// shared area with the area's file again (`loader_fork.cpp`). Cannot check
/// that the range is that area: the server's area table says so.
pub fn map_file_over(address: *mut c_void, len: usize, prot: i32, file: &std::fs::File) -> bool {
    // SAFETY: MAP_FIXED replaces the child's copy of the area, which only
    // guest code uses, with the same pages of the area's file; the loader
    // holds no reference into it.
    let result = unsafe {
        libc::mmap(
            address,
            len,
            prot,
            libc::MAP_FIXED | libc::MAP_SHARED,
            file.as_raw_fd(),
            0,
        )
    };
    result != libc::MAP_FAILED
}

/// Copies `len` bytes of this process's memory at `address` without
/// faulting: `None` where it is not readable (`process_vm_readv` on
/// itself). For the debugger nub, which reads what a debugger asks for.
pub fn copy_own(address: usize, len: usize) -> Option<Vec<u8>> {
    let mut out = vec![0u8; len];
    let local = libc::iovec {
        iov_base: out.as_mut_ptr().cast(),
        iov_len: len,
    };
    let remote = libc::iovec {
        iov_base: std::ptr::without_provenance_mut(address),
        iov_len: len,
    };
    // SAFETY: the local iovec covers `out`, live and len bytes long; the
    // kernel reads the remote range through the process's page tables and
    // fails instead of faulting where it is not mapped.
    let n = unsafe {
        libc::process_vm_readv(libc::getpid(), &raw const local, 1, &raw const remote, 1, 0)
    };
    (usize::try_from(n).ok() == Some(len)).then_some(out)
}

/// Writes `bytes` into a mapping the loader made (`map_anonymous`) at
/// `offset`. Cannot check that `base` is such a mapping of at least
/// `offset + bytes.len()` bytes; checks the arithmetic.
pub fn fill(base: *mut c_void, offset: usize, bytes: &[u8]) -> bool {
    if offset.checked_add(bytes.len()).is_none() {
        return false;
    }
    // SAFETY: the caller's own fresh mapping, large enough (see above); the
    // source is a loader buffer, so they cannot overlap.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), base.cast::<u8>().add(offset), bytes.len());
    }
    true
}

/// Writes `value` at `offset` in a mapping the loader made. Cannot check
/// that `base` is such a mapping with room for a `T` there; checks the
/// arithmetic.
pub fn put<T: Copy>(base: *mut c_void, offset: usize, value: T) -> bool {
    if offset.checked_add(size_of::<T>()).is_none() {
        return false;
    }
    // SAFETY: the caller's own mapping with room for a T at offset (see
    // above); unaligned writes are allowed.
    unsafe {
        base.cast::<u8>()
            .add(offset)
            .cast::<T>()
            .write_unaligned(value)
    };
    true
}
