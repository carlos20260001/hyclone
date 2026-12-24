//! Every `unsafe` block of the loader (docs/rust/LOADER.md §4 lists them).
//!
//! Each submodule wraps one kind of system interface behind safe
//! functions. A wrapper's documentation says what it checks itself and
//! what it cannot: the loader runs guest code in its own process, so some
//! wrappers take guest pointers whose validity no one can check (the
//! guest's own syscall layer passes them, as a kernel takes user
//! pointers). Those are named as such and read or write through them
//! once, copying, never keeping a reference.

pub mod dir;
pub mod dl;
pub mod entry;
pub mod futex;
pub mod guest;
pub mod jump;
pub mod mem;
pub mod proc;
pub mod profile;
pub mod signals;
pub mod sock;
pub mod thread;
pub mod tls;

/// The calling thread's `errno`.
pub fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}
