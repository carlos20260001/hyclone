//! The loader's answer to a stop from the server (`haiku-loader`'s
//! `requests.rs`, [`hyclone_proto::stop`]), for tests whose process is the
//! guest: `suspend_thread` of another thread sends that thread the request
//! signal with a stop, which it waits out in the handler until the
//! continue for it comes. Without a handler the signal would end the
//! process. Shared by the server's tests (`#[path]`).
//!
//! A plain request (no value) is ignored: these tests send none.

#![allow(dead_code, reason = "each test binary uses what it needs")]

use std::{
    cell::Cell,
    ffi::{c_int, c_void},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::{
        Once, OnceLock,
        atomic::{AtomicI32, Ordering},
    },
};

use hyclone_proto::stop::{self, Order};

thread_local! {
    static CONTINUED: Cell<u64> = const { Cell::new(0) };
}

/// Where the handler reports a stop it starts (`b'S'`) and ends (`b'C'`),
/// -1 for nowhere.
static REPORTS: AtomicI32 = AtomicI32::new(-1);

fn report(byte: u8) {
    let fd = REPORTS.load(Ordering::Acquire);
    if fd >= 0 {
        // SAFETY: one byte from a local to a pipe: async-signal-safe.
        unsafe { libc::write(fd, (&raw const byte).cast(), 1) };
    }
}

extern "C" fn on_request(_: c_int, info: *mut libc::siginfo_t, _: *mut c_void) {
    // SAFETY: the kernel passes an SA_SIGINFO handler a valid siginfo.
    let Some(info) = (unsafe { info.as_ref() }) else {
        return;
    };
    if info.si_code != libc::SI_QUEUE {
        return;
    }
    // SAFETY: SI_QUEUE: the kernel filled si_value.
    let value = unsafe { info.si_value() }.sival_ptr.addr();
    match u64::try_from(value).ok().and_then(stop::decode) {
        Some(Order::Stop(generation)) => {
            report(b'S');
            // SAFETY: a local sigset_t, filled and edited in place.
            let mask = unsafe {
                let mut mask: libc::sigset_t = std::mem::zeroed();
                libc::sigfillset(&raw mut mask);
                libc::sigdelset(&raw mut mask, hyclone_server_core::request_signal());
                libc::sigdelset(&raw mut mask, hyclone_server_core::kill_signal());
                mask
            };
            while !stop::is_over(generation, CONTINUED.get()) {
                // SAFETY: a valid mask for the call.
                unsafe { libc::sigsuspend(&raw const mask) };
            }
            report(b'C');
        }
        Some(Order::Continue(generation)) => {
            CONTINUED.set(generation.max(CONTINUED.get()));
        }
        None => {}
    }
}

/// Installs the handler for the request signal, and opens its reports,
/// once per process.
pub fn install() {
    reports();
}

fn install_handler() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: a zeroed sigaction is a valid value to fill in; the
        // handler is async-signal-safe; the action lives for the call.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_request as *const () as usize;
            action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
            libc::sigfillset(&raw mut action.sa_mask);
            assert_eq!(
                libc::sigaction(
                    hyclone_server_core::request_signal(),
                    &raw const action,
                    std::ptr::null_mut()
                ),
                0
            );
        }
    });
}

/// The read end of the handler's reports (installing the handler too).
pub fn reports() -> &'static OwnedFd {
    static READ: OnceLock<OwnedFd> = OnceLock::new();
    READ.get_or_init(|| {
        let mut fds = [0; 2];
        // SAFETY: pipe2 writes two descriptors into the local array.
        assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
        REPORTS.store(fds[1], Ordering::Release);
        install_handler();
        // SAFETY: a new descriptor nothing else owns.
        unsafe { OwnedFd::from_raw_fd(fds[0]) }
    })
}

/// The next report, waiting for it.
pub fn next_report() -> u8 {
    let mut byte = 0u8;
    // SAFETY: one byte into a local from a descriptor that lives for the
    // process.
    let read = unsafe { libc::read(reports().as_raw_fd(), (&raw mut byte).cast(), 1) };
    assert_eq!(read, 1);
    byte
}

/// Whether a report is waiting, without waiting.
pub fn report_waiting() -> bool {
    let mut poll = libc::pollfd {
        fd: reports().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one pollfd, a local, and no wait.
    unsafe { libc::poll(&raw mut poll, 1, 0) == 1 }
}
