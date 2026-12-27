//! Memory mappings the loader makes for itself and the guest.
//!
//! A [`Mapping`] is a range the loader mapped itself: only it can be
//! filled, protected or unmapped, so safe code cannot point these at
//! memory someone else owns. Ranges are checked against the mapping.

use std::{ffi::c_void, os::fd::AsRawFd};

/// An anonymous private mapping the loader made and owns. It is never
/// unmapped implicitly (the commpage and the argument block live as long
/// as the process); [`Mapping::unmap`] consumes it.
#[derive(Debug)]
pub struct Mapping {
    address: usize,
    len: usize,
}

impl Mapping {
    /// A new anonymous private mapping of `len` bytes with `prot` (a stack
    /// when `stack`); `None` if it fails.
    pub fn anonymous(len: usize, prot: i32, stack: bool) -> Option<Self> {
        let flags =
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | if stack { libc::MAP_STACK } else { 0 };
        // SAFETY: a new mapping at an address the kernel chooses; it cannot
        // alias anything the program holds.
        let address = unsafe { libc::mmap(std::ptr::null_mut(), len, prot, flags, -1, 0) };
        (address != libc::MAP_FAILED).then(|| Self {
            address: address.expose_provenance(),
            len,
        })
    }

    /// Where it starts.
    pub fn address(&self) -> usize {
        self.address
    }

    /// The start as a pointer (handed to the guest or runtime_loader).
    pub fn ptr(&self) -> *mut c_void {
        std::ptr::with_exposed_provenance_mut(self.address)
    }

    /// Whether `[offset, offset + len)` lies inside the mapping.
    fn holds(&self, offset: usize, len: usize) -> bool {
        offset.checked_add(len).is_some_and(|end| end <= self.len)
    }

    /// Changes the protection of `[offset, offset + len)` of the mapping;
    /// false if the range is outside it or the call fails.
    pub fn protect(&self, offset: usize, len: usize, prot: i32) -> bool {
        if !self.holds(offset, len) {
            return false;
        }
        // SAFETY: a range of this mapping (checked); mprotect changes page
        // permissions only.
        unsafe { libc::mprotect(self.ptr().wrapping_byte_add(offset), len, prot) == 0 }
    }

    /// Copies `bytes` to `offset`; false outside the mapping.
    pub fn fill(&self, offset: usize, bytes: &[u8]) -> bool {
        if !self.holds(offset, bytes.len()) {
            return false;
        }
        // SAFETY: a range of this mapping (checked), which only the loader
        // writes while it sets the mapping up; the source is a loader
        // buffer, so they cannot overlap.
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                self.ptr().cast::<u8>().add(offset),
                bytes.len(),
            );
        }
        true
    }

    /// Writes `value` at `offset`; false outside the mapping.
    pub fn put<T: Copy>(&self, offset: usize, value: T) -> bool {
        if !self.holds(offset, size_of::<T>()) {
            return false;
        }
        // SAFETY: room for a T at offset inside this mapping (checked);
        // unaligned writes are allowed.
        unsafe {
            self.ptr()
                .cast::<u8>()
                .add(offset)
                .cast::<T>()
                .write_unaligned(value);
        }
        true
    }

    /// Unmaps it (a joined thread's stack: nothing runs on it any more).
    pub fn unmap(self) {
        // SAFETY: the loader's own mapping, given up here: `self` is
        // consumed, so nothing of the loader uses it after.
        unsafe { libc::munmap(self.ptr(), self.len) };
    }
}

/// Maps `file` shared over `[address, address + len)` (`MAP_FIXED`):
/// after `fork`, the child replaces its private copy of a shared area with
/// the area's file (`loader_fork.cpp`). Checks that the range is
/// page-aligned, does not wrap, and is mapped now (`maps` is
/// `/proc/self/maps`), so it only replaces pages that exist; that they are
/// the area's is the server's word, which listed the area for this team.
///
/// The new pages get the protections the old ones had in `maps`, page run
/// by page run: a fork's copy keeps its source's protection and per-page
/// protections (`vm/vm.cpp:vm_copy_area`), which the area's own protection
/// no longer describes once part of it was given its own
/// (`allocate_area_page_protections`). They are mapped with no access
/// first, so a page whose protection cannot be set again stays
/// inaccessible rather than getting more access than it had.
pub fn map_file_over(address: usize, len: usize, file: &std::fs::File, maps: &str) -> bool {
    let aligned = address != 0 && address.is_multiple_of(4096) && len.is_multiple_of(4096);
    if !aligned || !hyclone_loader_core::procfs::covered(maps, address, len) {
        return false;
    }
    let runs = hyclone_loader_core::procfs::protections(maps, address, len);
    // SAFETY: MAP_FIXED replaces mapped pages of the child's (checked
    // above) with the same pages of the area's file; the loader holds no
    // reference into guest areas.
    let result = unsafe {
        libc::mmap(
            std::ptr::with_exposed_provenance_mut(address),
            len,
            libc::PROT_NONE,
            libc::MAP_FIXED | libc::MAP_SHARED,
            file.as_raw_fd(),
            0,
        )
    };
    if result == libc::MAP_FAILED {
        return false;
    }
    let mut restored = true;
    for (start, end, prot) in runs {
        // SAFETY: a range of the mapping just made (the runs are cut to
        // it); mprotect changes page permissions only.
        restored &= unsafe {
            libc::mprotect(
                std::ptr::with_exposed_provenance_mut(start),
                end - start,
                prot,
            ) == 0
        };
    }
    restored
}
