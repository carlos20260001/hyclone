//! Simulated guests, for the crate's own tests and fuzz builds only
//! (`cfg(any(test, fuzzing))`; see `guest` for why a server binary never
//! has them).
//!
//! [`Guests`], [`Peer`] and [`Process`] are `hyclone_auth`'s registry, peer
//! and process handle, or a simulated counterpart. A server made with
//! `Server::new` holds real processes only, exactly as the server binary
//! does; one made with `Server::simulated` holds simulated ones only, and
//! the two never mix (attaching a peer of the other kind is refused).
//!
//! A simulated process ([`Simulated`]) has a pid, a parent, threads, ids,
//! and memory: a byte vector at a base address. A thread can end, and a
//! new thread can then get its tid, as on Linux. Reading or
//! writing outside it fails as `process_vm_readv` does on an unmapped
//! address (`EFAULT`); a dead one fails as a dead process does. The
//! registry of simulated processes keeps `hyclone_auth::Registry`'s rules:
//! a peer is held while alive, a child only when it is the claimed
//! parent's, a pid's dead holder is replaced.

use std::{
    collections::HashMap,
    fmt, io,
    ops::Range,
    os::{fd::OwnedFd, unix::net::UnixStream},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

use hyclone_auth::{AttachResult, AuthError, Ids, Plain, ProcessHandle, Registry, RemotePtr};
use hyclone_kernel::{HostThread, Status};

use crate::sys;

/// What a simulated process does when one of its threads is signalled (a
/// request is waiting for it, or it is killed): called with the process's
/// pid, the thread's id and the signal, with no lock of the server held.
pub(crate) type Handler = Arc<dyn Fn(i32, i32, i32) + Send + Sync>;

/// One thread of a simulated process: its tid, and whether it has ended
/// (once ended, it stays ended; a later thread with the same tid is
/// another `SimulatedThread`).
#[derive(Debug)]
pub(crate) struct SimulatedThread {
    tid: i32,
    ended: AtomicBool,
}

impl SimulatedThread {
    fn new(tid: i32) -> Arc<Self> {
        Arc::new(Self {
            tid,
            ended: AtomicBool::new(false),
        })
    }

    fn has_ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }
}

/// The server's handle on a simulated thread: it has ended when the thread
/// or its process has, and a signal through it runs the process's handler,
/// if it has one, at once (the server signals a thread to tell it a
/// request waits, or to kill it).
struct SimulatedHost {
    process: Arc<Simulated>,
    thread: Arc<SimulatedThread>,
}

impl fmt::Debug for SimulatedHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SimulatedHost")
            .field("pid", &self.process.pid)
            .field("tid", &self.thread.tid)
            .finish_non_exhaustive()
    }
}

impl HostThread for SimulatedHost {
    fn ended(&self) -> bool {
        self.thread.has_ended() || !self.process.is_alive()
    }

    fn signal(&self, signal: i32) -> Result<(), Status> {
        if self.ended() {
            return Err(Status::BAD_THREAD_ID);
        }
        if let Some(handler) = &self.process.handler {
            handler(self.process.pid, self.thread.tid, signal);
        }
        Ok(())
    }

    /// As [`signal`](Self::signal); a simulated handler gets no value.
    fn signal_value(&self, signal: i32, _value: u64) -> Result<(), Status> {
        self.signal(signal)
    }
}

/// The threads of a simulated process: the live ones, and the tid whose
/// thread ends right after its next claim is checked.
#[derive(Debug, Default)]
struct Threads {
    live: Vec<Arc<SimulatedThread>>,
    end_after_claim: Option<i32>,
}

/// What a simulated process does before each write into its memory, with
/// no lock held: a test's stand-in for a copy that waits, as
/// `process_vm_writev` does on the target's page faults.
pub(crate) type WriteHook = Arc<dyn Fn() + Send + Sync>;

/// One simulated process.
pub(crate) struct Simulated {
    pid: i32,
    parent: Option<i32>,
    /// When it was made, in the order of all simulated processes: its
    /// start time.
    born: u64,
    /// Whether its start time cannot be read (as when `/proc` fails).
    start_hidden: AtomicBool,
    threads: Mutex<Threads>,
    ids: Ids,
    alive: AtomicBool,
    base: usize,
    memory: Mutex<Vec<u8>>,
    handler: Option<Handler>,
    write_hook: Mutex<Option<WriteHook>>,
}

impl fmt::Debug for Simulated {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Simulated")
            .field("pid", &self.pid)
            .field("parent", &self.parent)
            .field("threads", &*lock(&self.threads))
            .field("alive", &self.is_alive())
            .finish_non_exhaustive()
    }
}

impl Simulated {
    /// A live process `pid` with `threads`, whose memory is `memory` at
    /// address `base`, and which runs `handler` when a thread is signalled.
    pub(crate) fn new(
        (pid, parent): (i32, Option<i32>),
        threads: Vec<i32>,
        ids: Ids,
        (base, memory): (usize, Vec<u8>),
        handler: Option<Handler>,
    ) -> Self {
        static NEXT_BIRTH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            pid,
            parent,
            born: NEXT_BIRTH.fetch_add(1, Ordering::Relaxed),
            start_hidden: AtomicBool::new(false),
            threads: Mutex::new(Threads {
                live: threads.into_iter().map(SimulatedThread::new).collect(),
                end_after_claim: None,
            }),
            ids,
            alive: AtomicBool::new(true),
            base,
            memory: Mutex::new(memory),
            handler,
            write_hook: Mutex::new(None),
        }
    }

    /// Runs `hook` before each later write into the memory.
    #[cfg(test)]
    pub(crate) fn set_write_hook(&self, hook: WriteHook) {
        *self
            .write_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(hook);
    }

    /// Its start time cannot be read from now on (`hidden`), or can again.
    #[cfg(test)]
    pub(crate) fn hide_start_time(&self, hidden: bool) {
        self.start_hidden.store(hidden, Ordering::Release);
    }

    /// The process dies: every later access to it fails.
    pub(crate) fn kill(&self) {
        self.alive.store(false, Ordering::Release);
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Thread `tid` ends (as it leaves `pthread_exit`), without telling
    /// the server. Its tid is free for a new thread.
    pub(crate) fn end_thread(&self, tid: i32) {
        lock(&self.threads).live.retain(|thread| {
            if thread.tid != tid {
                return true;
            }
            thread.ended.store(true, Ordering::Release);
            false
        });
    }

    /// A new thread starts with id `tid` (reusing an ended thread's tid,
    /// as Linux does once the old one is reaped).
    #[cfg(test)]
    pub(crate) fn start_thread(&self, tid: i32) {
        let mut threads = lock(&self.threads);
        if threads.live.iter().all(|thread| thread.tid != tid) {
            threads.live.push(SimulatedThread::new(tid));
        }
    }

    /// Thread `tid` ends right after the next check of a claim that names
    /// it succeeds: the gap between the check and the use of the claim.
    #[cfg(test)]
    pub(crate) fn end_after_claim(&self, tid: i32) {
        lock(&self.threads).end_after_claim = Some(tid);
    }

    /// The live thread `tid` of this live process, as a claim check finds
    /// it; it then ends if [`end_after_claim`](Self::end_after_claim)
    /// named it.
    fn claim(&self, tid: i32) -> Option<Arc<SimulatedThread>> {
        if !self.is_alive() {
            return None;
        }
        let mut threads = lock(&self.threads);
        let thread = threads.live.iter().find(|t| t.tid == tid).cloned()?;
        if threads.end_after_claim == Some(tid) {
            threads.end_after_claim = None;
            drop(threads);
            self.end_thread(tid);
        }
        Some(thread)
    }

    fn memory(&self) -> MutexGuard<'_, Vec<u8>> {
        self.memory.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Where `length` bytes at `address` are in the memory vector.
    fn range(&self, address: usize, length: usize, size: usize) -> Option<Range<usize>> {
        let start = address.checked_sub(self.base)?;
        let end = start.checked_add(length)?;
        (end <= size).then_some(start..end)
    }

    /// Checks the process is alive, as `ProcessHandle` does before a copy.
    fn check_alive(&self) -> Result<(), AuthError> {
        if self.is_alive() {
            Ok(())
        } else {
            Err(AuthError::NotAuthenticated(self.pid))
        }
    }

    /// Reads `buffer.len()` bytes at `address`.
    ///
    /// # Errors
    ///
    /// The process is dead, or the range is outside its memory (`EFAULT`).
    pub(crate) fn read_bytes(&self, address: usize, buffer: &mut [u8]) -> Result<(), AuthError> {
        if buffer.is_empty() {
            return Ok(());
        }
        self.check_alive()?;
        let memory = self.memory();
        let range = self
            .range(address, buffer.len(), memory.len())
            .ok_or_else(|| fault("process_vm_readv"))?;
        let source = memory.get(range).ok_or_else(|| fault("process_vm_readv"))?;
        buffer.copy_from_slice(source);
        Ok(())
    }

    /// Writes `bytes` at `address`.
    ///
    /// # Errors
    ///
    /// The process is dead, or the range is outside its memory (`EFAULT`).
    pub(crate) fn write_bytes(&self, address: usize, bytes: &[u8]) -> Result<(), AuthError> {
        if bytes.is_empty() {
            return Ok(());
        }
        let hook = self
            .write_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(hook) = hook {
            hook();
        }
        self.check_alive()?;
        let mut memory = self.memory();
        let size = memory.len();
        let range = self
            .range(address, bytes.len(), size)
            .ok_or_else(|| fault("process_vm_writev"))?;
        let target = memory
            .get_mut(range)
            .ok_or_else(|| fault("process_vm_writev"))?;
        target.copy_from_slice(bytes);
        Ok(())
    }
}

/// The error `process_vm_readv`/`writev` give for an unmapped address.
fn fault(call: &'static str) -> AuthError {
    AuthError::Os {
        call,
        source: io::Error::from_raw_os_error(libc::EFAULT),
    }
}

/// The simulated system: every simulated process that exists, and those
/// the server holds.
#[derive(Debug, Default)]
pub(crate) struct World {
    /// By pid, the process that has it now (live or dead).
    system: Mutex<HashMap<i32, Arc<Simulated>>>,
    /// By pid, the processes the server holds, as `Registry` does.
    held: Mutex<HashMap<i32, Arc<Simulated>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl World {
    /// `process` now exists under its pid, in place of any earlier one.
    pub(crate) fn spawn(&self, process: Arc<Simulated>) {
        lock(&self.system).insert(process.pid, process);
    }

    /// The process that has `pid` now, live or dead.
    pub(crate) fn process(&self, pid: i32) -> Option<Arc<Simulated>> {
        lock(&self.system).get(&pid).cloned()
    }

    fn insert(&self, process: &Arc<Simulated>) -> AttachResult {
        let mut held = lock(&self.held);
        match held.get(&process.pid) {
            None => {
                held.insert(process.pid, Arc::clone(process));
                AttachResult::New
            }
            Some(existing) if existing.is_alive() => AttachResult::Same,
            Some(_) => {
                held.insert(process.pid, Arc::clone(process));
                AttachResult::Replaced
            }
        }
    }

    fn attach(&self, peer: &Arc<Simulated>) -> Result<AttachResult, AuthError> {
        if !peer.is_alive() {
            return Err(AuthError::Refused("the peer has exited"));
        }
        Ok(self.insert(peer))
    }

    fn attach_child(&self, pid: i32, parent: i32) -> Result<AttachResult, AuthError> {
        if self.handle(parent).is_err() {
            return Err(AuthError::NotAuthenticated(parent));
        }
        let child = lock(&self.system)
            .get(&pid)
            .cloned()
            .ok_or(AuthError::Refused("no such process"))?;
        if child.parent != Some(parent) || !child.is_alive() {
            return Err(AuthError::Refused("not a child of the caller"));
        }
        Ok(self.insert(&child))
    }

    fn sweep(&self) -> Vec<i32> {
        let mut dead = Vec::new();
        lock(&self.held).retain(|&pid, process| {
            let alive = process.is_alive();
            if !alive {
                dead.push(pid);
            }
            alive
        });
        dead
    }

    fn handle(&self, pid: i32) -> Result<Arc<Simulated>, AuthError> {
        match lock(&self.held).get(&pid) {
            Some(process) if process.is_alive() => Ok(Arc::clone(process)),
            _ => Err(AuthError::NotAuthenticated(pid)),
        }
    }

    fn parent_of(&self, pid: i32) -> Option<i32> {
        lock(&self.system)
            .get(&pid)
            .filter(|process| process.is_alive())
            .and_then(|process| process.parent)
    }
}

/// The processes the server holds: real ones in a `Registry`, or
/// simulated ones.
#[derive(Debug)]
pub(crate) enum Guests {
    /// Real processes, held through pidfds.
    Kernel(Registry),
    /// Simulated processes.
    Simulated(World),
}

impl Guests {
    /// An empty registry of real processes.
    pub(crate) fn new() -> Self {
        Self::Kernel(Registry::new())
    }

    /// Whether these are simulated processes.
    pub(crate) fn is_simulated(&self) -> bool {
        matches!(self, Self::Simulated(_))
    }

    /// The simulated system, if these are simulated processes.
    pub(crate) fn world(&self) -> Option<&World> {
        match self {
            Self::Kernel(_) => None,
            Self::Simulated(world) => Some(world),
        }
    }

    /// `Registry::attach`.
    pub(crate) fn attach(&self, peer: &Peer) -> Result<AttachResult, AuthError> {
        match (self, peer) {
            (Self::Kernel(registry), Peer::Kernel(peer)) => registry.attach(peer),
            (Self::Simulated(world), Peer::Simulated(peer)) => world.attach(peer),
            _ => Err(AuthError::Refused("a peer of another kind of guest")),
        }
    }

    /// `Registry::attach_child`.
    pub(crate) fn attach_child(&self, pid: i32, parent: i32) -> Result<AttachResult, AuthError> {
        match self {
            Self::Kernel(registry) => registry.attach_child(pid, parent),
            Self::Simulated(world) => world.attach_child(pid, parent),
        }
    }

    /// `Registry::sweep` (for simulated processes, not amortized).
    pub(crate) fn sweep(&self) -> Vec<i32> {
        match self {
            Self::Kernel(registry) => registry.sweep(),
            Self::Simulated(world) => world.sweep(),
        }
    }

    /// `Registry::sweep_now`.
    pub(crate) fn sweep_now(&self) -> Vec<i32> {
        match self {
            Self::Kernel(registry) => registry.sweep_now(),
            Self::Simulated(world) => world.sweep(),
        }
    }

    /// `Registry::detach`.
    pub(crate) fn detach(&self, pid: i32) {
        match self {
            Self::Kernel(registry) => registry.detach(pid),
            Self::Simulated(world) => {
                lock(&world.held).remove(&pid);
            }
        }
    }

    /// `Registry::handle`.
    pub(crate) fn handle(&self, pid: i32) -> Result<Process, AuthError> {
        match self {
            Self::Kernel(registry) => registry.handle(pid).map(Process::Kernel),
            Self::Simulated(world) => world.handle(pid).map(Process::Simulated),
        }
    }

    /// `hyclone_auth::start_time_of`, or the simulated process's start
    /// time (the order it was made in).
    pub(crate) fn identity_of(&self, pid: i32) -> Option<u64> {
        match self {
            Self::Kernel(_) => hyclone_auth::start_time_of(pid),
            Self::Simulated(world) => world
                .process(pid)
                .filter(|process| {
                    process.is_alive() && !process.start_hidden.load(Ordering::Acquire)
                })
                .map(|process| process.born),
        }
    }

    /// `hyclone_auth::parent_of`, or the simulated process's parent.
    pub(crate) fn parent_of(&self, pid: i32) -> Option<i32> {
        match self {
            Self::Kernel(_) => hyclone_auth::parent_of(pid),
            Self::Simulated(world) => world.parent_of(pid),
        }
    }
}

/// A connection's peer: real, or a simulated process.
#[derive(Debug, Clone)]
pub(crate) enum Peer {
    /// Authenticated by the kernel.
    Kernel(hyclone_auth::Peer),
    /// A simulated process.
    Simulated(Arc<Simulated>),
}

impl Peer {
    /// `hyclone_auth::Peer::of`.
    pub(crate) fn of(stream: &UnixStream) -> Result<Self, AuthError> {
        hyclone_auth::Peer::of(stream).map(Self::Kernel)
    }

    /// The peer's process id.
    pub(crate) fn pid(&self) -> i32 {
        match self {
            Self::Kernel(peer) => peer.pid(),
            Self::Simulated(process) => process.pid,
        }
    }

    /// The handle on `tid`, if it is a live thread of the peer's process
    /// (`guest::claim_thread`).
    pub(crate) fn claim_thread(
        &self,
        tid: i32,
    ) -> Result<Arc<dyn HostThread>, crate::guest::Refusal> {
        match self {
            Self::Kernel(peer) => crate::guest::claim_kernel_thread(peer, tid),
            Self::Simulated(process) => process
                .claim(tid)
                .map(|thread| {
                    Arc::new(SimulatedHost {
                        process: Arc::clone(process),
                        thread,
                    }) as Arc<dyn HostThread>
                })
                .ok_or(crate::guest::Refusal::NotPeers),
        }
    }

    /// The peer's real and effective ids.
    pub(crate) fn ids(&self) -> Result<Ids, AuthError> {
        match self {
            Self::Kernel(peer) => peer.ids(),
            Self::Simulated(process) if process.is_alive() => Ok(process.ids),
            Self::Simulated(_) => Err(AuthError::Refused("the peer has exited")),
        }
    }
}

/// Access to one held process's memory: a `ProcessHandle`, or a simulated
/// process.
#[derive(Debug, Clone)]
pub(crate) enum Process {
    /// A real process.
    Kernel(ProcessHandle),
    /// A simulated one.
    Simulated(Arc<Simulated>),
}

impl Process {
    /// `ProcessHandle::read`.
    pub(crate) fn read<T: Plain>(&self, pointer: RemotePtr<T>) -> Result<T, AuthError> {
        match self {
            Self::Kernel(handle) => handle.read(pointer),
            Self::Simulated(process) => {
                let mut bytes = vec![0; size_of::<T>()];
                process.read_bytes(pointer.address(), &mut bytes)?;
                sys::plain_from(&bytes).ok_or_else(|| fault("process_vm_readv"))
            }
        }
    }

    /// `ProcessHandle::write`.
    pub(crate) fn write<T: Plain>(
        &self,
        pointer: RemotePtr<T>,
        value: &T,
    ) -> Result<(), AuthError> {
        match self {
            Self::Kernel(handle) => handle.write(pointer, value),
            Self::Simulated(process) => {
                process.write_bytes(pointer.address(), sys::plain_bytes(value))
            }
        }
    }

    /// `ProcessHandle::read_bytes`.
    pub(crate) fn read_bytes(&self, address: usize, buffer: &mut [u8]) -> Result<(), AuthError> {
        match self {
            Self::Kernel(handle) => handle.read_bytes(address, buffer),
            Self::Simulated(process) => process.read_bytes(address, buffer),
        }
    }

    /// `ProcessHandle::write_bytes`.
    pub(crate) fn write_bytes(&self, address: usize, bytes: &[u8]) -> Result<(), AuthError> {
        match self {
            Self::Kernel(handle) => handle.write_bytes(address, bytes),
            Self::Simulated(process) => process.write_bytes(address, bytes),
        }
    }

    /// `ProcessHandle::duplicate_fd`: a simulated process has no
    /// descriptors (`EBADF`).
    pub(crate) fn duplicate_fd(&self, fd: i32) -> Result<OwnedFd, AuthError> {
        match self {
            Self::Kernel(handle) => handle.duplicate_fd(fd),
            Self::Simulated(process) => {
                process.check_alive()?;
                Err(AuthError::Os {
                    call: "pidfd_getfd",
                    source: io::Error::from_raw_os_error(libc::EBADF),
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use hyclone_auth::{AttachResult, Ids, RemotePtr};

    use super::{Guests, Peer, Process, Simulated, World};
    use crate::server::Server;

    const IDS: Ids = Ids {
        uid: 1,
        euid: 1,
        gid: 1,
        egid: 1,
    };

    fn process(pid: i32, parent: Option<i32>) -> Arc<Simulated> {
        Arc::new(Simulated::new(
            (pid, parent),
            vec![pid],
            IDS,
            (0x1000, vec![0; 64]),
            None,
        ))
    }

    /// A server made with `Server::new`, as the binary makes it, holds
    /// real processes only: a simulated peer is refused.
    #[test]
    fn a_real_server_refuses_simulated_peers() {
        let server = Server::new(1);
        assert!(!server.registry.is_simulated());
        assert!(server.registry.world().is_none());
        let peer = Peer::Simulated(process(5, None));
        assert!(server.registry.attach(&peer).is_err());
        assert!(server.registry.handle(5).is_err());
    }

    #[test]
    fn memory_outside_the_vector_faults() {
        let guest = process(5, None);
        let handle = Process::Simulated(Arc::clone(&guest));
        handle
            .write(RemotePtr::<u32>::new(0x1000 + 60), &7)
            .unwrap();
        assert_eq!(handle.read(RemotePtr::<u32>::new(0x1000 + 60)).unwrap(), 7);
        assert!(handle.read(RemotePtr::<u32>::new(0x1000 + 61)).is_err());
        assert!(handle.read(RemotePtr::<u32>::new(0xfff)).is_err());
        assert!(handle.read(RemotePtr::<u64>::new(usize::MAX - 2)).is_err());
        let mut buffer = [0; 4];
        assert!(handle.read_bytes(usize::MAX, &mut buffer).is_err());
        handle.read_bytes(usize::MAX, &mut []).unwrap();
        guest.kill();
        assert!(handle.read(RemotePtr::<u32>::new(0x1000)).is_err());
    }

    /// The simulated registry keeps the real one's rules.
    #[test]
    fn the_simulated_registry_keeps_the_registrys_rules() {
        let guests = Guests::Simulated(World::default());
        let world = guests.world().unwrap();
        let parent = process(10, None);
        let child = process(11, Some(10));
        let stranger = process(12, None);
        for p in [&parent, &child, &stranger] {
            world.spawn(Arc::clone(p));
        }
        // A child only through its parent, which must be held.
        assert!(guests.attach_child(11, 10).is_err());
        let peer = Peer::Simulated(Arc::clone(&parent));
        assert_eq!(guests.attach(&peer).unwrap(), AttachResult::New);
        assert_eq!(guests.attach(&peer).unwrap(), AttachResult::Same);
        assert!(guests.attach_child(12, 10).is_err());
        assert_eq!(guests.attach_child(11, 10).unwrap(), AttachResult::New);
        assert_eq!(guests.parent_of(11), Some(10));
        // A dead holder is replaced, and swept.
        parent.kill();
        assert!(guests.handle(10).is_err());
        assert!(peer.claim_thread(10).is_err());
        let again = process(10, None);
        world.spawn(Arc::clone(&again));
        let peer = Peer::Simulated(again);
        assert!(peer.claim_thread(10).is_ok() && peer.claim_thread(11).is_err());
        assert_eq!(guests.attach(&peer).unwrap(), AttachResult::Replaced);
        child.kill();
        assert_eq!(guests.sweep(), vec![11]);
        guests.detach(10);
        assert!(guests.handle(10).is_err());
    }
}
