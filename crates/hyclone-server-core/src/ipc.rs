//! Ports and semaphores (R2a, docs/goals/specs/R2a-ports-semaphores.md):
//! the servercalls of the C++ server's `port.cpp` and `hsemaphore.cpp`, over
//! the kernel objects of `hyclone-kernel`.
//!
//! # Locks
//!
//! The registries ([`Objects`]) are one mutex. The order is
//! **teams → objects → a port's or semaphore's own state**; no code takes
//! them the other way round. A port's or semaphore's lock is only held for
//! short, non-blocking work (its waits release it), and no registry lock is
//! held across a wait: a call clones the object's `Arc` out, drops the
//! registry, and waits on the object alone, with its worker slot given back
//! (`Port::wait`, `Semaphore::acquire`; antipattern pass 15).
//!
//! # Ownership
//!
//! Every object records its owning team. When a team goes
//! ([`Server::remove_team_locked`]), what it owns is deleted, waking its waiters
//! with `B_BAD_PORT_ID` / `B_BAD_SEM_ID`, as the C++ server's disconnect
//! does. An object created while its team is being removed is caught by a
//! second look after it is registered (see [`register_owned`]).
//!
//! # Where this differs from the C++ server
//!
//! Each is deliberate and listed in ARCHITECTURE.md §18:
//!
//! - Guest lengths are bounded before anything is allocated: a name is read
//!   only as far as an object keeps it ([`MAX_NAME`] bytes), and a message
//!   larger than [`MAX_MESSAGE_SIZE`] is refused with `B_BAD_VALUE`, as the
//!   system's kernel refuses it. (The C++ server allocates whatever size the
//!   guest names.)
//! - A semaphore count above `INT32_MAX`, and a `release_sem_etc` count of
//!   0, are `B_BAD_VALUE`, as on the system; the C++ server turns the first
//!   into a negative count and accepts the second.
//! - `get_next_port_info` reports a team's last port: the C++ server skips
//!   it when the cookie equals its id, which the previous call's cookie
//!   (`id + 1`) does whenever two ports have consecutive ids.
//! - Deleting one of two ports with the same name leaves the other findable
//!   (the C++ name map forgets the name altogether).
//! - Since C3, as the system's kernel: port reads on a closed, empty port
//!   fail at once, `close_port` wakes readers and may be repeated, ports
//!   take `B_ABSOLUTE_TIMEOUT`, semaphore waiters are served in order with
//!   a negative count while they wait, `B_RELEASE_ALL` and
//!   `B_RELEASE_IF_WAITING_ONLY` work, and a relative timeout at or below
//!   0 is `B_WOULD_BLOCK` (ARCHITECTURE.md, "C3: ports, semaphores and
//!   waits as the system's kernel").

use std::{
    collections::{BTreeSet, HashMap, hash_map::Entry},
    mem::offset_of,
    sync::Arc,
};

use haiku_abi::{
    B_ABSOLUTE_TIMEOUT, B_RELATIVE_TIMEOUT, B_RELEASE_ALL, B_RELEASE_IF_WAITING_ONLY, B_TIMEOUT,
};
use hyclone_auth::{Plain, RemotePtr};
use hyclone_kernel::{
    Calls, IdTable, MAX_NAME, MAX_QUEUE_LENGTH, Message, MessageInfo, Port, PortInfo, Semaphore,
    Status, TeamId, Teams, Timeout, Wait,
};
use hyclone_proto::ServercallId;

use crate::{
    area,
    guest::{self, Process},
    notify::{Event, Notices, TeamEvent, ThreadEvent},
    server::Server,
    sys,
};

/// The largest message a port takes, in bytes (the system's
/// `PORT_MAX_MESSAGE_SIZE`).
pub const MAX_MESSAGE_SIZE: usize = 256 * 1024;

/// The server's ports and semaphores.
#[derive(Debug, Default)]
pub(crate) struct Objects {
    ports: IdTable<Arc<Port>>,
    /// Port ids by name. Names need not be unique; `find_port` gives the
    /// lowest id, which is the first created until ids wrap.
    port_names: HashMap<Vec<u8>, BTreeSet<i32>>,
    semaphores: IdTable<Arc<Semaphore>>,
}

impl Objects {
    pub(crate) fn add_port(&mut self, port: Arc<Port>) -> Option<i32> {
        let name = port.name();
        let id = self.ports.add(port)?;
        self.port_names.entry(name).or_default().insert(id);
        Some(id)
    }

    pub(crate) fn port(&self, id: i32) -> Option<Arc<Port>> {
        self.ports.get(id).cloned()
    }

    pub(crate) fn remove_port(&mut self, id: i32) -> Option<Arc<Port>> {
        let port = self.ports.remove(id)?;
        if let Entry::Occupied(mut ids) = self.port_names.entry(port.name()) {
            ids.get_mut().remove(&id);
            if ids.get().is_empty() {
                ids.remove();
            }
        }
        Some(port)
    }

    /// Whether no port or semaphore is registered (for the fuzz driver's
    /// checks).
    #[cfg(any(test, fuzzing))]
    pub(crate) fn is_empty(&self) -> bool {
        self.ports.is_empty() && self.port_names.is_empty() && self.semaphores.is_empty()
    }

    pub(crate) fn find_port(&self, name: &[u8]) -> Option<i32> {
        self.port_names.get(name)?.first().copied()
    }

    /// The first port `team` owns with an id of at least `from`.
    fn next_port_of(&self, team: i32, from: i32) -> Option<(i32, Arc<Port>)> {
        let mut after = from.checked_sub(1)?;
        while let Some((id, port)) = self.ports.next_after(after) {
            if port.owner() == team {
                return Some((id, Arc::clone(port)));
            }
            after = id;
        }
        None
    }

    pub(crate) fn semaphore(&self, id: i32) -> Option<Arc<Semaphore>> {
        self.semaphores.get(id).cloned()
    }

    /// Takes semaphore `id` out of the registry; the caller deletes it once
    /// the registry lock is released.
    pub(crate) fn remove_semaphore(&mut self, id: i32) -> Option<Arc<Semaphore>> {
        self.semaphores.remove(id)
    }

    /// Registers a semaphore and returns its id.
    #[cfg(test)]
    pub(crate) fn add_semaphore(&mut self, sem: Arc<Semaphore>) -> Option<i32> {
        self.semaphores.add(sem)
    }

    /// Takes out of the registries everything `team` owns. The caller
    /// deletes the objects once the registry lock is released.
    fn take_team(&mut self, team: i32) -> (Vec<Arc<Port>>, Vec<Arc<Semaphore>>) {
        let ports: Vec<i32> = self
            .ports
            .iter()
            .filter(|(_, port)| port.owner() == team)
            .map(|(id, _)| id)
            .collect();
        let ports = ports
            .into_iter()
            .filter_map(|id| self.remove_port(id))
            .collect();
        let semaphores: Vec<i32> = self
            .semaphores
            .iter()
            .filter(|(_, sem)| sem.owner() == team)
            .map(|(id, _)| id)
            .collect();
        let semaphores = semaphores
            .into_iter()
            .filter_map(|id| self.semaphores.remove(id))
            .collect();
        (ports, semaphores)
    }
}

/// What a removed team owned, taken out of the registries, and what is to
/// be announced about it. Dropping it deletes the objects, waking their
/// waiters with a bad-id error, removes or closes the files no area uses
/// any more, and then delivers the notices (team and thread events, the
/// debugger's message). Callers must drop it after releasing their locks:
/// removing a large shared-memory file can take a while, and must not hold
/// up every other call, and no notification is delivered under a lock.
#[derive(Debug)]
pub(crate) struct Orphans {
    ports: Vec<Arc<Port>>,
    semaphores: Vec<Arc<Semaphore>>,
    files: area::Released,
    /// Host watches of the team's node monitor listeners, given back.
    watches: crate::node_monitor::Unwatch,
    /// The calls of the team's connections, closed once the locks are
    /// released, so a dead guest's waits end (ARCHITECTURE.md §25).
    calls: Vec<Arc<Calls>>,
    /// Delivered last, when the fields above are done with.
    pub(crate) notices: Notices,
}

impl Drop for Orphans {
    fn drop(&mut self) {
        for calls in self.calls.drain(..) {
            calls.close();
        }
        for port in self.ports.drain(..) {
            port.delete();
        }
        for sem in self.semaphores.drain(..) {
            sem.delete();
        }
        self.files.release();
        drop(std::mem::take(&mut self.watches));
        // `notices` delivers as it drops, after this.
    }
}

impl Server {
    /// Removes team `pid` and takes out what it owns, with the teams lock
    /// held by the caller (teams → objects, then teams → areas; the two
    /// registries are never held together), so no connect, disconnect or
    /// fork can come between the team's removal and its objects' and areas'.
    /// Its removal, and that of the threads it still had, are announced
    /// when the result is dropped.
    pub(crate) fn remove_team_locked(&self, teams: &mut Teams, pid: i32) -> Orphans {
        let removed = teams.remove_team(TeamId(pid));
        crate::fs_calls::team_removed_locked(self, pid);
        let mut orphans = self.orphan_objects(pid);
        // Every connection of the team (teams → connections; a thread's
        // `calls` are its primary connection's): their calls end as killed.
        orphans.calls = self
            .connections()
            .values()
            .filter(|c| c.pid == pid)
            .map(|c| Arc::clone(&c.calls))
            .collect();
        let nub_port = removed.as_ref().map_or(-1, |t| t.info.debugger_nub_port);
        let (debugger, nub) = self.end_debugging_locked(pid, nub_port);
        orphans.ports.extend(nub);
        if let Some(event) = debugger {
            orphans.notices.push(event);
        }
        orphans.notices.push(Event::Team(TeamEvent::Removed, pid));
        for thread in removed.iter().flat_map(|team| team.threads()) {
            orphans
                .notices
                .push(Event::Thread(ThreadEvent::Removed, thread.0, pid));
        }
        self.notify.system().remove_team(pid);
        orphans.watches = self.nodes.remove_team_locked(pid);
        orphans
    }

    /// Takes out what team `pid` owns, leaving the team (an image that
    /// ended in `exec`). The caller holds the teams lock. The messaging
    /// service ends too if the team was it, as the C++ disconnect
    /// unregisters it whenever a process ends.
    pub(crate) fn orphan_objects(&self, pid: i32) -> Orphans {
        let (ports, semaphores) = self.objects().take_team(pid);
        let mut files = self.released(self.areas().take_team(pid));
        if let Some(messaging) = self.end_messaging_locked(pid) {
            files.absorb(messaging);
        }
        Orphans {
            ports,
            semaphores,
            files,
            watches: crate::node_monitor::Unwatch::default(),
            calls: Vec::new(),
            notices: Notices::new(self),
        }
    }

    /// Whether port `id` exists.
    pub(crate) fn port_exists(&self, id: i32) -> bool {
        self.objects().port(id).is_some()
    }
}

/// `haiku_port_info` as written into a guest.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PortInfoAbi {
    port: i32,
    team: i32,
    name: [u8; 32],
    capacity: i32,
    queue_count: i32,
    total_count: i32,
}

const _: () = {
    use haiku_abi::haiku_port_info as C;
    assert!(size_of::<PortInfoAbi>() == size_of::<C>());
    assert!(offset_of!(PortInfoAbi, port) == offset_of!(C, port));
    assert!(offset_of!(PortInfoAbi, team) == offset_of!(C, team));
    assert!(offset_of!(PortInfoAbi, name) == offset_of!(C, name));
    assert!(offset_of!(PortInfoAbi, capacity) == offset_of!(C, capacity));
    assert!(offset_of!(PortInfoAbi, queue_count) == offset_of!(C, queue_count));
    assert!(offset_of!(PortInfoAbi, total_count) == offset_of!(C, total_count));
};

// SAFETY: integers and a byte array, 4-byte aligned with no gaps (the
// asserts above pin the C layout): no padding, every bit pattern valid.
unsafe impl Plain for PortInfoAbi {}

impl PortInfoAbi {
    fn new(id: i32, info: &PortInfo) -> Self {
        let mut name = [0u8; 32];
        // At most MAX_NAME (31) bytes: the last stays NUL.
        let length = info.name.len().min(MAX_NAME);
        name[..length].copy_from_slice(&info.name[..length]);
        Self {
            port: id,
            team: info.team,
            name,
            capacity: info.capacity,
            queue_count: info.queue_count,
            total_count: info.total_count,
        }
    }
}

/// `haiku_port_message_info` as written into a guest, its tail padding
/// made a field.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MessageInfoAbi {
    size: u64,
    sender: u32,
    sender_group: u32,
    sender_team: i32,
    padding: u32,
}

const _: () = {
    use haiku_abi::haiku_port_message_info as C;
    assert!(size_of::<MessageInfoAbi>() == size_of::<C>());
    assert!(offset_of!(MessageInfoAbi, size) == offset_of!(C, size));
    assert!(offset_of!(MessageInfoAbi, sender) == offset_of!(C, sender));
    assert!(offset_of!(MessageInfoAbi, sender_group) == offset_of!(C, sender_group));
    assert!(offset_of!(MessageInfoAbi, sender_team) == offset_of!(C, sender_team));
};

// SAFETY: integers only, with the one padding gap made an explicit field:
// no padding bytes, every bit pattern valid.
unsafe impl Plain for MessageInfoAbi {}

impl From<MessageInfo> for MessageInfoAbi {
    fn from(info: MessageInfo) -> Self {
        Self {
            size: u64::try_from(info.size).unwrap_or(u64::MAX),
            sender: info.sender,
            sender_group: info.sender_group,
            sender_team: info.sender_team,
            padding: 0,
        }
    }
}

/// An `int` argument, as C++ receives it from the word: its low 32 bits.
pub(crate) fn int(arg: i64) -> i32 {
    let [a, b, c, d, ..] = arg.to_le_bytes();
    i32::from_le_bytes([a, b, c, d])
}

/// An `unsigned int` argument: its low 32 bits.
pub(crate) fn uint(arg: i64) -> u32 {
    let [a, b, c, d, ..] = arg.to_le_bytes();
    u32::from_le_bytes([a, b, c, d])
}

/// A `size_t` or pointer argument: the word's bits, unsigned.
pub(crate) fn size(arg: i64) -> usize {
    usize::try_from(arg.cast_unsigned()).unwrap_or(usize::MAX)
}

/// The calling process, to read and write its memory.
pub(crate) fn caller(server: &Server, pid: i32) -> Result<Process, Status> {
    server.registry.handle(pid).map_err(|_| Status::BAD_VALUE)
}

/// Reads a name of `length` bytes at `address`, only as far as an object
/// keeps it ([`MAX_NAME`] bytes), so a long length allocates nothing.
fn read_name(process: &Process, address: i64, length: i64) -> Result<Vec<u8>, Status> {
    let mut name = vec![0; size(length).min(MAX_NAME)];
    process
        .read_bytes(size(address), &mut name)
        .map_err(|_| Status::BAD_ADDRESS)?;
    Ok(name)
}

/// Writes `value` at the guest `address`.
pub(crate) fn write<T: Plain>(process: &Process, address: i64, value: &T) -> Result<(), Status> {
    process
        .write(RemotePtr::new(size(address)), value)
        .map_err(|_| Status::BAD_ADDRESS)
}

/// A port call's timeout, as the system's `port.cpp` reads it
/// (`read_port_etc`, `writev_port_etc`, `_get_port_message_info_etc`):
/// relative with `B_TIMEOUT` (`B_RELATIVE_TIMEOUT`), where a timeout at or
/// below 0 does not wait (`B_WOULD_BLOCK`); absolute with
/// `B_ABSOLUTE_TIMEOUT`; otherwise none. (The C++ server ignores
/// `B_ABSOLUTE_TIMEOUT` and answers a negative relative timeout with
/// `B_TIMED_OUT`.)
fn port_timeout(server: &Server, flags: u32, timeout: i64) -> Timeout {
    guest::limit(
        server,
        if flags & B_TIMEOUT != 0 {
            if timeout <= 0 {
                Timeout::Immediate
            } else {
                Timeout::relative_micros(timeout)
            }
        } else if flags & B_ABSOLUTE_TIMEOUT != 0 {
            Timeout::absolute_micros(timeout, sys::monotonic_micros())
        } else {
            Timeout::Never
        },
    )
}

/// `acquire_sem_etc`'s timeout, as the system's `sem.cpp:switch_sem_etc`
/// reads it: both timeout flags together are `B_BAD_VALUE`; a relative
/// timeout at or below 0 does not wait (`B_WOULD_BLOCK`); an absolute one
/// in the past fails with `B_TIMED_OUT`. Other flags are accepted:
/// `B_CAN_INTERRUPT` is what the system's `_user_acquire_sem_etc` sets for
/// every guest call anyway. (The C++ server refuses every other flag.)
pub(crate) fn semaphore_timeout(flags: u32, timeout: i64) -> Result<Timeout, Status> {
    let both = B_RELATIVE_TIMEOUT | B_ABSOLUTE_TIMEOUT;
    if flags & both == both {
        return Err(Status::BAD_VALUE);
    }
    Ok(if flags & B_RELATIVE_TIMEOUT != 0 {
        if timeout <= 0 {
            Timeout::Immediate
        } else {
            Timeout::relative_micros(timeout)
        }
    } else if flags & B_ABSOLUTE_TIMEOUT != 0 {
        Timeout::absolute_micros(timeout, sys::monotonic_micros())
    } else {
        Timeout::Never
    })
}

/// Registers an object for `pid` with `add`, then checks the team is still
/// there. A team removed meanwhile may have swept the registries before
/// the object was in them; then the object is taken out again with
/// `remove`, and deleted. The team's removal happens before its sweep, and
/// the object's registration before this check, so one of the two sees it.
fn register_owned<T>(
    server: &Server,
    pid: i32,
    add: impl FnOnce(&mut Objects) -> Option<i32>,
    remove: impl FnOnce(&mut Objects, i32) -> Option<T>,
    delete: impl FnOnce(T),
) -> Result<i32, Status> {
    // Every id taken: the system's B_NO_MORE_PORTS/SEMS; the C++ server
    // has no such limit, and the guest only sees a failure.
    let id = add(&mut server.objects()).ok_or(Status::BAD_VALUE)?;
    if server.teams().team(TeamId(pid)).is_none() {
        let object = remove(&mut server.objects(), id);
        if let Some(object) = object {
            delete(object);
        }
        return Err(Status::BAD_VALUE);
    }
    Ok(id)
}

/// Runs one port or semaphore call, or `None` if `call` is not one.
///
/// `wait` is how this call's waits wait: every semaphore and port wait of a
/// userland call is interruptible (`sem.cpp:_user_acquire_sem_etc` and
/// `port.cpp:_user_read_port_etc` and friends add `B_CAN_INTERRUPT`).
pub(crate) fn dispatch(
    server: &Server,
    pid: i32,
    wait: Wait<'_>,
    call: ServercallId,
    args: [i64; 6],
) -> Option<Result<i64, Status>> {
    let [a1, a2, a3, a4, a5, a6] = args;
    let done = |r: Result<(), Status>| r.map(|()| 0);
    Some(match call {
        ServercallId::CreateSem => create_sem(server, pid, int(a1), a2, a3),
        ServercallId::DeleteSem => done(delete_sem(server, pid, int(a1))),
        ServercallId::AcquireSem => done(acquire_sem(server, wait, int(a1), 1, 0, 0)),
        ServercallId::AcquireSemEtc => {
            done(acquire_sem(server, wait, int(a1), uint(a2), uint(a3), a4))
        }
        ServercallId::ReleaseSem => done(release_sem(server, int(a1), 1, 0)),
        ServercallId::ReleaseSemEtc => done(release_sem(server, int(a1), uint(a2), uint(a3))),
        ServercallId::GetSemCount => done(get_sem_count(server, pid, int(a1), a2)),
        ServercallId::GetSystemSemCount => Ok(server
            .objects()
            .semaphores
            .len()
            .try_into()
            .unwrap_or(i64::MAX)),
        ServercallId::CreatePort => create_port(server, pid, int(a1), a2, a3),
        ServercallId::ClosePort => done(port(server, int(a1)).and_then(|p| p.close())),
        ServercallId::DeletePort => done(delete_port(server, int(a1))),
        ServercallId::FindPort => find_port(server, pid, a1, a2),
        ServercallId::GetPortInfo => done(get_port_info(server, pid, int(a1), a2)),
        ServercallId::GetNextPortInfo => done(get_next_port_info(server, pid, int(a1), a2, a3)),
        ServercallId::PortCount => port(server, int(a1)).map(|p| i64::from(p.info().queue_count)),
        ServercallId::PortBufferSizeEtc => port(server, int(a1)).and_then(|p| {
            p.buffer_size(port_timeout(server, uint(a2), a3), wait)
                .map(|size| i64::try_from(size).unwrap_or(i64::MAX))
        }),
        ServercallId::SetPortOwner => done(set_port_owner(server, int(a1), int(a2))),
        ServercallId::WritePortEtc => done(write_port_etc(
            server,
            (pid, wait),
            int(a1),
            int(a2),
            (a3, size(a4)),
            port_timeout(server, uint(a5), a6),
        )),
        ServercallId::ReadPortEtc => read_port_etc(
            server,
            (pid, wait),
            int(a1),
            (a2, a3, size(a4)),
            port_timeout(server, uint(a5), a6),
        ),
        ServercallId::GetPortMessageInfoEtc => done(get_port_message_info_etc(
            server,
            (pid, wait),
            int(a1),
            (a2, size(a3)),
            port_timeout(server, uint(a4), a5),
        )),
        _ => return None,
    })
}

fn semaphore(server: &Server, id: i32) -> Result<Arc<Semaphore>, Status> {
    server.objects().semaphore(id).ok_or(Status::BAD_SEM_ID)
}

fn create_sem(
    server: &Server,
    pid: i32,
    count: i32,
    name: i64,
    length: i64,
) -> Result<i64, Status> {
    let name = read_name(&caller(server, pid)?, name, length)?;
    let sem = Arc::new(Semaphore::new(pid, count, name)?);
    let id = register_owned(
        server,
        pid,
        |objects| objects.semaphores.add(sem),
        |objects, id| objects.semaphores.remove(id),
        |sem| sem.delete(),
    )?;
    Ok(i64::from(id))
}

/// Only the owner may delete a semaphore; to others it does not exist.
fn delete_sem(server: &Server, pid: i32, id: i32) -> Result<(), Status> {
    let sem = {
        let mut objects = server.objects();
        match objects.semaphore(id) {
            Some(sem) if sem.owner() == pid => objects.semaphores.remove(id),
            _ => None,
        }
    }
    .ok_or(Status::BAD_SEM_ID)?;
    sem.delete();
    Ok(())
}

fn acquire_sem(
    server: &Server,
    wait: Wait<'_>,
    id: i32,
    count: u32,
    flags: u32,
    timeout: i64,
) -> Result<(), Status> {
    let sem = semaphore(server, id)?;
    let count = i32::try_from(count).map_err(|_| Status::BAD_VALUE)?;
    if count < 1 {
        return Err(Status::BAD_VALUE);
    }
    let timeout = guest::limit(server, semaphore_timeout(flags, timeout)?);
    sem.acquire(count, timeout, wait)
}

/// `release_sem_etc`, with the system's flags (`sem.cpp:release_sem_etc`):
/// `B_RELEASE_ALL`, `B_RELEASE_IF_WAITING_ONLY`; `B_DO_NOT_RESCHEDULE` and
/// unknown flags change nothing here. The count is the system's `int32`.
fn release_sem(server: &Server, id: i32, count: u32, flags: u32) -> Result<(), Status> {
    let sem = semaphore(server, id)?;
    sem.release_etc(
        count.cast_signed(),
        flags & B_RELEASE_ALL != 0,
        flags & B_RELEASE_IF_WAITING_ONLY != 0,
    )
}

fn get_sem_count(server: &Server, pid: i32, id: i32, address: i64) -> Result<(), Status> {
    let count = semaphore(server, id)?.count();
    write(&caller(server, pid)?, address, &count)
}

fn port(server: &Server, id: i32) -> Result<Arc<Port>, Status> {
    server.objects().port(id).ok_or(Status::BAD_PORT_ID)
}

fn create_port(
    server: &Server,
    pid: i32,
    capacity: i32,
    name: i64,
    length: i64,
) -> Result<i64, Status> {
    // Checked before the name is read, as the C++ server does.
    if !(1..=MAX_QUEUE_LENGTH).contains(&capacity) {
        return Err(Status::BAD_VALUE);
    }
    let name = read_name(&caller(server, pid)?, name, length)?;
    let port = Arc::new(Port::new(pid, capacity, name)?);
    let id = register_owned(
        server,
        pid,
        |objects| objects.add_port(port),
        Objects::remove_port,
        |port| port.delete(),
    )?;
    Ok(i64::from(id))
}

/// Any team may delete any port, as in the C++ server (and the system,
/// for user ports).
fn delete_port(server: &Server, id: i32) -> Result<(), Status> {
    let port = server
        .objects()
        .remove_port(id)
        .ok_or(Status::BAD_PORT_ID)?;
    port.delete();
    Ok(())
}

/// The name is compared whole: a length beyond what a port keeps, or a
/// NUL inside it, matches nothing (the C++ server compares its whole
/// buffer too).
fn find_port(server: &Server, pid: i32, name: i64, length: i64) -> Result<i64, Status> {
    if size(length) > MAX_NAME {
        return Err(Status::NAME_NOT_FOUND);
    }
    let name = read_name(&caller(server, pid)?, name, length)?;
    let id = server
        .objects()
        .find_port(&name)
        .ok_or(Status::NAME_NOT_FOUND)?;
    Ok(i64::from(id))
}

fn get_port_info(server: &Server, pid: i32, id: i32, address: i64) -> Result<(), Status> {
    let info = PortInfoAbi::new(id, &port(server, id)?.info());
    write(&caller(server, pid)?, address, &info)
}

/// Iterates `team`'s ports by cookie: the cookie is the next id to look
/// at, written back after each port found, and -1 (with `B_BAD_VALUE`)
/// when there is none.
fn get_next_port_info(
    server: &Server,
    pid: i32,
    team: i32,
    cookie: i64,
    address: i64,
) -> Result<(), Status> {
    if server.teams().team(TeamId(team)).is_none() {
        return Err(Status::BAD_TEAM_ID);
    }
    let process = caller(server, pid)?;
    let from: i32 = process
        .read(RemotePtr::new(size(cookie)))
        .map_err(|_| Status::BAD_ADDRESS)?;
    if from < 0 {
        return Err(Status::BAD_VALUE);
    }
    let found = server.objects().next_port_of(team, from);
    let Some((id, port)) = found else {
        write(&process, cookie, &-1i32)?;
        return Err(Status::BAD_VALUE);
    };
    write(&process, address, &PortInfoAbi::new(id, &port.info()))?;
    // After the last possible id there is nothing more: -1 ends the walk.
    write(&process, cookie, &id.checked_add(1).unwrap_or(-1))
}

/// Gives a port to another team. The teams lock is held while the owner
/// changes (teams → port order), so the new team cannot be removed between
/// the check and the change without its sweep seeing the port.
fn set_port_owner(server: &Server, id: i32, team: i32) -> Result<(), Status> {
    let port = port(server, id)?;
    let teams = server.teams();
    // An owner gone means the port is on its way out.
    if teams.team(TeamId(port.owner())).is_none() {
        return Err(Status::BAD_PORT_ID);
    }
    if teams.team(TeamId(team)).is_none() {
        return Err(Status::BAD_TEAM_ID);
    }
    port.set_owner(team);
    Ok(())
}

fn write_port_etc(
    server: &Server,
    (pid, wait): (i32, Wait<'_>),
    id: i32,
    code: i32,
    (buffer, length): (i64, usize),
    timeout: Timeout,
) -> Result<(), Status> {
    let port = port(server, id)?;
    // A race with close_port is harmless: the write checks again.
    if port.is_closed() {
        return Err(Status::BAD_PORT_ID);
    }
    if length > MAX_MESSAGE_SIZE {
        return Err(Status::BAD_VALUE);
    }
    let mut data = vec![0; length];
    caller(server, pid)?
        .read_bytes(size(buffer), &mut data)
        .map_err(|_| Status::BAD_ADDRESS)?;
    crate::debug::note_nub_message(server, pid, id, code, &data);
    let message = Message {
        code,
        data,
        // Sender ids are 0, as the C++ server sends them.
        info: MessageInfo {
            sender_team: pid,
            ..MessageInfo::default()
        },
    };
    port.write(message, timeout, wait)
}

/// Returns how much of the message was copied: its size, or the buffer's
/// if smaller. The message is taken from the port before the copy, so a
/// bad buffer loses it (as in the C++ server).
fn read_port_etc(
    server: &Server,
    (pid, wait): (i32, Wait<'_>),
    id: i32,
    (code, buffer, length): (i64, i64, usize),
    timeout: Timeout,
) -> Result<i64, Status> {
    let port = port(server, id)?;
    let message = port.read(timeout, wait)?;
    let process = caller(server, pid)?;
    write(&process, code, &message.code)?;
    let copied = message.data.len().min(length);
    process
        .write_bytes(size(buffer), &message.data[..copied])
        .map_err(|_| Status::BAD_ADDRESS)?;
    Ok(i64::try_from(copied).unwrap_or(i64::MAX))
}

fn get_port_message_info_etc(
    server: &Server,
    (pid, wait): (i32, Wait<'_>),
    id: i32,
    (address, length): (i64, usize),
    timeout: Timeout,
) -> Result<(), Status> {
    if length != size_of::<MessageInfoAbi>() {
        return Err(Status::BAD_VALUE);
    }
    let info = port(server, id)?.message_info(timeout, wait)?;
    write(&caller(server, pid)?, address, &MessageInfoAbi::from(info))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use hyclone_kernel::Port;

    use super::{Objects, int, size, uint};

    #[test]
    fn arguments_are_cut_as_cxx_receives_them() {
        assert_eq!(int(-1), -1);
        assert_eq!(int(0x1_0000_0005), 5);
        assert_eq!(int(0xffff_ffff), -1);
        assert_eq!(uint(-1), u32::MAX);
        assert_eq!(uint(0x2_0000_0003), 3);
        assert_eq!(size(-1), usize::MAX);
        assert_eq!(size(42), 42);
    }

    #[test]
    fn duplicate_port_names_survive_one_deletion() {
        let mut objects = Objects::default();
        let a = objects
            .add_port(Arc::new(Port::new(1, 1, "n").unwrap()))
            .unwrap();
        let b = objects
            .add_port(Arc::new(Port::new(1, 1, "n").unwrap()))
            .unwrap();
        assert_eq!(objects.find_port(b"n"), Some(a));
        objects.remove_port(a);
        assert_eq!(objects.find_port(b"n"), Some(b));
        objects.remove_port(b);
        assert_eq!(objects.find_port(b"n"), None);
        assert!(objects.port_names.is_empty());
    }

    #[test]
    fn a_team_walk_includes_consecutive_last_ports() {
        let mut objects = Objects::default();
        let other = objects
            .add_port(Arc::new(Port::new(2, 1, "x").unwrap()))
            .unwrap();
        let a = objects
            .add_port(Arc::new(Port::new(1, 1, "a").unwrap()))
            .unwrap();
        let b = objects
            .add_port(Arc::new(Port::new(1, 1, "b").unwrap()))
            .unwrap();
        assert_eq!(objects.next_port_of(1, 0).map(|(id, _)| id), Some(a));
        assert_eq!(objects.next_port_of(1, a + 1).map(|(id, _)| id), Some(b));
        assert_eq!(objects.next_port_of(1, b + 1).map(|(id, _)| id), None);
        assert_eq!(objects.next_port_of(2, 0).map(|(id, _)| id), Some(other));
    }

    #[test]
    fn a_team_takes_only_its_own_objects() {
        let mut objects = Objects::default();
        objects.add_port(Arc::new(Port::new(1, 1, "mine").unwrap()));
        let theirs = objects
            .add_port(Arc::new(Port::new(2, 1, "theirs").unwrap()))
            .unwrap();
        let (ports, sems) = objects.take_team(1);
        assert_eq!((ports.len(), sems.len()), (1, 0));
        assert_eq!(objects.find_port(b"mine"), None);
        assert_eq!(objects.find_port(b"theirs"), Some(theirs));
    }
}
