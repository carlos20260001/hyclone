//! `wait_for_objects` (`events/wait_for_objects.cpp:_user_wait_for_objects`
//! and `common_wait_for_objects`; ARCHITECTURE.md §25): one wait on
//! semaphores, ports, threads and file descriptors at once.
//!
//! The server owns the semaphores, ports and threads: each entry for one
//! is filed with the object ([`Selection`], as the kernel's
//! `select_object`), which reports what is true at once and every change
//! after. File descriptors live in the guest's process: the server takes a
//! copy of each through the process's pidfd (`pidfd_getfd`, as
//! `lock_node` does) and polls the copies, so a descriptor the guest closes
//! meanwhile does not end the wait (`fs/fd.cpp:deselect_select_infos`
//! sends no event the caller selected, and the kernel's wait goes on). A
//! wait with descriptors polls them and an event counter that the
//! selection rings on every report and on an interruption; a wait without
//! descriptors waits on the selection alone. Either way the wait holds no
//! lock, gives its worker slot back and is interruptible
//! (`B_CAN_INTERRUPT`, as `common_wait_for_objects` passes it).
//!
//! # Results
//!
//! As the kernel's: every entry selects `B_EVENT_INVALID`,
//! `B_EVENT_ERROR` and `B_EVENT_DISCONNECTED` too; an object that cannot
//! be selected gets `B_EVENT_INVALID` and ends the call without a wait;
//! the result is the number of entries with events, each entry's events
//! written back. `B_WOULD_BLOCK`, `B_TIMED_OUT` and `B_INTERRUPTED` leave
//! the caller's entries as they were (`_user_wait_for_objects` copies
//! them back only on success).
//!
//! # Bounds
//!
//! At most [`MAX_WAIT_OBJECTS`] entries, and [`MAX_WAIT_DESCRIPTORS`] of
//! them descriptors (the kernel bounds the count by its tables' sizes;
//! the server bounds what one call makes it allocate and hold). Larger
//! calls are `B_BAD_VALUE`.

use std::{
    os::fd::{AsFd, AsRawFd, OwnedFd},
    sync::Arc,
    time::Instant,
};

use hyclone_kernel::{
    EVENT_DISCONNECTED, EVENT_ERROR, EVENT_HIGH_PRIORITY_READ, EVENT_INVALID, EVENT_PRIORITY_READ,
    EVENT_PRIORITY_WRITE, EVENT_READ, EVENT_WRITE, Port, Selection, Semaphore, Status,
    ThreadEvents, ThreadId, Timeout, Wait, Wake,
};

use crate::{
    guest,
    ipc::{caller, semaphore_timeout},
    server::Server,
    sys,
};

/// The most entries one call takes.
pub const MAX_WAIT_OBJECTS: usize = 4096;

/// The most file descriptors one call takes (each is copied into the
/// server for the wait).
pub const MAX_WAIT_DESCRIPTORS: usize = 1024;

/// `object_wait_info`'s size: `int32 object; uint16 type; uint16 events`.
const INFO_SIZE: usize = 8;

/// `B_OBJECT_TYPE_FD`.
const TYPE_FD: u16 = 0;
/// `B_OBJECT_TYPE_SEMAPHORE`.
const TYPE_SEMAPHORE: u16 = 1;
/// `B_OBJECT_TYPE_PORT`.
const TYPE_PORT: u16 = 2;
/// `B_OBJECT_TYPE_THREAD`.
const TYPE_THREAD: u16 = 3;

/// One `object_wait_info`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Info {
    object: i32,
    kind: u16,
    events: u16,
}

impl Info {
    fn parse(bytes: &[u8; INFO_SIZE]) -> Self {
        let [o0, o1, o2, o3, k0, k1, e0, e1] = *bytes;
        Self {
            object: i32::from_ne_bytes([o0, o1, o2, o3]),
            kind: u16::from_ne_bytes([k0, k1]),
            events: u16::from_ne_bytes([e0, e1]),
        }
    }

    fn write(self, bytes: &mut [u8; INFO_SIZE]) {
        let [o0, o1, o2, o3] = self.object.to_ne_bytes();
        let [k0, k1] = self.kind.to_ne_bytes();
        let [e0, e1] = self.events.to_ne_bytes();
        *bytes = [o0, o1, o2, o3, k0, k1, e0, e1];
    }
}

/// What an entry was filed with, to take it out again.
enum Selected {
    Semaphore(Arc<Semaphore>),
    Port(Arc<Port>),
    Thread(Arc<ThreadEvents>),
    /// A copy of the guest's descriptor, for entry `.0`.
    Descriptor(usize, OwnedFd),
}

/// The host's poll events for the events an entry selected (the system's
/// `B_EVENT_*` values are its `poll.h` values: `POLLRDBAND`, `POLLWRBAND`
/// and `POLLPRI` are the priority events).
fn poll_events(selected: u16) -> libc::c_short {
    let mut events = 0;
    for (event, host) in [
        (EVENT_READ, libc::POLLIN),
        (EVENT_WRITE, libc::POLLOUT),
        (EVENT_PRIORITY_READ, libc::POLLRDBAND),
        (EVENT_PRIORITY_WRITE, libc::POLLWRBAND),
        (EVENT_HIGH_PRIORITY_READ, libc::POLLPRI),
    ] {
        if selected & event != 0 {
            events |= host;
        }
    }
    events
}

/// The system's events for what the host's poll reported.
fn guest_events(revents: libc::c_short) -> u16 {
    let mut events = 0;
    for (host, event) in [
        (libc::POLLIN, EVENT_READ),
        (libc::POLLOUT, EVENT_WRITE),
        (libc::POLLRDBAND, EVENT_PRIORITY_READ),
        (libc::POLLWRBAND, EVENT_PRIORITY_WRITE),
        (libc::POLLPRI, EVENT_HIGH_PRIORITY_READ),
        (libc::POLLERR, EVENT_ERROR),
        (libc::POLLHUP, EVENT_DISCONNECTED),
        (libc::POLLNVAL, EVENT_INVALID),
    ] {
        if revents & host != 0 {
            events |= event;
        }
    }
    events
}

/// `wait_for_objects(infos, count, flags, timeout)`.
///
/// # Errors
///
/// `B_BAD_VALUE` for a negative or too large count, or both timeout
/// flags; `B_BAD_ADDRESS`; `B_WOULD_BLOCK`, `B_TIMED_OUT` or
/// `B_INTERRUPTED` when no event came.
pub(crate) fn wait_for_objects(
    server: &Server,
    (pid, wait): (i32, Wait<'_>),
    (address, count): (i64, i64),
    flags: u32,
    timeout: i64,
) -> Result<i64, Status> {
    let count = usize::try_from(count)
        .ok()
        .filter(|&count| count <= MAX_WAIT_OBJECTS)
        .ok_or(Status::BAD_VALUE)?;
    let timeout = guest::limit(server, semaphore_timeout(flags, timeout)?);
    let address = usize::try_from(address).map_err(|_| Status::BAD_ADDRESS)?;
    let mut bytes = vec![0u8; count * INFO_SIZE];
    let process = if count == 0 {
        None
    } else {
        let process = caller(server, pid)?;
        process
            .read_bytes(address, &mut bytes)
            .map_err(|_| Status::BAD_ADDRESS)?;
        Some(process)
    };
    let mut infos: Vec<Info> = bytes
        .as_chunks::<INFO_SIZE>()
        .0
        .iter()
        .map(Info::parse)
        .collect();
    let descriptors = infos.iter().filter(|i| i.kind == TYPE_FD).count();
    if descriptors > MAX_WAIT_DESCRIPTORS {
        return Err(Status::BAD_VALUE);
    }

    let selected: Vec<u16> = infos.iter().map(|i| i.events).collect();
    let bell = if descriptors > 0 {
        Some(Arc::new(sys::event_fd().map_err(|_| Status::NO_MEMORY)?))
    } else {
        None
    };
    let selection = Arc::new(match &bell {
        Some(bell) => {
            let bell = Arc::clone(bell);
            Selection::new(&selected).with_bell(move || sys::ring(bell.as_fd()))
        }
        None => Selection::new(&selected),
    });

    // `select_object` for each entry, in order.
    let mut filed = Vec::with_capacity(infos.len());
    let mut invalid = false;
    for (index, info) in infos.iter().enumerate() {
        match select(server, process.as_ref(), &selection, index, *info) {
            Some(target) => filed.push(target),
            None => {
                selection.notify(index, EVENT_INVALID);
                invalid = true;
            }
        }
    }

    // An entry that could not be selected ends the call without a wait;
    // what the other entries reported when selected still counts, the
    // descriptors' too (one poll that does not wait).
    let status = match (&bell, invalid) {
        (Some(bell), true) => {
            let _ = wait_with_descriptors(&selection, &filed, bell, Timeout::Immediate, wait);
            Ok(())
        }
        (None, true) => Ok(()),
        (Some(bell), false) => wait_with_descriptors(&selection, &filed, bell, timeout, wait),
        (None, false) => selection.wait(timeout, wait),
    };

    // `deselect_object`.
    for target in &filed {
        match target {
            Selected::Semaphore(sem) => sem.deselect(&selection),
            Selected::Port(port) => port.deselect(&selection),
            Selected::Thread(thread) => thread.deselect(&selection),
            Selected::Descriptor(..) => {}
        }
    }
    drop(filed);
    status?;

    let happened = selection.events();
    let mut ready = 0i64;
    for (info, happened) in infos.iter_mut().zip(happened) {
        info.events = selection_mask(info.events) & happened;
        if info.events != 0 {
            ready += 1;
        }
    }
    if let Some(process) = process {
        for (chunk, info) in bytes.as_chunks_mut::<INFO_SIZE>().0.iter_mut().zip(&infos) {
            info.write(chunk);
        }
        process
            .write_bytes(address, &bytes)
            .map_err(|_| Status::BAD_ADDRESS)?;
    }
    Ok(ready)
}

/// What an entry selects: what it asked for and the events always
/// selected (`common_wait_for_objects` adds them to the caller's entry).
fn selection_mask(events: u16) -> u16 {
    events | hyclone_kernel::ALWAYS_SELECTED
}

/// Files entry `index` with its object; `None` when the object cannot be
/// selected (unknown, gone, a closed port, a bad descriptor, an unknown
/// type).
fn select(
    server: &Server,
    process: Option<&guest::Process>,
    selection: &Arc<Selection>,
    index: usize,
    info: Info,
) -> Option<Selected> {
    match info.kind {
        TYPE_SEMAPHORE => {
            let sem = server.objects().semaphore(info.object)?;
            sem.select(selection, index).ok()?;
            Some(Selected::Semaphore(sem))
        }
        TYPE_PORT => {
            let port = server.objects().port(info.object)?;
            port.select(selection, index).ok()?;
            Some(Selected::Port(port))
        }
        TYPE_THREAD => {
            let events = Arc::clone(&server.teams().thread(ThreadId(info.object))?.events);
            events.select(selection, index).ok()?;
            Some(Selected::Thread(events))
        }
        TYPE_FD => {
            let copy = process?.duplicate_fd(info.object).ok()?;
            Some(Selected::Descriptor(index, copy))
        }
        _ => None,
    }
}

/// The wait of a call with descriptors: polls their copies and the bell,
/// reporting what they show to the selection, until an entry has an
/// event, the timeout passes or the call is interrupted. The first poll
/// does not wait: what is true already counts, as `select_fd` reports it.
fn wait_with_descriptors(
    selection: &Arc<Selection>,
    filed: &[Selected],
    bell: &OwnedFd,
    timeout: Timeout,
    wait: Wait<'_>,
) -> Result<(), Status> {
    let mut entries = Vec::new();
    let mut fds: Vec<libc::pollfd> = Vec::new();
    for target in filed {
        if let Selected::Descriptor(index, copy) = target {
            entries.push(*index);
            fds.push(libc::pollfd {
                fd: copy.as_raw_fd(),
                events: poll_events(selection.selected(*index)),
                revents: 0,
            });
        }
    }
    fds.push(libc::pollfd {
        fd: bell.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    });
    let workers = wait.workers();
    let _watch = wait.watch(Arc::clone(selection) as Arc<dyn Wake>);
    let deadline = timeout.deadline();
    let mut first = true;
    loop {
        let left_ms = if first {
            0
        } else {
            match deadline {
                None => -1,
                Some(deadline) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    // Rounded up, so a wait does not end early.
                    let ms = left.as_micros().div_ceil(1000);
                    libc::c_int::try_from(ms).unwrap_or(libc::c_int::MAX)
                }
            }
        };
        for fd in &mut fds {
            fd.revents = 0;
        }
        let polled = if first {
            sys::poll(&mut fds, 0)
        } else {
            workers.blocking(|| sys::poll(&mut fds, left_ms))
        };
        first = false;
        polled.map_err(|_| Status::NO_MEMORY)?;
        for (index, fd) in entries.iter().zip(&fds) {
            if fd.revents != 0 {
                selection.notify(*index, guest_events(fd.revents));
            }
        }
        if fds.last().is_some_and(|bell| bell.revents != 0) {
            sys::drain(bell.as_fd());
        }
        if selection.any() {
            return Ok(());
        }
        if wait.interrupted() {
            return Err(Status::INTERRUPTED);
        }
        if timeout == Timeout::Immediate {
            return Err(Status::WOULD_BLOCK);
        }
        if deadline.is_some_and(|d| d <= Instant::now()) {
            return Err(Status::TIMED_OUT);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Info, guest_events, poll_events};
    use hyclone_kernel::{EVENT_DISCONNECTED, EVENT_READ, EVENT_WRITE};

    #[test]
    fn infos_read_and_write_as_the_system_lays_them_out() {
        let info = Info {
            object: -7,
            kind: 2,
            events: 0x1003,
        };
        let mut bytes = [0u8; 8];
        info.write(&mut bytes);
        assert_eq!(Info::parse(&bytes), info);
        assert_eq!(bytes[..4], (-7i32).to_ne_bytes());
    }

    #[test]
    fn events_map_to_the_hosts_poll_and_back() {
        assert_eq!(
            poll_events(EVENT_READ | EVENT_WRITE),
            libc::POLLIN | libc::POLLOUT
        );
        assert_eq!(
            guest_events(libc::POLLIN | libc::POLLHUP),
            EVENT_READ | EVENT_DISCONNECTED
        );
    }
}
