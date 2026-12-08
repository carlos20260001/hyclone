//! Connections: every accepted client is authenticated by the kernel, then
//! served on its own thread, one request at a time. A connection is one
//! guest thread, whose calls are sequential anyway; each call runs under a
//! [`Workers`] slot, as in the C++ server.

use std::{
    collections::HashMap,
    io::{ErrorKind, Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use hyclone_auth::{Peer, Registry};
use hyclone_kernel::{Teams, Workers};
use hyclone_proto::{REPLY_SIZE, REQUEST_SIZE, Request, encode_reply};

use crate::dispatch;

/// What a connection is to the server once its `connect` succeeded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Connection {
    pub pid: i32,
    pub tid: i32,
    /// `false` for the secondary connections `request_ack` opens.
    pub primary: bool,
}

/// The server's state, shared by all connections.
#[derive(Debug)]
pub struct Server {
    pub(crate) registry: Registry,
    pub(crate) teams: Mutex<Teams>,
    pub(crate) connections: Mutex<HashMap<u64, Connection>>,
    pub(crate) workers: Workers,
    pub(crate) owner: (u32, u32),
    next_connection: AtomicU64,
}

impl Server {
    /// A server with no clients. `workers` bounds how many calls run at once.
    #[must_use]
    pub fn new(workers: usize) -> Self {
        Self {
            registry: Registry::new(),
            teams: Mutex::new(Teams::new()),
            connections: Mutex::new(HashMap::new()),
            workers: Workers::new(workers),
            owner: crate::sys::user(),
            next_connection: AtomicU64::new(1),
        }
    }

    pub(crate) fn teams(&self) -> MutexGuard<'_, Teams> {
        self.teams.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn connections(&self) -> MutexGuard<'_, HashMap<u64, Connection>> {
        self.connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Accepts clients forever. A client that fails authentication (another
    /// user, or no credentials) is dropped at once.
    pub fn serve(self: &Arc<Self>, listener: &UnixListener) {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            match Peer::of(&stream) {
                Ok(peer) => {
                    let id = self.next_connection.fetch_add(1, Ordering::Relaxed);
                    let server = Arc::clone(self);
                    std::thread::spawn(move || server.handle(id, stream, &peer));
                }
                Err(e) => eprintln!("Rejecting connection: {e}"),
            }
        }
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
