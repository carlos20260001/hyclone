//! The guest's thread-local storage (`loader_tls.cpp`): 64 slots and a
//! `user_thread` per host thread, in the loader's own TLS. The hostcalls
//! here are async-signal-safe (no lock, no allocation): a handler may use
//! them on top of anything.

use std::{
    cell::UnsafeCell,
    ffi::c_void,
    sync::atomic::{AtomicI32, Ordering},
};

use haiku_abi::user_thread;
use hyclone_loader_core::abi::{
    TLS_BASE_ADDRESS_SLOT, TLS_DYNAMIC_THREAD_VECTOR, TLS_FIRST_FREE_SLOT, TLS_MAX_KEYS,
    TLS_THREAD_ID_SLOT, TLS_USER_THREAD_SLOT,
};

const EMPTY_USER_THREAD: user_thread = user_thread {
    pthread: std::ptr::null_mut(),
    flags: 0,
    wait_status: 0,
    defer_signals: 0,
    pending_signals: 0,
};

thread_local! {
    static SLOTS: UnsafeCell<[*mut c_void; TLS_MAX_KEYS]> =
        const { UnsafeCell::new([std::ptr::null_mut(); TLS_MAX_KEYS]) };
    static USER_THREAD: UnsafeCell<user_thread> = const { UnsafeCell::new(EMPTY_USER_THREAD) };
}

static NEXT_SLOT: AtomicI32 = AtomicI32::new(TLS_FIRST_FREE_SLOT);

/// The calling thread's slot array. Lives as long as the thread; only the
/// thread itself (and the guest code on it) uses it.
fn slots() -> *mut [*mut c_void; TLS_MAX_KEYS] {
    SLOTS.with(UnsafeCell::get)
}

/// The calling thread's `user_thread`.
pub fn user_thread() -> *mut user_thread {
    USER_THREAD.with(UnsafeCell::get)
}

/// The slot `index`, or `None` outside `0..TLS_MAX_KEYS`.
fn slot(index: i32) -> Option<*mut *mut c_void> {
    let index = usize::try_from(index).ok().filter(|&i| i < TLS_MAX_KEYS)?;
    // SAFETY: `slots()` is this thread's live array; `index` is in bounds,
    // so the place projection stays inside it.
    Some(unsafe { (&raw mut (*slots())[index]) })
}

/// Sets up the calling thread's slots (`loader_init_tls`): the base
/// address, the thread id, the `user_thread` (cleared, then given `flags`
/// and `pthread`), no dynamic TLS vector.
pub fn init(tid: i32, flags: u32, pthread: *mut c_void) {
    let user = user_thread();
    // SAFETY: `user` and the slots are this thread's TLS, not yet given to
    // guest code (init runs before it on this thread), so nothing else
    // reads or writes them now.
    unsafe {
        user.write(user_thread {
            pthread: pthread.cast(),
            flags,
            ..EMPTY_USER_THREAD
        });
        let slots = &mut *slots();
        slots.fill(std::ptr::null_mut());
        slots[TLS_BASE_ADDRESS_SLOT] = slots.as_mut_ptr().cast();
        slots[TLS_THREAD_ID_SLOT] =
            std::ptr::without_provenance_mut(usize::try_from(tid).unwrap_or(0));
        slots[TLS_USER_THREAD_SLOT] = user.cast();
        slots[TLS_DYNAMIC_THREAD_VECTOR] = std::ptr::null_mut();
    }
}

/// Sets the thread id slot (after `fork`, in the child).
pub fn set_thread_id(tid: i32) {
    tls_set(
        i32::try_from(TLS_THREAD_ID_SLOT).unwrap_or(1),
        std::ptr::without_provenance_mut(usize::try_from(tid).unwrap_or(0)),
    );
}

/// Hostcall `tls_allocate`.
pub extern "C" fn tls_allocate() -> i32 {
    let next = NEXT_SLOT.fetch_add(1, Ordering::Relaxed);
    if usize::try_from(next).is_ok_and(|n| n < TLS_MAX_KEYS) {
        next
    } else {
        NEXT_SLOT.fetch_sub(1, Ordering::Relaxed);
        haiku_abi::B_NO_MEMORY
    }
}

/// Hostcall `tls_get`: null for an index out of range (the C++ loader
/// read past the array).
pub extern "C" fn tls_get(index: i32) -> *mut c_void {
    match slot(index) {
        // SAFETY: an in-bounds slot of this thread's array.
        Some(slot) => unsafe { slot.read() },
        None => std::ptr::null_mut(),
    }
}

/// Hostcall `tls_address`.
pub extern "C" fn tls_address(index: i32) -> *mut *mut c_void {
    slot(index).unwrap_or(std::ptr::null_mut())
}

/// Hostcall `tls_set`.
pub extern "C" fn tls_set(index: i32, value: *mut c_void) {
    if let Some(slot) = slot(index) {
        // SAFETY: an in-bounds slot of this thread's array.
        unsafe { slot.write(value) };
    }
}
