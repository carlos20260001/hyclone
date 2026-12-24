//! The servercall fuzz driver (docs/rust/HARDENING.md, tooling item 5):
//! runs a sequence of servercalls, decoded from arbitrary bytes, through
//! the dispatcher of a server whose guests are simulated processes (see
//! `simulated`), then ends every connection and checks that nothing was
//! left behind. Only the crate's tests and fuzz builds have it.
//!
//! # The simulated system
//!
//! Three processes, each with two threads and [`MEMORY`] bytes of memory
//! at [`BASE`], all starting from the same image (the input's first
//! bytes): process 1000, connected from the start; process 2000, its
//! child, which the server learns of only through 1000's `fork` (it then
//! connects itself); and process 3000, connected from the start, whose
//! user is not the server's. Each thread has a connection slot. A
//! simulated thread answers a request at once when the server signals it
//! (`request_ack`, `request_read`, `request_reply` on a connection of its
//! own), with the answer the input set last, unless the input made it
//! silent. Signalled to die (`kill_thread`), it sends `interrupt_call` for
//! a kill of its last call on a connection of its own, as the loader's
//! handler does (ARCHITECTURE.md §25); its connection stays.
//!
//! # The input
//!
//! A little-endian `u16` length and that many bytes of memory image (at
//! most [`MEMORY`]), then up to [`MAX_OPS`] operations, each a byte:
//!
//! | Byte | Operation |
//! |---|---|
//! | below `0xf0` | a servercall from slot `byte % 6`: a call id byte, then six arguments |
//! | `0xf0` | write process `p % 3`'s memory: a byte `p`, offset `u16`, length byte, bytes |
//! | `0xf1` | process `p % 3` dies (a byte `p`) |
//! | `0xf2` | process `p % 3`'s pid is reused by a new process (same threads; a byte `p`); its slots get new connections |
//! | `0xf3` | slot `s % 6`'s connection ends (as when its socket closes; a byte `s`); the slot gets a new one |
//! | `0xf4` | the oldest connection no slot uses any more ends |
//! | `0xf5` | threads answer requests with the next argument |
//! | `0xf6` | threads do not answer requests |
//! | `0xf7` to `0xff` | slot `s % 6` connects with its own pid and tid (a byte `s`) |
//!
//! An argument is a tag byte and its value: (tag % 6) 0, a signed byte;
//! 1, an address [`BASE`] + `u16` (beyond the memory too); 2, any `u64`;
//! 3, the (byte % 8)-th most recent reply (ids the server gave); 4, one of
//! a few pids, tids and special values; 5, a `u16`. Missing bytes are 0.
//!
//! # What never runs
//!
//! Every wait of a simulated server is over at once (`guest::limit`). Four
//! calls wait with no timeout at all; the driver leaves out a call that
//! would wait, which it can tell exactly, as it is the only thread:
//! `receive_data` with no message, `send_data` to a thread whose mailbox
//! is full, `wait_for_resume` while suspended, and `wait_for_fork_unlock`
//! before the fork has unlocked the team. A real guest would hang there
//! too, until another thread acted.

use std::{
    collections::HashMap,
    fs::File,
    os::fd::OwnedFd,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError, Weak,
        atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering},
    },
};

use haiku_abi::{B_INFINITE_TIMEOUT, HAIKU_AT_FDCWD};
use hyclone_auth::Ids;
use hyclone_kernel::{TeamId, ThreadId};
use hyclone_proto::{Request, ServercallId};
use hyclone_vfs::{UserMap, Vfs};

use crate::{
    dispatch,
    guest::Peer,
    ipc::int,
    server::Server,
    simulated::{Handler, Simulated, World},
    team_calls::kill_signal,
};

/// Where a simulated process's memory starts.
pub const BASE: usize = 0x1000_0000;

/// The size of a simulated process's memory.
pub const MEMORY: usize = 16 * 1024;

/// The most operations one input runs.
pub const MAX_OPS: usize = 512;

/// Where a simulated thread copies a request it reads (the last 256
/// bytes, `MAX_REQUEST_SIZE`).
const REQUEST_BUFFER: usize = MEMORY - 256;

/// The simulated processes: pid, parent, threads.
const PROCESSES: [(i32, Option<i32>, [i32; 2]); 3] = [
    (1000, None, [1000, 1001]),
    (2000, Some(1000), [2000, 2001]),
    (3000, None, [3000, 3001]),
];

/// The connection slots: one per thread.
const SLOTS: usize = 6;

/// The values of argument tag 4.
const IDENTITIES: [i64; 12] = [
    1000,
    1001,
    2000,
    2001,
    3000,
    3001,
    0,
    -1,
    1,
    HAIKU_AT_FDCWD as i64,
    B_INFINITE_TIMEOUT,
    i32::MAX as i64,
];

/// Runs servercall sequences against simulated guests.
#[derive(Debug, Clone, Default)]
pub struct Servercalls {
    prefix: Option<PathBuf>,
    shm: Option<PathBuf>,
}

impl Servercalls {
    /// A driver whose servers have no file system and no shared memory
    /// (the file-system calls are `ENOSYS`, sharing an area `B_NO_MEMORY`).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The same driver, giving each server the standard volumes of the
    /// prefix at `prefix`, made anew for every input. Its `/SystemRoot`
    /// is the host's `/`, and guests may mount any host directory, as in
    /// the server: run it only where the process may write nothing that
    /// matters (fuzz/README.md).
    #[must_use]
    pub fn with_vfs(mut self, prefix: &Path) -> Self {
        self.prefix = Some(prefix.to_path_buf());
        self
    }

    /// The same driver, creating shared areas' files in the directory
    /// `dir`.
    #[must_use]
    pub fn with_shared_memory(mut self, dir: &Path) -> Self {
        self.shm = Some(dir.to_path_buf());
        self
    }

    /// Runs the sequence `data` encodes (see the module's documentation)
    /// and returns the replies, in order (the first four are the slots'
    /// connects).
    ///
    /// # Panics
    ///
    /// When the server leaves a team, connection, object, area, I/O
    /// context or request behind once every connection has ended.
    pub fn run(&self, data: &[u8]) -> Vec<i64> {
        let mut server = Server::simulated(2);
        if let Some(dir) = &self.shm
            && let Ok(file) = File::open(dir)
        {
            server = server.with_shared_memory(OwnedFd::from(file), dir);
        }
        if let Some(prefix) = &self.prefix
            && let Ok(vfs) = Vfs::standard(prefix, UserMap::of_this_process())
        {
            server = server.with_vfs(vfs);
        }
        let server = Arc::new(server);
        let mut input = Input(data);
        let length = usize::from(input.u16()).min(MEMORY);
        let mut image = vec![0; MEMORY];
        let given = input.bytes(length);
        if let Some(start) = image.get_mut(..given.len()) {
            start.copy_from_slice(given);
        }
        let Some(mut run) = Run::new(&server, image) else {
            return Vec::new();
        };
        run.connect_slot(0);
        run.connect_slot(1);
        run.connect_slot(4);
        run.connect_slot(5);
        for _ in 0..MAX_OPS {
            let Some(op) = input.byte() else { break };
            run.op(op, &mut input);
        }
        run.end()
    }
}

/// The input, read from the front; missing bytes read as 0.
struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn byte(&mut self) -> Option<u8> {
        let (&first, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(first)
    }

    fn bytes(&mut self, length: usize) -> &'a [u8] {
        let (taken, rest) = self.0.split_at(length.min(self.0.len()));
        self.0 = rest;
        taken
    }

    fn u16(&mut self) -> u16 {
        let mut word = [0; 2];
        let taken = self.bytes(2);
        word[..taken.len()].copy_from_slice(taken);
        u16::from_le_bytes(word)
    }

    fn u64(&mut self) -> u64 {
        let mut word = [0; 8];
        let taken = self.bytes(8);
        word[..taken.len()].copy_from_slice(taken);
        u64::from_le_bytes(word)
    }
}

/// The address `offset` bytes past [`BASE`], as an argument word.
fn address(offset: usize) -> i64 {
    i64::try_from(BASE.saturating_add(offset)).unwrap_or(i64::MAX)
}

/// What the simulated threads answer requests with, the connection ids,
/// and the number of requests each thread sent on its connection (the call
/// an interruption names), shared by the driver and the threads' handler.
#[derive(Debug, Default)]
struct Script {
    answer: AtomicI64,
    silent: AtomicBool,
    last_connection: AtomicU64,
    calls: Mutex<HashMap<i32, i64>>,
}

impl Script {
    fn connection(&self) -> u64 {
        self.last_connection
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1)
    }
}

/// A simulated thread's answer to a request, on a connection of its own,
/// as the guest library's signal handler gives it.
fn handler(server: Weak<Server>, script: Arc<Script>) -> Handler {
    Arc::new(move |pid, tid, signal| {
        let Some(server) = server.upgrade() else {
            return;
        };
        let Some(process) = server.registry.world().and_then(|w| w.process(pid)) else {
            return;
        };
        let peer = Peer::Simulated(process);
        let connection = script.connection();
        let call =
            |call, args| dispatch::dispatch(&server, connection, &peer, &Request::new(call, args));
        if signal == kill_signal() {
            let last = script
                .calls
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&tid)
                .copied()
                .unwrap_or(0);
            call(
                ServercallId::InterruptCall,
                [i64::from(pid), i64::from(tid), last, 1, 0, 0],
            );
            dispatch::disconnect(&server, connection);
            return;
        }
        if script.silent.load(Ordering::Relaxed) {
            return;
        }
        if call(
            ServercallId::RequestAck,
            [i64::from(pid), i64::from(tid), 0, 0, 0, 0],
        ) >= 0
        {
            call(
                ServercallId::RequestRead,
                [address(REQUEST_BUFFER), 0, 0, 0, 0, 0],
            );
            let answer = script.answer.load(Ordering::Relaxed);
            call(ServercallId::RequestReply, [answer, 0, 0, 0, 0, 0]);
        }
        dispatch::disconnect(&server, connection);
    })
}

/// A thread's connection.
struct Slot {
    process: usize,
    tid: i32,
    connection: u64,
    peer: Peer,
}

/// One input's run.
struct Run<'a> {
    server: &'a Arc<Server>,
    world: &'a World,
    script: Arc<Script>,
    handler: Handler,
    image: Vec<u8>,
    processes: Vec<Arc<Simulated>>,
    slots: Vec<Slot>,
    /// Every connection opened and not ended, oldest first.
    open: Vec<u64>,
    /// The latest replies, the most recent first.
    recent: [i64; 8],
    /// Every reply, in order.
    replies: Vec<i64>,
}

impl<'a> Run<'a> {
    fn new(server: &'a Arc<Server>, image: Vec<u8>) -> Option<Self> {
        let world = server.registry.world()?;
        let script = Arc::new(Script::default());
        let handler = handler(Arc::downgrade(server), Arc::clone(&script));
        let mut run = Self {
            server,
            world,
            script,
            handler,
            image,
            processes: Vec::new(),
            slots: Vec::new(),
            open: Vec::new(),
            recent: [0; 8],
            replies: Vec::new(),
        };
        for index in 0..PROCESSES.len() {
            let process = run.spawn(index);
            run.processes.push(process);
        }
        for slot in 0..SLOTS {
            let process = slot / 2;
            let tid = PROCESSES.get(process).map_or(0, |(_, _, t)| t[slot % 2]);
            let connection = run.new_connection();
            let peer = Peer::Simulated(Arc::clone(run.processes.get(process)?));
            run.slots.push(Slot {
                process,
                tid,
                connection,
                peer,
            });
        }
        Some(run)
    }

    /// A new process for `PROCESSES[index]`, existing from now on.
    fn spawn(&self, index: usize) -> Arc<Simulated> {
        let (pid, parent, threads) = PROCESSES.get(index).copied().unwrap_or_default();
        let (uid, gid) = self.server.users.host_owner();
        // The third process belongs to another user.
        let other = u32::from(index == 2);
        let ids = Ids {
            uid: uid.wrapping_add(other),
            euid: uid.wrapping_add(other),
            gid,
            egid: gid,
        };
        let process = Arc::new(Simulated::new(
            (pid, parent),
            threads.to_vec(),
            ids,
            (BASE, self.image.clone()),
            Some(Arc::clone(&self.handler)),
        ));
        self.world.spawn(Arc::clone(&process));
        process
    }

    fn new_connection(&mut self) -> u64 {
        let connection = self.script.connection();
        self.open.push(connection);
        connection
    }

    fn remember(&mut self, reply: i64) {
        self.recent.rotate_right(1);
        self.recent[0] = reply;
        self.replies.push(reply);
    }

    /// Slot `slot`'s request, as its connection's thread sends it.
    fn send(&mut self, slot: usize, request: &Request) {
        let Some(Slot {
            connection,
            peer,
            tid,
            ..
        }) = self.slots.get(slot)
        else {
            return;
        };
        if self.would_wait(*connection, request) {
            return;
        }
        *self
            .script
            .calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(*tid)
            .or_default() += 1;
        let server = self.server;
        let reply = server
            .workers
            .run(|| dispatch::dispatch(server, *connection, peer, request));
        self.remember(reply);
    }

    fn connect_slot(&mut self, slot: usize) {
        let Some(&Slot { tid, ref peer, .. }) = self.slots.get(slot) else {
            return;
        };
        let pid = i64::from(peer.pid());
        let request = Request::new(ServercallId::Connect, [pid, i64::from(tid), 0, 0, 0, 0]);
        self.send(slot, &request);
    }

    fn arg(&self, input: &mut Input<'_>) -> i64 {
        let Some(tag) = input.byte() else { return 0 };
        self.arg_tagged(usize::from(tag), input)
    }

    /// An argument whose tag byte was `tag`.
    fn arg_tagged(&self, tag: usize, input: &mut Input<'_>) -> i64 {
        match tag % 6 {
            0 => i64::from(input.byte().unwrap_or(0).cast_signed()),
            1 => address(usize::from(input.u16())),
            2 => input.u64().cast_signed(),
            3 => {
                let index = usize::from(input.byte().unwrap_or(0)) % self.recent.len();
                self.recent[index]
            }
            4 => {
                let index = usize::from(input.byte().unwrap_or(0)) % IDENTITIES.len();
                IDENTITIES[index]
            }
            _ => i64::from(input.u16()),
        }
    }

    fn op(&mut self, op: u8, input: &mut Input<'_>) {
        if op >= 0xf0 && op != 0xf4 && op != 0xf6 {
            let selector = usize::from(input.byte().unwrap_or(0));
            self.special(op, selector, input);
            return;
        }
        match op {
            0..0xf0 => {
                let id = i64::from(input.byte().unwrap_or(0));
                let mut args = [0; 6];
                for arg in &mut args {
                    *arg = self.arg(input);
                }
                self.send(usize::from(op) % SLOTS, &Request { id, args });
            }
            0xf4 => {
                let current: Vec<u64> = self.slots.iter().map(|s| s.connection).collect();
                if let Some(&stale) = self.open.iter().find(|c| !current.contains(c)) {
                    self.end_connection(stale);
                }
            }
            _ => self.script.silent.store(true, Ordering::Relaxed),
        }
    }

    /// An operation with a selector byte: a process (`% 3`) or a slot
    /// (`% 6`).
    fn special(&mut self, op: u8, selector: usize, input: &mut Input<'_>) {
        let process = selector % PROCESSES.len();
        let slot = selector % SLOTS;
        match op {
            0xf0 => {
                let offset = usize::from(input.u16());
                let length = usize::from(input.byte().unwrap_or(0));
                let bytes = input.bytes(length);
                if let Some(process) = self.processes.get(process) {
                    let _ = process.write_bytes(BASE.saturating_add(offset), bytes);
                }
            }
            0xf1 => {
                if let Some(process) = self.processes.get(process) {
                    process.kill();
                }
            }
            0xf2 => self.respawn(process),
            0xf3 => {
                let fresh = self.new_connection();
                if let Some(slot) = self.slots.get_mut(slot) {
                    let old = std::mem::replace(&mut slot.connection, fresh);
                    let tid = slot.tid;
                    self.end_connection(old);
                    self.forget_calls(tid);
                }
            }
            0xf5 => {
                // The selector byte was the argument's tag.
                let answer = self.arg_tagged(selector, input);
                self.script.answer.store(answer, Ordering::Relaxed);
                self.script.silent.store(false, Ordering::Relaxed);
            }
            _ => self.connect_slot(slot),
        }
    }

    /// Process `index` dies and a new one takes its pid; the old one's
    /// connections stay open until they are ended.
    fn respawn(&mut self, index: usize) {
        let Some(old) = self.processes.get(index) else {
            return;
        };
        old.kill();
        let process = self.spawn(index);
        let slots: Vec<usize> = (0..self.slots.len())
            .filter(|&s| self.slots.get(s).is_some_and(|s| s.process == index))
            .collect();
        for slot in slots {
            let connection = self.new_connection();
            if let Some(slot) = self.slots.get_mut(slot) {
                slot.connection = connection;
                slot.peer = Peer::Simulated(Arc::clone(&process));
                let tid = slot.tid;
                self.forget_calls(tid);
            }
        }
        if let Some(entry) = self.processes.get_mut(index) {
            *entry = process;
        }
    }

    /// Thread `tid` has a new connection: no call made on it yet.
    fn forget_calls(&self, tid: i32) {
        self.script
            .calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&tid);
    }

    /// The connection ends, as when its socket closes.
    fn end_connection(&mut self, connection: u64) {
        self.open.retain(|&c| c != connection);
        dispatch::disconnect(self.server, connection);
    }

    /// Whether `request` on `connection` would wait with no timeout (see
    /// the module's documentation).
    fn would_wait(&self, connection: u64, request: &Request) -> bool {
        let Some(call) = request.call() else {
            return false;
        };
        let Some(caller) = self.server.connections().get(&connection).cloned() else {
            return false;
        };
        let teams = self.server.teams();
        let own = teams.thread(ThreadId(caller.tid));
        match call {
            ServercallId::ReceiveData => own.is_some_and(|t| !t.events.has_mail()),
            ServercallId::SendData => teams
                .thread(ThreadId(int(request.args[0])))
                .is_some_and(|t| t.events.has_mail()),
            ServercallId::WaitForResume => own.is_some_and(|t| t.events.is_suspended()),
            ServercallId::WaitForForkUnlock => teams
                .team(TeamId(caller.pid))
                .is_some_and(|t| !t.events.is_fork_unlocked()),
            _ => false,
        }
    }

    /// Ends every connection and removes the teams left (forked children
    /// that never connected), then checks nothing else is left. Returns
    /// the replies.
    fn end(mut self) -> Vec<i64> {
        for connection in std::mem::take(&mut self.open) {
            dispatch::disconnect(self.server, connection);
        }
        let server = self.server;
        let mut orphans = Vec::new();
        {
            let mut teams = server.teams();
            while let Some(pid) = teams.next_team_after(TeamId(i32::MIN)).map(|t| t.id().0) {
                orphans.push(server.remove_team_locked(&mut teams, pid));
                server.registry.detach(pid);
            }
        }
        drop(orphans);
        assert!(server.connections().is_empty(), "a connection is left");
        assert!(server.objects().is_empty(), "a port or semaphore is left");
        let areas = server.areas();
        assert!(
            areas.is_empty() && areas.file_count() == 0,
            "an area or file is left"
        );
        drop(areas);
        assert!(server.io().is_empty(), "an I/O context is left");
        assert!(server.requests.is_empty(), "a request is left");
        assert!(
            server.notify.system().is_empty(),
            "a system listener is left"
        );
        assert!(
            !server.notify.messaging.is_registered(),
            "a messaging service is left"
        );
        assert!(
            server.nodes.is_empty(),
            "a node listener or host watch is left"
        );
        assert!(server.debug.is_empty(), "a debugger record is left");
        self.replies
    }
}

#[cfg(test)]
mod tests {
    use std::mem::offset_of;

    use haiku_abi::{
        B_CLONEABLE_AREA, B_READ_AREA, B_WRITE_AREA, haiku_area_info, haiku_extended_image_info,
        haiku_stat, haiku_team_info, haiku_thread_info,
    };
    use hyclone_proto::ServercallId as C;

    use super::{BASE, Servercalls};

    /// An argument, as the input encodes it.
    #[derive(Debug, Clone, Copy)]
    enum Arg {
        /// A signed byte.
        Small(i8),
        /// The address [`BASE`] + offset.
        At(usize),
        /// Any word.
        Word(i64),
        /// The n-th most recent reply.
        Recent(u8),
        /// An entry of `IDENTITIES`.
        Who(u8),
        /// A `u16`.
        Wide(u16),
    }

    use Arg::{At, Recent, Small, Who, Wide, Word};

    /// `IDENTITIES` indexes.
    const PARENT: Arg = Who(0);
    const PARENT_SECOND: Arg = Who(1);
    const CHILD: Arg = Who(2);
    const OTHER: Arg = Who(4);
    const AT_FDCWD: Arg = Who(9);

    /// Where the seeds' image keeps things.
    const NAME: usize = 0;
    const DATA: usize = 16;
    const ROOT: usize = 64;
    const SYSTEM: usize = 80;
    const FS: usize = 96;
    const FS_ARGS: usize = 112;
    const COOKIE: usize = 160;
    const COOKIE2: usize = 176;
    const TEAM_INFO: usize = 256;
    const THREAD_INFO: usize = 512;
    const AREA_INFO: usize = 1024;
    const OTHER_AREA: usize = 1280;
    /// An area of 1000's inside its simulated memory, at [`SAMPLES`].
    const SAMPLE_AREA: usize = 1536;
    const SAMPLES: usize = 8192;
    const IMAGE_INFO: usize = 2048;
    const PAIRS: usize = 3072;
    const WANTED: usize = 3200;
    const WAIT_INFOS: usize = 3328;
    const OUT: usize = 4096;

    fn put(image: &mut [u8], at: usize, bytes: &[u8]) {
        image[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn put_i32(image: &mut [u8], at: usize, value: i32) {
        put(image, at, &value.to_ne_bytes());
    }

    fn put_u64(image: &mut [u8], at: usize, value: u64) {
        put(image, at, &value.to_ne_bytes());
    }

    fn base(offset: usize) -> u64 {
        u64::try_from(BASE + offset).unwrap()
    }

    /// The seeds' memory image: names, paths, and the structures the
    /// register calls read, valid for process 1000 (and an area of 3000).
    fn image() -> Vec<u8> {
        let mut image = vec![0; 4096];
        put(&mut image, NAME, b"port");
        put(&mut image, DATA, b"hello, world");
        put(&mut image, ROOT, b"/");
        put(&mut image, SYSTEM, b"/boot/system");
        put(&mut image, FS, b"bindfs");
        put(&mut image, FS_ARGS, b"source /boot/system");
        put_i32(
            &mut image,
            TEAM_INFO + offset_of!(haiku_team_info, team),
            1000,
        );
        put_i32(
            &mut image,
            THREAD_INFO + offset_of!(haiku_thread_info, thread),
            1000,
        );
        put_i32(
            &mut image,
            THREAD_INFO + offset_of!(haiku_thread_info, team),
            1000,
        );
        put(
            &mut image,
            THREAD_INFO + offset_of!(haiku_thread_info, name),
            b"main",
        );
        for (at, team, address) in [
            (AREA_INFO, 1000, 0x2000_0000),
            (OTHER_AREA, 3000, 0x3000_0000),
            (SAMPLE_AREA, 1000, base(SAMPLES)),
        ] {
            put(&mut image, at + offset_of!(haiku_area_info, name), b"area");
            put_u64(&mut image, at + offset_of!(haiku_area_info, size), 4096);
            let protection = B_READ_AREA | B_WRITE_AREA | B_CLONEABLE_AREA;
            put_i32(
                &mut image,
                at + offset_of!(haiku_area_info, protection),
                protection,
            );
            put_i32(&mut image, at + offset_of!(haiku_area_info, team), team);
            put_u64(
                &mut image,
                at + offset_of!(haiku_area_info, address),
                address,
            );
        }
        // Pairs (address, length): a mount point, a device, a file system.
        for (index, (at, length)) in [(SYSTEM, 12), (ROOT, 1), (FS, 6)].into_iter().enumerate() {
            put_u64(&mut image, PAIRS + 16 * index, base(at));
            put_u64(&mut image, PAIRS + 16 * index + 8, length);
        }
        put_u64(&mut image, WANTED, 0x4000_0000);
        // `object_wait_info`s: thread 1001 (B_EVENT_INVALID), port -1
        // (B_EVENT_READ), descriptor 0 (B_EVENT_READ).
        for (index, (object, kind, events)) in [(1001, 3u16, 0x1000u16), (-1, 2, 1), (0, 0, 1)]
            .into_iter()
            .enumerate()
        {
            let at = WAIT_INFOS + 8 * index;
            put_i32(&mut image, at, object);
            put(&mut image, at + 4, &kind.to_ne_bytes());
            put(&mut image, at + 6, &events.to_ne_bytes());
        }
        image
    }

    /// An input, built call by call.
    struct Seed(Vec<u8>);

    impl Seed {
        fn new() -> Self {
            let image = image();
            let mut bytes = u16::try_from(image.len()).unwrap().to_le_bytes().to_vec();
            bytes.extend_from_slice(&image);
            Self(bytes)
        }

        fn call(mut self, slot: u8, call: C, args: &[Arg]) -> Self {
            assert!(slot < 6);
            self.0.push(slot);
            self.0.push(u8::try_from(call as i64).unwrap());
            for index in 0..6 {
                match args.get(index).copied().unwrap_or(Small(0)) {
                    Small(value) => self.0.extend([0, value.cast_unsigned()]),
                    At(offset) => {
                        self.0.push(1);
                        let offset = u16::try_from(offset).unwrap();
                        self.0.extend(offset.to_le_bytes());
                    }
                    Word(word) => {
                        self.0.push(2);
                        self.0.extend(word.to_le_bytes());
                    }
                    Recent(n) => self.0.extend([3, n]),
                    Who(n) => self.0.extend([4, n]),
                    Wide(value) => {
                        self.0.push(5);
                        self.0.extend(value.to_le_bytes());
                    }
                }
            }
            self
        }

        fn op(mut self, bytes: &[u8]) -> Self {
            self.0.extend_from_slice(bytes);
            self
        }
    }

    fn size<T>() -> Arg {
        Wide(u16::try_from(size_of::<T>()).unwrap())
    }

    /// B_TIMEOUT / B_RELATIVE_TIMEOUT.
    const RELATIVE: Arg = Small(8);

    fn ports() -> Seed {
        Seed::new()
            .call(0, C::CreatePort, &[Small(1), At(NAME), Small(4)])
            .call(
                0,
                C::WritePortEtc,
                &[Recent(0), Small(7), At(DATA), Small(12), RELATIVE, Small(0)],
            )
            // The queue is full: this one would wait for ever.
            .call(
                0,
                C::WritePortEtc,
                &[Recent(1), Small(8), At(DATA), Small(12)],
            )
            .call(0, C::PortCount, &[Recent(2)])
            .call(
                1,
                C::GetPortMessageInfoEtc,
                &[Recent(3), At(OUT), Small(24), RELATIVE, Small(0)],
            )
            .call(0, C::PortBufferSizeEtc, &[Recent(4), RELATIVE, Small(0)])
            .call(
                1,
                C::ReadPortEtc,
                &[
                    Recent(5),
                    At(OUT),
                    At(OUT + 8),
                    Small(64),
                    RELATIVE,
                    Small(0),
                ],
            )
            .call(0, C::FindPort, &[At(NAME), Small(4)])
            .call(0, C::GetPortInfo, &[Recent(0), At(OUT)])
            .call(0, C::GetNextPortInfo, &[PARENT, At(COOKIE), At(OUT)])
            .call(4, C::SetPortOwner, &[Recent(2), OTHER])
            .call(4, C::GetNextPortInfo, &[OTHER, At(COOKIE2), At(OUT)])
            .call(4, C::ClosePort, &[Recent(4)])
            .call(
                4,
                C::ReadPortEtc,
                &[Recent(5), At(OUT), At(OUT + 8), Small(64)],
            )
            .call(0, C::DeletePort, &[Recent(6)])
            .call(0, C::CreatePort, &[Small(-1), At(NAME), Small(4)])
            .call(4, C::CreatePort, &[Small(4), At(NAME), Wide(60000)])
    }

    fn semaphores() -> Seed {
        Seed::new()
            .call(0, C::CreateSem, &[Small(1), At(NAME), Small(3)])
            .call(0, C::AcquireSem, &[Recent(0)])
            .call(
                1,
                C::AcquireSemEtc,
                &[Recent(1), Small(1), RELATIVE, Small(10)],
            )
            .call(
                1,
                C::AcquireSemEtc,
                &[Recent(2), Small(1), Small(0), Small(0)],
            )
            .call(0, C::ReleaseSemEtc, &[Recent(3), Small(2), Small(0)])
            .call(0, C::GetSemCount, &[Recent(4), At(OUT)])
            .call(0, C::GetSystemSemCount, &[])
            .call(4, C::DeleteSem, &[Recent(6)])
            .call(4, C::ReleaseSem, &[Recent(7)])
            .call(0, C::DeleteSem, &[Recent(7)])
            .call(
                4,
                C::CreateSem,
                &[Word(i64::from(u32::MAX)), At(NAME), Small(3)],
            )
            // A queued waiter that times out, then B_RELEASE_ALL and
            // B_RELEASE_IF_WAITING_ONLY (`sem.cpp:release_sem_etc`).
            .call(0, C::CreateSem, &[Small(1), At(NAME), Small(3)])
            .call(
                1,
                C::AcquireSemEtc,
                &[Recent(0), Small(2), RELATIVE, Small(10)],
            )
            .call(0, C::ReleaseSemEtc, &[Recent(1), Small(0), Small(8)])
            .call(0, C::ReleaseSemEtc, &[Recent(2), Small(1), Small(16)])
            .call(0, C::GetSemCount, &[Recent(3), At(OUT)])
    }

    fn areas() -> Seed {
        Seed::new()
            .call(0, C::RegisterArea, &[At(AREA_INFO), Small(0)])
            .call(0, C::GetAreaInfo, &[Recent(0), At(OUT)])
            .call(0, C::AreaFor, &[Word(0x2000_0010)])
            .call(
                0,
                C::ShareArea,
                &[Recent(2), Small(-1), Small(0), At(OUT + 512), Wide(256)],
            )
            .call(4, C::GetSharedAreaPath, &[Recent(3), At(OUT), Wide(256)])
            .call(
                0,
                C::GetNextAreaInfo,
                &[Small(0), At(COOKIE), At(OUT), At(OUT + 256)],
            )
            .call(0, C::SetAreaProtection, &[Recent(5), Small(3)])
            .call(0, C::ResizeArea, &[Recent(6), Wide(8192)])
            .call(
                0,
                C::SetMemoryProtection,
                &[Word(0x2000_1000), Wide(4096), Small(1)],
            )
            .call(
                0,
                C::SetMemoryLock,
                &[Word(0x2000_0000), Wide(4096), Small(1)],
            )
            .call(0, C::Fork, &[CHILD])
            .op(&[0xf7, 2])
            .call(2, C::WaitForForkUnlock, &[])
            .call(
                2,
                C::GetNextAreaInfo,
                &[Small(0), At(COOKIE), At(OUT), Small(0)],
            )
            .call(0, C::UnmapMemory, &[Word(0x2000_0000), Wide(4096)])
            .call(0, C::RegisterArea, &[At(AREA_INFO), Small(1)])
            .call(0, C::UnregisterArea, &[Recent(0)])
            .call(
                0,
                C::ShareArea,
                &[Recent(1), Small(5), Small(0), At(OUT), Wide(256)],
            )
    }

    fn teams() -> Seed {
        Seed::new()
            .call(0, C::RegisterTeamInfo, &[At(TEAM_INFO)])
            .call(0, C::GetTeamInfo, &[Small(0), At(OUT)])
            .call(4, C::GetTeamInfo, &[PARENT, At(OUT)])
            .call(0, C::GetNextTeamInfo, &[At(COOKIE), At(OUT)])
            .call(0, C::GetNextTeamInfo, &[At(COOKIE), At(OUT)])
            .call(0, C::RegisterThreadInfo, &[At(THREAD_INFO)])
            .call(1, C::RegisterThreadInfo, &[At(THREAD_INFO)])
            .call(0, C::GetNextThreadInfo, &[Small(0), At(COOKIE2), At(OUT)])
            .call(0, C::GetThreadInfo, &[PARENT_SECOND, At(OUT)])
            .call(0, C::RenameThread, &[PARENT_SECOND, At(NAME), Small(4)])
            .call(0, C::SetThreadPriority, &[PARENT, Small(10)])
            .call(0, C::SetThreadPriority, &[PARENT, Small(110)])
            .call(0, C::SuspendThread, &[PARENT])
            .call(0, C::WaitForResume, &[])
            .call(1, C::ResumeThread, &[PARENT])
            .call(0, C::WaitForResume, &[])
            .call(0, C::RegisterUserThread, &[At(OUT + 1024)])
            .op(&[0xf0, 0, 0x00, 0x14, 4, 1, 0, 0, 0])
            .call(0, C::BlockThread, &[RELATIVE, Small(5)])
            .call(1, C::UnblockThread, &[PARENT, Small(0)])
            .call(0, C::BlockThread, &[Small(0), Small(0)])
            .call(
                0,
                C::SendData,
                &[PARENT_SECOND, Small(5), At(DATA), Small(12)],
            )
            .call(
                0,
                C::SendData,
                &[PARENT_SECOND, Small(6), At(DATA), Small(12)],
            )
            .call(1, C::ReceiveData, &[At(OUT), At(OUT + 64), Small(64)])
            .call(1, C::ReceiveData, &[At(OUT), At(OUT + 64), Small(64)])
            .call(
                0,
                C::RegisterImage,
                &[At(IMAGE_INFO), size::<haiku_extended_image_info>()],
            )
            .call(
                0,
                C::GetImageInfo,
                &[Recent(0), At(OUT), size::<haiku_extended_image_info>()],
            )
            .call(
                0,
                C::GetNextImageInfo,
                &[
                    Small(0),
                    At(COOKIE),
                    At(OUT),
                    size::<haiku_extended_image_info>(),
                ],
            )
            .call(0, C::Fork, &[CHILD])
            .op(&[0xf7, 2, 0xf7, 3])
            .call(2, C::WaitForForkUnlock, &[])
            .call(2, C::ImageRelocated, &[Small(1)])
            .call(2, C::NotifyLoadingApp, &[Small(-1)])
            .call(0, C::WaitForAppLoad, &[CHILD])
            .call(0, C::WaitForAppLoad, &[CHILD])
            .call(0, C::UnregisterImage, &[Small(1)])
            .call(2, C::Exec, &[Small(1)])
            .call(2, C::Disconnect, &[])
            .call(3, C::Disconnect, &[])
            .op(&[0xf7, 2])
            .call(2, C::Exec, &[Small(0)])
    }

    fn requests() -> Seed {
        Seed::new()
            .call(4, C::RegisterArea, &[At(OTHER_AREA), Small(0)])
            .op(&[0xf5, 3, 0])
            .call(0, C::RegisterArea, &[At(AREA_INFO), Small(0)])
            .call(
                0,
                C::ShareArea,
                &[Recent(0), Small(-1), Small(0), At(OUT), Wide(256)],
            )
            .call(
                0,
                C::TransferArea,
                &[Recent(1), At(WANTED), Small(0), Recent(1), OTHER],
            )
            .op(&[0xf6])
            .call(
                0,
                C::TransferArea,
                &[Recent(2), At(WANTED), Small(0), Recent(2), OTHER],
            )
            .op(&[0xf5, 0, 0xfe])
            .call(
                0,
                C::TransferArea,
                &[Recent(3), At(WANTED), Small(0), Recent(3), OTHER],
            )
            .call(4, C::RequestAck, &[OTHER, OTHER])
            .op(&[0xf3, 3])
            .call(3, C::RequestAck, &[CHILD, CHILD])
            .call(3, C::RequestRead, &[At(OUT)])
            .call(3, C::RequestReply, &[Small(0)])
    }

    fn files() -> Seed {
        let pair = |n: usize| At(PAIRS + 16 * n);
        Seed::new()
            .call(0, C::Setcwd, &[AT_FDCWD, At(ROOT), Small(1), Small(1)])
            .call(0, C::Getcwd, &[At(OUT), Wide(1024), Small(1)])
            .call(
                0,
                C::NormalizePath,
                &[At(SYSTEM), Small(12), Small(1), At(OUT), Wide(1024)],
            )
            .call(
                0,
                C::ReadStat,
                &[
                    AT_FDCWD,
                    At(SYSTEM),
                    Small(12),
                    Small(1),
                    At(OUT),
                    size::<haiku_stat>(),
                ],
            )
            .call(
                0,
                C::RegisterFd,
                &[Small(3), AT_FDCWD, At(SYSTEM), Small(12), Small(1)],
            )
            .call(0, C::RegisterDupFd, &[Small(4), Small(3)])
            .call(
                0,
                C::VchrootExpandat,
                &[Small(4), At(DATA), Small(5), Small(1), At(OUT), Wide(1024)],
            )
            .call(0, C::ReadFsInfo, &[Small(1), At(OUT)])
            .call(0, C::NextDevice, &[At(COOKIE)])
            .call(0, C::GetRoot, &[At(OUT), Wide(1024)])
            .call(
                0,
                C::Mount,
                &[pair(0), pair(1), pair(2), Small(0), At(FS_ARGS), Small(19)],
            )
            .call(0, C::Unmount, &[At(SYSTEM), Small(12)])
            .call(
                0,
                C::ReadAttr,
                &[Small(3), At(NAME), Small(4), Small(0), At(OUT), Wide(64)],
            )
            .call(0, C::Fork, &[CHILD])
            .call(4, C::ChangeRoot, &[At(SYSTEM), Small(12), Small(1)])
            .call(4, C::GetRoot, &[At(OUT), Wide(1024)])
            .call(0, C::LockNode, &[Small(3)])
            .call(0, C::UnlockNode, &[Small(3)])
            .call(0, C::UnregisterFd, &[Small(3)])
    }

    fn connections() -> Seed {
        Seed::new()
            .call(0, C::CreatePort, &[Small(4), At(NAME), Small(4)])
            .op(&[0xf1, 2, 0xf2, 0])
            .call(0, C::CreatePort, &[Small(4), At(NAME), Small(4)])
            .op(&[0xf7, 0])
            .call(0, C::FindPort, &[At(NAME), Small(4)])
            .op(&[0xf4, 0xf3, 4, 0xf7, 4, 0xf4])
            .call(4, C::Connect, &[PARENT, PARENT])
            .call(4, C::GetServerPid, &[])
            .call(5, C::Disconnect, &[])
            .call(5, C::CreateSem, &[Small(1), At(NAME), Small(3)])
            .call(0, C::Fork, &[OTHER])
    }

    /// R2f: the messaging service, system notifications and their teams'
    /// events.
    fn messaging() -> Seed {
        Seed::new()
            .call(0, C::CreateSem, &[Small(0), At(NAME), Small(3)])
            .call(0, C::CreateSem, &[Small(0), At(NAME), Small(3)])
            .call(0, C::RegisterMessagingService, &[Recent(1), Recent(0)])
            .call(0, C::CreatePort, &[Small(4), At(NAME), Small(4)])
            .call(
                0,
                C::StartWatchingSystem,
                &[Small(-1), Small(0x1f), Recent(0), Small(1)],
            )
            .call(
                4,
                C::StartWatchingSystem,
                &[PARENT, Small(0x0c), Recent(1), Small(2)],
            )
            .call(1, C::RenameThread, &[PARENT_SECOND, At(DATA), Small(5)])
            .call(0, C::Fork, &[CHILD])
            .op(&[0xf7, 2])
            .op(&[0xf3, 1])
            .call(
                4,
                C::StopWatchingSystem,
                &[PARENT, Small(0x0c), Recent(4), Small(2)],
            )
            .call(
                0,
                C::StopWatchingSystem,
                &[Small(-1), Small(0x01), Recent(5), Small(1)],
            )
            .call(0, C::UnregisterMessagingService, &[])
            .call(0, C::RegisterMessagingService, &[Recent(9), Recent(10)])
    }

    /// R2f: node monitoring, with a mount to announce.
    fn nodes() -> Seed {
        let pair = |n: usize| At(PAIRS + 16 * n);
        Seed::new()
            .call(
                0,
                C::StartWatching,
                &[Small(-1), Small(-1), Small(0x10), Small(5), Small(1)],
            )
            .call(
                0,
                C::RegisterFd,
                &[Small(3), AT_FDCWD, At(SYSTEM), Small(12), Small(1)],
            )
            .call(
                0,
                C::ReadStat,
                &[
                    AT_FDCWD,
                    At(SYSTEM),
                    Small(12),
                    Small(1),
                    At(OUT),
                    size::<haiku_stat>(),
                ],
            )
            .call(
                0,
                C::StartWatching,
                &[Small(1), Small(1), Small(0x0f), Small(5), Small(2)],
            )
            .call(
                0,
                C::StartWatching,
                &[Small(1), Small(1), Wide(0xf001), Small(5), Small(3)],
            )
            .call(
                0,
                C::Mount,
                &[pair(0), pair(1), pair(2), Small(0), At(FS_ARGS), Small(19)],
            )
            .call(0, C::Unmount, &[At(SYSTEM), Small(12)])
            .call(
                0,
                C::StopWatching,
                &[Small(1), Small(1), Small(5), Small(2)],
            )
            .call(4, C::StopNotifying, &[Small(5), Small(1)])
            .call(0, C::StopNotifying, &[Small(5), Small(3)])
    }

    /// R2f: the debugger calls; 1000 debugs 3000 (another user, but 1000
    /// is the guest's root).
    fn debugger() -> Seed {
        Seed::new()
            .call(0, C::DebugOutput, &[At(DATA), Small(12)])
            .call(0, C::CreatePort, &[Small(4), At(NAME), Small(4)])
            .call(0, C::InstallDefaultDebugger, &[Recent(0)])
            .op(&[0xf5, 0, 9])
            .call(0, C::InstallTeamDebugger, &[OTHER, Recent(1)])
            .call(4, C::CreateSem, &[Small(1), At(NAME), Small(3)])
            .call(4, C::RegisterNub, &[Small(9), OTHER, Recent(0)])
            .call(0, C::InstallTeamDebugger, &[OTHER, Recent(4)])
            .call(4, C::CreatePort, &[Small(4), At(NAME), Small(4)])
            .call(4, C::InstallTeamDebugger, &[PARENT, Recent(0)])
            .op(&[0xf1, 2])
            .call(0, C::InstallTeamDebugger, &[OTHER, Recent(6)])
    }

    /// The R3 rest's calls: a debugger names a sample area in its
    /// `B_DEBUG_MESSAGE_START_PROFILER` to the nub port, the debugged team
    /// writes it (`write_debugger_area`), the profile stops, the debugger is
    /// removed (`remove_team_debugger`, twice); then a secondary connection
    /// (`connect_secondary`: level 1, then out of range) and an interruption
    /// that names its level.
    fn profiles() -> Seed {
        let start = [
            Recent(4),
            Wide(2000),
            At(DATA),
            Small(32),
            RELATIVE,
            Small(0),
        ];
        let stop = [
            Recent(6),
            Wide(2001),
            At(DATA),
            Small(32),
            RELATIVE,
            Small(0),
        ];
        Seed::new()
            .call(0, C::CreatePort, &[Small(4), At(NAME), Small(4)])
            .call(4, C::CreatePort, &[Small(4), At(NAME), Small(4)])
            .call(4, C::CreateSem, &[Small(1), At(NAME), Small(3)])
            .op(&[0xf5, 3, 1])
            .call(0, C::InstallTeamDebugger, &[OTHER, Recent(2)])
            .call(4, C::RegisterNub, &[Recent(2), OTHER, Recent(1)])
            .call(0, C::RegisterArea, &[At(AREA_INFO), Small(0)])
            // The start message names area 1 (the first area's id).
            .op(&[0xf0, 0, 32, 0, 4, 1, 0, 0, 0])
            .call(0, C::WritePortEtc, &start)
            .call(
                4,
                C::WriteDebuggerArea,
                &[Recent(1), Small(0), At(DATA), Small(8)],
            )
            .call(0, C::WritePortEtc, &stop)
            .call(
                4,
                C::WriteDebuggerArea,
                &[Recent(3), Small(0), At(DATA), Small(8)],
            )
            .call(
                4,
                C::WriteDebuggerArea,
                &[Recent(4), Word(-1), At(DATA), Small(8)],
            )
            .call(0, C::RemoveTeamDebugger, &[OTHER])
            .call(0, C::RemoveTeamDebugger, &[OTHER])
            // Slot 0's new connection becomes the second thread's
            // secondary one (its first thread's ended with the old one).
            .op(&[0xf3, 0])
            .call(0, C::ConnectSecondary, &[PARENT, PARENT_SECOND, Small(1)])
            .call(0, C::CreateSem, &[Small(0), At(NAME), Small(3)])
            .call(
                1,
                C::InterruptCall,
                &[PARENT, PARENT_SECOND, Small(2), Wide(0x100)],
            )
            .op(&[0xf3, 0])
            .call(0, C::ConnectSecondary, &[PARENT, PARENT_SECOND, Small(16)])
    }

    /// The profiler's write that succeeds: the debugger (1000) names an
    /// area of its own inside its memory in its start message, the
    /// debugged team (3000) writes 8 bytes of its memory into it
    /// (`write_debugger_area`), and the debugger finds a port by the name
    /// those bytes spell there (not found before the write).
    fn samples() -> Seed {
        let start = [
            Recent(4),
            Wide(2000),
            At(DATA),
            Small(32),
            RELATIVE,
            Small(0),
        ];
        Seed::new()
            .call(0, C::CreatePort, &[Small(4), At(NAME), Small(4)])
            .call(4, C::CreatePort, &[Small(4), At(NAME), Small(4)])
            .call(4, C::CreateSem, &[Small(1), At(NAME), Small(3)])
            .op(&[0xf5, 3, 1])
            .call(0, C::InstallTeamDebugger, &[OTHER, Recent(2)])
            .call(4, C::RegisterNub, &[Recent(2), OTHER, Recent(1)])
            .call(0, C::RegisterArea, &[At(SAMPLE_AREA), Small(0)])
            // The start message names area 1 (the first area's id).
            .op(&[0xf0, 0, 32, 0, 4, 1, 0, 0, 0])
            .call(0, C::WritePortEtc, &start)
            // "hello, w": a port by that name, not yet in the area.
            .call(0, C::CreatePort, &[Small(4), At(DATA), Small(8)])
            .call(0, C::FindPort, &[At(SAMPLES), Small(8)])
            .call(
                4,
                C::WriteDebuggerArea,
                &[Recent(3), Small(0), At(DATA), Small(8)],
            )
            .call(0, C::FindPort, &[At(SAMPLES), Small(8)])
            .call(0, C::RemoveTeamDebugger, &[OTHER])
    }

    /// Interruptions (ARCHITECTURE.md §25): one claimed for another
    /// process, one for the caller's own call in progress and one for a
    /// later call, then `kill_thread` of a thread of the same process (its
    /// handler interrupts its last call), of an unknown thread and of id 0;
    /// then `wait_for_objects`.
    fn interrupts() -> Seed {
        Seed::new()
            .call(0, C::CreateSem, &[Small(0), At(NAME), Small(3)])
            .call(0, C::InterruptCall, &[OTHER, OTHER, Small(3), Small(0)])
            .call(0, C::InterruptCall, &[PARENT, PARENT, Small(4), Small(0)])
            .call(0, C::InterruptCall, &[PARENT, PARENT, Small(9), Small(1)])
            .call(0, C::KillThread, &[PARENT_SECOND])
            .call(0, C::KillThread, &[Small(7)])
            .call(0, C::KillThread, &[Small(0)])
            .call(
                1,
                C::AcquireSemEtc,
                &[Recent(6), Small(1), RELATIVE, Small(10)],
            )
            // wait_for_objects: the thread alone (nothing happens), then
            // with an invalid port and a descriptor, then a bad count.
            .call(
                0,
                C::WaitForObjects,
                &[At(WAIT_INFOS), Small(1), RELATIVE, Small(0)],
            )
            .call(
                0,
                C::WaitForObjects,
                &[At(WAIT_INFOS), Small(3), Small(0), Small(0)],
            )
            .call(
                0,
                C::WaitForObjects,
                &[At(WAIT_INFOS), Small(-1), Small(0), Small(0)],
            )
    }

    fn seeds() -> Vec<(&'static str, Seed)> {
        vec![
            ("interrupts", interrupts()),
            ("messaging", messaging()),
            ("nodes", nodes()),
            ("debugger", debugger()),
            ("profiles", profiles()),
            ("samples", samples()),
            ("ports", ports()),
            ("semaphores", semaphores()),
            ("areas", areas()),
            ("teams", teams()),
            ("requests", requests()),
            ("files", files()),
            ("connections", connections()),
        ]
    }

    /// Every seed runs and leaves nothing behind; with
    /// `SERVERCALLS_FUZZ_SEEDS` set, they are written there as the fuzz
    /// target's seed corpus.
    #[test]
    fn write_fuzz_seeds() {
        let out = std::env::var_os("SERVERCALLS_FUZZ_SEEDS");
        for (name, seed) in seeds() {
            Servercalls::new().run(&seed.0);
            if let Some(dir) = &out {
                std::fs::write(std::path::Path::new(dir).join(name), &seed.0).unwrap();
            }
        }
    }

    /// The R3 rest's seed reaches its handlers: the named sample area
    /// passes the check (the copy then fails: the area's address is not in
    /// the simulated memory), an offset that overflows does not, the
    /// debugger is removed once, and a secondary connection is made and
    /// used while one of an impossible level is refused.
    #[test]
    fn the_profiler_seed_reaches_the_handlers() {
        let replies = Servercalls::new().run(&profiles().0);
        let bad_address = i64::from(haiku_abi::B_BAD_ADDRESS);
        let bad_value = i64::from(haiku_abi::B_BAD_VALUE);
        assert_eq!(replies[9], 1, "register_area: {replies:?}");
        assert_eq!(replies[11], bad_address, "write_debugger_area: {replies:?}");
        assert_eq!(replies[13], bad_address, "after the stop: {replies:?}");
        assert_eq!(replies[14], bad_value, "overflow: {replies:?}");
        assert_eq!(replies[15..17], [0, bad_value], "removals: {replies:?}");
        assert_eq!(replies[17], 0, "connect_secondary: {replies:?}");
        assert!(replies[18] > 0, "a call on it: {replies:?}");
        assert_eq!(replies[20], bad_value, "level 16: {replies:?}");
    }

    /// The sample area seed's write succeeds: the area the debugger named,
    /// inside its memory, gets the debugged team's bytes.
    #[test]
    fn a_write_into_the_named_sample_area_succeeds() {
        let replies = Servercalls::new().run(&samples().0);
        let port = replies[11];
        assert_eq!(replies[9], 1, "register_area: {replies:?}");
        assert_eq!(replies[10], 0, "the start message: {replies:?}");
        assert!(port > 0, "create_port: {replies:?}");
        assert_eq!(
            replies[12],
            i64::from(hyclone_kernel::Status::NAME_NOT_FOUND.code()),
            "before the write: {replies:?}"
        );
        assert_eq!(replies[13], 0, "write_debugger_area: {replies:?}");
        assert_eq!(replies[14], port, "the bytes in the area: {replies:?}");
        assert_eq!(replies[15], 0, "remove_team_debugger: {replies:?}");
    }

    /// The driver really reaches the handlers: the slots connect, a port
    /// is created and found by name, an area is shared, and a transfer is
    /// answered by the target thread.
    #[test]
    fn the_seeds_reach_the_handlers() {
        let replies = Servercalls::new().run(&ports().0);
        assert_eq!(replies[..4], [0, 0, 0, 0], "{replies:?}");
        let port = replies[4];
        assert!(port >= 0, "{replies:?}");
        assert_eq!(replies[11], port, "find_port: {replies:?}");

        let replies = Servercalls::new().run(&requests().0);
        let other_area = replies[4];
        assert!(other_area >= 0, "{replies:?}");
        // Without shared memory the share fails, so the transfer too.
        assert!(replies[7] < 0, "{replies:?}");
        let dir = std::env::temp_dir().join(format!("hcdriver-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let replies = Servercalls::new()
            .with_shared_memory(&dir)
            .run(&requests().0);
        assert_eq!(replies[6], 0, "share_area: {replies:?}");
        assert_eq!(replies[7], other_area, "transfer_area: {replies:?}");
        // Silent: the request times out at once.
        assert!(replies[8] < 0, "{replies:?}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The interruption seeds reach their handlers: a claim for another
    /// process is refused, the caller's own call is interrupted, a kill of
    /// a thread of the same process signals it, bad ids are refused.
    #[test]
    fn the_interruption_seeds_reach_the_handlers() {
        let replies = Servercalls::new().run(&interrupts().0);
        assert_eq!(replies[..4], [0, 0, 0, 0], "{replies:?}");
        assert!(replies[4] > 0, "create_sem: {replies:?}");
        assert_eq!(
            replies[5..],
            [
                i64::from(haiku_abi::B_NOT_ALLOWED),
                0,
                0,
                0,
                i64::from(haiku_abi::B_BAD_THREAD_ID),
                i64::from(haiku_abi::B_BAD_VALUE),
                i64::from(haiku_abi::B_TIMED_OUT),
                i64::from(haiku_abi::B_WOULD_BLOCK),
                // The port and the descriptor (none in a simulated
                // process) are invalid.
                2,
                i64::from(haiku_abi::B_BAD_VALUE),
            ],
            "{replies:?}"
        );
    }

    /// R2f's seeds reach their handlers: the messaging service registers
    /// (with shared memory), the debugger installs and is refused a second
    /// time, and a team of another user cannot debug the guest's root.
    #[test]
    fn the_messaging_and_debugger_seeds_reach_the_handlers() {
        let dir = std::env::temp_dir().join(format!("hcdriver-msg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let replies = Servercalls::new()
            .with_shared_memory(&dir)
            .run(&messaging().0);
        assert!(replies[6] > 0, "register_messaging_service: {replies:?}");
        assert_eq!(replies[8..10], [0, 0], "start_watching_system: {replies:?}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "areas left");
        let _ = std::fs::remove_dir_all(&dir);

        let replies = Servercalls::new().run(&debugger().0);
        assert_eq!(replies[4..7], [0, replies[5], 0], "{replies:?}");
        assert_eq!(replies[7], 9, "install_team_debugger: {replies:?}");
        let not_allowed = i64::from(haiku_abi::B_NOT_ALLOWED);
        assert_eq!(replies[10], not_allowed, "a second debugger: {replies:?}");
        assert_eq!(replies[12], not_allowed, "another user's team: {replies:?}");
    }

    /// With a prefix, the file-system calls reach the VFS. (The seed only
    /// reads, and changes nothing on the host.)
    #[test]
    fn the_file_system_calls_reach_the_vfs() {
        let prefix = std::env::temp_dir().join(format!("hcdriver-vfs-{}", std::process::id()));
        let replies = Servercalls::new().with_vfs(&prefix).run(&files().0);
        let _ = std::fs::remove_dir_all(&prefix);
        // setcwd, getcwd, normalize_path, read_stat, register_fd.
        assert_eq!(replies[4..9], [0, 0, 0, 0, 0], "{replies:?}");
    }

    #[test]
    fn any_bytes_run() {
        let driver = Servercalls::new();
        driver.run(&[]);
        driver.run(&[0xff; 64]);
        driver.run(&[0; 64]);
        let mut state = 0x2545_f491_4f6c_dd1du64;
        for _ in 0..64 {
            let bytes: Vec<u8> = (0..512)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    state.to_le_bytes()[0]
                })
                .collect();
            driver.run(&bytes);
        }
    }
}
