//! Every `unsafe` block of the spikes: signal queries, `execv`, a thread
//! created with `pthread_create`, and the fault the guest handler catches.

use std::ffi::{CString, c_int, c_void};

/// A signal's disposition.
pub enum Disposition {
    /// `SIG_DFL`.
    Default,
    /// `SIG_IGN`.
    Ignore,
    /// A handler is installed.
    Handler,
}

/// The current disposition of `signal`. Checks nothing: an invalid signal
/// reads as `Default`.
pub fn disposition(signal: c_int) -> Disposition {
    // SAFETY: sigaction with a null new action only writes the old action
    // into `old`, a local zeroed struct that lives for the call.
    let old = unsafe {
        let mut old: libc::sigaction = std::mem::zeroed();
        libc::sigaction(signal, std::ptr::null(), &raw mut old);
        old
    };
    match old.sa_sigaction {
        libc::SIG_DFL => Disposition::Default,
        libc::SIG_IGN => Disposition::Ignore,
        _ => Disposition::Handler,
    }
}

/// Whether the calling thread has an alternate signal stack.
pub fn has_altstack() -> bool {
    // SAFETY: sigaltstack with a null new stack only writes the current one
    // into `old`, a local struct that lives for the call.
    let old = unsafe {
        let mut old: libc::stack_t = std::mem::zeroed();
        libc::sigaltstack(std::ptr::null(), &raw mut old);
        old
    };
    old.ss_flags & libc::SS_DISABLE == 0
}

extern "C" fn altstack_entry(result: *mut c_void) -> *mut c_void {
    let has = has_altstack();
    // SAFETY: `result` is the `bool` of `pthread_has_altstack`, which waits
    // in pthread_join while this thread runs, so it is live and only this
    // thread writes it.
    unsafe { result.cast::<bool>().write(has) };
    std::ptr::null_mut()
}

/// Whether a thread made by `pthread_create`, as guest threads are, has an
/// alternate signal stack. False if the thread cannot be created.
pub fn pthread_has_altstack() -> bool {
    let mut result = false;
    // SAFETY: the thread gets a pointer to `result`, which outlives it: the
    // thread is joined before `result` goes out of scope.
    unsafe {
        let mut thread: libc::pthread_t = std::mem::zeroed();
        if libc::pthread_create(
            &raw mut thread,
            std::ptr::null(),
            altstack_entry,
            (&raw mut result).cast(),
        ) != 0
        {
            return false;
        }
        libc::pthread_join(thread, std::ptr::null_mut());
    }
    result
}

/// Replaces the process with `path`, arguments `argv`. Returns only if
/// `execv` failed.
pub fn execv(path: &CString, argv: &[CString]) {
    let mut pointers: Vec<*const libc::c_char> = argv.iter().map(|a| a.as_ptr()).collect();
    pointers.push(std::ptr::null());
    // SAFETY: `path` and every element of `pointers` (null-terminated) point
    // into CStrings that live until execv returns or replaces the process.
    unsafe { libc::execv(path.as_ptr(), pointers.as_ptr()) };
}

extern "C" fn guest_handler(_signal: c_int) {
    let message = b"guest handler\n";
    // SAFETY: write and _exit are async-signal-safe; `message` is a static
    // byte string.
    unsafe {
        libc::write(2, message.as_ptr().cast(), message.len());
        libc::_exit(42);
    }
}

/// Installs a `SIGSEGV` handler as monika does for a guest: through
/// `sigaction`, replacing whatever was there.
pub fn install_guest_segv_handler() {
    // SAFETY: the action is a zeroed struct with a valid handler (an
    // extern "C" fn that only calls async-signal-safe functions) and an
    // empty mask; sigaction copies it.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = guest_handler as extern "C" fn(c_int) as usize;
        libc::sigemptyset(&raw mut action.sa_mask);
        libc::sigaction(libc::SIGSEGV, &raw const action, std::ptr::null_mut());
    }
}

/// Faults on a fresh `PROT_NONE` page. Returns only if the mapping failed.
pub fn fault() {
    // SAFETY: a new anonymous mapping, owned by nobody else. The load runs
    // in inline assembly, outside Rust's memory model: it faults, and the
    // handler ends the process before control comes back.
    unsafe {
        let page = libc::mmap(
            std::ptr::null_mut(),
            4096,
            libc::PROT_NONE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        );
        if page == libc::MAP_FAILED {
            return;
        }
        #[cfg(target_arch = "x86_64")]
        std::arch::asm!("mov {tmp}, qword ptr [{page}]", page = in(reg) page, tmp = out(reg) _);
        #[cfg(target_arch = "aarch64")]
        std::arch::asm!("ldr {tmp}, [{page}]", page = in(reg) page, tmp = out(reg) _);
    }
}

extern "C" fn fault_entry(_arg: *mut c_void) -> *mut c_void {
    fault();
    std::ptr::null_mut()
}

/// Faults on a `pthread_create` thread.
pub fn fault_on_pthread() {
    // SAFETY: the entry takes no argument; the thread is joined (it never
    // returns: the handler ends the process).
    unsafe {
        let mut thread: libc::pthread_t = std::mem::zeroed();
        if libc::pthread_create(
            &raw mut thread,
            std::ptr::null(),
            fault_entry,
            std::ptr::null_mut(),
        ) == 0
        {
            libc::pthread_join(thread, std::ptr::null_mut());
        }
    }
}
