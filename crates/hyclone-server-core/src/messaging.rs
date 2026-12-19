//! The kernel messaging service (R2f, `server_messaging.cpp`):
//! `register_messaging_service` and `unregister_messaging_service`, and the
//! delivery of notifications into the messaging areas.
//!
//! The registrar registers itself with two semaphores of its own: a lock
//! semaphore (for the areas' benaphores) and a counter semaphore (released
//! when a command lands in an empty area). The server gives it the id of
//! the first messaging area, a cloneable area of the kernel team backed by
//! a file in the shared-memory directory, which the registrar clones. The
//! server writes commands with `hyclone_kernel::Ring`; the registrar takes
//! them out and sends each message to its targets' ports. That is how
//! every notification reaches its listener, as on the system: system
//! notifications (`notify`), node monitoring (`node_monitor`).
//!
//! # Delivery, and why it never stalls a call
//!
//! A notifier (a servercall announcing something, or the inotify thread)
//! pushes the message and its targets onto the service's queue
//! ([`hyclone_kernel::Deliveries`], bounded per target and in total) and
//! goes on: pushing never waits. One delivery thread per registered
//! service takes messages out and writes them into the areas. Only that
//! thread ever waits for the registrar (on its lock semaphore, when the
//! registrar holds an area's benaphore), and it holds no server lock while
//! it does. A registrar that stops reading loses notifications (the queue
//! and the area pool are bounded); it never stalls the server.
//!
//! # Locks
//!
//! `Messaging::state`, a leaf: never held while another lock is taken,
//! except under the teams lock when a team is removed (teams → messaging,
//! then teams → areas for the areas it took out, never together). The
//! queue's own lock is a leaf below everything. The delivery thread holds
//! none of the server's locks; it touches only the mapped areas, the two
//! semaphores and the queue.
//!
//! # Ownership
//!
//! The service belongs to the registering team. When that team goes
//! (`Server::remove_team_locked`), or unregisters, the queue is closed (the
//! delivery thread ends) and the areas and their files go.
//!
//! # Where this differs from the C++ server
//!
//! Each is deliberate and listed in ARCHITECTURE.md §23:
//!
//! - Delivery is asynchronous, through the bounded queue and one thread:
//!   the C++ server writes into the areas in the notifying call, holding
//!   the service's lock, and waits there for the registrar's benaphore.
//! - The areas come from a pool of [`POOL`] areas made at registration;
//!   the C++ server makes new ones without bound.
//! - A registration made while the registering team is being removed
//!   fails and leaves nothing behind.

use std::{
    os::fd::AsFd,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread::Builder,
    time::Duration,
};

use hyclone_kernel::{
    AREA_SIZE, AreaMemory, Deliveries, Delivery, Ring, SEND_MESSAGE, Semaphore, Status, TeamId,
    Timeout, Workers, send_message_data,
};

use crate::{
    area::{self, Released},
    guest,
    server::Server,
    sys::SharedMapping,
};

/// How many messaging areas a service has: 64 KiB of commands waiting for
/// the registrar.
pub(crate) const POOL: usize = 4;

/// The most targets one command names (`MAX_MESSAGING_TARGET_COUNT`).
const TARGETS_PER_COMMAND: usize = 16;

/// How long the delivery thread waits for the registrar's benaphore at a
/// time, before it looks whether the service is still there.
const LOCK_WAIT: Duration = Duration::from_millis(250);

/// A registered service.
#[derive(Debug)]
struct Service {
    /// The registering team (the registrar).
    team: i32,
    /// What waits for the delivery thread.
    queue: Arc<Deliveries>,
    /// The areas of the pool.
    areas: Vec<i32>,
}

/// The messaging service: at most one registered at a time.
#[derive(Debug, Default)]
pub(crate) struct Messaging {
    state: Mutex<Option<Service>>,
}

impl Messaging {
    fn lock(&self) -> MutexGuard<'_, Option<Service>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues `message` for `targets` (port and token each), if a service
    /// is registered; dropped otherwise, as the C++ `SendMessage` fails
    /// with `B_NO_INIT`. Never waits.
    pub(crate) fn send(&self, message: &[u8], targets: &[(i32, i32)]) {
        if targets.is_empty() {
            return;
        }
        let queue = self.lock().as_ref().map(|s| Arc::clone(&s.queue));
        if let Some(queue) = queue {
            queue.push(message.to_vec(), targets);
        }
    }

    /// Whether a service is registered.
    pub(crate) fn is_registered(&self) -> bool {
        self.lock().is_some()
    }

    /// The service's queue, if one is registered (for tests).
    #[cfg(test)]
    pub(crate) fn queue(&self) -> Option<Arc<Deliveries>> {
        self.lock().as_ref().map(|s| Arc::clone(&s.queue))
    }
}

impl Server {
    /// Called under the teams lock when team `pid` goes: if it is the
    /// messaging service, the service ends; its areas are taken out and
    /// their files returned, to be removed once the locks are released.
    pub(crate) fn end_messaging_locked(&self, pid: i32) -> Option<Released> {
        let service = {
            let mut state = self.notify.messaging.lock();
            if state.as_ref().is_some_and(|s| s.team == pid) {
                state.take()
            } else {
                None
            }
        }?;
        service.queue.close();
        Some(area::take_kernel_areas(self, &service.areas))
    }
}

/// An area as the ring and the delivery thread see it: the mapping, and
/// what its benaphore waits on.
#[derive(Debug)]
struct MappedArea {
    mapping: SharedMapping,
    /// The sealed memory file behind the mapping, kept open while the area
    /// exists: the area's name in `shm/` is a link to this descriptor.
    _file: std::fs::File,
    lock: Arc<Semaphore>,
    /// The service's queue: a wait for the benaphore ends once it is
    /// closed.
    queue: Arc<Deliveries>,
    /// The delivery thread's own worker slot, for the semaphore's wait.
    workers: Workers,
    /// How long one wait for the benaphore lasts.
    wait: Duration,
}

impl AreaMemory for MappedArea {
    fn load(&self, offset: usize) -> i32 {
        self.mapping.load(offset)
    }

    fn store(&mut self, offset: usize, value: i32) {
        self.mapping.store(offset, value);
    }

    fn copy_in(&mut self, offset: usize, bytes: &[u8]) {
        self.mapping.copy_in(offset, bytes);
    }

    /// The benaphore: the counter's old value 0 means it is ours;
    /// otherwise the registrar holds it and releases the lock semaphore
    /// when it lets go. Waits in steps, ending when the service goes.
    fn lock(&mut self) -> bool {
        match self.mapping.fetch_add(hyclone_kernel::LOCK_COUNTER, 1) {
            Some(0) => return true,
            Some(_) => {}
            None => return false,
        }
        loop {
            if self.queue.is_closed() {
                return false;
            }
            let timeout = Timeout::After(self.wait);
            match self
                .workers
                .run(|| self.lock.acquire(1, timeout, &self.workers))
            {
                Ok(()) => return true,
                Err(status) if status == Status::TIMED_OUT => {}
                Err(_) => return false,
            }
        }
    }

    fn unlock(&mut self) {
        let held = self
            .mapping
            .fetch_add(hyclone_kernel::LOCK_COUNTER, -1)
            .unwrap_or(0);
        if held > 1 {
            let _ = self.lock.release(1);
        }
    }
}

/// The delivery thread's loop: takes messages off the queue and writes
/// them into the ring, until the queue is closed.
fn deliver(queue: &Deliveries, mut ring: Ring<MappedArea>, counter: &Semaphore) {
    while let Some(Delivery { message, targets }) = queue.pop() {
        for chunk in targets.chunks(TARGETS_PER_COMMAND) {
            let Some(data) = send_message_data(&message, chunk) else {
                continue;
            };
            // A message that does not fit, or finds no room, is lost.
            if let Ok(true) = ring.send(SEND_MESSAGE, &data) {
                let _ = counter.release(1);
            }
        }
    }
}

/// `register_messaging_service(lock_sem, counter_sem)`: the caller becomes
/// the messaging service. Returns the first area's id.
pub(crate) fn register(server: &Server, pid: i32, lock: i32, counter: i32) -> Result<i64, Status> {
    let (lock, counter) = {
        let objects = server.objects();
        (objects.semaphore(lock), objects.semaphore(counter))
    };
    let (Some(lock), Some(counter)) = (lock, counter) else {
        return Err(Status::BAD_SEM_ID);
    };
    // Both semaphores must be the caller's (`RegisterService`).
    if lock.owner() != pid || counter.owner() != pid {
        return Err(Status::BAD_VALUE);
    }
    if server.notify.messaging.is_registered() {
        return Err(Status::BAD_VALUE);
    }
    let queue = Arc::new(Deliveries::new());
    let mut ids = Vec::new();
    let mut pool = Vec::new();
    for _ in 0..POOL {
        let made =
            area::create_kernel_area(server, b"messaging", AREA_SIZE).and_then(|(id, file)| {
                ids.push(id);
                SharedMapping::map(file.as_fd(), AREA_SIZE)
                    .map(|mapping| (id, mapping, file))
                    .map_err(|_| Status::NO_MEMORY)
            });
        match made {
            Ok((id, mapping, file)) => pool.push((
                id,
                MappedArea {
                    mapping,
                    _file: file,
                    lock: Arc::clone(&lock),
                    queue: Arc::clone(&queue),
                    workers: Workers::new(1),
                    wait: guest::limit_duration(server, LOCK_WAIT),
                },
            )),
            Err(status) => {
                area::delete_kernel_areas(server, &ids);
                return Err(status);
            }
        }
    }
    let Some(ring) = Ring::new(pool) else {
        area::delete_kernel_areas(server, &ids);
        return Err(Status::NO_MEMORY);
    };
    let first = ring.first_id();
    // Installed under the teams lock, so a team being removed either is
    // gone already or ends this service with it.
    let installed = {
        let teams = server.teams();
        let mut state = server.notify.messaging.lock();
        if teams.team(TeamId(pid)).is_none() || state.is_some() {
            false
        } else {
            *state = Some(Service {
                team: pid,
                queue: Arc::clone(&queue),
                areas: ids.clone(),
            });
            true
        }
    };
    if !installed {
        drop(ring);
        area::delete_kernel_areas(server, &ids);
        return Err(Status::BAD_VALUE);
    }
    let thread_queue = Arc::clone(&queue);
    let spawned = Builder::new()
        .name("messaging".into())
        .spawn(move || deliver(&thread_queue, ring, &counter));
    if spawned.is_err() {
        if let Some(files) = server.end_messaging_locked(pid) {
            drop(files);
        }
        return Err(Status::NO_MEMORY);
    }
    Ok(i64::from(first))
}

/// `unregister_messaging_service`: the caller stops being the messaging
/// service. `B_BAD_VALUE` if it is not the one registered.
pub(crate) fn unregister(server: &Server, pid: i32) -> Result<(), Status> {
    let files = server.end_messaging_locked(pid).ok_or(Status::BAD_VALUE)?;
    drop(files);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        os::fd::{AsFd, OwnedFd},
        sync::Arc,
        time::{Duration, Instant},
    };

    use hyclone_kernel::{GuestIds, Semaphore, TeamId, ThreadId};

    use super::{POOL, register, unregister};
    use crate::{server::Server, sys::SharedMapping};

    /// A server with a shared-memory directory and team `pid`, and the
    /// directory.
    fn server(pid: i32) -> (Server, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("hcmsg-{}-{pid}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fd = OwnedFd::from(std::fs::File::open(&dir).unwrap());
        let server = Server::new(1).with_shared_memory(fd, &dir);
        {
            let mut teams = server.teams();
            teams.add_team(TeamId(pid), GuestIds::default());
            teams.add_thread(TeamId(pid), ThreadId(pid));
        }
        (server, dir)
    }

    fn semaphore(server: &Server, pid: i32, count: i32) -> i32 {
        let sem = Arc::new(Semaphore::new(pid, count, "s").unwrap());
        server.objects().add_semaphore(sem).unwrap()
    }

    /// The registrar's side of an area, mapped from its file.
    fn map(dir: &std::path::Path, id: i64) -> SharedMapping {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.join(id.to_string()))
            .unwrap();
        SharedMapping::map(file.as_fd(), hyclone_kernel::AREA_SIZE).unwrap()
    }

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_message_lands_in_the_first_area_and_wakes_the_registrar() {
        let (server, dir) = server(40);
        let lock = semaphore(&server, 40, 0);
        let counter = semaphore(&server, 40, 0);
        let first = register(&server, 40, lock, counter).unwrap();
        assert_eq!(server.areas().len(), POOL);
        // A second registration is refused.
        assert_eq!(
            register(&server, 40, lock, counter),
            Err(hyclone_kernel::Status::BAD_VALUE)
        );
        let area = map(&dir, first);
        assert_eq!(area.load(0), 0, "unlocked");
        assert_eq!(area.load(8), i32::try_from(first).unwrap());
        assert_eq!(area.load(12), -1);
        server.notify.messaging.send(b"hello", &[(7, 9)]);
        wait_for("the command", || area.load(16) == 1);
        // The command: next, code, size, then the send-message data.
        assert_eq!(area.load(28 + 4), 0);
        assert_eq!(area.load(28 + 8), 12 + 8 + 8 + 5);
        assert_eq!(area.load(28 + 12), 5);
        assert_eq!(area.load(28 + 16), 1);
        assert_eq!(area.load(28 + 20), 7);
        assert_eq!(area.load(28 + 24), 9);
        let counter_sem = server.objects().semaphore(counter).unwrap();
        wait_for("the counter", || counter_sem.count() == 1);
        assert_eq!(
            unregister(&server, 41),
            Err(hyclone_kernel::Status::BAD_VALUE)
        );
        assert_eq!(unregister(&server, 40), Ok(()));
        assert!(server.areas().is_empty());
        assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A guest that opens a messaging area by its path cannot change its
    /// size: shrinking it used to make the server's next access fault
    /// (HARDENING.md R2f). Deliveries go on afterwards.
    #[test]
    fn a_guest_cannot_shrink_a_messaging_area() {
        let (server, dir) = server(44);
        let lock = semaphore(&server, 44, 0);
        let counter = semaphore(&server, 44, 0);
        let first = register(&server, 44, lock, counter).unwrap();
        let path = dir.join(first.to_string());
        // The name in shm/ leads to the server's own descriptor.
        let target = std::fs::read_link(&path).unwrap();
        assert!(
            target.starts_with(format!("/proc/{}/fd/", std::process::id())),
            "{target:?}"
        );
        let opened = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        for size in [0, 4, u64::try_from(hyclone_kernel::AREA_SIZE).unwrap() * 2] {
            let refused = opened.set_len(size).unwrap_err();
            assert_eq!(refused.raw_os_error(), Some(libc::EPERM), "set_len({size})");
        }
        // Still the area's size, and still delivered into.
        assert_eq!(
            opened.metadata().unwrap().len(),
            u64::try_from(hyclone_kernel::AREA_SIZE).unwrap()
        );
        let area = map(&dir, first);
        server.notify.messaging.send(b"after", &[(1, 2)]);
        wait_for("the command", || area.load(16) == 1);
        assert_eq!(unregister(&server, 44), Ok(()));
        assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_delivery_thread_waits_for_the_registrars_benaphore() {
        let (server, dir) = server(42);
        let lock = semaphore(&server, 42, 0);
        let counter = semaphore(&server, 42, 0);
        let first = register(&server, 42, lock, counter).unwrap();
        let area = map(&dir, first);
        // The registrar holds the benaphore.
        assert_eq!(area.fetch_add(0, 1), Some(0));
        server.notify.messaging.send(b"x", &[(1, 1)]);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(area.load(16), 0, "nothing written while it is held");
        // Meanwhile notifications are only queued: nothing waits.
        server.notify.messaging.send(b"y", &[(1, 1)]);
        // The registrar lets go: it sees a waiter and releases the lock.
        if area.fetch_add(0, -1).unwrap() > 1 {
            server
                .objects()
                .semaphore(lock)
                .unwrap()
                .release(1)
                .unwrap();
        }
        wait_for("both commands", || area.load(16) == 2);
        unregister(&server, 42).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_semaphores_must_be_the_callers() {
        let (server, dir) = server(43);
        let theirs = semaphore(&server, 44, 0);
        let ours = semaphore(&server, 43, 0);
        assert_eq!(
            register(&server, 43, theirs, ours),
            Err(hyclone_kernel::Status::BAD_VALUE)
        );
        assert_eq!(
            register(&server, 43, ours, 9999),
            Err(hyclone_kernel::Status::BAD_SEM_ID)
        );
        // Without a shared-memory directory: no memory.
        let bare = Server::new(1);
        bare.teams().add_team(TeamId(43), GuestIds::default());
        let sem = semaphore(&bare, 43, 0);
        assert_eq!(
            register(&bare, 43, sem, sem),
            Err(hyclone_kernel::Status::NO_MEMORY)
        );
        assert!(server.areas().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_service_ends_with_its_team() {
        let (server, dir) = server(45);
        let lock = semaphore(&server, 45, 0);
        let counter = semaphore(&server, 45, 0);
        register(&server, 45, lock, counter).unwrap();
        let queue = server.notify.messaging.queue().unwrap();
        let orphans = server.remove_team_locked(&mut server.teams(), 45);
        drop(orphans);
        assert!(queue.is_closed());
        assert!(!server.notify.messaging.is_registered());
        assert!(server.areas().is_empty());
        assert!(std::fs::read_dir(&dir).unwrap().next().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
