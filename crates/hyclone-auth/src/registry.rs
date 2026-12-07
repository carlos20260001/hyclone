use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
};

use crate::{AuthError, Ids, Peer, PidFd, ProcessHandle, procfs};

/// The result of attaching a process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachResult {
    /// The PID was not held; it is now.
    New,
    /// The PID was held and still names the same, live process.
    Same,
    /// The PID was held, but that process had died; the new process replaced
    /// it. The caller must drop any state kept for the old one.
    Replaced,
}

/// The processes the server may touch, each held through a pidfd.
#[derive(Debug, Default)]
pub struct Registry {
    processes: Mutex<HashMap<i32, Arc<PidFd>>>,
}

impl Registry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn insert(&self, pid: i32, pidfd: Arc<PidFd>) -> AttachResult {
        let mut processes = self
            .processes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match processes.get(&pid) {
            None => {
                processes.insert(pid, pidfd);
                AttachResult::New
            }
            // A PID cannot be reused while its process is alive, so a live
            // entry for the same PID is the same process.
            Some(existing) if existing.is_alive() => AttachResult::Same,
            Some(_) => {
                processes.insert(pid, pidfd);
                AttachResult::Replaced
            }
        }
    }

    /// Holds the process behind an authenticated connection.
    ///
    /// # Errors
    ///
    /// The peer has died.
    pub fn attach(&self, peer: &Peer) -> Result<AttachResult, AuthError> {
        if !peer.pidfd().is_alive() {
            return Err(AuthError::Refused("the peer has exited"));
        }
        Ok(self.insert(peer.pid(), Arc::clone(peer.pidfd())))
    }

    /// Holds `pid` only if it is a child of `parent`, which must itself be
    /// held (a `fork` names its child: the claim is checked, not trusted).
    ///
    /// # Errors
    ///
    /// `parent` is not held, or `pid` is not its child.
    pub fn attach_child(&self, pid: i32, parent: i32) -> Result<AttachResult, AuthError> {
        if self.handle(parent).is_err() {
            return Err(AuthError::NotAuthenticated(parent));
        }
        let pidfd = PidFd::open(pid)?;
        // Checked after taking the pidfd: if the process is still alive
        // afterwards, the parent read belongs to the process the pidfd names.
        if procfs::parent(pid) != Some(parent) || !pidfd.is_alive() {
            return Err(AuthError::Refused("not a child of the caller"));
        }
        Ok(self.insert(pid, Arc::new(pidfd)))
    }

    /// Stops holding `pid`.
    pub fn detach(&self, pid: i32) {
        self.processes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&pid);
    }

    /// A handle on `pid`, if it is held and alive.
    ///
    /// # Errors
    ///
    /// The process is not held, or has died.
    pub fn handle(&self, pid: i32) -> Result<ProcessHandle, AuthError> {
        let pidfd = {
            let processes = self
                .processes
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            processes.get(&pid).cloned()
        };
        match pidfd {
            Some(pidfd) if pidfd.is_alive() => Ok(ProcessHandle::new(pidfd)),
            _ => Err(AuthError::NotAuthenticated(pid)),
        }
    }

    /// The real and effective ids of a held process, read from the kernel
    /// (claims from the client are never used).
    ///
    /// # Errors
    ///
    /// The process is not held, or its ids cannot be read.
    pub fn ids(&self, pid: i32) -> Result<Ids, AuthError> {
        let handle = self.handle(pid)?;
        let ids = procfs::ids(pid).ok_or(AuthError::Refused("cannot read the process's ids"))?;
        if !handle.is_alive() {
            return Err(AuthError::NotAuthenticated(pid));
        }
        Ok(ids)
    }
}
