//! Node monitoring (R2f, `server_nodemonitor.cpp`,
//! `sys/linux/server_inotify.cpp`): `start_watching`, `stop_watching` and
//! `stop_notifying`, the `B_NODE_MONITOR` messages for entries created and
//! removed (seen by inotify on the host) and for volumes mounted and
//! unmounted (sent by `mount` and `unmount`).
//!
//! # Locks, written before the code
//!
//! The C++ server deadlocked here (G1): `mount` held the VFS lock and took
//! the node monitor's, while `start_watching` held the node monitor's and
//! took the VFS lock. The rule now is that no lock of this module is held
//! while another is taken, except as listed:
//!
//! 1. `NodeMonitor::monitors` (the listeners): a leaf. Taken under the
//!    teams lock when a team goes (its listeners go with it), otherwise
//!    alone. Never held across a VFS call, an inotify call, a wait or a
//!    delivery.
//! 2. `Inotify::table` (the host watches): a leaf. Held across
//!    `inotify_add_watch` and `inotify_rm_watch` (system calls that do not
//!    wait), never across a VFS call or with `monitors`.
//! 3. The VFS's own locks (mounts, entry refs) are below everything and
//!    taken only inside VFS calls, which this module makes with none of
//!    its locks held.
//!
//! `start_watching` resolves the node in the VFS first (no lock of ours),
//! then takes the host watch (`table`, released), then records the
//! listener (`monitors`, released). The inotify thread reads events with
//! no lock, copies the watch's directory out of `table` (released), asks
//! the VFS about the entry (no lock of ours), collects the targets under
//! `monitors` (released), and only then pushes the message onto the
//! messaging queue, which never waits. `mount` and `unmount` announce
//! after the VFS call returns. So no cycle is possible: the inotify thread
//! never takes a VFS lock while holding its own, and nothing takes ours
//! while holding the VFS's.
//!
//! # Where this differs from the C++ server
//!
//! Each is deliberate and listed in ARCHITECTURE.md §23:
//!
//! - A team has at most [`MAX_WATCHES`] listeners (the C++ server's
//!   per-context `DEFAULT_NODE_MONITORS`, 4096, checked there only when a
//!   new node is first watched): beyond it `B_NO_MEMORY`.
//! - A listener is its team's: another team naming the same node, port and
//!   token gets its own, and `stop_watching` and `stop_notifying` only
//!   reach the caller's (the C++ listeners are matched by port and token
//!   alone, across teams).
//! - Host watches are counted: two listeners of one node share it, and it
//!   goes with the last. The C++ server added one per listener and removed
//!   the node's watch with the first listener that went.
//! - A node is watched through an `O_PATH` descriptor reached as the VFS
//!   reaches every node (no symlink followed), never by its host path.
//! - inotify events are parsed one after the other; the C++ loop stepped
//!   over two headers per event, so every event after the first in a read
//!   was misread.

use std::{
    collections::HashMap,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    thread::Builder,
};

use hyclone_kernel::{Status, TeamId};
use hyclone_vfs::{Vfs, VfsPath, ref_key};

use crate::{kmessage::KMessage, notify::Notify, server::Server, sys};

/// The most listeners one team may have.
pub(crate) const MAX_WATCHES: usize = 4096;

/// `B_WATCH_NAME`.
const WATCH_NAME: u32 = 0x0001;
/// `B_WATCH_DIRECTORY`.
const WATCH_DIRECTORY: u32 = 0x0008;
/// `B_WATCH_MOUNT`.
const WATCH_MOUNT: u32 = 0x0010;
/// `B_WATCH_VOLUME`.
const WATCH_VOLUME: u32 = 0xF000;

/// `B_NODE_MONITOR`, the code of a node monitor message.
const NODE_MONITOR: u32 = u32::from_be_bytes(*b"NDMN");
/// `B_ENTRY_CREATED`.
const ENTRY_CREATED: i32 = 1;
/// `B_ENTRY_REMOVED`.
const ENTRY_REMOVED: i32 = 2;
/// `B_DEVICE_MOUNTED`.
const DEVICE_MOUNTED: i32 = 6;
/// `B_DEVICE_UNMOUNTED`.
const DEVICE_UNMOUNTED: i32 = 7;

/// What the host watches report: entries created, removed, moved in and
/// out (the C++ server's mask).
const INOTIFY_MASK: u32 =
    libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVED_FROM | libc::IN_MOVED_TO;

/// A watched node (device, node) as guests name it.
type NodeKey = (i32, i64);

/// What a listener watches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    /// A node, or with (-1, -1) the mounts.
    Node(i32, i64),
    /// A volume (`B_WATCH_VOLUME`).
    Volume(i32),
}

/// One listener.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Listener {
    team: i32,
    port: i32,
    token: u32,
    flags: u32,
    /// Whether it holds a host watch of its node.
    native: bool,
}

#[derive(Debug, Default)]
struct Monitors {
    by_key: HashMap<Key, Vec<Listener>>,
    per_team: HashMap<i32, usize>,
}

impl Monitors {
    fn forget_one(&mut self, team: i32) {
        if let Some(count) = self.per_team.get_mut(&team) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.per_team.remove(&team);
            }
        }
    }

    /// Removes the listeners of `key` that `matches`; returns the nodes
    /// whose host watch they held.
    fn remove(&mut self, key: Key, matches: impl Fn(&Listener) -> bool) -> (usize, Vec<NodeKey>) {
        let Some(list) = self.by_key.get_mut(&key) else {
            return (0, Vec::new());
        };
        let mut removed = Vec::new();
        list.retain(|l| {
            let gone = matches(l);
            if gone {
                removed.push(*l);
            }
            !gone
        });
        if list.is_empty() {
            self.by_key.remove(&key);
        }
        let mut natives = Vec::new();
        for listener in &removed {
            self.forget_one(listener.team);
            if listener.native
                && let Key::Node(dev, node) = key
            {
                natives.push((dev, node));
            }
        }
        (removed.len(), natives)
    }

    /// The targets among `key`'s listeners whose flags have `flag`.
    fn add_targets(&self, key: Key, flag: u32, targets: &mut Vec<(i32, i32)>) {
        for listener in self.by_key.get(&key).into_iter().flatten() {
            let target = (listener.port, listener.token.cast_signed());
            if listener.flags & flag != 0 && !targets.contains(&target) {
                targets.push(target);
            }
        }
    }
}

/// One host watch.
#[derive(Debug)]
struct Watch {
    /// Its watch descriptor; `None` once the host dropped it (the node
    /// went: `IN_IGNORED`).
    wd: Option<i32>,
    /// How many listeners hold it.
    refs: usize,
    /// The watched node's VFS path, where its entries are.
    path: VfsPath,
}

#[derive(Debug, Default)]
struct Watches {
    by_key: HashMap<NodeKey, Watch>,
    by_wd: HashMap<i32, Vec<NodeKey>>,
}

/// The inotify instance, its watches, and the descriptor that wakes its
/// thread.
#[derive(Debug)]
struct Inotify {
    fd: OwnedFd,
    wake: OwnedFd,
    table: Mutex<Watches>,
}

impl Inotify {
    fn table(&self) -> MutexGuard<'_, Watches> {
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes a reference to the host watch of `key`, adding it through
    /// `node` if there is none. `false` if the host refused it.
    fn acquire(&self, key: NodeKey, node: BorrowedFd<'_>, path: VfsPath) -> bool {
        let mut table = self.table();
        let alive = table.by_key.get(&key).and_then(|w| w.wd).is_some();
        if !alive {
            let Ok(wd) = sys::inotify_watch(self.fd.as_fd(), node, INOTIFY_MASK) else {
                return false;
            };
            let refs = table.by_key.get(&key).map_or(0, |w| w.refs);
            table.by_key.insert(
                key,
                Watch {
                    wd: Some(wd),
                    refs,
                    path,
                },
            );
            let keys = table.by_wd.entry(wd).or_default();
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        if let Some(watch) = table.by_key.get_mut(&key) {
            watch.refs += 1;
        }
        true
    }

    /// Gives back a reference to the host watch of `key`; the watch goes
    /// with the last (and the host's with the last key on it).
    fn release(&self, key: NodeKey) {
        let mut table = self.table();
        let Some(watch) = table.by_key.get_mut(&key) else {
            return;
        };
        watch.refs = watch.refs.saturating_sub(1);
        if watch.refs > 0 {
            return;
        }
        let wd = watch.wd;
        table.by_key.remove(&key);
        let Some(wd) = wd else { return };
        let empty = table.by_wd.get_mut(&wd).is_some_and(|keys| {
            keys.retain(|k| *k != key);
            keys.is_empty()
        });
        if empty {
            table.by_wd.remove(&wd);
            sys::inotify_unwatch(self.fd.as_fd(), wd);
        }
    }

    /// The nodes watched by `wd`, with their paths.
    fn targets(&self, wd: i32) -> Vec<(NodeKey, VfsPath)> {
        let table = self.table();
        table
            .by_wd
            .get(&wd)
            .into_iter()
            .flatten()
            .filter_map(|key| table.by_key.get(key).map(|w| (*key, w.path.clone())))
            .collect()
    }

    /// The host dropped watch `wd` (its node went).
    fn ignored(&self, wd: i32) {
        let mut table = self.table();
        for key in table.by_wd.remove(&wd).unwrap_or_default() {
            if let Some(watch) = table.by_key.get_mut(&key) {
                watch.wd = None;
            }
        }
    }
}

/// Host watches to give back once the locks are released (see
/// [`NodeMonitor::remove_team_locked`]).
#[derive(Debug, Default)]
pub(crate) struct Unwatch {
    inotify: Option<Arc<Inotify>>,
    nodes: Vec<NodeKey>,
}

impl Drop for Unwatch {
    fn drop(&mut self) {
        if let Some(inotify) = &self.inotify {
            for key in self.nodes.drain(..) {
                inotify.release(key);
            }
        }
    }
}

/// The node monitor: listeners, and the host watches behind them.
#[derive(Debug)]
pub(crate) struct NodeMonitor {
    monitors: Mutex<Monitors>,
    inotify: Mutex<Option<Arc<Inotify>>>,
    notify: Arc<Notify>,
}

impl Drop for NodeMonitor {
    fn drop(&mut self) {
        // The inotify thread holds only a weak reference: it ends when
        // woken and finding the monitor gone.
        let inotify = self
            .inotify
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(inotify) = inotify {
            sys::eventfd_signal(inotify.wake.as_fd());
        }
    }
}

impl NodeMonitor {
    /// A monitor delivering through `notify`.
    pub(crate) fn new(notify: Arc<Notify>) -> Self {
        Self {
            monitors: Mutex::new(Monitors::default()),
            inotify: Mutex::new(None),
            notify,
        }
    }

    fn monitors(&self) -> MutexGuard<'_, Monitors> {
        self.monitors.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn current_inotify(&self) -> Option<Arc<Inotify>> {
        self.inotify
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The inotify instance, made (with its thread) on first use.
    fn inotify(self: &Arc<Self>, vfs: &Arc<Vfs>) -> Option<Arc<Inotify>> {
        let mut slot = self.inotify.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(inotify) = &*slot {
            return Some(Arc::clone(inotify));
        }
        let inotify = Arc::new(Inotify {
            fd: sys::inotify_init().ok()?,
            wake: sys::eventfd().ok()?,
            table: Mutex::new(Watches::default()),
        });
        let (thread_inotify, monitor, vfs) =
            (Arc::clone(&inotify), Arc::downgrade(self), Arc::clone(vfs));
        Builder::new()
            .name("inotify".into())
            .spawn(move || watch_host(&thread_inotify, &monitor, &vfs))
            .ok()?;
        *slot = Some(Arc::clone(&inotify));
        Some(inotify)
    }

    /// Called under the teams lock when team `pid` goes: its listeners go;
    /// the host watches they held are given back when the result drops.
    pub(crate) fn remove_team_locked(&self, pid: i32) -> Unwatch {
        let mut monitors = self.monitors();
        if !monitors.per_team.contains_key(&pid) {
            return Unwatch::default();
        }
        let keys: Vec<Key> = monitors.by_key.keys().copied().collect();
        let mut nodes = Vec::new();
        for key in keys {
            let (_, natives) = monitors.remove(key, |l| l.team == pid);
            nodes.extend(natives);
        }
        Unwatch {
            inotify: self.current_inotify(),
            nodes,
        }
    }

    /// Sends a node monitor `message` to the listeners `collect` finds
    /// (under the monitors' lock, released before sending).
    fn send(&self, message: &KMessage, collect: impl FnOnce(&Monitors, &mut Vec<(i32, i32)>)) {
        let mut targets = Vec::new();
        collect(&self.monitors(), &mut targets);
        if !targets.is_empty() {
            self.notify.messaging.send(message.bytes(), &targets);
        }
    }

    /// `NotifyEntryCreatedOrRemoved`: entry `name` of directory `dir` on
    /// device `dev`, node `node`, was created or removed.
    fn entry_changed(&self, opcode: i32, (dev, dir): NodeKey, name: &[u8], node: i64) {
        let mut message = KMessage::new(NODE_MONITOR);
        message.add_i32(b"opcode", opcode);
        message.add_i32(b"device", dev);
        message.add_i64(b"directory", dir);
        message.add_i64(b"node", node);
        message.add_string(b"name", name);
        self.send(&message, |monitors, targets| {
            monitors.add_targets(Key::Volume(dev), WATCH_NAME, targets);
            if opcode != ENTRY_CREATED {
                monitors.add_targets(Key::Node(dev, node), WATCH_NAME, targets);
            }
            monitors.add_targets(Key::Node(dev, dir), WATCH_DIRECTORY, targets);
        });
    }

    /// `NotifyMount`: device `device` was mounted on directory `dir` of
    /// device `parent`. Called with no lock held.
    pub(crate) fn mounted(&self, device: i32, (parent, dir): NodeKey) {
        let mut message = KMessage::new(NODE_MONITOR);
        message.add_i32(b"opcode", DEVICE_MOUNTED);
        message.add_i32(b"new device", device);
        message.add_i32(b"device", parent);
        message.add_i64(b"directory", dir);
        self.send(&message, |monitors, targets| {
            monitors.add_targets(Key::Node(-1, -1), WATCH_MOUNT, targets);
        });
    }

    /// `NotifyUnmount`: device `device` was unmounted. Called with no lock
    /// held.
    pub(crate) fn unmounted(&self, device: i32) {
        let mut message = KMessage::new(NODE_MONITOR);
        message.add_i32(b"opcode", DEVICE_UNMOUNTED);
        message.add_i32(b"device", device);
        self.send(&message, |monitors, targets| {
            monitors.add_targets(Key::Node(-1, -1), WATCH_MOUNT, targets);
        });
    }

    /// Whether no listener and no host watch is left (for the fuzz
    /// driver's checks).
    #[cfg(any(test, fuzzing))]
    pub(crate) fn is_empty(&self) -> bool {
        let watches = self
            .current_inotify()
            .is_none_or(|inotify| inotify.table().by_key.is_empty());
        let monitors = self.monitors();
        monitors.by_key.is_empty() && monitors.per_team.is_empty() && watches
    }
}

/// `start_watching(device, node, flags, port, token)` (`UpdateUserListener`):
/// sets the flags of the caller's listener for the node (or, with
/// `B_WATCH_VOLUME`, the volume), or adds one.
pub(crate) fn start_watching(
    server: &Server,
    pid: i32,
    (dev, node): NodeKey,
    flags: u32,
    (port, token): (i32, u32),
) -> Result<(), Status> {
    let key = if flags & WATCH_VOLUME != 0 {
        Key::Volume(dev)
    } else {
        Key::Node(dev, node)
    };
    let update = |monitors: &mut Monitors| {
        monitors
            .by_key
            .get_mut(&key)
            .into_iter()
            .flatten()
            .find(|l| l.team == pid && l.port == port && l.token == token)
            .map(|listener| listener.flags = flags)
            .is_some()
    };
    if update(&mut server.nodes.monitors()) {
        return Ok(());
    }
    // A new listener of a node takes a host watch first, with no lock of
    // ours held while the VFS finds the node.
    let native = match (key, server.vfs.as_ref()) {
        (Key::Node(dev, node), Some(vfs)) if node != -1 => watch_node(server, vfs, (dev, node)),
        _ => false,
    };
    let result = {
        // Under the teams lock: a team being removed takes its listeners
        // with it, so none is added after.
        let teams = server.teams();
        let mut monitors = server.nodes.monitors();
        if teams.team(TeamId(pid)).is_none() {
            Err(Status::BAD_VALUE)
        } else if update(&mut monitors) {
            // Added meanwhile by another thread of the team.
            Ok(false)
        } else if monitors.per_team.get(&pid).copied().unwrap_or(0) >= MAX_WATCHES {
            Err(Status::NO_MEMORY)
        } else {
            *monitors.per_team.entry(pid).or_default() += 1;
            monitors.by_key.entry(key).or_default().push(Listener {
                team: pid,
                port,
                token,
                flags,
                native,
            });
            Ok(true)
        }
    };
    if native && result != Ok(true) {
        drop(Unwatch {
            inotify: server.nodes.current_inotify(),
            nodes: vec![(dev, node)],
        });
    }
    result.map(drop)
}

/// Takes a host watch of the node `key` names, if the VFS knows its path.
fn watch_node(server: &Server, vfs: &Arc<Vfs>, (dev, node): NodeKey) -> bool {
    let Some(path) = vfs.entry_ref(ref_key(dev, node)) else {
        return false;
    };
    let Ok(fd) = vfs.open_node(path.clone()) else {
        return false;
    };
    let Some(inotify) = server.nodes.inotify(vfs) else {
        return false;
    };
    inotify.acquire((dev, node), fd.as_fd(), path)
}

/// `stop_watching(device, node, port, token)`: removes the caller's
/// listener of the node, else of the volume `device`.
pub(crate) fn stop_watching(
    server: &Server,
    pid: i32,
    (dev, node): NodeKey,
    (port, token): (i32, u32),
) -> Result<(), Status> {
    let matches = |l: &Listener| l.team == pid && l.port == port && l.token == token;
    let (removed, natives) = {
        let mut monitors = server.nodes.monitors();
        let (removed, natives) = monitors.remove(Key::Node(dev, node), matches);
        if removed > 0 {
            (removed, natives)
        } else {
            monitors.remove(Key::Volume(dev), matches)
        }
    };
    drop(Unwatch {
        inotify: server.nodes.current_inotify(),
        nodes: natives,
    });
    if removed == 0 {
        return Err(Status::BAD_VALUE);
    }
    Ok(())
}

/// `stop_notifying(port, token)`: removes every listener of the caller
/// with that port and token.
pub(crate) fn stop_notifying(
    server: &Server,
    pid: i32,
    (port, token): (i32, u32),
) -> Result<(), Status> {
    let matches = |l: &Listener| l.team == pid && l.port == port && l.token == token;
    let (count, natives) = {
        let mut monitors = server.nodes.monitors();
        let keys: Vec<Key> = monitors.by_key.keys().copied().collect();
        let mut count = 0;
        let mut natives = Vec::new();
        for key in keys {
            let (removed, held) = monitors.remove(key, matches);
            count += removed;
            natives.extend(held);
        }
        (count, natives)
    };
    drop(Unwatch {
        inotify: server.nodes.current_inotify(),
        nodes: natives,
    });
    if count == 0 {
        return Err(Status::from_code(haiku_abi::B_ENTRY_NOT_FOUND));
    }
    Ok(())
}

/// The size of `struct inotify_event` before its name.
const EVENT_HEADER: usize = 16;

/// The inotify events in `bytes`: watch descriptor, mask, name (up to its
/// first NUL). A truncated event ends the list.
fn parse_events(bytes: &[u8]) -> Vec<(i32, u32, &[u8])> {
    let mut events = Vec::new();
    let mut rest = bytes;
    while let Some(header) = rest.get(..EVENT_HEADER) {
        let word = |at: usize| {
            header
                .get(at..at + 4)
                .and_then(|b| b.try_into().ok())
                .map_or(0, u32::from_ne_bytes)
        };
        let (wd, mask, length) = (word(0).cast_signed(), word(4), word(12));
        let Ok(length) = usize::try_from(length) else {
            break;
        };
        let Some(name) = rest.get(EVENT_HEADER..EVENT_HEADER.saturating_add(length)) else {
            break;
        };
        let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        events.push((wd, mask, name.get(..end).unwrap_or_default()));
        rest = rest.get(EVENT_HEADER + length..).unwrap_or_default();
    }
    events
}

/// The inotify thread: reads host events and announces the entries
/// created and removed in watched directories, until the monitor goes.
fn watch_host(inotify: &Inotify, monitor: &Weak<NodeMonitor>, vfs: &Vfs) {
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let (events, woken) = match sys::poll_two(inotify.fd.as_fd(), inotify.wake.as_fd(), -1) {
            Ok(ready) => ready,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        };
        if woken {
            let _ = sys::read_some(inotify.wake.as_fd(), &mut [0u8; 8]);
        }
        if monitor.strong_count() == 0 {
            return;
        }
        if !events {
            continue;
        }
        let length = match sys::read_some(inotify.fd.as_fd(), &mut buffer) {
            Ok(length) => length,
            Err(_) => return,
        };
        for (wd, mask, name) in parse_events(buffer.get(..length).unwrap_or_default()) {
            if mask & libc::IN_IGNORED != 0 {
                inotify.ignored(wd);
                continue;
            }
            let created = mask & (libc::IN_CREATE | libc::IN_MOVED_TO) != 0;
            let removed = mask & (libc::IN_DELETE | libc::IN_MOVED_FROM) != 0;
            if name.is_empty() || !(created || removed) {
                continue;
            }
            for (key, path) in inotify.targets(wd) {
                let Ok(child) = path.join(name) else { continue };
                let node = if created {
                    let Ok(stat) = vfs.read_stat(&VfsPath::root(), child.clone(), false) else {
                        continue;
                    };
                    vfs.register_ref(ref_key(stat.dev, stat.ino), child);
                    stat.ino
                } else {
                    // The node is gone: the path's last known ref says
                    // which it was.
                    let Some((_, ino)) = vfs.take_ref_at(&child) else {
                        continue;
                    };
                    ino.cast_signed()
                };
                let Some(monitor) = monitor.upgrade() else {
                    return;
                };
                let opcode = if created {
                    ENTRY_CREATED
                } else {
                    ENTRY_REMOVED
                };
                monitor.entry_changed(opcode, key, name, node);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{EVENT_HEADER, parse_events};

    fn event(wd: i32, mask: u32, name: &[u8], padded: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&wd.to_ne_bytes());
        bytes.extend_from_slice(&mask.to_ne_bytes());
        bytes.extend_from_slice(&0u32.to_ne_bytes());
        bytes.extend_from_slice(&u32::try_from(padded).unwrap().to_ne_bytes());
        let mut field = name.to_vec();
        field.resize(padded, 0);
        bytes.extend_from_slice(&field);
        bytes
    }

    #[test]
    fn every_event_of_a_read_is_parsed() {
        let mut bytes = event(1, libc::IN_CREATE, b"a", 16);
        bytes.extend(event(2, libc::IN_DELETE, b"longer-name", 16));
        bytes.extend(event(3, libc::IN_IGNORED, b"", 0));
        let events = parse_events(&bytes);
        assert_eq!(
            events,
            [
                (1, libc::IN_CREATE, &b"a"[..]),
                (2, libc::IN_DELETE, &b"longer-name"[..]),
                (3, libc::IN_IGNORED, &b""[..])
            ]
        );
        // A truncated event, or a length past the end, ends the list.
        assert_eq!(parse_events(&bytes[..EVENT_HEADER + 3]).len(), 0);
        let mut hostile = event(4, 0, b"x", 4);
        hostile[12..16].copy_from_slice(&u32::MAX.to_ne_bytes());
        assert!(parse_events(&hostile).is_empty());
    }
}
