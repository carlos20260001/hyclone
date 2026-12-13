//! Entry refs: the paths the VFS has seen behind `(device, inode)` pairs
//! (the C++ `VfsService::_entryRefs`). Guests name a node by device and
//! inode (an `entry_ref`), and the server answers with the path it last
//! saw for it.
//!
//! The C++ map grows without bound ("TODO: Limit the total number of
//! entryRefs stored"); every directory a guest lists adds to it. This one
//! holds at most [`MAX_REF_BYTES`] of paths and forgets the oldest first.
//! A forgotten ref is `B_ENTRY_NOT_FOUND`, as one never seen.

use std::collections::{HashMap, VecDeque};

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
    order: VecDeque<RefKey>,
    bytes: usize,
}

impl EntryRefs {
    /// Records `path` for `key`, replacing what was there.
    pub(crate) fn insert(&mut self, key: RefKey, path: VfsPath) {
        let size = path.as_bytes().len();
        match self.paths.insert(key, path) {
            Some(old) => {
                self.bytes = self.bytes.saturating_sub(old.as_bytes().len());
            }
            None => self.order.push_back(key),
        }
        self.bytes = self.bytes.saturating_add(size);
        while self.bytes > MAX_REF_BYTES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(old) = self.paths.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(old.as_bytes().len());
            }
        }
    }

    /// The path recorded for `key`.
    pub(crate) fn get(&self, key: RefKey) -> Option<&VfsPath> {
        self.paths.get(&key)
    }

    /// Forgets every ref of the device `dev`.
    pub(crate) fn remove_device(&mut self, dev: i32) {
        let dev = ref_key(dev, 0).0;
        self.paths.retain(|key, _| key.0 != dev);
        self.order.retain(|key| key.0 != dev);
        self.bytes = self.paths.values().map(|p| p.as_bytes().len()).sum();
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
        let count = MAX_REF_BYTES / 4001 + 10;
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
    }
}
