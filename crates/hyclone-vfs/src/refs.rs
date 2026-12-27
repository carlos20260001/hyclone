//! Entry refs: the paths the VFS has seen behind `(device, inode)` pairs
//! (the C++ `VfsService::_entryRefs`). Guests name a node by device and
//! inode (an `entry_ref`), and the server answers with the path it last
//! saw for it.
//!
//! The C++ map grows without bound ("TODO: Limit the total number of
//! entryRefs stored"); every directory a guest lists adds to it. This one
//! holds at most [`MAX_REF_BYTES`] of paths (each counted twice: it is
//! also indexed by path, for the node monitor's removed entries) and
//! forgets the oldest first. A forgotten ref is `B_ENTRY_NOT_FOUND`, as one
//! never seen.

use std::collections::{HashMap, HashSet, VecDeque};

use crate::path::VfsPath;

/// The most path bytes the refs hold together.
pub const MAX_REF_BYTES: usize = 64 << 20;

/// A ref's key: device and inode as guests send them.
pub type RefKey = (u64, u64);

/// The key for a VFS device and inode (sign-extended, as the C++
/// `EntryRef(stat.st_dev, stat.st_ino)` converts them).
#[must_use]
pub fn ref_key(dev: i32, ino: i64) -> RefKey {
    (i64::from(dev).cast_unsigned(), ino.cast_unsigned())
}

/// The entry refs, oldest first.
#[derive(Debug, Default)]
pub(crate) struct EntryRefs {
    paths: HashMap<RefKey, VfsPath>,
    /// The key last recorded for each path (the C++ `SearchEntryRef`).
    keys: HashMap<VfsPath, RefKey>,
    order: VecDeque<RefKey>,
    bytes: usize,
}

impl EntryRefs {
    /// Records `path` for `key`, replacing what was there.
    pub(crate) fn insert(&mut self, key: RefKey, path: VfsPath) {
        let size = path.as_bytes().len().saturating_mul(2);
        match self.paths.insert(key, path.clone()) {
            Some(old) => {
                self.bytes = self.bytes.saturating_sub(old.as_bytes().len() * 2);
                self.unindex(&old, key);
            }
            None => self.order.push_back(key),
        }
        // Another node may have had this path before: the index now names
        // this one (that node's own ref stays, as in the C++ map).
        self.keys.insert(path, key);
        self.bytes = self.bytes.saturating_add(size);
        while self.bytes > MAX_REF_BYTES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(old) = self.paths.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(old.as_bytes().len() * 2);
                self.unindex(&old, oldest);
            }
        }
        self.compact();
    }

    /// Forgets the path index entry of `path` if it is `key`'s.
    fn unindex(&mut self, path: &VfsPath, key: RefKey) {
        if self.keys.get(path) == Some(&key) {
            self.keys.remove(path);
        }
    }

    /// Drops from the eviction order the keys forgotten some other way,
    /// once they are as many as the live ones (so it stays bounded).
    fn compact(&mut self) {
        if self.order.len() <= self.paths.len().saturating_mul(2).saturating_add(1024) {
            return;
        }
        let mut seen = HashSet::new();
        let paths = &self.paths;
        self.order
            .retain(|key| paths.contains_key(key) && seen.insert(*key));
    }

    /// Forgets the ref recorded at `path` and returns its key (the node
    /// that was there: the C++ `SearchEntryRef` then `UnregisterEntryRef`,
    /// for an entry the inotify thread saw removed).
    pub(crate) fn take_path(&mut self, path: &VfsPath) -> Option<RefKey> {
        let key = self.keys.remove(path)?;
        if let Some(old) = self.paths.remove(&key) {
            self.bytes = self.bytes.saturating_sub(old.as_bytes().len() * 2);
        }
        Some(key)
    }

    /// Forgets the ref of `key` (its node is gone); the path's index
    /// goes too if it names this node.
    pub(crate) fn remove(&mut self, key: RefKey) {
        let Some(path) = self.paths.remove(&key) else {
            return;
        };
        self.bytes = self.bytes.saturating_sub(path.as_bytes().len() * 2);
        self.unindex(&path, key);
        // Its place in the eviction order goes with the next compaction.
        self.compact();
    }

    /// The path recorded for `key`.
    pub(crate) fn get(&self, key: RefKey) -> Option<&VfsPath> {
        self.paths.get(&key)
    }

    /// Forgets every ref of the device `dev`.
    pub(crate) fn remove_device(&mut self, dev: i32) {
        let dev = ref_key(dev, 0).0;
        self.paths.retain(|key, _| key.0 != dev);
        self.keys.retain(|_, key| key.0 != dev);
        self.order.retain(|key| key.0 != dev);
        self.bytes = self.paths.values().map(|p| p.as_bytes().len() * 2).sum();
    }
}

#[cfg(test)]
mod tests {
    use super::{EntryRefs, MAX_REF_BYTES, ref_key};
    use crate::path::VfsPath;

    #[test]
    fn the_oldest_refs_go_first_past_the_bound() {
        let mut refs = EntryRefs::default();
        let name = vec![b'n'; 4000];
        let path = VfsPath::parse(&name).unwrap();
        let count = MAX_REF_BYTES / 8002 + 10;
        for ino in 0..count {
            refs.insert(ref_key(1, i64::try_from(ino).unwrap()), path.clone());
        }
        assert!(refs.bytes <= MAX_REF_BYTES);
        assert!(refs.get(ref_key(1, 0)).is_none());
        let last = i64::try_from(count - 1).unwrap();
        assert!(refs.get(ref_key(1, last)).is_some());
        refs.remove_device(1);
        assert!(refs.get(ref_key(1, last)).is_none());
        assert_eq!(refs.bytes, 0);
        assert!(refs.keys.is_empty());
    }

    #[test]
    fn a_path_finds_its_last_node_once() {
        let mut refs = EntryRefs::default();
        let a = VfsPath::parse(b"/boot/a").unwrap();
        let b = VfsPath::parse(b"/boot/b").unwrap();
        refs.insert(ref_key(3, 10), a.clone());
        refs.insert(ref_key(3, 11), b.clone());
        // Node 12 now has a's path: the index names it.
        refs.insert(ref_key(3, 12), a.clone());
        assert_eq!(refs.take_path(&a), Some(ref_key(3, 12)));
        assert_eq!(refs.take_path(&a), None);
        assert!(refs.get(ref_key(3, 12)).is_none());
        // Moving node 11 forgets its old path in the index.
        refs.insert(ref_key(3, 11), VfsPath::parse(b"/boot/c").unwrap());
        assert_eq!(refs.take_path(&b), None);
        assert_eq!(
            refs.bytes,
            (b"/boot/a".len() + b"/boot/c".len()) * 2,
            "node 10's ref is kept"
        );
        // Many inserts and takes keep the order bounded.
        for ino in 0..10_000 {
            refs.insert(ref_key(4, ino), a.clone());
            refs.take_path(&a);
        }
        assert!(refs.order.len() <= 2 * refs.paths.len() + 1024 + 1);
    }
}
