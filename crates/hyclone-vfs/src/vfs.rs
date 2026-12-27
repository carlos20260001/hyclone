//! The mount table and path resolution (the C++ `VfsService`).
//!
//! A VFS path belongs to the mount whose mount point is its longest
//! prefix. Resolution ([`Vfs::resolve`]) hands the path to that mount: a
//! bind mount rewrites it to the bound path and resolution goes on; a
//! host tree walks it ([`HostTree::walk`]) and either finds the node, finds
//! nothing, or meets a symlink, whose target becomes the next VFS path. At
//! most [`MAX_LINK_HOPS`] symlinks and bind mounts are crossed; the C++
//! server has no bound, so a symlink or bind cycle hangs or crashes it.
//!
//! # Locks
//!
//! See the crate documentation for the order. The mount table is read
//! only to find a mount (an `Arc` is cloned out); no lock of this module
//! is held while a host file is touched.

use std::{
    collections::{BTreeMap, HashMap},
    ffi::OsStr,
    os::{fd::AsFd, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard},
};

use haiku_abi::{
    B_BAD_VALUE, B_BUSY, B_DEVICE_NOT_FOUND, B_ENTRY_NOT_FOUND, B_FS_HAS_ATTR, B_FS_IS_PERSISTENT,
    B_FS_IS_SHARED, B_LINK_LIMIT, B_NO_MEMORY, B_NOT_A_DIRECTORY,
};
use hyclone_kernel::Status;

use crate::{
    host::{HostTree, Node, Walk},
    packages::PackageVolume,
    path::VfsPath,
    refs::{EntryRefs, RefKey, ref_key},
    stat::{FsInfo, Stat, StatChange},
    sys::{self, status_of},
    users::UserMap,
};

/// The most symlinks and bind mounts one resolution crosses (Linux's
/// `MAXSYMLINKS`); beyond it, `B_LINK_LIMIT`.
pub const MAX_LINK_HOPS: usize = 40;

/// `B_ENTRY_NOT_FOUND`.
pub(crate) const ENTRY_NOT_FOUND: Status = Status::from_code(B_ENTRY_NOT_FOUND);
/// `B_BUSY`.
const BUSY: Status = Status::from_code(B_BUSY);
/// `B_DEVICE_NOT_FOUND`.
const DEVICE_NOT_FOUND: Status = Status::from_code(B_DEVICE_NOT_FOUND);

/// Names a mount hides from guests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hidden {
    /// Nothing.
    Nothing,
    /// rootfs: anything whose first component starts with `.hyclone` (the
    /// C++ check is a string prefix of the host path).
    HycloneFiles,
    /// packagefs: its two state directories themselves (not their
    /// contents, which attribute paths name).
    PackageState,
}

/// The state directory of extracted packages, in a packagefs host root.
pub const INSTALLED_PACKAGES: &[u8] = b".hpkgvfsPackages";
/// The emulated attributes, in a packagefs host root.
pub const ATTRIBUTES: &[u8] = b".hyclone.pkgfsattrs";

impl Hidden {
    fn hides(self, components: &[&[u8]]) -> bool {
        match self {
            Self::Nothing => false,
            Self::HycloneFiles => components
                .first()
                .is_some_and(|first| first.starts_with(b".hyclone")),
            Self::PackageState => {
                matches!(components, [only] if *only == INSTALLED_PACKAGES || *only == ATTRIBUTES)
            }
        }
    }
}

/// What a mount serves.
#[derive(Debug)]
pub(crate) enum Fs {
    /// A host directory tree.
    Host {
        /// The tree.
        tree: HostTree,
        /// What it hides.
        hidden: Hidden,
    },
    /// Another VFS path (`bindfs`).
    Bind {
        /// The path bound here.
        bound: VfsPath,
    },
}

/// A mounted volume.
#[derive(Debug)]
pub struct Mount {
    pub(crate) id: i32,
    pub(crate) point: VfsPath,
    pub(crate) info: FsInfo,
    pub(crate) fs: Fs,
    /// A packagefs volume's own state.
    pub(crate) packages: Option<PackageVolume>,
}

impl Mount {
    /// The device id.
    #[must_use]
    pub fn id(&self) -> i32 {
        self.id
    }

    /// Where it is mounted.
    #[must_use]
    pub fn point(&self) -> &VfsPath {
        &self.point
    }

    /// The descriptor of its host root, if it serves a host tree.
    pub(crate) fn host_root(&self) -> Option<&std::os::fd::OwnedFd> {
        match &self.fs {
            Fs::Host { tree, .. } => Some(tree.root()),
            Fs::Bind { .. } => None,
        }
    }
}

/// The mount table.
#[derive(Debug, Default)]
struct Mounts {
    by_id: BTreeMap<i32, Arc<Mount>>,
    by_point: HashMap<VfsPath, i32>,
    last_id: i32,
}

impl Mounts {
    /// The mount `path` belongs to: the one at its longest mounted prefix.
    fn find(&self, path: &VfsPath) -> Option<Arc<Mount>> {
        let mut candidate = path.clone();
        loop {
            if let Some(id) = self.by_point.get(&candidate) {
                return self.by_id.get(id).cloned();
            }
            if candidate.is_root() {
                return None;
            }
            candidate = candidate.parent();
        }
    }
}

/// A path resolved to a node (or to where one would be).
#[derive(Debug)]
pub(crate) struct Resolution {
    /// The innermost VFS path reached (after symlinks and binds).
    pub path: VfsPath,
    /// The mount that holds it.
    pub mount: Arc<Mount>,
    /// The bind mounts crossed, outermost first.
    pub binds: Vec<Arc<Mount>>,
    /// The host path, for guests.
    pub host: Vec<u8>,
    /// The node, if it exists.
    pub node: Option<Node>,
}

impl Resolution {
    /// The resolved path as seen from outside the bind mounts crossed (the
    /// C++ `RealPath`).
    fn outer_path(&self) -> VfsPath {
        let mut path = self.path.clone();
        for bind in self.binds.iter().rev() {
            if let Fs::Bind { bound } = &bind.fs
                && let Some(rest) = path.strip_prefix(bound)
                && let Ok(outer) = bind.point.join_components(rest)
            {
                path = outer;
            }
        }
        path
    }

    /// The node's information as guests see it.
    fn stat(&self, users: &UserMap) -> Result<Stat, Status> {
        let node = self.node.as_ref().ok_or(ENTRY_NOT_FOUND)?;
        let mut stat = Stat::from_host(&node.stat, self.mount.id, users);
        if let Some(volume) = &self.mount.packages {
            stat.ino = volume.inode(node.stat.st_dev, node.stat.st_ino);
        }
        for bind in self.binds.iter().rev() {
            stat = stat.through_bind(bind.id);
        }
        Ok(stat)
    }
}

/// A host path for a VFS path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPath {
    /// The host path.
    pub path: Vec<u8>,
    /// Whether something is there.
    pub exists: bool,
}

/// Where a new volume was mounted, for the node monitor's
/// `B_DEVICE_MOUNTED` (sent by the caller with no VFS lock held).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MountedOn {
    /// The new device.
    pub device: i32,
    /// The device of the directory mounted on.
    pub parent_device: i32,
    /// The directory mounted on.
    pub parent_directory: i64,
}

/// The guest's file system tree.
#[derive(Debug)]
pub struct Vfs {
    mounts: RwLock<Mounts>,
    refs: Mutex<EntryRefs>,
    users: UserMap,
    ramfs: Option<RamfsDir>,
    /// The server's `libroot.so`, copied over the one packages extract.
    pub(crate) libroot: Option<PathBuf>,
}

/// Where `ramfs` mounts get their directories.
#[derive(Debug)]
struct RamfsDir {
    fd: std::os::fd::OwnedFd,
    path: PathBuf,
}

impl Vfs {
    /// An empty VFS (nothing mounted) mapping host ids with `users`.
    #[must_use]
    pub fn new(users: UserMap) -> Self {
        Self {
            mounts: RwLock::new(Mounts::default()),
            refs: Mutex::new(EntryRefs::default()),
            users,
            ramfs: None,
            libroot: None,
        }
    }

    /// The same VFS, copying the host file `path` over every `libroot.so`
    /// extracted into a packagefs volume's `lib` (the C++
    /// `server_replace_libroot`, whose file is `../lib/libroot.so` from the
    /// server's directory).
    #[must_use]
    pub fn with_libroot(mut self, path: &Path) -> Self {
        self.libroot = Some(path.to_path_buf());
        self
    }

    /// The same VFS, creating `ramfs` volumes as new directories in the
    /// directory `fd`, which is at `path` (the runtime directory's
    /// `ramfs/`, private to the user). Without it, mounting `ramfs` is
    /// `B_DEVICE_NOT_FOUND`, as in the C++ server without a runtime
    /// directory.
    #[must_use]
    pub fn with_ramfs(mut self, fd: std::os::fd::OwnedFd, path: &Path) -> Self {
        self.ramfs = Some(RamfsDir {
            fd,
            path: path.to_path_buf(),
        });
        self
    }

    /// How host ids map to the guest's.
    #[must_use]
    pub fn users(&self) -> &UserMap {
        &self.users
    }

    fn mounts(&self) -> RwLockReadGuard<'_, Mounts> {
        self.mounts.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn mounts_mut(&self) -> RwLockWriteGuard<'_, Mounts> {
        self.mounts.write().unwrap_or_else(PoisonError::into_inner)
    }

    fn refs(&self) -> MutexGuard<'_, EntryRefs> {
        self.refs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The mount with id `dev`.
    pub(crate) fn mount_by_id(&self, dev: i32) -> Option<Arc<Mount>> {
        self.mounts().by_id.get(&dev).cloned()
    }

    /// The mount `path` belongs to (no symlink followed).
    pub(crate) fn mount_of(&self, path: &VfsPath) -> Option<Arc<Mount>> {
        self.mounts().find(path)
    }

    /// Mounts the host directory `host` at `point` (a built-in volume, the
    /// C++ `RegisterDevice`). `info`'s device and root are filled in.
    ///
    /// # Errors
    ///
    /// The host directory cannot be opened, or `point` is taken.
    pub(crate) fn mount_host(
        &self,
        point: VfsPath,
        host: &Path,
        mut info: FsInfo,
        hidden: Hidden,
        fill_sizes: bool,
        packages: Option<PackageVolume>,
    ) -> Result<i32, Status> {
        let tree = HostTree::open(host).map_err(|e| status_of(&e))?;
        if fill_sizes && let Ok(sizes) = sys::fstatfs(tree.root().as_fd()) {
            info.fill_from(&sizes);
        }
        let root = sys::fstat(tree.root().as_fd()).map_err(|e| status_of(&e))?;
        info.root = crate::stat::host_inode(root.st_dev, root.st_ino);
        self.add_mount(point, info, Fs::Host { tree, hidden }, packages)
    }

    /// Mounts the packagefs host tree `tree` at `point`.
    pub(crate) fn mount_tree(
        &self,
        point: VfsPath,
        tree: HostTree,
        mut info: FsInfo,
        packages: Option<PackageVolume>,
    ) -> Result<i32, Status> {
        let root = sys::fstat(tree.root().as_fd()).map_err(|e| status_of(&e))?;
        info.root = crate::stat::host_inode(root.st_dev, root.st_ino);
        let hidden = Hidden::PackageState;
        self.add_mount(point, info, Fs::Host { tree, hidden }, packages)
    }

    /// Adds a mount; its id is the next free one.
    fn add_mount(
        &self,
        point: VfsPath,
        info: FsInfo,
        fs: Fs,
        packages: Option<PackageVolume>,
    ) -> Result<i32, Status> {
        let id = self.reserve_id()?;
        self.insert_mount(id, point, info, fs, packages)
    }

    /// A new device id. Ids count up from 1 and are not reused (the C++
    /// `IdMap` hands out the lowest free one again).
    fn reserve_id(&self) -> Result<i32, Status> {
        let mut mounts = self.mounts_mut();
        let id = mounts
            .last_id
            .checked_add(1)
            .ok_or(Status::from_code(B_NO_MEMORY))?;
        mounts.last_id = id;
        Ok(id)
    }

    /// Adds the mount `id` at `point`.
    fn insert_mount(
        &self,
        id: i32,
        point: VfsPath,
        mut info: FsInfo,
        fs: Fs,
        packages: Option<PackageVolume>,
    ) -> Result<i32, Status> {
        let mut mounts = self.mounts_mut();
        if mounts.by_point.contains_key(&point) {
            // The C++ server replaces the mount point's entry and keeps
            // the old device listed; a second mount there is refused here.
            return Err(BUSY);
        }
        info.dev = id;
        let root_ino = info.root;
        let mount = Arc::new(Mount {
            id,
            point: point.clone(),
            info,
            fs,
            packages,
        });
        mounts.by_id.insert(id, mount);
        mounts.by_point.insert(point.clone(), id);
        drop(mounts);
        self.register_ref(ref_key(id, root_ino), point);
        Ok(id)
    }

    /// Resolves `path` from the caller whose root is `root` (absolute
    /// symlink targets start there), following a symlink at the last
    /// component when `follow`.
    pub(crate) fn resolve(
        &self,
        root: &VfsPath,
        path: VfsPath,
        follow: bool,
    ) -> Result<Resolution, Status> {
        let mut path = path;
        let mut binds = Vec::new();
        for _ in 0..=MAX_LINK_HOPS {
            let mount = self.mount_of(&path).ok_or(ENTRY_NOT_FOUND)?;
            let next = {
                // A mount holds only paths below its point.
                let rest = path.strip_prefix(&mount.point).unwrap_or_default();
                match &mount.fs {
                    Fs::Bind { bound } => bound.join_components(rest.iter().copied())?,
                    Fs::Host { tree, hidden } => {
                        if hidden.hides(&rest) {
                            return Err(ENTRY_NOT_FOUND);
                        }
                        let host = tree.host_path(&rest);
                        match tree.walk(&rest, follow)? {
                            Walk::Found(node) => {
                                return Ok(Resolution {
                                    path,
                                    mount,
                                    binds,
                                    host,
                                    node: Some(node),
                                });
                            }
                            Walk::Missing => {
                                return Ok(Resolution {
                                    path,
                                    mount,
                                    binds,
                                    host,
                                    node: None,
                                });
                            }
                            Walk::Link { at, target } => {
                                link_target(root, &mount.point, &rest, at, &target)?
                            }
                        }
                    }
                }
            };
            if matches!(mount.fs, Fs::Bind { .. }) {
                binds.push(mount);
            }
            path = next;
        }
        Err(Status::from_code(B_LINK_LIMIT))
    }

    /// The host path for `path` (`vchroot_expandat`): where it is, or
    /// would be if it does not exist yet.
    ///
    /// # Errors
    ///
    /// No mount holds it, a component is not a directory, a hidden name,
    /// too many links.
    pub fn host_path(
        &self,
        root: &VfsPath,
        path: VfsPath,
        follow: bool,
    ) -> Result<HostPath, Status> {
        let resolution = self.resolve(root, path, follow)?;
        Ok(HostPath {
            exists: resolution.node.is_some(),
            path: resolution.host,
        })
    }

    /// `path` with every symlink followed, in the VFS (`RealPath`). A
    /// missing tail is kept as named; on any error, `path` itself.
    #[must_use]
    pub fn real_path(&self, root: &VfsPath, path: VfsPath) -> VfsPath {
        match self.resolve(root, path.clone(), true) {
            Ok(resolution) => resolution.outer_path(),
            Err(_) => path,
        }
    }

    /// The VFS path a guest names with `input` (the C++
    /// `Process::ReadDirFd`): relative to `base` (a descriptor's path or
    /// the working directory) unless absolute, where `/` is the caller's
    /// `root`. Symlinks in the directories are followed, and in the last
    /// component when `follow`. A `..` follows the symlinks before it, and
    /// does not go above `root` unless `base` is outside it already (a
    /// descriptor opened before a `chroot`).
    ///
    /// # Errors
    ///
    /// `B_NAME_TOO_LONG` for a path beyond [`MAX_PATH`](crate::MAX_PATH).
    pub fn lookup(
        &self,
        root: &VfsPath,
        base: &VfsPath,
        input: &[u8],
        follow: bool,
    ) -> Result<VfsPath, Status> {
        let input = input
            .iter()
            .position(|&b| b == 0)
            .map_or(input, |end| input.get(..end).unwrap_or_default());
        if input.len() > crate::MAX_PATH {
            return Err(crate::path::NAME_TOO_LONG);
        }
        let (start, floor) = if input.first() == Some(&b'/') {
            (root.clone(), Some(root))
        } else {
            (base.clone(), base.starts_with(root).then_some(root))
        };
        let mut components: Vec<&[u8]> = input
            .split(|&b| b == b'/')
            .filter(|c| !c.is_empty() && *c != b".")
            .collect();
        if components.is_empty() && !follow {
            // The node `base` itself, not followed.
            let Some(name) = start.file_name() else {
                return Ok(start);
            };
            let parent = self.real_path(root, start.parent());
            return parent.join_components([name]);
        }
        let leaf = match components.last() {
            Some(last) if !follow && *last != b".." => components.pop(),
            _ => None,
        };
        let mut current = start;
        let mut real = false;
        for component in components {
            if component == b".." {
                if !real {
                    current = self.real_path(root, current);
                }
                if floor != Some(&current) {
                    current = current.parent();
                }
                real = true;
            } else {
                current = current.join_components([component])?;
                real = false;
            }
        }
        if !real {
            current = self.real_path(root, current);
        }
        match leaf {
            Some(leaf) => current.join_components([leaf]),
            None => Ok(current),
        }
    }

    /// A node's information (`read_stat`).
    ///
    /// # Errors
    ///
    /// As resolution, and `B_ENTRY_NOT_FOUND` if nothing is there.
    pub fn read_stat(&self, root: &VfsPath, path: VfsPath, follow: bool) -> Result<Stat, Status> {
        self.resolve(root, path, follow)?.stat(&self.users)
    }

    /// Changes a node's information (`write_stat`), in the C++ order:
    /// mode, owner, size, times; the first failure ends it.
    ///
    /// # Errors
    ///
    /// As resolution; nothing there; the host's refusal. A symlink's mode
    /// is `ENOTSUP` (Linux has none); the size of anything but a regular
    /// file is `EISDIR` or `EINVAL` (the C++ `truncate` would follow a
    /// symlink).
    pub fn write_stat(
        &self,
        root: &VfsPath,
        path: VfsPath,
        follow: bool,
        change: &StatChange,
    ) -> Result<(), Status> {
        let resolution = self.resolve(root, path, follow)?;
        let node = resolution.node.as_ref().ok_or(ENTRY_NOT_FOUND)?;
        let host_error = |e: std::io::Error| status_of(&e);
        let errno = |code| status_of(&std::io::Error::from_raw_os_error(code));
        if let Some(mode) = change.mode {
            if node.is_symlink() {
                return Err(errno(libc::ENOTSUP));
            }
            sys::chmod_node(node.fd.as_fd(), mode).map_err(host_error)?;
        }
        if change.uid.is_some() || change.gid.is_some() {
            // A guest id with no host id leaves the host's unchanged (-1),
            // as the C++ `server_write_stat`.
            let uid = change
                .uid
                .and_then(|u| self.users.host_uid(u))
                .unwrap_or(u32::MAX);
            let gid = change
                .gid
                .and_then(|g| self.users.host_gid(g))
                .unwrap_or(u32::MAX);
            sys::chown_node(node.fd.as_fd(), uid, gid).map_err(host_error)?;
        }
        if let Some(size) = change.size {
            if node.is_dir() {
                return Err(errno(libc::EISDIR));
            }
            if node.stat.st_mode & libc::S_IFMT != libc::S_IFREG {
                return Err(errno(libc::EINVAL));
            }
            sys::truncate_node(node.fd.as_fd(), size).map_err(host_error)?;
        }
        if change.changes_times() {
            match (&node.parent, node.is_symlink()) {
                (Some((dir, name)), true) => {
                    sys::set_times_at(dir.as_fd(), name, change.atime, change.mtime)
                }
                _ => sys::set_times(node.fd.as_fd(), change.atime, change.mtime),
            }
            .map_err(host_error)?;
        }
        Ok(())
    }

    /// The device and inode of the entry `name` of the directory `dir`, for
    /// a directory listing (`transform_dirent`); the entry is remembered as
    /// an entry ref unless it is `.` or `..`. In a packagefs attribute
    /// directory, only attribute files are listed, under their attribute
    /// names (returned as the third value).
    ///
    /// # Errors
    ///
    /// The entry is hidden, gone, or not an attribute: guests skip it.
    pub fn dirent(
        &self,
        root: &VfsPath,
        dir: &VfsPath,
        name: &[u8],
    ) -> Result<(i32, i64, Option<Vec<u8>>), Status> {
        let path = dir.join(name)?;
        if self.is_attribute_directory(dir) {
            if name.first() != Some(&b'a') || name == b"." || name == b".." {
                return Err(Status::from_code(B_BAD_VALUE));
            }
            let stat = self.read_stat(root, path, false)?;
            let shown = crate::attrs::decode_attribute_file(name);
            return Ok((stat.dev, stat.ino, Some(shown)));
        }
        let stat = self.read_stat(root, path.clone(), false)?;
        if name != b"." && name != b".." {
            self.register_ref(ref_key(stat.dev, stat.ino), path);
        }
        Ok((stat.dev, stat.ino, None))
    }

    /// Remembers `path` for an entry ref.
    pub fn register_ref(&self, key: RefKey, path: VfsPath) {
        self.refs().insert(key, path);
    }

    /// Forgets the entry ref last recorded at `path` and returns it (the
    /// node monitor's removed entries).
    #[must_use]
    pub fn take_ref_at(&self, path: &VfsPath) -> Option<RefKey> {
        self.refs().take_path(path)
    }

    /// An `O_PATH` descriptor of the node at `path` (no symlink followed,
    /// not even the last), reached as every node is (see the crate's
    /// documentation), for the node monitor to watch it with inotify
    /// through the descriptor, never by name.
    ///
    /// # Errors
    ///
    /// No such node; as for any lookup.
    pub fn open_node(&self, path: VfsPath) -> Result<std::os::fd::OwnedFd, Status> {
        let resolution = self.resolve(&VfsPath::root(), path, false)?;
        resolution.node.map(|node| node.fd).ok_or(ENTRY_NOT_FOUND)
    }

    /// The path last seen for an entry ref.
    #[must_use]
    pub fn entry_ref(&self, key: RefKey) -> Option<VfsPath> {
        self.refs().get(key).cloned()
    }

    /// Forgets the entry ref of a node that is gone.
    pub(crate) fn forget_ref(&self, key: RefKey) {
        self.refs().remove(key);
    }

    /// The information of the volume `dev`.
    #[must_use]
    pub fn fs_info(&self, dev: i32) -> Option<FsInfo> {
        self.mount_by_id(dev).map(|m| m.info.clone())
    }

    /// The first device at `cookie` or after, and the cookie for the one
    /// after it (`-1` at the end), as the C++ `next_device`.
    #[must_use]
    pub fn next_device(&self, cookie: i32) -> Option<(i32, i32)> {
        let mounts = self.mounts();
        let mut ids = mounts.by_id.range(cookie.max(1)..).map(|(id, _)| *id);
        let id = ids.next()?;
        Some((id, ids.next().unwrap_or(-1)))
    }

    /// Mounts a volume of the file system `fs` at `path` (`mount`). `args`
    /// is the file system's: `systemfs` a host directory (default `/`),
    /// `bindfs` `source <path>`, `ramfs` nothing.
    ///
    /// # Errors
    ///
    /// `path` is not a directory; an unknown file system
    /// (`B_DEVICE_NOT_FOUND`); bad arguments (`B_BAD_VALUE`); a mount
    /// point already in use (`B_BUSY`); the host's refusal.
    pub fn mount(
        &self,
        root: &VfsPath,
        path: VfsPath,
        fs: &[u8],
        args: &[u8],
    ) -> Result<MountedOn, Status> {
        let point = self.real_path(root, path);
        let under = self.read_stat(root, point.clone(), false)?;
        if !under.is_dir() {
            return Err(Status::from_code(B_NOT_A_DIRECTORY));
        }
        let volume = point.file_name().unwrap_or_default().to_vec();
        let device = match fs {
            b"systemfs" => {
                let host: &[u8] = if args.is_empty() { b"/" } else { args };
                if host.first() != Some(&b'/') {
                    return Err(Status::from_code(B_BAD_VALUE));
                }
                let host = Path::new(OsStr::from_bytes(host));
                let info = FsInfo::new(
                    b"systemfs",
                    &volume,
                    flags(&[B_FS_IS_PERSISTENT, B_FS_IS_SHARED]),
                );
                self.mount_host(point.clone(), host, info, Hidden::Nothing, true, None)?
            }
            b"bindfs" => {
                let source = args
                    .strip_prefix(b"source")
                    .and_then(|rest| rest.get(1..))
                    .ok_or(Status::from_code(B_BAD_VALUE))?;
                let start = source
                    .iter()
                    .position(|&b| b != b' ')
                    .unwrap_or(source.len());
                let source = source.get(start..).unwrap_or_default();
                let bound = self.lookup(&VfsPath::root(), &VfsPath::root(), source, true)?;
                let mut info = FsInfo::new(
                    b"bindfs",
                    &volume,
                    flags(&[B_FS_IS_PERSISTENT, B_FS_IS_SHARED, B_FS_HAS_ATTR]),
                );
                let id = self.reserve_id()?;
                // The C++ server reads the root through the new mount; the
                // same value, before it is visible.
                info.root = self
                    .read_stat(root, bound.clone(), false)?
                    .through_bind(id)
                    .ino;
                self.insert_mount(id, point.clone(), info, Fs::Bind { bound }, None)?
            }
            b"ramfs" => self.mount_ramfs(&point, &volume)?,
            b"packagefs" => self.mount_packagefs(root, &point, args)?,
            _ => return Err(DEVICE_NOT_FOUND),
        };
        Ok(MountedOn {
            device,
            parent_device: under.dev,
            parent_directory: under.ino,
        })
    }

    /// A new, empty `ramfs` volume at `point`.
    fn mount_ramfs(&self, point: &VfsPath, volume: &[u8]) -> Result<i32, Status> {
        let ramfs = self.ramfs.as_ref().ok_or(DEVICE_NOT_FOUND)?;
        let name = format!("{}", next_ramfs_name());
        sys::mkdir_at(ramfs.fd.as_fd(), name.as_bytes(), 0o700).map_err(|e| status_of(&e))?;
        let info = FsInfo::new(b"ramfs", volume, 0);
        self.mount_host(
            point.clone(),
            &ramfs.path.join(name),
            info,
            Hidden::Nothing,
            false,
            None,
        )
    }

    /// Unmounts the volume mounted at `path` (`unmount`) and forgets its
    /// entry refs; returns its id, for the node monitor's
    /// `B_DEVICE_UNMOUNTED`.
    ///
    /// # Errors
    ///
    /// As `fs/vfs.cpp:fs_unmount`: nothing at `path` (its last symlink
    /// followed) is `B_ENTRY_NOT_FOUND`, whatever the lookup's error; a
    /// node that is no mount's root is `B_BAD_VALUE` (so is unmounting
    /// twice); `/` is `B_BUSY` (the kernel finds its vnodes in use; the
    /// C++ server would unmount it).
    pub fn unmount(&self, root: &VfsPath, path: VfsPath) -> Result<i32, Status> {
        let point = self.real_path(root, path);
        if self.read_stat(root, point.clone(), true).is_err() {
            return Err(ENTRY_NOT_FOUND);
        }
        if point.is_root() {
            return Err(BUSY);
        }
        // A packagefs volume a guest mounted removes what it extracted
        // first, with no lock held; then the mount goes.
        let mounted = {
            let mounts = self.mounts();
            mounts
                .by_point
                .get(&point)
                .and_then(|id| mounts.by_id.get(id))
                .cloned()
        };
        if let Some(mount) = mounted {
            self.before_unmount(&mount)?;
        }
        let mut mounts = self.mounts_mut();
        let id = mounts
            .by_point
            .remove(&point)
            .ok_or(Status::from_code(B_BAD_VALUE))?;
        let mount = mounts.by_id.remove(&id);
        drop(mounts);
        self.refs().remove_device(id);
        // The host tree's descriptor closes here, with no lock held.
        drop(mount);
        Ok(id)
    }
}

/// The flags `bits` together.
fn flags(bits: &[i32]) -> u32 {
    bits.iter().fold(0, |all, bit| all | bit.cast_unsigned())
}

/// A name for a new ramfs directory, unique in this server.
fn next_ramfs_name() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    u64::from(std::process::id()) << 32 | (n & u64::from(u32::MAX))
}

/// The VFS path a symlink at component `at` of `rest` (below the mount
/// point `point`) leads to, with the components after it: an absolute
/// target starts at the caller's `root`, a relative one at the link's
/// directory (the C++ `HostfsDevice::GetPath`).
fn link_target(
    root: &VfsPath,
    point: &VfsPath,
    rest: &[&[u8]],
    at: usize,
    target: &[u8],
) -> Result<VfsPath, Status> {
    let before = rest.get(..at).unwrap_or_default();
    let after = rest.get(at + 1..).unwrap_or_default();
    let base = if target.first() == Some(&b'/') {
        root.clone()
    } else {
        point.join_components(before.iter().copied())?
    };
    base.join(target)?.join_components(after.iter().copied())
}
