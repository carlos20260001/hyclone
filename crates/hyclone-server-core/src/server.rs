//! Connections: every accepted client is authenticated by the kernel, then
//! served on its own thread, one request at a time. A connection is one
//! guest thread, whose calls are sequential anyway; each call runs under a
//! [`Workers`] slot, as in the C++ server.

use std::{
    collections::HashMap,
    io::{ErrorKind, Read, Write},
    os::{
        fd::OwnedFd,
        unix::net::{UnixListener, UnixStream},
    },
    path::Path,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering},
    },
    thread::Builder,
};

use hyclone_kernel::{Calls, Condition, RateLimit, TeamId, Teams, Workers};
use hyclone_proto::{REPLY_SIZE, REQUEST_SIZE, Request, encode_reply};
use hyclone_vfs::{UserMap, Vfs};

use crate::{
    area::{AreaTable, Pins, SharedMemory},
    debug::Debug,
    dispatch,
    fs_calls::IoContexts,
    guest::{Guests, Peer},
    image::AppLoads,
    ipc::Objects,
    node_monitor::NodeMonitor,
    notify::Notify,
    requests::Requests,
    sys::{self, AcceptFailure},
};

/// The most connections served at once. A connection is one guest thread,
/// and each has a server thread; the C++ server has no bound. Beyond it a
/// new connection is closed at once (the client sees the server gone).
pub const MAX_CONNECTIONS: usize = 16_384;

/// The stack of a connection thread. A call is shallow; the default 2 MiB
/// per guest thread is mostly unused address space.
const CONNECTION_STACK: usize = 512 * 1024;

/// How often a serving server looks for guests that died while their
/// connections did not end: a thread blocked in a call when its process
/// was killed (a debugged team stopped on its nub port), whose connection
/// only sees the end once the call returns. Their teams then go, with
/// their objects, and their debuggers and listeners are told.
pub const REAP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

/// How long `serve` waits after `accept` fails for lack of descriptors or
/// memory, so it does not spin.
const ACCEPT_BACKOFF: std::time::Duration = std::time::Duration::from_millis(50);

/// Peers refused by authentication: each attempt is an event (another
/// user's process, or one gone before it was checked), possibly in a loop.
static REJECTED: RateLimit = RateLimit::new(
    "rejected connections",
    32,
    10,
    std::time::Duration::from_secs(60),
);

/// A place among [`MAX_CONNECTIONS`], held while a connection is served.
struct ConnectionPlace(Arc<Server>);

impl Drop for ConnectionPlace {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::AcqRel);
    }
}

/// What a connection is to the server once its `connect` succeeded.
#[derive(Debug, Clone)]
pub(crate) struct Connection {
    pub pid: i32,
    pub tid: i32,
    /// `false` for the secondary connections `request_ack` opens, and for
    /// a connection a later one of the same thread superseded (after
    /// `exec`, the new image connects before the old socket's end is seen).
    pub primary: bool,
    /// For a secondary connection a thread opened for a signal handler's
    /// calls (`connect_secondary`), its level (1 for the first handler on
    /// top of a waiting call); 0 for every other connection.
    pub level: u8,
    /// The incarnation of the team this connection joined: its disconnect
    /// only touches that team, never a later one that reused the pid.
    pub incarnation: u64,
    /// Its calls, numbered as the client numbers them, which
    /// `interrupt_call` interrupts (for a primary connection; see
    /// `hyclone_kernel::Calls`).
    pub calls: Arc<Calls>,
}

/// The server's state, shared by all connections.
#[derive(Debug)]
pub struct Server {
    pub(crate) registry: Guests,
    pub(crate) teams: Mutex<Teams>,
    pub(crate) connections: Mutex<HashMap<u64, Connection>>,
    /// Ports and semaphores. Lock order: `teams` before `objects` (see
    /// `ipc`). Team bookkeeping (connect, disconnect, fork, the sweep of
    /// dead processes) runs under the `teams` lock from start to end, with
    /// `registry`, `connections` and `objects` taken inside it.
    pub(crate) objects: Mutex<Objects>,
    /// Areas and the files backing shared ones (see `area`). Lock order:
    /// `teams` before `areas`; never held together with `objects`.
    pub(crate) areas: Mutex<AreaTable>,
    /// The areas a cross-process copy writes into now (see `area`): a
    /// leaf, taken after `areas` or alone.
    pub(crate) area_pins: Pins,
    /// The shared-memory directory, if the server has one (tests may not).
    pub(crate) shm: Option<Arc<SharedMemory>>,
    /// App-load notifications (R2c); its own lock, a leaf.
    pub(crate) app_loads: AppLoads,
    /// Requests to guest threads (R2d); its own lock, a leaf.
    pub(crate) requests: Requests,
    /// System listeners and the messaging service (R2f, see `notify` and
    /// `messaging`): leaves, shared with what delivers notifications.
    pub(crate) notify: Arc<Notify>,
    /// Node monitoring (R2f, see `node_monitor`): its locks are leaves.
    pub(crate) nodes: Arc<NodeMonitor>,
    /// Who debugs whom (R2f, see `debug`): a leaf.
    pub(crate) debug: Debug,
    pub(crate) workers: Workers,
    /// How host ids map to the guest's (`users` of `hyclone-vfs`): the
    /// minimal map unless [`Server::with_users`] gave the full one.
    pub(crate) users: UserMap,
    /// The guest's file system tree (R2e); without one, the file-system
    /// calls are `ENOSYS`.
    pub(crate) vfs: Option<Arc<Vfs>>,
    /// Each team's root, working directory and descriptors (see
    /// `fs_calls`). Lock order: `teams` before `io`; a leaf.
    pub(crate) io: Mutex<IoContexts>,
    /// The processes whose team went with their last connection
    /// (`lineage`).
    pub(crate) lineage: Mutex<crate::lineage::Lineage>,
    /// The scheduler mode guests set and read (`set_scheduler_mode`);
    /// nothing else uses it, as in the C++ server.
    pub(crate) scheduler_mode: AtomicI32,
    /// Whether `shutdown` ends the server process (the binary's choice,
    /// [`Server::with_shutdown`]); otherwise it is refused.
    exit_on_shutdown: AtomicBool,
    /// The server is turning connections away (all places taken, or no
    /// thread for one): logged when it starts and when a connection is
    /// served again, not per attempt.
    rejecting: Condition,
    next_connection: AtomicU64,
    active: AtomicUsize,
    max_connections: usize,
}

impl Server {
    /// A server with no clients. `workers` bounds how many calls run at once.
    #[must_use]
    pub fn new(workers: usize) -> Self {
        let notify = Arc::new(Notify::default());
        Self {
            registry: Guests::new(),
            teams: Mutex::new(Teams::new()),
            connections: Mutex::new(HashMap::new()),
            objects: Mutex::new(Objects::default()),
            areas: Mutex::new(AreaTable::new()),
            area_pins: Pins::default(),
            shm: None,
            app_loads: AppLoads::default(),
            requests: Requests::default(),
            nodes: Arc::new(NodeMonitor::new(Arc::clone(&notify))),
            notify,
            debug: Debug::default(),
            workers: Workers::new(workers),
            users: {
                let (uid, gid) = crate::sys::user();
                UserMap::owner(uid, gid)
            },
            vfs: None,
            io: Mutex::new(IoContexts::new()),
            lineage: Mutex::default(),
            scheduler_mode: AtomicI32::new(0),
            exit_on_shutdown: AtomicBool::new(false),
            rejecting: Condition::new(),
            next_connection: AtomicU64::new(1),
            active: AtomicUsize::new(0),
            max_connections: MAX_CONNECTIONS,
        }
    }

    /// A server whose guests are simulated processes (see `simulated`):
    /// only the crate's tests and fuzz builds have them.
    #[cfg(any(test, fuzzing))]
    pub(crate) fn simulated(workers: usize) -> Self {
        Self {
            registry: Guests::Simulated(crate::simulated::World::default()),
            ..Self::new(workers)
        }
    }

    /// The same server, serving at most `limit` connections at once
    /// (default [`MAX_CONNECTIONS`]).
    #[must_use]
    pub fn with_max_connections(mut self, limit: usize) -> Self {
        self.max_connections = limit;
        self
    }

    /// The same server, creating shared areas' files in `dir`, which
    /// guests open at `path` (`RuntimeDir::prepare_shm` and
    /// `<runtime dir>/shm`). Without it, sharing an area fails with
    /// `B_NO_MEMORY`.
    #[must_use]
    pub fn with_shared_memory(mut self, dir: OwnedFd, path: &Path) -> Self {
        self.shm = Some(Arc::new(SharedMemory::new(dir, path)));
        self
    }

    /// The same server, mapping user and group ids with `users` (give the
    /// VFS the same map).
    #[must_use]
    pub fn with_users(mut self, users: UserMap) -> Self {
        self.users = users;
        self
    }

    /// The same server, ending its process when a guest calls `shutdown`,
    /// as the C++ server does (every guest is the system's root).
    #[must_use]
    pub fn with_shutdown(self) -> Self {
        self.exit_on_shutdown.store(true, Ordering::Relaxed);
        self
    }

    /// `shutdown`: ends the process with status 0 if the binary allowed it
    /// (no reply is sent, as in the C++ server); otherwise refused.
    pub(crate) fn shutdown(&self, restart: bool) -> Result<(), hyclone_kernel::Status> {
        if !self.exit_on_shutdown.load(Ordering::Relaxed) {
            return Err(hyclone_kernel::Status::NOT_ALLOWED);
        }
        eprintln!(
            "Shutdown requested by a guest{}",
            if restart {
                " (restart is not supported)"
            } else {
                ""
            }
        );
        std::process::exit(0)
    }

    /// The same server, serving the guest file system tree `vfs`.
    #[must_use]
    pub fn with_vfs(mut self, vfs: Vfs) -> Self {
        self.vfs = Some(Arc::new(vfs));
        self
    }

    pub(crate) fn io(&self) -> MutexGuard<'_, IoContexts> {
        self.io.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn lineage(&self) -> MutexGuard<'_, crate::lineage::Lineage> {
        self.lineage.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn teams(&self) -> MutexGuard<'_, Teams> {
        self.teams.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn objects(&self) -> MutexGuard<'_, Objects> {
        self.objects.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn connections(&self) -> MutexGuard<'_, HashMap<u64, Connection>> {
        self.connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Accepts clients forever. A client that fails authentication (another
    /// user, or no credentials) is dropped at once, and so is one beyond
    /// [`MAX_CONNECTIONS`] or one the system refuses a thread for: the
    /// server goes on serving the others.
    pub fn serve(self: &Arc<Self>, listener: &UnixListener) {
        let server = Arc::downgrade(self);
        let reaper = Builder::new().name("reaper".into()).spawn(move || {
            while let Some(server) = {
                std::thread::sleep(REAP_INTERVAL);
                server.upgrade()
            } {
                server.reap_dead();
            }
        });
        if let Err(e) = reaper {
            eprintln!("No thread to look for dead guests: {e}");
        }
        for stream in listener.incoming() {
            let stream = match stream {
                Ok(stream) => stream,
                Err(e) => match sys::accept_failure(&e) {
                    AcceptFailure::Retry => continue,
                    // Without the pause, a server out of descriptors would
                    // spin on accept until one is freed.
                    AcceptFailure::Backoff => {
                        std::thread::sleep(ACCEPT_BACKOFF);
                        continue;
                    }
                    AcceptFailure::Fatal => {
                        eprintln!("The listening socket is unusable: {e}");
                        return;
                    }
                },
            };
            let peer = match Peer::of(&stream) {
                Ok(peer) => peer,
                Err(e) => {
                    REJECTED.log(format_args!("Rejecting connection: {e}"));
                    continue;
                }
            };
            let Some(place) = self.take_place() else {
                self.rejecting.observe(format_args!(
                    "Rejecting connections: {} connections already",
                    self.max_connections
                ));
                continue;
            };
            let id = self.next_connection.fetch_add(1, Ordering::Relaxed);
            let spawned = Builder::new()
                .name(format!("connection {id}"))
                .stack_size(CONNECTION_STACK)
                .spawn(move || {
                    let place = place;
                    place.0.handle(id, stream, &peer);
                });
            match spawned {
                // The closure, with the stream and the place, was dropped.
                Err(e) => {
                    self.rejecting.observe(format_args!(
                        "Rejecting connections: no thread for one: {e}"
                    ));
                }
                Ok(_) => {
                    self.rejecting
                        .clear(|seen| format!("Serving connections again ({seen} rejected)"));
                }
            }
        }
    }

    /// Removes the teams of every held process that died (see
    /// [`REAP_INTERVAL`]), under the teams lock as `connect`'s sweep does,
    /// and drops what they owned once it is released.
    pub(crate) fn reap_dead(&self) {
        let mut teams = self.teams();
        let mut orphans = Vec::new();
        for pid in self.registry.sweep_now() {
            if teams.team(TeamId(pid)).is_some() {
                orphans.push(self.remove_team_locked(&mut teams, pid));
            }
        }
        drop(teams);
        drop(orphans);
    }

    /// A place for one more connection, if there is one.
    fn take_place(self: &Arc<Self>) -> Option<ConnectionPlace> {
        self.active
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < self.max_connections).then_some(n + 1)
            })
            .ok()
            .map(|_| ConnectionPlace(Arc::clone(self)))
    }

    /// The connections being served now.
    #[must_use]
    pub fn active_connections(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }

    fn handle(&self, id: u64, mut stream: UnixStream, peer: &Peer) {
        let mut request = [0u8; REQUEST_SIZE];
        loop {
            match stream.read_exact(&mut request) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => break,
                Err(_) => break,
            }
            let request = Request::decode(&request);
            let reply = self
                .workers
                .run(|| dispatch::dispatch(self, id, peer, &request));
            let reply: [u8; REPLY_SIZE] = encode_reply(reply);
            if stream.write_all(&reply).is_err() {
                break;
            }
        }
        // The client is gone: as a disconnect, whether or not it sent one.
        dispatch::disconnect(self, id);
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::Read,
        os::unix::net::{UnixListener, UnixStream},
        sync::Arc,
        thread,
        time::{Duration, Instant},
    };

    use super::Server;

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting: {what}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn connections_beyond_the_limit_are_closed_and_places_come_back() {
        let dir = std::env::temp_dir().join(format!("hcconn-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let server = Arc::new(Server::new(1).with_max_connections(1));
        {
            let server = Arc::clone(&server);
            thread::spawn(move || server.serve(&listener));
        }

        let first = UnixStream::connect(&path).unwrap();
        wait_for("the first connection", || server.active_connections() == 1);

        // Over the limit: closed at once, so a read sees the end.
        let mut second = UnixStream::connect(&path).unwrap();
        second
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        assert_eq!(second.read(&mut [0u8; 1]).unwrap(), 0);
        assert_eq!(server.active_connections(), 1);

        // The first one's place comes back when it goes.
        drop(first);
        wait_for("the place to come back", || {
            server.active_connections() == 0
        });
        let _third = UnixStream::connect(&path).unwrap();
        wait_for("the third connection", || server.active_connections() == 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
