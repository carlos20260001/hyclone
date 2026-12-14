//! The merged tree (the C++ `HpkgVfs::Entry`).
//!
//! The C++ entries are shared pointers with weak parent pointers; here a
//! node owns its children, and what the C++ code propagated up through the
//! parents (a node no longer on disk makes its ancestors not on disk
//! either, `UnsetUpdateFlag`) is returned up the recursion instead: each
//! operation that can take a node off disk returns whether it did, and the
//! caller then takes itself off disk.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use hpkg::Raw;

/// A package, by the name of its file (`bash-5.3-1-x86_64.hpkg`). The empty
/// name is the server's own nodes (the C++ "manually created" entries).
pub type PackageId = Arc<[u8]>;

/// Owner, group and other write permission.
const WRITE_BITS: u32 = 0o222;
/// Owner write permission (`PermissionsWritable`).
const OWNER_WRITE: u32 = 0o200;

/// A time, in seconds and nanoseconds since the epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Time {
    /// Seconds since the epoch.
    pub seconds: i64,
    /// Nanoseconds, below 1 000 000 000.
    pub nanos: u32,
}

impl Time {
    /// A package's time (seconds and nanoseconds as stored), if it is one a
    /// file can have: seconds that fit an `i64`, nanoseconds below one
    /// second.
    #[must_use]
    pub fn from_package((seconds, nanos): (u64, u64)) -> Option<Self> {
        let seconds = i64::try_from(seconds).ok()?;
        let nanos = u32::try_from(nanos).ok().filter(|n| *n < 1_000_000_000)?;
        Some(Self { seconds, nanos })
    }
}

/// Where a file's contents come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Contents {
    /// No data: an empty file.
    Empty,
    /// The package's data for the file.
    Raw(Raw),
    /// The package file itself (its copy in `.hpkgvfsPackages`).
    PackageFile,
}

/// An extended attribute of a node, as the package stores it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attribute {
    /// Its name.
    pub name: Vec<u8>,
    /// Its type code.
    pub kind: u32,
    /// Its data, if any.
    pub data: Option<Raw>,
}

/// What a node is.
#[derive(Debug)]
pub enum Kind {
    /// A regular file and where its contents are.
    File(Contents),
    /// A directory.
    Directory(Directory),
    /// A symbolic link and its target (kept as data, never followed).
    Symlink(Vec<u8>),
}

/// A directory's children and its pending changes.
#[derive(Debug, Default)]
pub struct Directory {
    /// For each name, its candidates: the first is the active one.
    pub(crate) children: BTreeMap<Vec<u8>, Vec<Node>>,
    /// Names whose active candidate changed or went (`_updatedChildren`):
    /// what is on disk there is removed before writing.
    pub(crate) changed: BTreeSet<Vec<u8>>,
    /// Removed nodes (`_deletedChildren`): their directories are visited to
    /// remove what they held.
    pub(crate) deleted: Vec<Node>,
}

impl Directory {
    /// Adds `child` (the C++ `AddChild`): a directory merges into a
    /// directory of the same name; anything else becomes a candidate,
    /// placed by precedence. A second node of the same package under one
    /// name is dropped. Returns whether a node already here was taken off
    /// disk.
    pub(crate) fn add_child(&mut self, mut child: Node, parent_shine_through: bool) -> bool {
        child.shine_through |= parent_shine_through;
        let candidates = self.children.entry(child.name.clone()).or_default();
        if child.is_directory() {
            if let Some(existing) = candidates.iter_mut().find(|c| c.is_directory()) {
                return existing.merge(child);
            }
            candidates.push(child);
            return false;
        }
        if candidates.iter().any(|c| c.origin == child.origin) {
            // The C++ code throws "Child already exists.".
            return false;
        }
        let at = candidates
            .iter()
            .position(|c| !c.has_precedence_over(&child))
            .unwrap_or(candidates.len());
        if at == 0
            && !child.on_disk
            && let Some(displaced) = candidates.first_mut()
        {
            // A new active candidate: what is on disk is the old one's,
            // which is no longer there once the new one is written.
            self.changed.insert(child.name.clone());
            displaced.on_disk = false;
        }
        candidates.insert(at, child);
        false
    }

    /// The active node named `name`.
    #[must_use]
    pub fn child(&self, name: &[u8]) -> Option<&Node> {
        self.children.get(name).and_then(|c| c.first())
    }

    /// Every candidate named `name`, the active one first.
    #[must_use]
    pub fn candidates(&self, name: &[u8]) -> &[Node] {
        self.children.get(name).map_or(&[], Vec::as_slice)
    }

    /// The names of the active children, in order.
    pub fn names(&self) -> impl Iterator<Item = &[u8]> {
        self.children.keys().map(Vec::as_slice)
    }
}

/// A file, directory or link of the tree.
#[derive(Debug)]
pub struct Node {
    pub(crate) name: Vec<u8>,
    pub(crate) kind: Kind,
    /// Permissions as the package gives them (written masked to 07777).
    pub(crate) mode: u32,
    pub(crate) shine_through: bool,
    pub(crate) accessed: Option<Time>,
    pub(crate) modified: Option<Time>,
    pub(crate) attributes: Vec<Attribute>,
    /// The package whose data this node carries.
    pub(crate) origin: PackageId,
    /// The packages that own the node, and whether each made it writable.
    pub(crate) owners: BTreeMap<PackageId, bool>,
    /// How many owners made it writable.
    pub(crate) writable_owners: usize,
    /// Whether the node is on disk as it is here (the C++ `_updated`).
    pub(crate) on_disk: bool,
}

impl Node {
    /// A node of `owner`, not on disk.
    pub(crate) fn new(name: Vec<u8>, kind: Kind, mode: u32, owner: PackageId) -> Self {
        let writable = mode & OWNER_WRITE != 0;
        let mut owners = BTreeMap::new();
        owners.insert(Arc::clone(&owner), writable);
        Self {
            name,
            kind,
            mode,
            shine_through: false,
            accessed: None,
            modified: None,
            attributes: Vec::new(),
            origin: owner,
            owners,
            writable_owners: usize::from(writable),
            on_disk: false,
        }
    }

    /// The node's name in its directory.
    #[must_use]
    pub fn name(&self) -> &[u8] {
        &self.name
    }

    /// What it is.
    #[must_use]
    pub fn kind(&self) -> &Kind {
        &self.kind
    }

    /// Its permissions as given.
    #[must_use]
    pub fn mode(&self) -> u32 {
        self.mode
    }

    /// Its modification time, if it has one.
    #[must_use]
    pub fn modified(&self) -> Option<Time> {
        self.modified
    }

    /// Whether it is on disk as it is here.
    #[must_use]
    pub fn is_on_disk(&self) -> bool {
        self.on_disk
    }

    /// Whether it is shine-through (its writable files survive changes).
    #[must_use]
    pub fn is_shine_through(&self) -> bool {
        self.shine_through
    }

    /// The packages that own it.
    pub fn owners(&self) -> impl Iterator<Item = &[u8]> {
        self.owners.keys().map(|k| &**k)
    }

    /// Whether it is a directory.
    #[must_use]
    pub fn is_directory(&self) -> bool {
        matches!(self.kind, Kind::Directory(_))
    }

    /// Its children, if it is a directory.
    #[must_use]
    pub fn directory(&self) -> Option<&Directory> {
        match &self.kind {
            Kind::Directory(directory) => Some(directory),
            _ => None,
        }
    }

    /// The active node at `path` below this one (each component a name).
    #[must_use]
    pub fn find(&self, path: &[&[u8]]) -> Option<&Node> {
        let Some((first, rest)) = path.split_first() else {
            return Some(self);
        };
        self.directory()?.child(first)?.find(rest)
    }

    /// The C++ `HasPrecedenceOver`: for two directories, more attributes
    /// wins; otherwise, and on a tie, the newer modification time.
    pub(crate) fn has_precedence_over(&self, other: &Node) -> bool {
        if self.is_directory()
            && other.is_directory()
            && self.attributes.len() != other.attributes.len()
        {
            return self.attributes.len() > other.attributes.len();
        }
        self.modified > other.modified
    }

    /// Merges the directory `other` into this one (the C++ `Merge`):
    /// its children are added, its pending changes, owners and permissions
    /// joined. Returns whether this node was taken off disk.
    pub(crate) fn merge(&mut self, other: Node) -> bool {
        let mut unset = false;
        if self.on_disk && !other.on_disk {
            self.on_disk = false;
            unset = true;
        }
        let shine_through = self.shine_through;
        if let (Kind::Directory(mine), Kind::Directory(theirs)) = (&mut self.kind, other.kind) {
            for candidates in theirs.children.into_values() {
                for child in candidates {
                    unset |= mine.add_child(child, shine_through);
                }
            }
            mine.changed.extend(theirs.changed);
            mine.deleted.extend(theirs.deleted);
            for (owner, writable) in other.owners {
                self.owners.entry(owner).or_insert(writable);
            }
            self.mode |= other.mode;
        }
        if unset {
            self.on_disk = false;
        }
        unset
    }

    /// Removes `package` from this node and below (the C++
    /// `RemovePackage`). A node left with no owner is removed from its
    /// directory and remembered there. Returns whether this node was taken
    /// off disk.
    pub(crate) fn remove_package(&mut self, package: &[u8]) -> bool {
        let Some(writable) = self.owners.remove(package) else {
            return false;
        };
        self.on_disk = false;
        if writable {
            self.writable_owners = self.writable_owners.saturating_sub(1);
            if self.writable_owners == 0 {
                self.mode &= !OWNER_WRITE;
            }
        }
        if let Kind::Directory(Directory {
            children,
            changed,
            deleted,
        }) = &mut self.kind
        {
            for (name, candidates) in children.iter_mut() {
                let mut kept = Vec::with_capacity(candidates.len());
                let mut front_went = false;
                for (index, mut child) in std::mem::take(candidates).into_iter().enumerate() {
                    child.remove_package(package);
                    if child.owners.is_empty() {
                        front_went |= index == 0;
                        deleted.push(child);
                    } else {
                        kept.push(child);
                    }
                }
                if kept.is_empty() || front_went {
                    changed.insert(name.clone());
                }
                *candidates = kept;
            }
            children.retain(|_, candidates| !candidates.is_empty());
        }
        true
    }

    /// Gives the node at `path` below this one write permission for
    /// everyone (a global writable file or directory). `.` and empty
    /// components are skipped; a missing node or `..` finds nothing.
    /// Returns whether it was found. (The C++ `AddPermissions` also takes
    /// the node off disk, so an installed package's writable files were
    /// written again at every start, empty if the user had removed them.)
    pub(crate) fn add_write_permission(&mut self, path: &[&[u8]]) -> bool {
        let mut rest = path;
        while let Some((first, tail)) = rest.split_first() {
            if first.is_empty() || *first == b"." {
                rest = tail;
            } else {
                break;
            }
        }
        let Some((first, tail)) = rest.split_first() else {
            self.mode |= WRITE_BITS;
            return true;
        };
        if *first == b".." {
            return false;
        }
        let Kind::Directory(directory) = &mut self.kind else {
            return false;
        };
        directory
            .children
            .get_mut(*first)
            .and_then(|c| c.first_mut())
            .is_some_and(|child| child.add_write_permission(tail))
    }
}

/// A packagefs volume's merged tree.
#[derive(Debug)]
pub struct Tree {
    pub(crate) root: Node,
}

impl Tree {
    /// The volume's own directories, with no package (the C++
    /// `CreatePackageFsRootEntry`).
    #[must_use]
    pub fn new() -> Self {
        // owner_all | group read, exec | others exec.
        const WRITABLE_DIRECTORY: u32 = 0o751;
        let server: PackageId = Arc::from(&b""[..]);
        let directory = |name: &[u8], mode: u32, shine_through: bool| {
            let mut node = Node::new(
                name.to_vec(),
                Kind::Directory(Directory::default()),
                mode,
                Arc::clone(&server),
            );
            node.shine_through = shine_through;
            node
        };
        let mut root = directory(b"", WRITABLE_DIRECTORY & !OWNER_WRITE, false);
        if let Kind::Directory(children) = &mut root.kind {
            for name in [
                &b"non-packaged"[..],
                b"settings",
                b"cache",
                b"packages",
                b"var",
            ] {
                children.add_child(directory(name, WRITABLE_DIRECTORY, true), false);
            }
            children.add_child(
                directory(
                    b".hpkgvfsPackages",
                    WRITABLE_DIRECTORY & !OWNER_WRITE,
                    false,
                ),
                false,
            );
        }
        Self { root }
    }

    /// The volume's root.
    #[must_use]
    pub fn root(&self) -> &Node {
        &self.root
    }

    /// The active node at `path` (each component a name).
    #[must_use]
    pub fn find(&self, path: &[&[u8]]) -> Option<&Node> {
        self.root.find(path)
    }

    /// Adds a package's tree ([`PackageInfo::tree`](crate::PackageInfo::tree)).
    /// Its root merges into the volume's root whatever its name (the C++
    /// `Merge` throws when the names differ, so a home volume, whose root
    /// is `config`, could take no package).
    pub fn merge(&mut self, package: Node) {
        self.root.merge(package);
    }

    /// Removes a package (by its file name) from the tree.
    pub fn remove_package(&mut self, package: &[u8]) {
        if !package.is_empty() {
            self.root.remove_package(package);
        }
    }
}

impl Default for Tree {
    fn default() -> Self {
        Self::new()
    }
}
