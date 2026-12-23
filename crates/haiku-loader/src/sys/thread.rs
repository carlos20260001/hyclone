//! Host threads for guest threads (`loader_spawn_thread.cpp`): created with
//! `pthread_create` on the guest's stack, joined by `wait_for_thread`.

use std::ffi::{CString, c_void};

/// A host thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pthread(libc::pthread_t);

/// A thread's start function.
pub type StartFn = extern "C" fn(*mut c_void) -> *mut c_void;

/// Starts `start(arg)` on a new thread using `[stack, stack + size)` as its
/// stack, at scheduling priority `priority`. Returns the thread or an
/// errno. Cannot check that the stack is a usable mapping of `size` bytes
/// that stays mapped for the thread's life: the guest (or the loader's own
/// allocation) provides it; nor that `arg` stays valid as long as `start`
/// needs it.
pub fn spawn(
    stack: *mut c_void,
    size: usize,
    priority: i32,
    start: StartFn,
    arg: *mut c_void,
) -> Result<Pthread, i32> {
    // SAFETY: the attributes are initialised, used for the one create and
    // destroyed; pthread_create gets a valid start function; stack and arg
    // are the caller's promise (see above).
    unsafe {
        let mut attr: libc::pthread_attr_t = std::mem::zeroed();
        libc::pthread_attr_init(&raw mut attr);
        let status = libc::pthread_attr_setstack(&raw mut attr, stack, size);
        if status != 0 {
            libc::pthread_attr_destroy(&raw mut attr);
            return Err(status);
        }
        let mut param: libc::sched_param = std::mem::zeroed();
        param.sched_priority = priority;
        libc::pthread_attr_setschedparam(&raw mut attr, &raw const param);
        let mut thread: libc::pthread_t = 0;
        let status = libc::pthread_create(&raw mut thread, &raw const attr, start, arg);
        libc::pthread_attr_destroy(&raw mut attr);
        if status == 0 {
            Ok(Pthread(thread))
        } else {
            Err(status)
        }
    }
}

/// Starts `start(arg)` on a loader thread with a stack of the host's
/// default size (the request handler). Returns `false` if it fails.
pub fn spawn_loader_thread(start: StartFn, arg: *mut c_void) -> bool {
    let mut thread: libc::pthread_t = 0;
    // SAFETY: default attributes; `start` is a loader function and `arg`
    // the caller's to keep valid (the request handler takes none).
    let status = unsafe { libc::pthread_create(&raw mut thread, std::ptr::null(), start, arg) };
    if status != 0 {
        return false;
    }
    // SAFETY: a thread just created, never joined.
    unsafe { libc::pthread_detach(thread) };
    true
}

/// Joins `thread`, at most until `deadline` (`CLOCK_REALTIME` microseconds,
/// as `pthread_timedjoin_np` takes it) when given. Returns the thread's
/// value or an errno. Cannot check that the thread was not joined or
/// detached before: the thread table hands each out once.
pub fn join(thread: Pthread, deadline_realtime_us: Option<i64>) -> Result<isize, i32> {
    let mut value: *mut c_void = std::ptr::null_mut();
    // SAFETY: a joinable thread (see above); the value slot is a local.
    let status = unsafe {
        match deadline_realtime_us {
            None => libc::pthread_join(thread.0, &raw mut value),
            Some(us) => {
                let at = libc::timespec {
                    tv_sec: us / 1_000_000,
                    tv_nsec: (us % 1_000_000) * 1000,
                };
                libc::pthread_timedjoin_np(thread.0, &raw mut value, &raw const at)
            }
        }
    };
    if status == 0 {
        Ok(value.addr().cast_signed())
    } else {
        Err(status)
    }
}

/// Names the calling thread (cut to the host's 15 bytes).
pub fn set_name(name: &[u8]) {
    let mut name = name.to_vec();
    name.truncate(15);
    name.retain(|&b| b != 0);
    if let Ok(name) = CString::new(name) {
        // SAFETY: names the calling thread with a terminated string.
        unsafe { libc::pthread_setname_np(libc::pthread_self(), name.as_ptr()) };
    }
}

/// The calling thread's stack (base, size) and scheduling priority.
pub fn own_stack() -> Option<(usize, usize, i32)> {
    // SAFETY: pthread_getattr_np initialises the attributes of the calling
    // thread, read and destroyed here.
    unsafe {
        let mut attr: libc::pthread_attr_t = std::mem::zeroed();
        if libc::pthread_getattr_np(libc::pthread_self(), &raw mut attr) != 0 {
            return None;
        }
        let mut base: *mut c_void = std::ptr::null_mut();
        let mut size = 0usize;
        let ok = libc::pthread_attr_getstack(&raw const attr, &raw mut base, &raw mut size) == 0;
        let mut param: libc::sched_param = std::mem::zeroed();
        libc::pthread_attr_getschedparam(&raw const attr, &raw mut param);
        libc::pthread_attr_destroy(&raw mut attr);
        ok.then_some((base.addr(), size, param.sched_priority))
    }
}

/// Ends the calling loader thread at once (`SYS_exit`), for a thread that
/// was told to die outside guest code: nothing of it is used again.
pub fn exit_now() -> ! {
    // SAFETY: SYS_exit ends only the calling thread; it never returns.
    unsafe {
        libc::syscall(libc::SYS_exit, 0);
    }
    std::process::abort()
}

use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};

use hyclone_loader_core::abi::ThreadCreationAttributes;

/// What a creator and its new guest thread share until the thread has
/// registered: on the creator's stack, which waits.
struct Start {
    attributes: ThreadCreationAttributes,
    /// The creator's guest signal mask, which the thread starts with
    /// (`thread.cpp:create_thread`: the creator's `sig_block_mask`); the
    /// host thread inherits the creator's blocked loader mask instead.
    mask: libc::sigset_t,
    tid: AtomicI32,
    started: AtomicU32,
}

/// The new thread's handle on its creator: [`Started::notify`] hands its id
/// over, after which the creator's `Start` may be gone.
#[derive(Debug)]
pub struct Started(*const c_void);

impl Started {
    /// Tells the creator the thread's id; consumes the handle.
    pub fn notify(self, tid: i32) {
        let start = self.0.cast::<Start>();
        // SAFETY: the creator waits in `spawn_guest` until `started` is 1,
        // so its `Start` is live until the store of 1; the wake-up after it
        // uses the word's address only (the creator may have returned).
        unsafe {
            (*start).tid.store(tid, Ordering::Relaxed);
            let word = (*start).started.as_ptr().addr();
            (*start).started.store(1, Ordering::Release);
            super::futex::wake_address(word, 1);
        }
    }
}

/// The body of a guest thread: given its attributes (copied) and the
/// handle to notify its creator with.
pub type GuestMain = fn(ThreadCreationAttributes, Started) -> isize;

static GUEST_MAIN: std::sync::OnceLock<GuestMain> = std::sync::OnceLock::new();

/// Sets the function every guest thread runs (once, at start-up).
pub fn set_guest_main(main: GuestMain) {
    let _ = GUEST_MAIN.set(main);
}

extern "C" fn guest_trampoline(arg: *mut c_void) -> *mut c_void {
    // SAFETY: `arg` is the creator's `Start`, live until `notify` (the
    // creator waits); the attributes are copied out before anything else.
    let (attributes, mask) = unsafe {
        let start = arg.cast::<Start>().cast_const();
        ((*start).attributes, (*start).mask)
    };
    super::signals::set_mask(&mask);
    let value = match GUEST_MAIN.get() {
        Some(main) => main(attributes, Started(arg.cast_const())),
        None => {
            Started(arg.cast_const()).notify(-1);
            0
        }
    };
    std::ptr::without_provenance_mut(value.cast_unsigned())
}

/// Starts a guest thread on `[stack, stack + size)` and waits until it has
/// registered: its host thread and id, or an errno. The stack is the
/// caller's promise, as for [`spawn`].
pub fn spawn_guest(
    attributes: ThreadCreationAttributes,
    stack: *mut c_void,
    size: usize,
) -> Result<(Pthread, i32), i32> {
    let start = Start {
        attributes,
        mask: super::signals::guest_mask(),
        tid: AtomicI32::new(0),
        started: AtomicU32::new(0),
    };
    let thread = spawn(
        stack,
        size,
        attributes.priority,
        guest_trampoline,
        (&raw const start).cast_mut().cast(),
    )?;
    while start.started.load(Ordering::Acquire) == 0 {
        super::futex::wait(&start.started, 0, None);
    }
    Ok((thread, start.tid.load(Ordering::Relaxed)))
}
