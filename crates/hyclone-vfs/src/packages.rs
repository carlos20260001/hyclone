//! packagefs volumes: extracting the active packages into the volume's host
//! directory (the C++ `PackagefsDevice` constructor, `Cleanup` and
//! `CHANGE_ACTIVATION`), on [`hpkgvfs`]'s merged tree.
//!
//! A volume's host root holds, besides the extracted files:
//!
//! - `packages/`: the packages to activate, which a guest puts there;
//! - `.hpkgvfsPackages/`: a copy of each extracted package, the record of
//!   what is on disk;
//! - `.hyclone.pkgfsattrs/`: the emulated attributes (`attrs.rs`).
//!
//! Extraction ([`Vfs::extract_packages`]) reads the installed copies (their
//! files only), then removes what is installed but no longer in
//! `packages/`, re-extracts what is there with a newer modification time,
//! and extracts what is new; then the server's `libroot.so` replaces the
//! extracted one, and attribute directories of nodes that are gone are
//! removed.
//!
//! # Not leaving the volume
//!
//! Every host file is reached from the volume root's descriptor one
//! component at a time (`sys::open_child`, `openat2` with no symlink
//! followed), created with `O_EXCL`, and changed through a descriptor or
//! with `AT_SYMLINK_NOFOLLOW`. Names come from `hpkg` (checked to be one
//! component) or from listings; a package's link targets are written as
//! data and never followed. The packages in `packages/` are found through
//! the VFS (a link there is followed in the guest's tree, as in the C++
//! server, and the file is then opened through descriptors).
//!
//! # Locks
//!
//! No lock is held while extracting: a volume has a `busy` flag, set for
//! the whole of an extraction, activation change or clean-up, and a second
//! one is refused (`B_BUSY`; the C++ server waits on a mutex held across
//! the extraction). The VFS's own locks are taken only briefly, by the
//! resolutions that find the packages.

use std::{
    collections::{BTreeMap, HashMap},
    fs::File,
    io::{self, BufReader, Read, Write},
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::fs::FileExt,
    },
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

use std::os::unix::ffi::OsStrExt;

use hyclone_kernel::{RateLimit, Status, shown};

use hpkg::{HeapCoordinates, Raw};
use hpkgvfs::{Contents, Disk, FileType, NodeStatus, PackageInfo, Source, Time, Tree};

use crate::{
    attrs::{MAX_ATTR_SIZE, write_extracted},
    path::VfsPath,
    sys::{self, Unlink},
    vfs::{ATTRIBUTES, INSTALLED_PACKAGES, Mount, Vfs},
};

/// The directory of packages to activate, in a volume's host root.
pub const PACKAGES: &[u8] = b"packages";

/// The file name extension of a package.
const PACKAGE_EXTENSION: &[u8] = b".hpkg";

/// How much package data is read at once while copying a file.
const COPY_CHUNK: u64 = 1 << 20;

/// The deepest directory tree the clean-ups remove.
const MAX_REMOVE_DEPTH: usize = 1024;

/// The largest `libroot.so` copied into a volume.
const MAX_LIBROOT: u64 = 256 << 20;

/// What a packagefs volume serves (`PackageFSMountType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum MountType {
    /// `/boot/system`.
    System = 0,
    /// The home's `config`.
    Home = 1,
    /// Anything else.
    Custom = 2,
}

/// A packagefs volume's own state, kept with its mount.
#[derive(Debug)]
pub(crate) struct PackageVolume {
    /// Its mount type.
    pub kind: MountType,
    /// Set while an extraction, activation change or clean-up runs.
    busy: AtomicBool,
    /// The host root's mode before the server made its state directories,
    /// restored by the clean-up.
    pub root_mode: u32,
    /// Whether unmounting removes the extracted packages (a volume a guest
    /// mounted; the standard volumes keep theirs).
    pub clean_up: bool,
    /// The ids of the nodes extractions made in this server's run.
    nodes: Mutex<NodeIds>,
}

/// The most extracted nodes whose ids [`NodeIds`] keeps. Past it a new
/// node has the plain host-inode id (as one extracted by an earlier run),
/// which can repeat a removed node's.
pub(crate) const MAX_NODE_IDS: usize = 1 << 20;

/// The ids of the nodes an extraction made: packagefs
/// `Volume.cpp:_CreateUnpackingNode` gives every node of an activated
/// package a new id (`fNextNodeID++`). A node's id is the hash of its host
/// device and inode with the serial number of its creation, so a node
/// made again where the host reuses a removed node's inode number still
/// has a new id. One entry per extracted node that exists; a removal takes
/// its entry.
#[derive(Debug, Default)]
struct NodeIds {
    serials: HashMap<(u64, u64), u64>,
    next: u64,
}

impl NodeIds {
    /// A node was made at host `(dev, ino)`.
    fn made(&mut self, key: (u64, u64)) {
        if self.serials.len() >= MAX_NODE_IDS && !self.serials.contains_key(&key) {
            return;
        }
        self.next = self.next.wrapping_add(1);
        self.serials.insert(key, self.next);
    }

    /// The id guests see for the node at host `(dev, ino)`.
    fn inode(&self, (dev, ino): (u64, u64)) -> i64 {
        match self.serials.get(&(dev, ino)) {
            Some(&serial) => crate::stat::made_inode(dev, ino, serial),
            None => crate::stat::host_inode(dev, ino),
        }
    }
}

impl PackageVolume {
    /// A volume of `kind` whose root had mode `root_mode`.
    pub(crate) fn new(kind: MountType, root_mode: u32, clean_up: bool) -> Self {
        Self {
            kind,
            busy: AtomicBool::new(false),
            root_mode,
            clean_up,
            nodes: Mutex::default(),
        }
    }

    fn nodes(&self) -> MutexGuard<'_, NodeIds> {
        self.nodes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The id guests see for the node at host `(dev, ino)` in this volume.
    pub(crate) fn inode(&self, dev: u64, ino: u64) -> i64 {
        self.nodes().inode((dev, ino))
    }

    /// Marks the volume busy, or says it already is.
    pub(crate) fn begin(&self) -> Option<Busy<'_>> {
        self.busy
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| Busy(&self.busy))
    }
}

/// A volume marked busy until this is dropped.
#[derive(Debug)]
pub(crate) struct Busy<'a>(&'a AtomicBool);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// The host side of [`Disk`]: directories are `O_PATH` descriptors below
/// the volume's root.
struct HostDisk<'a> {
    root: BorrowedFd<'a>,
    /// The volume's node ids: a node made gets a new one, a node removed
    /// takes its id and its entry ref with it.
    volume: &'a PackageVolume,
    vfs: &'a Vfs,
    /// The volume's device.
    dev: i32,
}

impl HostDisk<'_> {
    /// Records the node just made at `fd` (a node not recorded keeps the
    /// plain host-inode id; nothing else depends on it).
    fn made(&self, fd: BorrowedFd<'_>) {
        if let Ok(stat) = sys::fstat(fd) {
            self.volume.nodes().made((stat.st_dev, stat.st_ino));
        }
    }

    /// Records the node made at `name` in `dir`.
    fn made_at(&self, dir: &OwnedFd, name: &[u8]) {
        if let Ok(fd) = sys::open_child(dir.as_fd(), name, libc::O_PATH) {
            self.made(fd.as_fd());
        }
    }
}

fn time_of(seconds: i64, nanos: i64) -> Time {
    Time {
        seconds,
        nanos: u32::try_from(nanos).unwrap_or(0),
    }
}

fn sys_time(time: Option<Time>) -> sys::Time {
    time.map_or(sys::Time::Omit, |t| {
        sys::Time::At(t.seconds, i64::from(t.nanos))
    })
}

fn status_of_stat(stat: &libc::stat) -> NodeStatus {
    let kind = match stat.st_mode & libc::S_IFMT {
        libc::S_IFREG => FileType::File,
        libc::S_IFDIR => FileType::Directory,
        libc::S_IFLNK => FileType::Symlink,
        _ => FileType::Other,
    };
    NodeStatus {
        kind,
        mode: stat.st_mode & 0o7777,
        modified: time_of(stat.st_mtime, stat.st_mtime_nsec),
    }
}

/// `fd`'s mode with owner write permission added.
fn add_owner_write(fd: BorrowedFd<'_>) -> io::Result<()> {
    let mode = sys::fstat(fd)?.st_mode & 0o7777;
    if mode & 0o200 == 0 {
        sys::chmod_node(fd, mode | 0o200)?;
    }
    Ok(())
}

impl Disk for HostDisk<'_> {
    type Dir = OwnedFd;
    type File = File;

    fn status(&mut self, dir: &OwnedFd, name: &[u8]) -> io::Result<Option<NodeStatus>> {
        match sys::open_child(dir.as_fd(), name, libc::O_PATH) {
            Ok(fd) => Ok(Some(status_of_stat(&sys::fstat(fd.as_fd())?))),
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn allow_writes(&mut self, dir: &OwnedFd, name: &[u8]) -> io::Result<()> {
        let fd = sys::open_child(dir.as_fd(), name, libc::O_PATH)?;
        let stat = sys::fstat(fd.as_fd())?;
        if stat.st_mode & libc::S_IFMT == libc::S_IFLNK {
            return Ok(());
        }
        add_owner_write(fd.as_fd())
    }

    fn allow_directory_writes(&mut self, dir: &OwnedFd) -> io::Result<()> {
        add_owner_write(dir.as_fd())
    }

    fn directory(&mut self, dir: &OwnedFd, name: &[u8]) -> io::Result<OwnedFd> {
        let made = match sys::mkdir_at(dir.as_fd(), name, 0o755) {
            Ok(()) => true,
            Err(e) if e.raw_os_error() == Some(libc::EEXIST) => false,
            Err(e) => return Err(e),
        };
        let fd = sys::open_child(dir.as_fd(), name, libc::O_PATH | libc::O_DIRECTORY)?;
        if made {
            self.made(fd.as_fd());
        }
        Ok(fd)
    }

    fn remove(&mut self, dir: &OwnedFd, name: &[u8]) -> io::Result<()> {
        let fd = match sys::open_child(dir.as_fd(), name, libc::O_PATH) {
            Ok(fd) => fd,
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {
                return sys::unlink_at(dir.as_fd(), name, Unlink::File);
            }
            Err(e) => return Err(e),
        };
        let stat = sys::fstat(fd.as_fd())?;
        let kind = if stat.st_mode & libc::S_IFMT == libc::S_IFDIR {
            Unlink::Directory
        } else {
            Unlink::File
        };
        sys::unlink_at(dir.as_fd(), name, kind)?;
        // The node is gone: its id goes, and so does its entry ref, which
        // would otherwise lead to whatever is made at its path next.
        let key = (stat.st_dev, stat.st_ino);
        let id = {
            let mut nodes = self.volume.nodes();
            let id = nodes.inode(key);
            nodes.serials.remove(&key);
            id
        };
        self.vfs.forget_ref(crate::ref_key(self.dev, id));
        Ok(())
    }

    fn create_file(&mut self, dir: &OwnedFd, name: &[u8]) -> io::Result<File> {
        let file = sys::create_file(dir.as_fd(), name, 0o600)?;
        self.made(file.as_fd());
        Ok(file)
    }

    fn create_symlink(&mut self, dir: &OwnedFd, name: &[u8], target: &[u8]) -> io::Result<()> {
        sys::symlink_at(target, dir.as_fd(), name)?;
        self.made_at(dir, name);
        Ok(())
    }

    fn set_mode(&mut self, dir: &OwnedFd, name: &[u8], mode: u32) -> io::Result<()> {
        let fd = sys::open_child(dir.as_fd(), name, libc::O_PATH)?;
        let stat = sys::fstat(fd.as_fd())?;
        // A symlink has no mode of its own; the same mode is not set again
        // (a chmod writes the change time).
        if stat.st_mode & libc::S_IFMT == libc::S_IFLNK || stat.st_mode & 0o7777 == mode {
            return Ok(());
        }
        sys::chmod_node(fd.as_fd(), mode)
    }

    fn set_directory_mode(&mut self, dir: &OwnedFd, mode: u32) -> io::Result<()> {
        if sys::fstat(dir.as_fd())?.st_mode & 0o7777 == mode {
            return Ok(());
        }
        sys::chmod_node(dir.as_fd(), mode)
    }

    fn set_times(
        &mut self,
        dir: &OwnedFd,
        name: &[u8],
        accessed: Option<Time>,
        modified: Option<Time>,
    ) -> io::Result<()> {
        sys::set_times_at(dir.as_fd(), name, sys_time(accessed), sys_time(modified))
    }

    fn write_attributes(
        &mut self,
        path: &[Vec<u8>],
        attributes: &[(Vec<u8>, u32, Vec<u8>)],
    ) -> io::Result<()> {
        write_extracted(self.root, path, attributes)
    }
}

/// An open package: its reader and its file.
struct OpenPackage {
    name: Vec<u8>,
    reader: hpkg::Package<BufReader<File>>,
    file: File,
}

impl OpenPackage {
    /// Reads the package in `file`, named `name`.
    fn read(name: &[u8], file: File) -> io::Result<Self> {
        let reader =
            hpkg::Package::from_reader(BufReader::new(file.try_clone()?)).map_err(package_error)?;
        Ok(Self {
            name: name.to_vec(),
            reader,
            file,
        })
    }

    /// Its information and table of contents.
    fn contents(&mut self) -> io::Result<(PackageInfo, Vec<hpkg::Entry>)> {
        let attributes = self.reader.package_attributes().map_err(package_error)?;
        let info = PackageInfo::from_attributes(&self.name, &attributes);
        let toc = self.reader.toc_entries().map_err(package_error)?;
        Ok((info, toc))
    }
}

fn package_error(error: hpkg::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

/// The packages' data, for [`Tree::write`]: the package being extracted,
/// and any other through its installed copy.
struct PackageSource {
    /// `.hpkgvfsPackages`.
    installed: OwnedFd,
    /// The package last read.
    open: Option<OpenPackage>,
}

impl PackageSource {
    /// The open package `name`, opening its installed copy if needed.
    fn package(&mut self, name: &[u8]) -> io::Result<&mut OpenPackage> {
        if self.open.as_ref().is_none_or(|p| p.name != name) {
            let file = sys::open_file(self.installed.as_fd(), name, false)?;
            self.open = Some(OpenPackage::read(name, file)?);
        }
        self.open
            .as_mut()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::ENOENT))
    }
}

impl Source for PackageSource {
    fn copy(&mut self, package: &[u8], contents: &Contents, out: &mut dyn Write) -> io::Result<()> {
        match contents {
            Contents::Empty => Ok(()),
            Contents::Raw(Raw::Inline(bytes)) => out.write_all(bytes),
            Contents::Raw(Raw::Heap(coordinates)) => {
                let reader = &mut self.package(package)?.reader;
                let mut done = 0;
                while done < coordinates.length {
                    let length = (coordinates.length - done).min(COPY_CHUNK);
                    let offset = coordinates
                        .offset
                        .checked_add(done)
                        .ok_or_else(|| io::Error::from_raw_os_error(libc::EOVERFLOW))?;
                    let piece = Raw::Heap(HeapCoordinates::new(offset, length));
                    out.write_all(&reader.read_raw(&piece).map_err(package_error)?)?;
                    done += length;
                }
                Ok(())
            }
            Contents::PackageFile => {
                let file = &self.package(package)?.file;
                let mut buffer = vec![0u8; 1 << 16];
                let mut at = 0u64;
                loop {
                    let read = match file.read_at(&mut buffer, at) {
                        Ok(0) => return Ok(()),
                        Ok(read) => read,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) => return Err(e),
                    };
                    out.write_all(buffer.get(..read).unwrap_or_default())?;
                    at = at.saturating_add(u64::try_from(read).unwrap_or(u64::MAX));
                }
            }
        }
    }

    fn attribute(&mut self, package: &[u8], data: &Raw) -> io::Result<Vec<u8>> {
        let too_large = || io::Error::from_raw_os_error(libc::E2BIG);
        match data {
            Raw::Inline(bytes) if bytes.len() > MAX_ATTR_SIZE => Err(too_large()),
            Raw::Inline(bytes) => Ok(bytes.clone()),
            Raw::Heap(coordinates) => {
                if usize::try_from(coordinates.length).map_or(true, |l| l > MAX_ATTR_SIZE) {
                    return Err(too_large());
                }
                let reader = &mut self.package(package)?.reader;
                Ok(reader.read_raw(data).map_err(package_error)?.into_owned())
            }
        }
    }
}

/// The names of packages in the directory `dir`, in name order.
fn package_names(dir: BorrowedFd<'_>) -> Vec<Vec<u8>> {
    let mut names: Vec<Vec<u8>> = sys::list_dir(dir)
        .unwrap_or_default()
        .into_iter()
        .filter(|name| name.ends_with(PACKAGE_EXTENSION) && sys::is_component(name))
        .collect();
    names.sort();
    names
}

fn show(name: &[u8]) -> String {
    shown(name, MAX_SHOWN_NAME)
}

/// The most bytes of a package or entry name a log line shows (escaped).
const MAX_SHOWN_NAME: usize = 256;

/// Package messages: one or a few per package at start-up (the burst
/// covers large prefixes), and per package when a guest mounts a
/// packagefs or changes activations, which it can do in a loop.
static PACKAGE_LOG: RateLimit =
    RateLimit::new("packagefs", 8192, 60, std::time::Duration::from_secs(60));

/// A package to activate, found in `packages/`.
struct Enabled {
    file: File,
    modified: Time,
}

/// The modification time of an open file.
fn modified_of(file: &File) -> io::Result<Time> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok(time_of(meta.mtime(), meta.mtime_nsec()))
}

/// What an activation change does to one package
/// (`PackageFSActivationChangeType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activation {
    /// Extract it.
    Activate,
    /// Remove it.
    Deactivate,
    /// Remove it and extract it again.
    Reactivate,
}

/// One volume's extraction: its root, its tree and where its data comes
/// from.
struct Extraction<'a> {
    vfs: &'a Vfs,
    point: &'a VfsPath,
    volume: &'a PackageVolume,
    dev: i32,
    root: OwnedFd,
    tree: Tree,
    source: PackageSource,
    /// The installed packages and their copies' modification times.
    installed: BTreeMap<Vec<u8>, Time>,
}

impl<'a> Extraction<'a> {
    /// Reads the installed packages of the volume `mount` (their files
    /// only).
    fn start(vfs: &'a Vfs, mount: &'a Mount) -> io::Result<Self> {
        let volume = mount
            .packages
            .as_ref()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))?;
        let root = mount
            .host_root()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))?
            .try_clone()?;
        let installed_dir = sys::open_child(
            root.as_fd(),
            INSTALLED_PACKAGES,
            libc::O_PATH | libc::O_DIRECTORY,
        )?;
        let mut tree = Tree::new();
        let mut installed = BTreeMap::new();
        for name in package_names(installed_dir.as_fd()) {
            let read = || -> io::Result<_> {
                let file = sys::open_file(installed_dir.as_fd(), &name, false)?;
                let modified = modified_of(&file)?;
                let (info, toc) = OpenPackage::read(&name, file)?.contents()?;
                let node = info
                    .tree(toc, Some(modified), false)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
                Ok((node, modified))
            };
            match read() {
                // Not logged per package: it is the state of an earlier
                // run, and would be repeated at every start.
                Ok((node, modified)) => {
                    tree.merge(node);
                    installed.insert(name, modified);
                }
                Err(e) => PACKAGE_LOG.log(format_args!(
                    "packagefs: skipping installed {}: {e}",
                    show(&name)
                )),
            }
        }
        Ok(Self {
            vfs,
            point: &mount.point,
            volume,
            dev: mount.id,
            source: PackageSource {
                installed: installed_dir,
                open: None,
            },
            root,
            tree,
            installed,
        })
    }

    /// The package `name` in `packages/`, found through the VFS.
    fn enabled(&self, name: &[u8]) -> io::Result<Enabled> {
        let not_found = || io::Error::from_raw_os_error(libc::ENOENT);
        let path = self
            .point
            .join_components([PACKAGES, name])
            .map_err(|_| not_found())?;
        let resolution = self
            .vfs
            .resolve(&VfsPath::root(), path, true)
            .map_err(|_| not_found())?;
        let node = resolution.node.ok_or_else(not_found)?;
        let (dir, leaf) = node.parent.as_ref().ok_or_else(not_found)?;
        let file = sys::open_file(dir.as_fd(), leaf, false)?;
        let modified = modified_of(&file)?;
        Ok(Enabled { file, modified })
    }

    /// The packages in `packages/`, by name.
    fn all_enabled(&self) -> BTreeMap<Vec<u8>, Enabled> {
        let Ok(dir) = sys::open_child(
            self.root.as_fd(),
            PACKAGES,
            libc::O_PATH | libc::O_DIRECTORY,
        ) else {
            return BTreeMap::new();
        };
        let mut enabled = BTreeMap::new();
        for name in package_names(dir.as_fd()) {
            match self.enabled(&name) {
                Ok(package) => {
                    enabled.insert(name, package);
                }
                Err(e) => PACKAGE_LOG.log(format_args!(
                    "packagefs: skipping package {}: {e}",
                    show(&name)
                )),
            }
        }
        enabled
    }

    /// Writes what changed in the tree.
    fn write(&mut self) {
        let mut disk = HostDisk {
            root: self.root.as_fd(),
            volume: self.volume,
            vfs: self.vfs,
            dev: self.dev,
        };
        let root = match self.root.try_clone() {
            Ok(root) => root,
            Err(e) => {
                PACKAGE_LOG.log(format_args!("packagefs: {e}"));
                return;
            }
        };
        self.tree
            .write(&mut disk, &root, &mut self.source, &mut |path, e| {
                let path = path.join(&b'/');
                PACKAGE_LOG.log(format_args!(
                    "packagefs: cannot write {}: {e}",
                    shown(&path, 4 * MAX_SHOWN_NAME)
                ));
            });
    }

    /// Removes the package `name`.
    fn remove(&mut self, name: &[u8]) {
        self.tree.remove_package(name);
        self.write();
        self.installed.remove(name);
    }

    /// Extracts the package `name` from `package`.
    fn install(&mut self, name: &[u8], package: Enabled) {
        let read = || -> io::Result<_> {
            let mut open = OpenPackage::read(name, package.file)?;
            let (info, toc) = open.contents()?;
            let node = info
                .tree(toc, Some(package.modified), true)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
            Ok((open, node))
        };
        match read() {
            Ok((open, node)) => {
                self.source.open = Some(open);
                self.tree.merge(node);
                self.write();
                self.installed.insert(name.to_vec(), package.modified);
            }
            Err(e) => PACKAGE_LOG.log(format_args!(
                "Failed to install package: {} ({e})",
                show(name)
            )),
        }
    }

    /// What follows every extraction: the server's `libroot.so`, and the
    /// attributes of nodes that are gone.
    fn finish(&self) {
        if let Some(libroot) = &self.vfs.libroot {
            replace_libroot(self.root.as_fd(), libroot);
        }
        clean_attributes(self.root.as_fd());
    }
}

/// Replaces `lib/libroot.so` in the volume, if there is one, with the
/// server's (`server_replace_libroot`), keeping its mode.
fn replace_libroot(root: BorrowedFd<'_>, source: &PathBuf) {
    let Ok(lib) = sys::open_child(root, b"lib", libc::O_PATH | libc::O_DIRECTORY) else {
        return;
    };
    let Ok(target) = sys::open_child(lib.as_fd(), b"libroot.so", libc::O_PATH) else {
        return;
    };
    let Ok(stat) = sys::fstat(target.as_fd()) else {
        return;
    };
    if stat.st_mode & libc::S_IFMT != libc::S_IFREG {
        return;
    }
    let mut bytes = Vec::new();
    if let Err(e) = File::open(source).and_then(|f| f.take(MAX_LIBROOT).read_to_end(&mut bytes)) {
        PACKAGE_LOG.log(format_args!(
            "Could not find libroot.so at {} ({e}); HyClone may not work correctly without it",
            source.display()
        ));
        return;
    }
    // The same bytes already there (every start after the first): nothing
    // is written, so the file's data and times stay as they are.
    if let Ok(current) = sys::open_file(lib.as_fd(), b"libroot.so", false) {
        let limit = u64::try_from(bytes.len()).map_or(u64::MAX, |n| n.saturating_add(1));
        let mut existing = Vec::new();
        if current.take(limit).read_to_end(&mut existing).is_ok() && existing == bytes {
            return;
        }
    }
    let replace = || -> io::Result<()> {
        let lib_mode = sys::fstat(lib.as_fd())?.st_mode & 0o7777;
        sys::chmod_node(lib.as_fd(), lib_mode | 0o200)?;
        let result = sys::unlink_at(lib.as_fd(), b"libroot.so", Unlink::File).and_then(|()| {
            let file = sys::create_file(lib.as_fd(), b"libroot.so", 0o600)?;
            file.write_all_at(&bytes, 0)?;
            sys::chmod_node(file.as_fd(), stat.st_mode & 0o7777)
        });
        sys::chmod_node(lib.as_fd(), lib_mode)?;
        result
    };
    if let Err(e) = replace() {
        PACKAGE_LOG.log(format_args!("packagefs: cannot replace libroot.so: {e}"));
    }
}

/// Removes the file, link or directory tree `name` in `dir`, making
/// directories writable on the way (`depth` bounds the recursion).
pub(crate) fn remove_tree(dir: BorrowedFd<'_>, name: &[u8], depth: usize) -> io::Result<()> {
    match sys::unlink_at(dir, name, Unlink::File) {
        Ok(()) => return Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(()),
        Err(e)
            if e.raw_os_error() != Some(libc::EISDIR) && e.raw_os_error() != Some(libc::EPERM) =>
        {
            return Err(e);
        }
        Err(_) => {}
    }
    if depth == 0 {
        return Err(io::Error::from_raw_os_error(libc::ELOOP));
    }
    let child = sys::open_child(dir, name, libc::O_PATH | libc::O_DIRECTORY)?;
    sys::chmod_node(child.as_fd(), 0o700)?;
    for entry in sys::list_dir(child.as_fd())? {
        remove_tree(child.as_fd(), &entry, depth - 1)?;
    }
    sys::unlink_at(dir, name, Unlink::Directory)
}

/// Removes the attribute directories of nodes that no longer exist (the
/// C++ `_CleanupAttributes`). A node is looked for without following a
/// link: a dangling link keeps its attributes.
fn clean_attributes(root: BorrowedFd<'_>) {
    let Ok(attributes) = sys::open_child(root, ATTRIBUTES, libc::O_PATH | libc::O_DIRECTORY) else {
        return;
    };
    let Ok(root) = root.try_clone_to_owned() else {
        return;
    };
    clean_attribute_directory(
        attributes.as_fd(),
        Some(root.as_fd()),
        true,
        MAX_REMOVE_DEPTH,
    );
}

/// Cleans the attribute directory `dir` of the node `node` (`None`: it is
/// gone or not a directory).
fn clean_attribute_directory(
    dir: BorrowedFd<'_>,
    node: Option<BorrowedFd<'_>>,
    top: bool,
    depth: usize,
) {
    let Ok(entries) = sys::list_dir(dir) else {
        return;
    };
    for entry in entries {
        let Some((&b'f', name)) = entry.split_first() else {
            continue;
        };
        let Ok(sub) = sys::open_child(dir, &entry, libc::O_PATH | libc::O_DIRECTORY) else {
            continue;
        };
        let child = if top && name == b"." {
            node.and_then(|n| n.try_clone_to_owned().ok())
        } else {
            node.and_then(|n| sys::open_child(n, name, libc::O_PATH).ok())
        };
        match child {
            Some(child) if depth > 0 => {
                clean_attribute_directory(sub.as_fd(), Some(child.as_fd()), false, depth - 1);
            }
            Some(_) => {}
            None => {
                PACKAGE_LOG.log(format_args!(
                    "Removing stale attribute directory: {} (the file is gone)",
                    show(&entry)
                ));
                if let Err(e) = remove_tree(dir, &entry, MAX_REMOVE_DEPTH) {
                    PACKAGE_LOG.log(format_args!(
                        "packagefs: cannot remove {}: {e}",
                        show(&entry)
                    ));
                }
            }
        }
    }
}

impl Vfs {
    /// Extracts the packages of the packagefs volume `mount`: removes the
    /// installed ones no longer in `packages/`, extracts again those there
    /// with a newer modification time, and extracts the new ones (the C++
    /// `PackagefsDevice` constructor). Packages go in name order.
    ///
    /// # Errors
    ///
    /// The volume is not a packagefs volume, is busy, or its state
    /// directory cannot be read. A package that cannot be read or written
    /// is logged and skipped.
    pub(crate) fn extract_packages(&self, mount: &Mount) -> io::Result<()> {
        let volume = mount
            .packages
            .as_ref()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))?;
        let _busy = volume
            .begin()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EBUSY))?;
        let mut extraction = Extraction::start(self, mount)?;
        let mut enabled = extraction.all_enabled();
        let installed: Vec<(Vec<u8>, Time)> = extraction
            .installed
            .iter()
            .map(|(name, time)| (name.clone(), *time))
            .collect();
        // Only changes are logged per package; what an earlier run left
        // as it is, is counted.
        let mut kept = 0usize;
        for (name, installed_time) in installed {
            match enabled.remove(&name) {
                None => {
                    PACKAGE_LOG.log(format_args!("Uninstalling package: {}", show(&name)));
                    extraction.remove(&name);
                }
                Some(package) if package.modified > installed_time => {
                    PACKAGE_LOG.log(format_args!(
                        "Updating package: {} (later timestamp detected)",
                        show(&name)
                    ));
                    extraction.tree.remove_package(&name);
                    extraction.install(&name, package);
                }
                Some(_) => kept += 1,
            }
        }
        for (name, package) in enabled {
            PACKAGE_LOG.log(format_args!("Installing package: {}", show(&name)));
            extraction.install(&name, package);
        }
        extraction.finish();
        PACKAGE_LOG.log(format_args!(
            "Done extracting packagefs at {} ({kept} installed packages unchanged)",
            show(mount.point.as_bytes())
        ));
        Ok(())
    }

    /// Applies activation changes to the packagefs volume `mount` (the C++
    /// `PACKAGE_FS_OPERATION_CHANGE_ACTIVATION`): each named package of
    /// `packages/` is extracted, removed, or both. A package that is not
    /// there, or not installed when it should be, is logged and skipped.
    ///
    /// # Errors
    ///
    /// As [`Vfs::extract_packages`].
    fn change_activation(
        &self,
        mount: &Mount,
        changes: &[(Activation, Vec<u8>)],
    ) -> io::Result<()> {
        let volume = mount
            .packages
            .as_ref()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))?;
        let _busy = volume
            .begin()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EBUSY))?;
        let mut extraction = Extraction::start(self, mount)?;
        for (change, name) in changes {
            let installed = extraction.installed.contains_key(name);
            let enabled = || match extraction.enabled(name) {
                Ok(package) => Some(package),
                Err(_) => {
                    PACKAGE_LOG.log(format_args!("Package not found: {}", show(name)));
                    None
                }
            };
            match (change, installed) {
                (Activation::Activate, false) => {
                    if let Some(package) = enabled() {
                        PACKAGE_LOG.log(format_args!("Installing package: {}", show(name)));
                        extraction.install(name, package);
                    }
                }
                (Activation::Activate, true) => {
                    PACKAGE_LOG.log(format_args!("Package already installed: {}", show(name)));
                }
                (Activation::Deactivate, true) => {
                    PACKAGE_LOG.log(format_args!("Uninstalling package: {}", show(name)));
                    extraction.remove(name);
                }
                (Activation::Reactivate, true) => {
                    if let Some(package) = enabled() {
                        extraction.tree.remove_package(name);
                        extraction.install(name, package);
                    }
                }
                (_, false) => PACKAGE_LOG.log(format_args!("Package not found: {}", show(name))),
            }
        }
        extraction.finish();
        PACKAGE_LOG.log(format_args!(
            "Done updating packagefs at {}",
            show(mount.point.as_bytes())
        ));
        Ok(())
    }

    /// Removes every extracted package of the packagefs volume `mount` and
    /// its state directories, and gives its root its old mode back (the
    /// C++ `PackagefsDevice::Cleanup`, run when it is unmounted).
    ///
    /// # Errors
    ///
    /// As [`Vfs::extract_packages`].
    fn clean_up_packages(&self, mount: &Mount) -> io::Result<()> {
        let volume = mount
            .packages
            .as_ref()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))?;
        let _busy = volume
            .begin()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EBUSY))?;
        let mut extraction = Extraction::start(self, mount)?;
        let installed: Vec<Vec<u8>> = extraction.installed.keys().cloned().collect();
        for name in installed {
            PACKAGE_LOG.log(format_args!("Cleaning up package: {}", show(&name)));
            extraction.remove(&name);
        }
        let root = extraction.root.as_fd();
        let _ = sys::chmod_node(root, volume.root_mode | 0o700);
        for state in [ATTRIBUTES, INSTALLED_PACKAGES] {
            if let Err(e) = remove_tree(root, state, MAX_REMOVE_DEPTH) {
                PACKAGE_LOG.log(format_args!("Failed to remove {}: {e}", show(state)));
            }
        }
        sys::chmod_node(root, volume.root_mode)
    }
}

/// What `PACKAGE_FS_OPERATION_GET_VOLUME_INFO` reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VolumeInfo {
    /// The mount type.
    pub kind: MountType,
    /// The device and node of the volume's root scope (`/boot` for the
    /// standard volumes; `(-1, 0)` for a custom one).
    pub scope: (i32, i64),
    /// The device and node of its `packages` directory.
    pub packages: (i32, i64),
}

/// One package `PACKAGE_FS_OPERATION_GET_PACKAGE_INFOS` lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageEntry {
    /// The package file's name.
    pub name: Vec<u8>,
    /// Its device and node.
    pub node: (i32, i64),
}

/// `B_BAD_VALUE`.
const BAD_VALUE: Status = Status::from_code(haiku_abi::B_BAD_VALUE);

/// The guest status for an extraction error.
fn extraction_status(error: &io::Error) -> Status {
    if error.raw_os_error() == Some(libc::EBUSY) {
        Status::from_code(haiku_abi::B_BUSY)
    } else {
        crate::sys::status_of(error)
    }
}

impl Vfs {
    /// The packagefs volume holding `path` (symlinks followed), or
    /// `B_BAD_VALUE` (what every other volume answers to a package ioctl).
    fn package_mount(&self, root: &VfsPath, path: VfsPath) -> Result<Arc<Mount>, Status> {
        let resolution = self.resolve(root, path, true)?;
        if resolution.mount.packages.is_some() {
            Ok(resolution.mount)
        } else {
            Err(BAD_VALUE)
        }
    }

    /// `PACKAGE_FS_OPERATION_GET_VOLUME_INFO` on the volume holding `path`;
    /// its `packages` directory is remembered as an entry ref.
    ///
    /// # Errors
    ///
    /// Not a packagefs volume (`B_BAD_VALUE`); its scope or `packages`
    /// cannot be read.
    pub fn package_volume_info(&self, root: &VfsPath, path: VfsPath) -> Result<VolumeInfo, Status> {
        let mount = self.package_mount(root, path)?;
        let kind = mount
            .packages
            .as_ref()
            .map_or(MountType::Custom, |v| v.kind);
        let scope = match kind {
            MountType::System => Some(mount.point.parent()),
            MountType::Home => Some(mount.point.parent().parent()),
            MountType::Custom => None,
        };
        let scope = match scope {
            Some(scope) => {
                let stat = self.read_stat(root, scope, false)?;
                (stat.dev, stat.ino)
            }
            None => (-1, 0),
        };
        let packages_path = mount.point.join(PACKAGES)?;
        let packages = self.read_stat(root, packages_path.clone(), false)?;
        self.register_ref(crate::ref_key(packages.dev, packages.ino), packages_path);
        Ok(VolumeInfo {
            kind,
            scope,
            packages: (packages.dev, packages.ino),
        })
    }

    /// `PACKAGE_FS_OPERATION_GET_PACKAGE_INFOS` on the volume holding
    /// `path`: its `packages` directory, and every installed package (in
    /// name order), each found in `packages/` or else as its installed
    /// copy. The packages found are remembered as entry refs.
    ///
    /// # Errors
    ///
    /// Not a packagefs volume (`B_BAD_VALUE`); `packages` cannot be read.
    pub fn package_infos(
        &self,
        root: &VfsPath,
        path: VfsPath,
    ) -> Result<((i32, i64), Vec<PackageEntry>), Status> {
        let mount = self.package_mount(root, path)?;
        let packages_path = mount.point.join(PACKAGES)?;
        let directory = self.read_stat(root, packages_path.clone(), false)?;
        let host_root = mount.host_root().ok_or(BAD_VALUE)?;
        let installed = sys::open_child(
            host_root.as_fd(),
            INSTALLED_PACKAGES,
            libc::O_PATH | libc::O_DIRECTORY,
        )
        .map_err(|e| crate::sys::status_of(&e))?;
        let mut names = sys::list_dir(installed.as_fd()).map_err(|e| crate::sys::status_of(&e))?;
        names.sort();
        let mut entries = Vec::with_capacity(names.len());
        for name in names {
            let package_path = packages_path.join(&name)?;
            let node = match self.read_stat(root, package_path.clone(), true) {
                Ok(stat) => {
                    self.register_ref(crate::ref_key(stat.dev, stat.ino), package_path);
                    (stat.dev, stat.ino)
                }
                Err(_) => sys::open_child(installed.as_fd(), &name, libc::O_PATH)
                    .and_then(|fd| sys::fstat(fd.as_fd()))
                    .map(|st| {
                        let stat = crate::Stat::from_host(&st, mount.id, self.users());
                        (stat.dev, stat.ino)
                    })
                    .unwrap_or((-1, 0)),
            };
            entries.push(PackageEntry { name, node });
        }
        Ok(((directory.dev, directory.ino), entries))
    }

    /// `PACKAGE_FS_OPERATION_CHANGE_ACTIVATION` on the volume holding
    /// `path`. Names that are not one path component are skipped.
    ///
    /// # Errors
    ///
    /// Not a packagefs volume (`B_BAD_VALUE`); busy with another change
    /// (`B_BUSY`); its state cannot be read.
    pub fn change_package_activation(
        &self,
        root: &VfsPath,
        path: VfsPath,
        changes: &[(Activation, Vec<u8>)],
    ) -> Result<(), Status> {
        let mount = self.package_mount(root, path)?;
        let changes: Vec<(Activation, Vec<u8>)> = changes
            .iter()
            .filter(|(_, name)| {
                let ok = sys::is_component(name);
                if !ok {
                    PACKAGE_LOG.log(format_args!("Package not found: {}", show(name)));
                }
                ok
            })
            .cloned()
            .collect();
        self.change_activation(&mount, &changes)
            .map_err(|e| extraction_status(&e))
    }

    /// Mounts a packagefs volume on the directory `point` (already
    /// resolved): its host directory becomes the volume's root, gets its
    /// state directories, and its `packages/` are extracted. `args` is
    /// empty or `type system|home|custom` (the C++ `PackagefsDevice::Mount`).
    /// Unmounting it removes what was extracted.
    pub(crate) fn mount_packagefs(
        &self,
        root: &VfsPath,
        point: &VfsPath,
        args: &[u8],
    ) -> Result<i32, Status> {
        let mut words = args
            .split(|b| b.is_ascii_whitespace())
            .filter(|w| !w.is_empty());
        let kind = match words.next() {
            None => MountType::System,
            Some(b"type") => match words.next() {
                Some(b"system") => MountType::System,
                Some(b"home") => MountType::Home,
                Some(b"custom") => MountType::Custom,
                _ => return Err(BAD_VALUE),
            },
            Some(_) => return Err(BAD_VALUE),
        };
        let resolution = self.resolve(root, point.clone(), true)?;
        let node = resolution.node.ok_or(crate::vfs::ENTRY_NOT_FOUND)?;
        if !node.is_dir() || resolution.mount.host_root().is_none() {
            return Err(BAD_VALUE);
        }
        let host = PathBuf::from(std::ffi::OsStr::from_bytes(&resolution.host));
        let root_mode = crate::setup::package_state(node.fd.as_fd(), &[])
            .map_err(|e| crate::sys::status_of(&e))?;
        let tree = crate::host::HostTree::from_fd(node.fd, host.clone());
        let volume = host
            .file_name()
            .map(|n| n.as_bytes().to_vec())
            .unwrap_or_default();
        let mut info = crate::stat::FsInfo::new(
            b"packagefs",
            &volume,
            [
                haiku_abi::B_FS_IS_PERSISTENT,
                haiku_abi::B_FS_IS_SHARED,
                haiku_abi::B_FS_HAS_ATTR,
            ]
            .iter()
            .fold(0, |all, bit| all | bit.cast_unsigned()),
        );
        if let Ok(sizes) = sys::fstatfs(tree.root().as_fd()) {
            info.fill_from(&sizes);
        }
        let id = self.mount_tree(
            point.clone(),
            tree,
            info,
            Some(PackageVolume::new(kind, root_mode, true)),
        )?;
        if let Some(mount) = self.mount_by_id(id)
            && let Err(e) = self.extract_packages(&mount)
        {
            PACKAGE_LOG.log(format_args!(
                "packagefs: cannot extract {}: {e}",
                show(point.as_bytes())
            ));
        }
        Ok(id)
    }

    /// Before `mount` is unmounted: a packagefs volume a guest mounted
    /// removes what it extracted.
    ///
    /// # Errors
    ///
    /// The volume is busy (`B_BUSY`).
    pub(crate) fn before_unmount(&self, mount: &Mount) -> Result<(), Status> {
        match &mount.packages {
            Some(volume) if volume.clean_up => self
                .clean_up_packages(mount)
                .map_err(|e| extraction_status(&e)),
            _ => Ok(()),
        }
    }
}
