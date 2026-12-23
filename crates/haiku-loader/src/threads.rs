//! Guest threads (`loader_spawn_thread.cpp`): each a host thread on the
//! guest's stack, registered with the server, started suspended as every
//! system thread is, and ended without unwinding (`sys::jump`).

use std::{cell::Cell, collections::HashMap, ffi::c_int, ffi::c_void};

use haiku_abi::{B_INTERRUPTED, B_OK, haiku_area_info, haiku_thread_info};
use hyclone_loader_core::{
    abi::{B_THREAD_RUNNING, B_THREAD_SUSPENDED, REGION_PRIVATE_MAP, ThreadCreationAttributes},
    timeout::{B_ABSOLUTE_TIMEOUT, B_RELATIVE_TIMEOUT},
};
use hyclone_proto::ServercallId;

use crate::{
    debugger,
    hostcalls::set_name,
    locks::SignalMutex,
    servercalls::{self, ptr, ptr_mut},
    sys::{guest, jump, mem, proc, signals, thread, tls},
};

/// What the loader keeps of a thread it created, until it is joined.
#[derive(Debug, Clone, Copy)]
pub struct Record {
    thread: thread::Pthread,
    /// The stack and guard the loader allocated (start, length).
    allocated: Option<(usize, usize)>,
}

/// The threads created and not joined yet, by thread id.
pub static THREADS: SignalMutex<Option<HashMap<i32, Record>>> = SignalMutex::new(None);

thread_local! {
    /// Set by the kill handler: the thread's connection is gone.
    static KILLED: Cell<bool> = const { Cell::new(false) };
}

fn empty_area() -> haiku_area_info {
    haiku_area_info {
        area: -1,
        name: [0; 32],
        size: 0,
        lock: 0,
        protection: 0,
        team: proc::pid(),
        ram_size: 0,
        copy_count: 0,
        in_count: 0,
        out_count: 0,
        address: std::ptr::null_mut(),
    }
}

/// Registers an area of this team's (a stack, its guard) with the server.
pub fn register_area(name: &[u8], address: usize, size: usize, protection: u32, lock: u32) -> i32 {
    let mut info = empty_area();
    set_name(&mut info.name, name);
    info.address = std::ptr::with_exposed_provenance_mut(address);
    info.size = size;
    info.protection = protection;
    info.lock = lock;
    servercalls::status(servercalls::call(
        ServercallId::RegisterArea,
        &[ptr(&raw const info), REGION_PRIVATE_MAP.into()],
    ))
}

/// Registers the calling thread (`loader_register_thread`): its stack and
/// priority as given, or the host's for the main thread.
pub fn register_thread(name: &[u8], stack: Option<(usize, usize, i32)>, suspended: bool) -> bool {
    let (base, size, priority) = stack.or_else(thread::own_stack).unwrap_or((0, 0, 0));
    let mut info = haiku_thread_info {
        thread: proc::tid(),
        team: proc::pid(),
        name: [0; 32],
        state: if suspended {
            B_THREAD_SUSPENDED
        } else {
            B_THREAD_RUNNING
        }
        .cast_unsigned(),
        priority,
        sem: 0,
        user_time: 0,
        kernel_time: 0,
        stack_base: std::ptr::with_exposed_provenance_mut(base),
        stack_end: std::ptr::with_exposed_provenance_mut(base.saturating_add(size)),
    };
    set_name(&mut info.name, name);
    servercalls::call(ServercallId::RegisterThreadInfo, &[ptr(&raw const info)]) == 0
}

/// Sets up the guest TLS of the calling thread and tells the server where
/// its `user_thread` is.
pub fn init_tls(flags: u32, pthread: *mut c_void) {
    tls::init(proc::tid(), flags, pthread);
    servercalls::call(
        ServercallId::RegisterUserThread,
        &[ptr_mut(tls::user_thread())],
    );
}

const STACK_PROTECTION: u32 =
    (haiku_abi::B_READ_AREA | haiku_abi::B_WRITE_AREA | haiku_abi::B_STACK_AREA).cast_unsigned();

/// A guest thread's life (`loader_pthread_entry_trampoline`), run by
/// `sys::thread`'s start function on the new thread.
fn guest_main(attributes: ThreadCreationAttributes, started: thread::Started) -> isize {
    let tid = proc::tid();
    init_tls(attributes.flags, attributes.pthread);
    let name = guest::cstr(attributes.name, 256)
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| b"user thread".to_vec());
    thread::set_name(&name);
    let stack = attributes.stack_address.addr();
    register_thread(
        &name,
        Some((stack, attributes.stack_size, attributes.priority)),
        true,
    );
    let label = |suffix: &str| [name.as_slice(), format!("_{tid}_{suffix}").as_bytes()].concat();
    let stack_area = register_area(
        &label("stack"),
        stack,
        attributes.stack_size,
        STACK_PROTECTION,
        0,
    );
    let guard_area = (attributes.guard_size > 0).then(|| {
        register_area(
            &label("stack_guard"),
            stack.saturating_sub(attributes.guard_size),
            attributes.guard_size,
            0,
            0,
        )
    });
    started.notify(tid);
    // Every system thread starts suspended.
    servercalls::call(ServercallId::WaitForResume, &[]);
    let value = match attributes.entry {
        Some(entry) => jump::enter(entry, attributes.args1, attributes.args2),
        None => 0,
    };
    signals::reset_after_leave();
    if !KILLED.get() {
        servercalls::call(ServercallId::UnregisterArea, &[stack_area.into()]);
        if let Some(guard) = guard_area {
            servercalls::call(ServercallId::UnregisterArea, &[guard.into()]);
        }
        servercalls::disconnect();
    }
    isize::try_from(value).unwrap_or(0)
}

/// Makes guest threads run [`guest_main`].
pub fn init() {
    thread::set_guest_main(guest_main);
}

/// Hostcall `spawn_thread`: the new thread's id, or `-errno`. The thread
/// waits suspended until resumed.
pub extern "C" fn spawn_thread(attributes: *mut c_void) -> c_int {
    let _b = signals::Blocked::new();
    let pointer = attributes.cast::<ThreadCreationAttributes>();
    let Some(mut attributes) = guest::read(pointer) else {
        return haiku_abi::B_BAD_ADDRESS;
    };
    let mut allocated = None;
    if attributes.stack_address.is_null() {
        let total = attributes.stack_size.saturating_add(attributes.guard_size);
        let prot = if attributes.guard_size == 0 {
            libc::PROT_READ | libc::PROT_WRITE
        } else {
            libc::PROT_NONE
        };
        let Some(base) = mem::map_anonymous(total, prot, true) else {
            return -libc::EAGAIN;
        };
        let stack = base.wrapping_byte_add(attributes.guard_size);
        if attributes.guard_size != 0 {
            mem::protect(
                stack,
                attributes.stack_size,
                libc::PROT_READ | libc::PROT_WRITE,
            );
        }
        attributes.stack_address = stack;
        // The guest's attributes say where the stack went (the C++ loader
        // wrote it back too).
        guest::write(pointer, attributes);
        allocated = Some((base.addr(), total));
    }
    let (pthread, tid) =
        match thread::spawn_guest(attributes, attributes.stack_address, attributes.stack_size) {
            Ok(spawned) => spawned,
            Err(errno) => {
                if let Some((base, len)) = allocated {
                    mem::unmap(std::ptr::with_exposed_provenance_mut(base), len);
                }
                return -errno;
            }
        };
    THREADS.lock().get_or_insert_with(HashMap::new).insert(
        tid,
        Record {
            thread: pthread,
            allocated,
        },
    );
    debugger::thread_created(tid);
    tid
}

/// Hostcall `exit_thread`: ends the calling thread with `status`; on the
/// main thread, the team (`thread.cpp:thread_exit`: the main thread's end
/// shuts the team down).
pub extern "C" fn exit_thread(status: c_int) {
    if proc::tid() == proc::pid() || !jump::in_guest() {
        proc::exit(status);
    }
    jump::leave(status);
}

/// Joins a child team's main thread: waits for the process and reaps it.
fn wait_for_child_team(team: i32, flags: u32, timeout: i64, status: *mut c_int) -> c_int {
    let timed = timeout != haiku_abi::B_INFINITE_TIMEOUT
        && flags & (B_ABSOLUTE_TIMEOUT | B_RELATIVE_TIMEOUT) != 0;
    if timed {
        let mut remaining = timeout;
        if flags & B_ABSOLUTE_TIMEOUT != 0 {
            remaining = remaining.saturating_sub(proc::monotonic_us());
        }
        let ms = if remaining <= 0 {
            0
        } else {
            i32::try_from(remaining.saturating_add(999) / 1000).unwrap_or(i32::MAX)
        };
        match signals::wait(|| proc::wait_end(team, ms)) {
            Ok(true) => {}
            Ok(false) => {
                return if remaining <= 0 {
                    -libc::EWOULDBLOCK
                } else {
                    -libc::ETIMEDOUT
                };
            }
            Err(errno) => return -errno,
        }
    }
    match signals::wait(|| proc::reap(team)) {
        Ok(ended) => {
            guest::write(
                status,
                match ended {
                    proc::Ended::Exited(code) => code,
                    proc::Ended::Killed => B_INTERRUPTED,
                },
            );
            B_OK
        }
        // Not a child (or reaped already): as an unknown thread.
        Err(libc::ECHILD) => -libc::ESRCH,
        Err(errno) => -errno,
    }
}

/// Hostcall `wait_for_thread`.
pub extern "C" fn wait_for_thread(
    tid: c_int,
    flags: u32,
    timeout: i64,
    status: *mut c_int,
) -> c_int {
    let _b = signals::Blocked::new();
    let record = THREADS.lock().as_ref().and_then(|t| t.get(&tid).copied());
    let Some(record) = record else {
        if tid > 0 && tid != proc::pid() {
            return wait_for_child_team(tid, flags, timeout, status);
        }
        return -libc::ESRCH;
    };
    let deadline = if timeout == haiku_abi::B_INFINITE_TIMEOUT
        || flags & (B_ABSOLUTE_TIMEOUT | B_RELATIVE_TIMEOUT) == 0
    {
        None
    } else {
        let relative = if flags & B_ABSOLUTE_TIMEOUT != 0 {
            timeout.saturating_sub(proc::monotonic_us())
        } else {
            timeout
        };
        Some(proc::realtime_us().saturating_add(relative))
    };
    let value = match signals::wait(|| thread::join(record.thread, deadline)) {
        Ok(value) => value,
        Err(errno) => return -errno,
    };
    guest::write(status, c_int::try_from(value).unwrap_or(0));
    THREADS.lock().as_mut().and_then(|t| t.remove(&tid));
    if let Some((base, len)) = record.allocated {
        mem::unmap(std::ptr::with_exposed_provenance_mut(base), len);
    }
    B_OK
}

/// The `SIGKILLTHR` handler (`thread.cpp:thread_kill_thread`): the call in
/// progress ends as killed, the connection closes, and the thread leaves
/// its guest code; a killed main thread ends the team by the signal
/// (`signal.cpp:handle_signals`). Async-signal-safe throughout.
extern "C" fn kill_handler(signal: c_int, _info: *mut libc::siginfo_t, _context: *mut c_void) {
    if proc::tid() == proc::pid() {
        signals::die_by(signal);
    }
    servercalls::abandon();
    KILLED.set(true);
    jump::leave(0);
    // Not in guest code (a loader thread): nothing to return to.
    thread::exit_now();
}

/// Installs the `SIGKILLTHR` handler (`SIGRTMIN + 0`).
pub fn init_kill() -> bool {
    signals::install(libc::SIGRTMIN(), kill_handler, 0)
}
