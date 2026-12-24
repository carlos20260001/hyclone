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

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
compile_error!("guest entry and exit are written for x86_64 and aarch64 only");

// x86_64 (System V ABI): callee-saved rbx, rbp, r12-r15, MXCSR's control
// bits and the x87 control word.
#[cfg(target_arch = "x86_64")]
std::arch::global_asm!(
    ".globl hyclone_loader_enter",
    ".type hyclone_loader_enter,@function",
    "hyclone_loader_enter:",
    // rdi = entry, rsi = arg1, rdx = arg2, rcx = &context, r8 = &mask,
    // r9 = &the loader's blocked mask.
    "push rbp",
    "push rbx",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    // Room for the floating-point control state, which also realigns the
    // stack to 16 for the call (six pushes and the return address).
    "sub rsp, 8",
    "stmxcsr [rsp]",
    "fnstcw [rsp + 4]",
    "mov [rcx], rsp",
    "mov r12, rdi",
    "mov r13, rsi",
    "mov r14, rdx",
    "mov r15, rcx",
    "mov rbx, r9",
    // rt_sigprocmask(SIG_SETMASK, mask, NULL, 8): the guest's mask, only
    // now that the context is saved, so a kill always finds it.
    "mov eax, 14",
    "mov edi, 2",
    "mov rsi, r8",
    "xor edx, edx",
    "mov r10d, 8",
    "syscall",
    "mov rdi, r13",
    "mov rsi, r14",
    "call r12",
    // Back from the guest: signals blocked again, then the context
    // cleared, so a kill can no longer find a frame that is returning.
    "mov r12d, eax",
    "mov eax, 14",
    "mov edi, 2",
    "mov rsi, rbx",
    "xor edx, edx",
    "mov r10d, 8",
    "syscall",
    "mov qword ptr [r15], 0",
    "movsxd rax, r12d",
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
    // rdi = the saved stack pointer, rsi = the value enter returns,
    // rdx = &context, rcx = &the loader's blocked mask. As enter's own
    // return: signals blocked, then the context cleared, while still on
    // the current stack (the mask is read from it), so a kill can never
    // find the frame enter's epilogue is leaving. The registers taken are
    // restored from enter's frame below.
    "mov r12, rdi",
    "mov r13, rsi",
    "mov r14, rdx",
    "mov eax, 14",
    "mov edi, 2",
    "mov rsi, rcx",
    "xor edx, edx",
    "mov r10d, 8",
    "syscall",
    "mov qword ptr [r14], 0",
    "mov rax, r13",
    "mov rsp, r12",
    // The guest may have changed MXCSR and the x87 control word: both are
    // callee-saved in the C ABI, so they come back as enter found them.
    "ldmxcsr [rsp]",
    "fldcw [rsp + 4]",
    "add rsp, 8",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbx",
    "pop rbp",
    "ret",
    ".size hyclone_loader_leave, .-hyclone_loader_leave",
);

// aarch64 (AAPCS64): callee-saved x19-x28, the frame pointer x29, the link
// register x30, the low halves of v8-v15 (d8-d15), and FPCR (its rounding
// and trap controls, as MXCSR on x86_64). Written, and checked to build;
// not run (docs/rust/LOADER.md §7).
#[cfg(target_arch = "aarch64")]
std::arch::global_asm!(
    ".globl hyclone_loader_enter",
    ".type hyclone_loader_enter,%function",
    "hyclone_loader_enter:",
    // x0 = entry, x1 = arg1, x2 = arg2, x3 = &context, x4 = &mask,
    // x5 = &the loader's blocked mask. A frame of 176 bytes (a multiple
    // of 16, as sp must stay): x29/x30, x19-x28, d8-d15, FPCR.
    "sub sp, sp, #176",
    "stp x29, x30, [sp, #0]",
    "stp x19, x20, [sp, #16]",
    "stp x21, x22, [sp, #32]",
    "stp x23, x24, [sp, #48]",
    "stp x25, x26, [sp, #64]",
    "stp x27, x28, [sp, #80]",
    "stp d8, d9, [sp, #96]",
    "stp d10, d11, [sp, #112]",
    "stp d12, d13, [sp, #128]",
    "stp d14, d15, [sp, #144]",
    "mrs x9, fpcr",
    "str x9, [sp, #160]",
    "mov x29, sp",
    "mov x9, sp",
    "str x9, [x3]",
    "mov x19, x0",
    "mov x20, x1",
    "mov x21, x2",
    "mov x22, x3",
    "mov x23, x5",
    // rt_sigprocmask(SIG_SETMASK, mask, NULL, 8) (syscall 135): the
    // guest's mask, only now that the context is saved, so a kill always
    // finds it.
    "mov x8, #135",
    "mov x0, #2",
    "mov x1, x4",
    "mov x2, #0",
    "mov x3, #8",
    "svc #0",
    "mov x0, x20",
    "mov x1, x21",
    "blr x19",
    // Back from the guest: signals blocked again, then the context
    // cleared, so a kill can no longer find a frame that is returning.
    "mov w24, w0",
    "mov x8, #135",
    "mov x0, #2",
    "mov x1, x23",
    "mov x2, #0",
    "mov x3, #8",
    "svc #0",
    "str xzr, [x22]",
    "sxtw x0, w24",
    "ldp x19, x20, [sp, #16]",
    "ldp x21, x22, [sp, #32]",
    "ldp x23, x24, [sp, #48]",
    "ldp x25, x26, [sp, #64]",
    "ldp x27, x28, [sp, #80]",
    "ldp d8, d9, [sp, #96]",
    "ldp d10, d11, [sp, #112]",
    "ldp d12, d13, [sp, #128]",
    "ldp d14, d15, [sp, #144]",
    "ldp x29, x30, [sp, #0]",
    "add sp, sp, #176",
    "ret",
    ".size hyclone_loader_enter, .-hyclone_loader_enter",
    ".globl hyclone_loader_leave",
    ".type hyclone_loader_leave,%function",
    "hyclone_loader_leave:",
    // x0 = the saved stack pointer, x1 = the value enter returns,
    // x2 = &context, x3 = &the loader's blocked mask. As enter's own
    // return: signals blocked, then the context cleared, while still on
    // the current stack (the mask is read from it; aarch64 has no red zone
    // to keep a signal frame off it), so a kill can never find the frame
    // enter's epilogue is leaving. The registers taken are restored from
    // enter's frame below.
    "mov x19, x0",
    "mov x20, x1",
    "mov x21, x2",
    "mov x8, #135",
    "mov x0, #2",
    "mov x1, x3",
    "mov x2, #0",
    "mov x3, #8",
    "svc #0",
    "str xzr, [x21]",
    "mov sp, x19",
    // The guest may have changed FPCR: it comes back as enter found it,
    // with the callee-saved registers.
    "ldr x9, [sp, #160]",
    "msr fpcr, x9",
    "mov x0, x20",
    "ldp x19, x20, [sp, #16]",
    "ldp x21, x22, [sp, #32]",
    "ldp x23, x24, [sp, #48]",
    "ldp x25, x26, [sp, #64]",
    "ldp x27, x28, [sp, #80]",
    "ldp d8, d9, [sp, #96]",
    "ldp d10, d11, [sp, #112]",
    "ldp d12, d13, [sp, #128]",
    "ldp d14, d15, [sp, #144]",
    "ldp x29, x30, [sp, #0]",
    "add sp, sp, #176",
    "ret",
    ".size hyclone_loader_leave, .-hyclone_loader_leave",
);

/// A guest thread entry (`thread_creation_attributes::entry`).
pub type Entry = unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32;

// SAFETY: both functions are defined by the global_asm! above for this
// architecture, with these signatures and the C calling convention.
unsafe extern "C" {
    fn hyclone_loader_enter(
        entry: Entry,
        a1: *mut c_void,
        a2: *mut c_void,
        ctx: *mut usize,
        mask: *const libc::sigset_t,
        blocked: *const libc::sigset_t,
    ) -> i64;
    fn hyclone_loader_leave(
        stack: usize,
        value: i64,
        ctx: *mut usize,
        blocked: *const libc::sigset_t,
    ) -> !;
}

thread_local! {
    /// The stack pointer `enter` saved, 0 outside guest code.
    static CONTEXT: Cell<usize> = const { Cell::new(0) };
}

/// Runs the guest entry `entry(a1, a2)` on this thread with the guest's
/// signal mask `mask` (set once the context is saved; until then the
/// loader's blocked mask stays) and returns its result, or the value
/// [`leave`] was called with. Cannot check `entry`: it is the guest's code,
/// called as the system calls a thread's entry. Not reentrant: a thread
/// enters guest code once.
pub fn enter(entry: Entry, a1: *mut c_void, a2: *mut c_void, mask: &libc::sigset_t) -> i32 {
    let ctx = CONTEXT.with(Cell::as_ptr);
    let blocked = super::signals::blocked_set();
    // SAFETY: `ctx` is this thread's context cell, alive for the thread.
    // The assembly saves the callee-saved registers and the stack pointer
    // there, calls the guest entry with the C ABI, and restores them; a
    // `leave` returns here with those registers restored. Nothing of this
    // frame is touched in between. `mask` and `blocked` are read by the
    // kernel, each once (`blocked` is a local that outlives the call).
    let result = unsafe { hyclone_loader_enter(entry, a1, a2, ctx, mask, &raw const blocked) };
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
    let ctx = CONTEXT.with(Cell::as_ptr);
    let blocked = super::signals::blocked_set();
    // SAFETY: `stack` was saved by `enter` on this thread, whose frame is
    // still live below every frame now running (guest frames, this
    // hostcall's, a signal frame). Jumping back abandons them: they are
    // guest frames or loader frames with nothing to drop, as documented.
    // `ctx` is this thread's context cell; `blocked` is a local the
    // assembly reads before it leaves this frame.
    unsafe { hyclone_loader_leave(stack, i64::from(value), ctx, &raw const blocked) }
}
