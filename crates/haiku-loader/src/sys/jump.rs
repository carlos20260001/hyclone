//! Entering guest code on a thread, and leaving it from anywhere below
//! (`exit_thread`, `kill_thread`): the system's `exit_thread` ends the
//! thread without unwinding its user frames, so neither does the loader.
//!
//! [`enter`] saves the callee-saved registers and the stack pointer in the
//! thread's context and calls the guest's entry; [`leave`] restores them,
//! so `enter` returns the value given. The C++ loader used `pthread_exit`,
//! a forced unwind that cannot cross Rust frames built with
//! `panic = "abort"`.

use std::{cell::Cell, ffi::c_void};

#[cfg(not(target_arch = "x86_64"))]
compile_error!("guest entry and exit are written for x86_64 only");

std::arch::global_asm!(
    ".globl hyclone_loader_enter",
    ".type hyclone_loader_enter,@function",
    "hyclone_loader_enter:",
    // rdi = entry, rsi = arg1, rdx = arg2, rcx = &context.
    "push rbp",
    "push rbx",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    "mov [rcx], rsp",
    // Six pushes and the return address: realign to 16 for the call.
    "sub rsp, 8",
    "mov rax, rdi",
    "mov rdi, rsi",
    "mov rsi, rdx",
    "call rax",
    "movsxd rax, eax",
    "add rsp, 8",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbx",
    "pop rbp",
    "ret",
    ".size hyclone_loader_enter, .-hyclone_loader_enter",
    ".globl hyclone_loader_leave",
    ".type hyclone_loader_leave,@function",
    "hyclone_loader_leave:",
    // rdi = the saved stack pointer, rsi = the value enter returns.
    "mov rax, rsi",
    "mov rsp, rdi",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbx",
    "pop rbp",
    "ret",
    ".size hyclone_loader_leave, .-hyclone_loader_leave",
);

/// A guest thread entry (`thread_creation_attributes::entry`).
pub type Entry = unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32;

// SAFETY: both functions are defined by the global_asm! above, with these
// signatures and the C calling convention.
unsafe extern "C" {
    fn hyclone_loader_enter(entry: Entry, a1: *mut c_void, a2: *mut c_void, ctx: *mut usize)
    -> i64;
    fn hyclone_loader_leave(stack: usize, value: i64) -> !;
}

thread_local! {
    /// The stack pointer `enter` saved, 0 outside guest code.
    static CONTEXT: Cell<usize> = const { Cell::new(0) };
}

/// Runs the guest entry `entry(a1, a2)` on this thread and returns its
/// result, or the value [`leave`] was called with. Cannot check `entry`:
/// it is the guest's code, called as the system calls a thread's entry.
/// Not reentrant: a thread enters guest code once.
pub fn enter(entry: Entry, a1: *mut c_void, a2: *mut c_void) -> i32 {
    let ctx = CONTEXT.with(Cell::as_ptr);
    // SAFETY: `ctx` is this thread's context cell, alive for the thread.
    // The assembly saves the callee-saved registers and the stack pointer
    // there, calls the guest entry with the C ABI, and restores them; a
    // `leave` returns here with those registers restored. Nothing of this
    // frame is touched in between.
    let result = unsafe { hyclone_loader_enter(entry, a1, a2, ctx) };
    CONTEXT.set(0);
    i32::try_from(result).unwrap_or(-1)
}

/// Whether this thread is in guest code entered with [`enter`].
pub fn in_guest() -> bool {
    CONTEXT.get() != 0
}

/// Leaves the guest code entered with [`enter`], which returns `value`;
/// does nothing outside one. Every frame between is abandoned without
/// running anything: the caller must hold no lock and nothing that needs
/// dropping (hostcalls call it last). Async-signal-safe.
pub fn leave(value: i32) {
    let stack = CONTEXT.get();
    if stack == 0 {
        return;
    }
    // SAFETY: `stack` was saved by `enter` on this thread, whose frame is
    // still live below every frame now running (guest frames, this
    // hostcall's, a signal frame). Jumping back abandons them: they are
    // guest frames or loader frames with nothing to drop, as documented.
    unsafe { hyclone_loader_leave(stack, i64::from(value)) }
}
