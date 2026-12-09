//! The C interface the C++ server uses to call Rust code during the port
//! (docs/rust/ARCHITECTURE.md §4.6, boundary B5 in §5.5). Every function here
//! is a thin wrapper around a safe function of an rlib; the data rules are
//! those of ARCHITECTURE.md §5.6. The C declarations are in
//! `include/hyclone_server_ffi.h` and must match this file.
//!
//! Today it exposes the package reader (`hpkg`) to the C++ `libhpkg` front
//! end (`libhpkg/src/HpkgFileExtractorRust.cpp`, built with
//! `HYCLONE_RUST_HPKG`).

use std::{
    ffi::{CStr, OsStr, c_char},
    fs::File,
    io::BufReader,
    os::unix::ffi::OsStrExt,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    ptr,
    sync::Mutex,
};

use hpkg::{Attribute, Package, Raw, Value};

const OK: i32 = 0;
const FAILED: i32 = -1;

const KIND_INT: u8 = 0;
const KIND_STRING: u8 = 1;
const KIND_RAW_INLINE: u8 = 2;
const KIND_RAW_HEAP: u8 = 3;

const SECTION_PACKAGE_ATTRIBUTES: u32 = 0;
const SECTION_TOC: u32 = 1;

/// `hyclone_hpkg_attribute` in the C header.
#[repr(C)]
#[derive(Debug)]
pub struct HpkgAttribute {
    depth: u32,
    id: u8,
    kind: u8,
    int_value: u64,
    bytes: *const u8,
    length: usize,
    heap_offset: u64,
    heap_length: u64,
}

/// A section flattened for C: the attributes point into `storage`, whose
/// boxes never move while the section exists.
#[derive(Debug)]
struct Section {
    attributes: Vec<HpkgAttribute>,
    _storage: Vec<Box<[u8]>>,
}

#[derive(Debug)]
struct Inner {
    package: Package<BufReader<File>>,
    sections: [Option<Section>; 2],
}

/// `hyclone_hpkg` in the C header: an open package.
#[derive(Debug)]
pub struct HpkgHandle {
    inner: Mutex<Inner>,
}

/// Writes `message` as a NUL-terminated string into the caller's buffer,
/// shortened to fit.
///
/// # Safety
///
/// `error` is null, or points to at least `error_size` writable bytes.
unsafe fn write_error(error: *mut c_char, error_size: usize, message: &str) {
    if error.is_null() || error_size == 0 {
        return;
    }
    let bytes = message.as_bytes();
    let length = bytes.len().min(error_size - 1);
    // SAFETY: the caller guarantees `error_size` writable bytes at `error`;
    // `length + 1 <= error_size`.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), error.cast::<u8>(), length);
        *error.add(length) = 0;
    }
}

/// Runs an entry point's body and turns a panic into `on_panic`, so no panic
/// unwinds into C++. The workspace builds with `panic = "abort"`, so today a
/// panic aborts before reaching this; the guard covers any build that
/// unwinds (tests, or a changed profile). Unwind safety: a panic while a
/// handle's lock is held poisons it, and later calls on that handle fail.
fn guarded<T>(on_panic: T, body: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(body)).unwrap_or(on_panic)
}

/// Flattens the attributes depth first, moving their bytes into the
/// section's storage.
fn flatten(attributes: Vec<Attribute>, depth: u32, section: &mut Section) {
    for attribute in attributes {
        let mut entry = HpkgAttribute {
            depth,
            id: attribute.id as u8,
            kind: KIND_INT,
            int_value: 0,
            bytes: ptr::null(),
            length: 0,
            heap_offset: 0,
            heap_length: 0,
        };
        let mut keep = |bytes: Vec<u8>, entry: &mut HpkgAttribute| {
            let boxed = bytes.into_boxed_slice();
            entry.bytes = boxed.as_ptr();
            entry.length = boxed.len();
            section._storage.push(boxed);
        };
        let Attribute {
            value, children, ..
        } = attribute;
        match value {
            Value::Int(value) => entry.int_value = value.as_u64(),
            Value::String(string) => {
                entry.kind = KIND_STRING;
                keep(string, &mut entry);
            }
            Value::Raw(Raw::Inline(bytes)) => {
                entry.kind = KIND_RAW_INLINE;
                keep(bytes, &mut entry);
            }
            Value::Raw(Raw::Heap(coordinates)) => {
                entry.kind = KIND_RAW_HEAP;
                entry.heap_offset = coordinates.offset;
                entry.heap_length = coordinates.length;
            }
        }
        section.attributes.push(entry);
        flatten(children, depth + 1, section);
    }
}

/// Opens the package at `path`.
///
/// # Safety
///
/// `path` is a NUL-terminated string; `handle` points to writable storage
/// for a pointer; `error` is null or points to `error_size` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hyclone_hpkg_open(
    path: *const c_char,
    handle: *mut *mut HpkgHandle,
    error: *mut c_char,
    error_size: usize,
) -> i32 {
    guarded(FAILED, || {
        if path.is_null() || handle.is_null() {
            // SAFETY: forwarded from the caller's guarantee.
            unsafe { write_error(error, error_size, "null argument") };
            return FAILED;
        }
        // SAFETY: the caller guarantees a NUL-terminated string. A path is
        // bytes, not necessarily UTF-8.
        let path = Path::new(OsStr::from_bytes(
            unsafe { CStr::from_ptr(path) }.to_bytes(),
        ));
        match Package::open(path) {
            Ok(package) => {
                let boxed = Box::new(HpkgHandle {
                    inner: Mutex::new(Inner {
                        package,
                        sections: [None, None],
                    }),
                });
                // SAFETY: `handle` is non-null and writable (caller's guarantee).
                unsafe { *handle = Box::into_raw(boxed) };
                OK
            }
            Err(e) => {
                // SAFETY: forwarded from the caller's guarantee.
                unsafe { write_error(error, error_size, &e.to_string()) };
                FAILED
            }
        }
    })
}

/// Closes a package.
///
/// # Safety
///
/// `handle` is null, or came from `hyclone_hpkg_open` and was not closed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hyclone_hpkg_close(handle: *mut HpkgHandle) {
    guarded((), || {
        if !handle.is_null() {
            // SAFETY: the handle came from Box::into_raw in hyclone_hpkg_open and
            // is closed once (caller's guarantee).
            drop(unsafe { Box::from_raw(handle) });
        }
    })
}

/// The attributes of a section, flattened depth first.
///
/// # Safety
///
/// `handle` is an open package; `attributes` and `count` point to writable
/// storage; `error` is null or points to `error_size` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hyclone_hpkg_attributes(
    handle: *mut HpkgHandle,
    section: u32,
    attributes: *mut *const HpkgAttribute,
    count: *mut usize,
    error: *mut c_char,
    error_size: usize,
) -> i32 {
    guarded(FAILED, || {
        if handle.is_null() || attributes.is_null() || count.is_null() || section > SECTION_TOC {
            // SAFETY: forwarded from the caller's guarantee.
            unsafe { write_error(error, error_size, "invalid argument") };
            return FAILED;
        }
        // SAFETY: an open handle (caller's guarantee); shared access only, the
        // mutex serialises the calls.
        let handle = unsafe { &*handle };
        let Ok(mut inner) = handle.inner.lock() else {
            // SAFETY: forwarded from the caller's guarantee.
            unsafe { write_error(error, error_size, "package lock poisoned") };
            return FAILED;
        };
        let index = section as usize;
        if inner.sections[index].is_none() {
            let read = if section == SECTION_PACKAGE_ATTRIBUTES {
                inner.package.package_attributes()
            } else {
                // The checks toc_entries() makes, every entry name among them.
                inner
                    .package
                    .toc()
                    .and_then(|toc| hpkg::validate_toc(&toc).map(|()| toc))
            };
            match read {
                Ok(list) => {
                    let mut flat = Section {
                        attributes: Vec::new(),
                        _storage: Vec::new(),
                    };
                    flatten(list, 0, &mut flat);
                    inner.sections[index] = Some(flat);
                }
                Err(e) => {
                    // SAFETY: forwarded from the caller's guarantee.
                    unsafe { write_error(error, error_size, &e.to_string()) };
                    return FAILED;
                }
            }
        }
        let flat = inner.sections[index]
            .as_ref()
            .map_or(&[][..], |s| s.attributes.as_slice());
        // SAFETY: `attributes` and `count` are writable (caller's guarantee). The
        // section is never replaced once built, so the pointer stays valid until
        // the handle is closed.
        unsafe {
            *attributes = flat.as_ptr();
            *count = flat.len();
        }
        OK
    })
}

/// Copies heap bytes into the caller's buffer.
///
/// # Safety
///
/// `handle` is an open package; `buffer` points to `buffer_size` writable
/// bytes; `error` is null or points to `error_size` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hyclone_hpkg_read_heap(
    handle: *mut HpkgHandle,
    offset: u64,
    length: u64,
    buffer: *mut u8,
    buffer_size: usize,
    error: *mut c_char,
    error_size: usize,
) -> i32 {
    guarded(FAILED, || {
        let fits = usize::try_from(length).is_ok_and(|l| l <= buffer_size);
        if handle.is_null() || (buffer.is_null() && length > 0) || !fits {
            // SAFETY: forwarded from the caller's guarantee.
            unsafe { write_error(error, error_size, "invalid argument") };
            return FAILED;
        }
        // SAFETY: an open handle (caller's guarantee).
        let handle = unsafe { &*handle };
        let Ok(mut inner) = handle.inner.lock() else {
            // SAFETY: forwarded from the caller's guarantee.
            unsafe { write_error(error, error_size, "package lock poisoned") };
            return FAILED;
        };
        match inner
            .package
            .read_raw(&Raw::Heap(hpkg::HeapCoordinates::new(offset, length)))
        {
            Ok(bytes) => {
                // SAFETY: `bytes.len() == length <= buffer_size`, and `buffer`
                // holds `buffer_size` writable bytes (caller's guarantee).
                unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, bytes.len()) };
                OK
            }
            Err(e) => {
                // SAFETY: forwarded from the caller's guarantee.
                unsafe { write_error(error, error_size, &e.to_string()) };
                FAILED
            }
        }
    })
}

/// The uncompressed heap's size, or 0 for a null handle.
///
/// # Safety
///
/// `handle` is null or an open package.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hyclone_hpkg_heap_size(handle: *mut HpkgHandle) -> u64 {
    guarded(0, || {
        if handle.is_null() {
            return 0;
        }
        // SAFETY: an open handle (caller's guarantee).
        let handle = unsafe { &*handle };
        handle
            .inner
            .lock()
            .map_or(0, |inner| inner.package.header().heap_size_uncompressed)
    })
}
