//! The file-system servercalls (R2e, docs/goals/specs/R2e-vfs.md): the
//! calls of the C++ server's `server_filesystem.cpp`, `entry_ref.cpp` and
//! the descriptor, working-directory and root calls of `process.cpp`, over
//! [`hyclone_vfs::Vfs`].
//!
//! Each team has an I/O context ([`IoContext`]): its `chroot` root, its
//! working directory and the VFS path behind each descriptor it registered
//! (the C++ `Process::{_root, _cwd, _fds}`). A guest path is resolved
//! against them ([`Vfs::lookup`], the C++ `ReadDirFd`).
//!
//! # Locks
//!
//! `Server::io` (the I/O contexts) is a leaf after the teams lock: a context
//! is created and removed under the teams lock (so a team being removed
//! cannot get one back), and read or changed with no other lock held. Order:
//! **teams → io**. The io lock is never held across guest memory I/O, a VFS
//! call (host file I/O), or a wait; a call copies the root, working
//! directory or descriptor path it needs out, and releases it. The VFS's own
//! locks are below everything (crate `hyclone-vfs`). No file-system call
//! blocks on another call, so none gives its worker slot back.
//!
//! # Bounds
//!
//! Every guest length is checked before anything is allocated: paths and
//! names at most [`MAX_PATH`] bytes (`B_NAME_TOO_LONG`), mount arguments the
//! same, a dirent at most [`MAX_DIRENT`] bytes, a stat at most the
//! structure's size (`B_BAD_VALUE`; the C++ server copies whatever size the
//! guest names out of a 128-byte structure). A team registers at most
//! [`MAX_FDS`] descriptors (`B_NO_MEMORY`).
//!
//! # Where this differs from the C++ server
//!
//! Besides `hyclone-vfs`'s (ARCHITECTURE.md §22):
//!
//! - `vchroot_expandat` of a hidden name or a path no mount holds returns
//!   its error without writing anything; the C++ server writes the *VFS*
//!   path as if it were the host path.
//! - `transform_dirent` writes back at most the size the guest gave (the C++
//!   server writes `d_reclen` bytes, a value the guest chose, from a buffer
//!   of the size it gave). Through a bind mount the dirent's inode is hashed
//!   as `read_stat`'s is (the C++ check `status == B_OK` never held, so the
//!   two disagreed).
//! - `setcwd` and `change_root` without `respectChroot` store the path
//!   normalized.

use std::{collections::HashMap, mem::offset_of};

use haiku_abi::{
    B_BUFFER_OVERFLOW, B_BUSY, B_CURRENT_TEAM, B_ENTRY_NOT_FOUND, B_FILE_ERROR, B_NAME_TOO_LONG,
    B_NO_MEMORY, HAIKU_AT_FDCWD, HAIKU_O_CREAT, HAIKU_POSIX_EBADF,
};
use hyclone_auth::{Plain, RemotePtr};
use hyclone_kernel::{Status, TeamId};
use hyclone_proto::ServercallId;
use hyclone_vfs::{
    Activation, FsInfo, MAX_ATTR_SIZE, MAX_PATH, MountType, Stat, StatChange, Vfs, VfsPath, ref_key,
};

use crate::{
    guest::Process,
    ipc::{caller, int, size, uint, write},
    kmessage::KMessage,
    server::Server,
};

/// The most descriptors a team registers.
pub const MAX_FDS: usize = 65_536;

/// The largest dirent `transform_dirent` takes: the header and a 255-byte
/// name with its NUL, rounded up.
pub const MAX_DIRENT: usize = 512;

/// `B_ENTRY_NOT_FOUND`.
const ENTRY_NOT_FOUND: Status = Status::from_code(B_ENTRY_NOT_FOUND);
/// `EBADF`, as guests see it.
const BAD_FD: Status = Status::from_code(HAIKU_POSIX_EBADF);
/// `B_BUFFER_OVERFLOW`.
const BUFFER_OVERFLOW: Status = Status::from_code(B_BUFFER_OVERFLOW);
/// `B_NAME_TOO_LONG`.
const NAME_TOO_LONG: Status = Status::from_code(B_NAME_TOO_LONG);
/// `B_FILE_ERROR`: a bad descriptor, as the kernel's `get_fd_and_vnode`.
const FILE_ERROR: Status = Status::from_code(B_FILE_ERROR);

/// A node as the host names it: its device and inode.
type NodeKey = (u64, u64);

/// A team's root, working directory and descriptors, and the nodes its
/// descriptors locked (`_kern_lock_node`).
#[derive(Debug, Clone)]
pub(crate) struct IoContext {
    root: VfsPath,
    cwd: Option<VfsPath>,
    fds: HashMap<i32, VfsPath>,
    locked: HashMap<i32, NodeKey>,
    /// Set from a new team's first `connect` until its first `setcwd`:
    /// while only its loader runs, which may set the root and working
    /// directory as it was told on the host (see [`change_root`]).
    starting: bool,
}

impl Default for IoContext {
    fn default() -> Self {
        Self {
            root: VfsPath::root(),
            cwd: None,
            fds: HashMap::new(),
            locked: HashMap::new(),
            starting: false,
        }
    }
}

impl IoContext {
    fn register(&mut self, fd: i32, path: VfsPath) -> Result<(), Status> {
        if self.fds.len() >= MAX_FDS && !self.fds.contains_key(&fd) {
            return Err(Status::from_code(B_NO_MEMORY));
        }
        self.fds.insert(fd, path);
        Ok(())
    }
}

/// The I/O contexts, by team.
pub(crate) type IoContexts = HashMap<i32, IoContext>;

impl Server {
    /// Runs `f` on team `pid`'s I/O context, creating it if the team exists.
    fn with_io<T>(&self, pid: i32, f: impl FnOnce(&mut IoContext) -> T) -> Result<T, Status> {
        let teams = self.teams();
        if teams.team(TeamId(pid)).is_none() {
            return Err(Status::BAD_VALUE);
        }
        let mut io = self.io();
        drop(teams);
        Ok(f(io.entry(pid).or_default()))
    }

    fn vfs(&self) -> Result<&Vfs, Status> {
        self.vfs.as_deref().ok_or(Status::NOT_IMPLEMENTED)
    }
}

/// Removes team `pid`'s I/O context; the caller holds the teams lock.
pub(crate) fn team_removed_locked(server: &Server, pid: i32) {
    server.io().remove(&pid);
    crate::lineage::removed_locked(server, pid);
}

/// A new team started by the host was filed by its first `connect` (see
/// `lineage`): its loader may set its root and working directory until
/// its first `setcwd`. The caller holds the teams lock.
pub(crate) fn team_started_locked(server: &Server, pid: i32) {
    server.io().entry(pid).or_default().starting = true;
}

/// A new team that inherits `root` and `cwd` (from its parent, or from its
/// own process's earlier team) was filed: no start of its own. The caller
/// holds the teams lock.
pub(crate) fn team_inherited_locked(
    server: &Server,
    pid: i32,
    root: VfsPath,
    cwd: Option<VfsPath>,
) {
    let mut io = server.io();
    let context = io.entry(pid).or_default();
    context.root = root;
    context.cwd = cwd;
    context.starting = false;
}

/// Team `pid`'s root and working directory (`/` and none if it has no I/O
/// context yet).
pub(crate) fn root_and_cwd(server: &Server, pid: i32) -> (VfsPath, Option<VfsPath>) {
    server.io().get(&pid).map_or((VfsPath::root(), None), |io| {
        (io.root.clone(), io.cwd.clone())
    })
}

/// Gives a forked child a copy of its parent's I/O context (descriptors,
/// working directory, root), as `Process::Fork`; the caller holds the
/// teams lock.
pub(crate) fn forked_locked(server: &Server, parent: i32, child: i32) {
    let mut io = server.io();
    if let Some(mut context) = io.get(&parent).cloned() {
        // The locks stay the parent's (see `lock_node`); a child runs the
        // parent's code at once, so it is never starting.
        context.locked.clear();
        context.starting = false;
        io.insert(child, context);
    }
}

/// `haiku_stat` as read from and written to guests.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct StatAbi {
    dev: i32,
    padding0: u32,
    ino: i64,
    mode: u32,
    nlink: i32,
    uid: u32,
    gid: u32,
    size: i64,
    rdev: i32,
    blksize: i32,
    atim: [i64; 2],
    mtim: [i64; 2],
    ctim: [i64; 2],
    crtim: [i64; 2],
    kind: u32,
    padding1: u32,
    blocks: i64,
}

const _: () = {
    use haiku_abi::haiku_stat as C;
    assert!(size_of::<StatAbi>() == size_of::<C>());
    assert!(offset_of!(StatAbi, dev) == offset_of!(C, st_dev));
    assert!(offset_of!(StatAbi, ino) == offset_of!(C, st_ino));
    assert!(offset_of!(StatAbi, mode) == offset_of!(C, st_mode));
    assert!(offset_of!(StatAbi, nlink) == offset_of!(C, st_nlink));
    assert!(offset_of!(StatAbi, uid) == offset_of!(C, st_uid));
    assert!(offset_of!(StatAbi, gid) == offset_of!(C, st_gid));
    assert!(offset_of!(StatAbi, size) == offset_of!(C, st_size));
    assert!(offset_of!(StatAbi, rdev) == offset_of!(C, st_rdev));
    assert!(offset_of!(StatAbi, blksize) == offset_of!(C, st_blksize));
    assert!(offset_of!(StatAbi, atim) == offset_of!(C, st_atim));
    assert!(offset_of!(StatAbi, mtim) == offset_of!(C, st_mtim));
    assert!(offset_of!(StatAbi, ctim) == offset_of!(C, st_ctim));
    assert!(offset_of!(StatAbi, crtim) == offset_of!(C, st_crtim));
    assert!(offset_of!(StatAbi, kind) == offset_of!(C, st_type));
    assert!(offset_of!(StatAbi, blocks) == offset_of!(C, st_blocks));
    assert!(size_of::<haiku_abi::haiku_timespec>() == size_of::<[i64; 2]>());
};

// SAFETY: integers and integer arrays, with the C layout's two padding
// gaps as fields (the asserts above pin it): no padding, every bit pattern
// valid.
unsafe impl Plain for StatAbi {}

impl StatAbi {
    fn new(stat: &Stat) -> Self {
        let time = |(sec, nsec): (i64, i64)| [sec, nsec];
        Self {
            dev: stat.dev,
            padding0: 0,
            ino: stat.ino,
            mode: stat.mode,
            nlink: stat.nlink,
            uid: stat.uid,
            gid: stat.gid,
            size: stat.size,
            rdev: stat.rdev,
            blksize: stat.blksize,
            atim: time(stat.atime),
            mtim: time(stat.mtime),
            ctim: time(stat.ctime),
            crtim: time(stat.crtime),
            kind: stat.kind,
            padding1: 0,
            blocks: stat.blocks,
        }
    }

    fn stat(&self) -> Stat {
        let time = |[sec, nsec]: [i64; 2]| (sec, nsec);
        Stat {
            dev: self.dev,
            ino: self.ino,
            mode: self.mode,
            nlink: self.nlink,
            uid: self.uid,
            gid: self.gid,
            size: self.size,
            rdev: self.rdev,
            blksize: self.blksize,
            atime: time(self.atim),
            mtime: time(self.mtim),
            ctime: time(self.ctim),
            crtime: time(self.crtim),
            kind: self.kind,
            blocks: self.blocks,
        }
    }
}

/// `haiku_fs_info` as written to guests.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct FsInfoAbi {
    dev: i32,
    padding0: u32,
    root: i64,
    flags: u32,
    padding1: u32,
    block_size: i64,
    io_size: i64,
    total_blocks: i64,
    free_blocks: i64,
    total_nodes: i64,
    free_nodes: i64,
    device_name: [u8; 128],
    volume_name: [u8; 256],
    fsh_name: [u8; 32],
}

const _: () = {
    use haiku_abi::haiku_fs_info as C;
    assert!(size_of::<FsInfoAbi>() == size_of::<C>());
    assert!(offset_of!(FsInfoAbi, dev) == offset_of!(C, dev));
    assert!(offset_of!(FsInfoAbi, root) == offset_of!(C, root));
    assert!(offset_of!(FsInfoAbi, flags) == offset_of!(C, flags));
    assert!(offset_of!(FsInfoAbi, block_size) == offset_of!(C, block_size));
    assert!(offset_of!(FsInfoAbi, io_size) == offset_of!(C, io_size));
    assert!(offset_of!(FsInfoAbi, total_blocks) == offset_of!(C, total_blocks));
    assert!(offset_of!(FsInfoAbi, free_blocks) == offset_of!(C, free_blocks));
    assert!(offset_of!(FsInfoAbi, total_nodes) == offset_of!(C, total_nodes));
    assert!(offset_of!(FsInfoAbi, free_nodes) == offset_of!(C, free_nodes));
    assert!(offset_of!(FsInfoAbi, device_name) == offset_of!(C, device_name));
    assert!(offset_of!(FsInfoAbi, volume_name) == offset_of!(C, volume_name));
    assert!(offset_of!(FsInfoAbi, fsh_name) == offset_of!(C, fsh_name));
};

// SAFETY: integers and byte arrays, with the C layout's two padding gaps
// as fields (the asserts above pin it): no padding, every bit pattern
// valid.
unsafe impl Plain for FsInfoAbi {}

/// `bytes` in a NUL-terminated array of `N` (cut to `N - 1`).
fn c_array<const N: usize>(bytes: &[u8]) -> [u8; N] {
    let mut array = [0u8; N];
    let length = bytes.len().min(N.saturating_sub(1));
    for (to, from) in array.iter_mut().zip(bytes.iter().take(length)) {
        *to = *from;
    }
    array
}

impl FsInfoAbi {
    fn new(info: &FsInfo) -> Self {
        Self {
            dev: info.dev,
            padding0: 0,
            root: info.root,
            flags: info.flags,
            padding1: 0,
            block_size: info.block_size,
            io_size: info.io_size,
            total_blocks: info.total_blocks,
            free_blocks: info.free_blocks,
            total_nodes: info.total_nodes,
            free_nodes: info.free_nodes,
            device_name: c_array(&info.device_name),
            volume_name: c_array(&info.volume_name),
            fsh_name: c_array(&info.fsh_name),
        }
    }
}

/// `haiku_dirent`'s header, as `haiku_dirent.h` lays it out (bindgen
/// cannot bind its flexible array): `d_dev` at 0, `d_pdev` at 4, `d_ino`
/// at 8, `d_pino` at 16, `d_reclen` at 24, `d_name` from 26.
mod dirent {
    pub(super) const DEV: usize = 0;
    pub(super) const INO: usize = 8;
    pub(super) const RECLEN: usize = 24;
    pub(super) const NAME: usize = 26;
}

/// Reads `length` bytes at `address`, refusing more than [`MAX_PATH`]
/// before allocating.
fn read_string(process: &Process, address: i64, length: usize) -> Result<Vec<u8>, Status> {
    if length > MAX_PATH {
        return Err(NAME_TOO_LONG);
    }
    let mut bytes = vec![0; length];
    process
        .read_bytes(size(address), &mut bytes)
        .map_err(|_| Status::BAD_ADDRESS)?;
    Ok(bytes)
}

/// Reads a `std::pair<const char*, size_t>` at `address`: the address and
/// size of a string.
fn read_pair(process: &Process, address: i64) -> Result<(i64, usize), Status> {
    let [pointer, length]: [u64; 2] = process
        .read(RemotePtr::new(size(address)))
        .map_err(|_| Status::BAD_ADDRESS)?;
    let pointer = i64::from_ne_bytes(pointer.to_ne_bytes());
    let length = usize::try_from(length).unwrap_or(usize::MAX);
    Ok((pointer, length))
}

/// Reads the string a pair at `address` describes.
fn read_pair_string(process: &Process, address: i64) -> Result<Vec<u8>, Status> {
    let (pointer, length) = read_pair(process, address)?;
    read_string(process, pointer, length)
}

/// Writes `bytes` and a NUL at `address`, if they fit in `capacity` bytes
/// (else `overflow`).
fn write_c_string(
    process: &Process,
    address: i64,
    capacity: usize,
    bytes: &[u8],
    overflow: Status,
) -> Result<(), Status> {
    if bytes.len() >= capacity {
        return Err(overflow);
    }
    let mut text = Vec::with_capacity(bytes.len() + 1);
    text.extend_from_slice(bytes);
    text.push(0);
    process
        .write_bytes(size(address), &text)
        .map_err(|_| Status::BAD_ADDRESS)
}

/// Runs one file-system call, or `None` if `call` is not one or the server
/// has no VFS.
pub(crate) fn dispatch(
    server: &Server,
    pid: i32,
    call: ServercallId,
    args: [i64; 6],
) -> Option<Result<i64, Status>> {
    server.vfs.as_ref()?;
    let [a1, a2, a3, a4, a5, a6] = args;
    let done = |r: Result<(), Status>| r.map(|()| 0);
    let flag = |word: i64| word & 0xff != 0;
    let ull = |word: i64| word.cast_unsigned();
    Some(match call {
        ServercallId::ReadFsInfo => done(read_fs_info(server, pid, int(a1), a2)),
        ServercallId::NextDevice => next_device(server, pid, a1),
        ServercallId::Mount => mount(server, pid, (a1, a2, a3), a5, size(a6)),
        ServercallId::Unmount => done(unmount(server, pid, a1, size(a2))),
        ServercallId::ReadStat => done(read_stat(
            server,
            pid,
            (int(a1), a2, size(a3), flag(a4)),
            a5,
            size(a6),
        )),
        ServercallId::WriteStat => done(write_stat(
            server,
            pid,
            (int(a1), a2, size(a3), flag(a4)),
            a5,
            uint(a6),
        )),
        ServercallId::TransformDirent => transform_dirent(server, pid, int(a1), a2, size(a3)),
        ServercallId::RegisterFd => done(register_fd(
            server,
            pid,
            int(a1),
            (int(a2), a3, size(a4), flag(a5)),
        )),
        ServercallId::RegisterFd1 => done(register_fd1(
            server,
            pid,
            int(a1),
            (ull(a2), ull(a3)),
            (a4, size(a5)),
        )),
        ServercallId::RegisterParentDirFd => done(register_parent_dir_fd(
            server,
            pid,
            (int(a1), int(a2)),
            (a3, size(a4)),
        )),
        ServercallId::RegisterDupFd => done(register_dup_fd(server, pid, int(a1), int(a2))),
        ServercallId::UnregisterFd => done(server.with_io(pid, |io| {
            io.fds.remove(&int(a1));
            io.locked.remove(&int(a1));
        })),
        ServercallId::LockNode => done(lock_node(server, pid, int(a1))),
        ServercallId::UnlockNode => done(unlock_node(server, pid, int(a1))),
        ServercallId::Setcwd => done(setcwd(server, pid, (int(a1), a2, size(a3)), flag(a4))),
        ServercallId::Getcwd => done(getcwd(server, pid, (a1, size(a2)), flag(a3))),
        ServercallId::ChangeRoot => done(change_root(server, pid, (a1, size(a2)), flag(a3))),
        ServercallId::GetRoot => done(get_root(server, pid, (a1, size(a2)))),
        ServercallId::NormalizePath => done(normalize_path(
            server,
            pid,
            (a1, size(a2), flag(a3)),
            (a4, size(a5)),
        )),
        ServercallId::VchrootExpandat => vchroot_expandat(
            server,
            pid,
            (int(a1), a2, size(a3), flag(a4)),
            (a5, size(a6)),
        ),
        ServercallId::GetAttrPath => done(get_attr_path(
            server,
            pid,
            (int(a1), a2, a3),
            (uint(a4), int(a5)),
            a6,
        )),
        ServercallId::RegisterAttrFd => done(register_attr_fd(
            server,
            pid,
            (int(a1), int(a2)),
            (a3, a4),
            flag(a5),
        )),
        ServercallId::StatAttr => done(stat_attr(server, pid, int(a1), (a2, size(a3)), a4)),
        ServercallId::ReadAttr => read_attr(
            server,
            pid,
            (int(a1), a2, size(a3)),
            ull(a4),
            (a5, size(a6)),
        ),
        ServercallId::WriteAttr => write_attr(
            server,
            pid,
            (int(a1), a2, uint(a3)),
            ull(a4),
            (a5, size(a6)),
        ),
        ServercallId::RemoveAttr => done(remove_attr(server, pid, int(a1), (a2, size(a3)))),
        ServercallId::Ioctl => done(ioctl(server, pid, int(a1), uint(a2), (a3, size(a4)))),
        ServercallId::GetExtendedTeamInfo => done(get_extended_team_info(
            server,
            pid,
            (int(a1), uint(a2)),
            (a3, size(a4)),
            a5,
        )),
        ServercallId::RegisterEntryRef => {
            done(register_entry_ref(server, pid, (ull(a1), ull(a2)), int(a3)))
        }
        ServercallId::RegisterEntryRefChild => done(register_entry_ref_child(
            server,
            pid,
            ((ull(a1), ull(a2)), (ull(a3), ull(a4))),
            (a5, size(a6)),
        )),
        ServercallId::GetEntryRef => {
            get_entry_ref(server, pid, (ull(a1), ull(a2)), (a3, a4), flag(a5))
        }
        _ => return None,
    })
}

/// What a guest path is relative to, and its root, from the I/O context.
fn path_base(
    server: &Server,
    pid: i32,
    fd: i32,
    input: &[u8],
) -> Result<(VfsPath, VfsPath), Status> {
    server.with_io(pid, |io| {
        let base = if input.first() == Some(&b'/') {
            io.root.clone()
        } else if fd == HAIKU_AT_FDCWD {
            // The C++ server logs this ("tried to access a VFS function
            // before registering its cwd") and refuses it.
            io.cwd.clone().ok_or(BAD_FD)?
        } else {
            io.fds.get(&fd).cloned().ok_or(BAD_FD)?
        };
        Ok((io.root.clone(), base))
    })?
}

/// The VFS path a guest names with `input` relative to `fd` (the C++
/// `ReadDirFd`), and the caller's root.
fn guest_path(
    server: &Server,
    pid: i32,
    fd: i32,
    input: &[u8],
    follow: bool,
) -> Result<(VfsPath, VfsPath), Status> {
    let (root, base) = path_base(server, pid, fd, input)?;
    let path = server.vfs()?.lookup(&root, &base, input, follow)?;
    Ok((root, path))
}

/// The caller's root.
fn root_of(server: &Server, pid: i32) -> Result<VfsPath, Status> {
    server.with_io(pid, |io| io.root.clone())
}

/// The path behind descriptor `fd`.
fn fd_path(server: &Server, pid: i32, fd: i32) -> Result<VfsPath, Status> {
    server.with_io(pid, |io| io.fds.get(&fd).cloned().ok_or(BAD_FD))?
}

/// Remembers `path` as an entry ref if it exists.
fn remember(server: &Server, root: &VfsPath, path: &VfsPath) -> Result<(), Status> {
    let vfs = server.vfs()?;
    let stat = vfs.read_stat(root, path.clone(), true)?;
    vfs.register_ref(ref_key(stat.dev, stat.ino), path.clone());
    Ok(())
}

fn read_fs_info(server: &Server, pid: i32, dev: i32, address: i64) -> Result<(), Status> {
    let info = server.vfs()?.fs_info(dev).ok_or(Status::BAD_VALUE)?;
    write(&caller(server, pid)?, address, &FsInfoAbi::new(&info))
}

fn next_device(server: &Server, pid: i32, address: i64) -> Result<i64, Status> {
    let process = caller(server, pid)?;
    let cookie: i32 = process
        .read(RemotePtr::new(size(address)))
        .map_err(|_| Status::BAD_ADDRESS)?;
    if cookie == -1 {
        return Err(Status::BAD_VALUE);
    }
    let (id, next) = server.vfs()?.next_device(cookie).ok_or(Status::BAD_VALUE)?;
    write(&process, address, &next)?;
    Ok(i64::from(id))
}

/// `B_NOT_ALLOWED` unless the caller's effective user is the guest's
/// root: the check `fs/vfs.cpp:_user_mount`, `_user_unmount` and
/// `_user_change_root` make before anything else (`geteuid() != 0`).
fn require_root(server: &Server, pid: i32) -> Result<(), Status> {
    let euid = server
        .teams()
        .team(TeamId(pid))
        .ok_or(Status::NOT_ALLOWED)?
        .ids
        .euid;
    if euid == 0 {
        Ok(())
    } else {
        Err(Status::NOT_ALLOWED)
    }
}

fn mount(
    server: &Server,
    pid: i32,
    (path, device, fs): (i64, i64, i64),
    args: i64,
    args_size: usize,
) -> Result<i64, Status> {
    require_root(server, pid)?;
    let process = caller(server, pid)?;
    let path = read_pair_string(&process, path)?;
    // The device is read (an error if unreadable) and, as in the C++
    // server, unused.
    read_pair_string(&process, device)?;
    let fs = read_pair_string(&process, fs)?;
    let args = read_string(&process, args, args_size)?;
    let (root, path) = guest_path(server, pid, HAIKU_AT_FDCWD, &path, true)?;
    let mounted = server.vfs()?.mount(&root, path, &fs, &args)?;
    // Announced after the VFS call returned, with no lock held (the G1
    // deadlock: see `node_monitor`).
    server.nodes.mounted(
        mounted.device,
        (mounted.parent_device, mounted.parent_directory),
    );
    Ok(i64::from(mounted.device))
}

fn unmount(server: &Server, pid: i32, path: i64, length: usize) -> Result<(), Status> {
    require_root(server, pid)?;
    let path = read_string(&caller(server, pid)?, path, length)?;
    let (root, path) = guest_path(server, pid, HAIKU_AT_FDCWD, &path, true)?;
    let device = server.vfs()?.unmount(&root, path)?;
    server.nodes.unmounted(device);
    Ok(())
}

fn read_stat(
    server: &Server,
    pid: i32,
    (fd, path, length, follow): (i32, i64, usize, bool),
    address: i64,
    stat_size: usize,
) -> Result<(), Status> {
    if stat_size > size_of::<StatAbi>() {
        return Err(Status::BAD_VALUE);
    }
    let process = caller(server, pid)?;
    let input = read_string(&process, path, length)?;
    let (root, path) = guest_path(server, pid, fd, &input, follow)?;
    let stat = server.vfs()?.read_stat(&root, path, follow)?;
    let abi = StatAbi::new(&stat);
    // Only the size the guest asked for is written.
    let mut bytes = [0u8; size_of::<StatAbi>()];
    stat_bytes(&abi, &mut bytes);
    process
        .write_bytes(size(address), bytes.get(..stat_size).unwrap_or_default())
        .map_err(|_| Status::BAD_ADDRESS)
}

/// The bytes of a stat as the guest lays it out.
fn stat_bytes(abi: &StatAbi, out: &mut [u8; size_of::<StatAbi>()]) {
    let mut put = |offset: usize, bytes: &[u8]| {
        if let Some(slot) = out.get_mut(offset..offset + bytes.len()) {
            slot.copy_from_slice(bytes);
        }
    };
    put(offset_of!(StatAbi, dev), &abi.dev.to_ne_bytes());
    put(offset_of!(StatAbi, ino), &abi.ino.to_ne_bytes());
    put(offset_of!(StatAbi, mode), &abi.mode.to_ne_bytes());
    put(offset_of!(StatAbi, nlink), &abi.nlink.to_ne_bytes());
    put(offset_of!(StatAbi, uid), &abi.uid.to_ne_bytes());
    put(offset_of!(StatAbi, gid), &abi.gid.to_ne_bytes());
    put(offset_of!(StatAbi, size), &abi.size.to_ne_bytes());
    put(offset_of!(StatAbi, rdev), &abi.rdev.to_ne_bytes());
    put(offset_of!(StatAbi, blksize), &abi.blksize.to_ne_bytes());
    for (offset, [sec, nsec]) in [
        (offset_of!(StatAbi, atim), abi.atim),
        (offset_of!(StatAbi, mtim), abi.mtim),
        (offset_of!(StatAbi, ctim), abi.ctim),
        (offset_of!(StatAbi, crtim), abi.crtim),
    ] {
        put(offset, &sec.to_ne_bytes());
        put(offset + 8, &nsec.to_ne_bytes());
    }
    put(offset_of!(StatAbi, kind), &abi.kind.to_ne_bytes());
    put(offset_of!(StatAbi, blocks), &abi.blocks.to_ne_bytes());
}

fn write_stat(
    server: &Server,
    pid: i32,
    (fd, path, length, follow): (i32, i64, usize, bool),
    address: i64,
    mask: u32,
) -> Result<(), Status> {
    let process = caller(server, pid)?;
    let input = read_string(&process, path, length)?;
    let wanted: StatAbi = process
        .read(RemotePtr::new(size(address)))
        .map_err(|_| Status::BAD_ADDRESS)?;
    let (root, path) = guest_path(server, pid, fd, &input, follow)?;
    let change = StatChange::new(&wanted.stat(), mask);
    server.vfs()?.write_stat(&root, path, follow, &change)
}

fn transform_dirent(
    server: &Server,
    pid: i32,
    fd: i32,
    address: i64,
    length: usize,
) -> Result<i64, Status> {
    if !(dirent::NAME + 1..=MAX_DIRENT).contains(&length) {
        return Err(Status::BAD_VALUE);
    }
    let process = caller(server, pid)?;
    let mut entry = vec![0u8; length];
    process
        .read_bytes(size(address), &mut entry)
        .map_err(|_| Status::BAD_ADDRESS)?;
    let dir = fd_path(server, pid, fd)?;
    let root = root_of(server, pid)?;
    let name = entry.get(dirent::NAME..).unwrap_or_default();
    let name = name
        .iter()
        .position(|&b| b == 0)
        .map_or(name, |end| name.get(..end).unwrap_or_default());
    let name_length = name.len();
    let (dev, ino, shown) = server.vfs()?.dirent(&root, &dir, name)?;
    let mut shrink = 0usize;
    if let Some(shown) = shown {
        // An attribute's name, never longer than its file's: written over
        // it, the record shortened by the difference (as the C++ server).
        let shown = shown.get(..name_length).unwrap_or(&shown);
        shrink = name_length - shown.len();
        if let Some(slot) = entry.get_mut(dirent::NAME..dirent::NAME + shown.len() + 1)
            && let Some((last, rest)) = slot.split_last_mut()
        {
            rest.copy_from_slice(shown);
            *last = 0;
        }
    }
    let mut put = |offset: usize, bytes: &[u8]| {
        if let Some(slot) = entry.get_mut(offset..offset + bytes.len()) {
            slot.copy_from_slice(bytes);
        }
    };
    put(dirent::DEV, &dev.to_ne_bytes());
    put(dirent::INO, &ino.to_ne_bytes());
    let reclen = entry
        .get(dirent::RECLEN..dirent::RECLEN + 2)
        .and_then(|b| <[u8; 2]>::try_from(b).ok())
        .map_or(0, u16::from_ne_bytes);
    let reclen = usize::from(reclen).saturating_sub(shrink).min(length);
    if let (Ok(short), Some(slot)) = (
        u16::try_from(reclen),
        entry.get_mut(dirent::RECLEN..dirent::RECLEN + 2),
    ) {
        slot.copy_from_slice(&short.to_ne_bytes());
    }
    process
        .write_bytes(size(address), entry.get(..reclen).unwrap_or_default())
        .map_err(|_| Status::BAD_ADDRESS)?;
    i64::try_from(reclen).map_err(|_| Status::BAD_VALUE)
}

fn register_fd(
    server: &Server,
    pid: i32,
    fd: i32,
    (parent, path, length, follow): (i32, i64, usize, bool),
) -> Result<(), Status> {
    let input = read_string(&caller(server, pid)?, path, length)?;
    let (root, path) = guest_path(server, pid, parent, &input, follow)?;
    refuse_locked(server, pid, fd)?;
    server.with_io(pid, |io| io.register(fd, path.clone()))??;
    remember(server, &root, &path)
}

fn register_fd1(
    server: &Server,
    pid: i32,
    fd: i32,
    key: (u64, u64),
    (name, length): (i64, usize),
) -> Result<(), Status> {
    let mut path = server.vfs()?.entry_ref(key).ok_or(ENTRY_NOT_FOUND)?;
    let name = read_string(&caller(server, pid)?, name, length)?;
    if !name.is_empty() && name != b"." {
        path = path.join(&name)?;
    }
    refuse_locked(server, pid, fd)?;
    server.with_io(pid, |io| io.register(fd, path))?
}

/// The node behind team `pid`'s descriptor `fd`; `B_FILE_ERROR` when it has
/// no such descriptor.
fn node_of(server: &Server, pid: i32, fd: i32) -> Result<NodeKey, Status> {
    use std::os::unix::fs::MetadataExt;
    let file = std::fs::File::from(
        caller(server, pid)?
            .duplicate_fd(fd)
            .map_err(|_| FILE_ERROR)?,
    );
    let metadata = file.metadata().map_err(|_| FILE_ERROR)?;
    Ok((metadata.dev(), metadata.ino()))
}

/// Whether some team's descriptor locked `key`.
fn locked_by_anyone(contexts: &IoContexts, key: NodeKey) -> bool {
    contexts
        .values()
        .any(|io| io.locked.values().any(|&k| k == key))
}

/// `B_BUSY` when the node a team just opened as `fd` is locked: as the
/// system's kernel refuses a new file or directory descriptor for a locked
/// node (`fs/vfs.cpp:get_new_fd`, `mandatory_locked_by`). The guest then
/// closes it. Costs nothing while no node is locked.
fn refuse_locked(server: &Server, pid: i32, fd: i32) -> Result<(), Status> {
    let any = server.io().values().any(|io| !io.locked.is_empty());
    if !any {
        return Ok(());
    }
    match node_of(server, pid, fd) {
        Ok(key) if locked_by_anyone(&server.io(), key) => Err(Status::from_code(B_BUSY)),
        _ => Ok(()),
    }
}

/// `_kern_lock_node`: locks the node behind `fd` for that descriptor, as
/// `fs/vfs.cpp:common_lock_node`: `B_BUSY` if any descriptor (this one
/// included) holds it already, `B_FILE_ERROR` for a bad descriptor. While
/// it is locked, no descriptor can be opened on it (`refuse_locked`). The
/// lock goes when the descriptor is closed (`unregister_fd`) or the team
/// goes.
///
/// The kernel binds the lock to the open file description, which `dup`
/// and `fork` share; here it is bound to the team's descriptor number: a
/// duplicate cannot unlock it, closing the locking number releases it even
/// while a duplicate is open, and a forked child does not hold it.
fn lock_node(server: &Server, pid: i32, fd: i32) -> Result<(), Status> {
    let key = node_of(server, pid, fd)?;
    let teams = server.teams();
    if teams.team(TeamId(pid)).is_none() {
        return Err(Status::BAD_VALUE);
    }
    let mut io = server.io();
    drop(teams);
    if locked_by_anyone(&io, key) {
        return Err(Status::from_code(B_BUSY));
    }
    let context = io.entry(pid).or_default();
    if context.locked.len() >= MAX_FDS {
        return Err(Status::from_code(B_NO_MEMORY));
    }
    context.locked.insert(fd, key);
    Ok(())
}

/// `_kern_unlock_node`, as `fs/vfs.cpp:common_unlock_node`: `B_BAD_VALUE`
/// unless this descriptor locked the node, `B_FILE_ERROR` for a bad
/// descriptor.
fn unlock_node(server: &Server, pid: i32, fd: i32) -> Result<(), Status> {
    let key = node_of(server, pid, fd)?;
    server.with_io(pid, |io| {
        if io.locked.get(&fd) == Some(&key) {
            io.locked.remove(&fd);
            Ok(())
        } else {
            Err(Status::BAD_VALUE)
        }
    })?
}

fn register_parent_dir_fd(
    server: &Server,
    pid: i32,
    (fd, original): (i32, i32),
    (name, capacity): (i64, usize),
) -> Result<(), Status> {
    let path = fd_path(server, pid, original)?;
    let parent = path.parent();
    let leaf = path.file_name().unwrap_or_default();
    write_c_string(&caller(server, pid)?, name, capacity, leaf, BUFFER_OVERFLOW)?;
    server.with_io(pid, |io| io.register(fd, parent.clone()))??;
    // As the C++ server, the stat's failure is not the call's.
    let _ = remember(server, &root_of(server, pid)?, &parent);
    Ok(())
}

fn register_dup_fd(server: &Server, pid: i32, fd: i32, old: i32) -> Result<(), Status> {
    server.with_io(pid, |io| {
        let path = io.fds.get(&old).cloned().ok_or(BAD_FD)?;
        io.register(fd, path)
    })?
}

fn setcwd(
    server: &Server,
    pid: i32,
    (fd, path, length): (i32, i64, usize),
    respect_chroot: bool,
) -> Result<(), Status> {
    let input = read_string(&caller(server, pid)?, path, length)?;
    let cwd = if respect_chroot {
        guest_path(server, pid, fd, &input, true)?.1
    } else {
        // The loader's, at start-up: a VFS path as it is.
        if fd != HAIKU_AT_FDCWD {
            return Err(Status::BAD_VALUE);
        }
        VfsPath::parse(&input)?
    };
    server.with_io(pid, |io| {
        // Outside a new team's start, a path taken as it is must be inside
        // the team's root: a working directory outside it would let
        // relative paths leave a chroot.
        if !respect_chroot && !io.starting && !cwd.starts_with(&io.root) {
            return Err(Status::NOT_ALLOWED);
        }
        io.starting = false;
        io.cwd = Some(cwd);
        Ok(())
    })?
}

fn getcwd(
    server: &Server,
    pid: i32,
    (buffer, capacity): (i64, usize),
    respect_chroot: bool,
) -> Result<(), Status> {
    let (cwd, root) = server.with_io(pid, |io| (io.cwd.clone(), io.root.clone()))?;
    let text = match (cwd, respect_chroot) {
        (Some(cwd), true) => cwd.relative_to_root(&root).as_bytes().to_vec(),
        (Some(cwd), false) => cwd.as_bytes().to_vec(),
        (None, true) => b"/".to_vec(),
        (None, false) => Vec::new(),
    };
    write_c_string(
        &caller(server, pid)?,
        buffer,
        capacity,
        &text,
        BUFFER_OVERFLOW,
    )
}

fn change_root(
    server: &Server,
    pid: i32,
    (path, length): (i64, usize),
    respect_chroot: bool,
) -> Result<(), Status> {
    // With `respectChroot`, the guest's chroot: `_user_change_root`, root
    // only, the path inside the current root. Without it, the loader's own
    // call, which sets a new team's root as it was told on the host: taken
    // as it is only while the new team starts (see `team_started_locked`),
    // before any guest code runs. After that, as when an `exec` hands the
    // root over, it may only name the root the team has (else
    // B_NOT_ALLOWED): the flag is the caller's, and any VFS path would
    // leave a chroot.
    if respect_chroot {
        require_root(server, pid)?;
    }
    let input = read_string(&caller(server, pid)?, path, length)?;
    if respect_chroot {
        let (_, root) = guest_path(server, pid, HAIKU_AT_FDCWD, &input, true)?;
        server.with_io(pid, |io| {
            io.root = root.clone();
            io.cwd = Some(root);
        })
    } else {
        let root = VfsPath::parse(&input)?;
        server.with_io(pid, |io| {
            if !io.starting && root != io.root {
                return Err(Status::NOT_ALLOWED);
            }
            io.root = root;
            Ok(())
        })?
    }
}

fn get_root(server: &Server, pid: i32, (buffer, capacity): (i64, usize)) -> Result<(), Status> {
    let root = root_of(server, pid)?;
    write_c_string(
        &caller(server, pid)?,
        buffer,
        capacity,
        root.as_bytes(),
        BUFFER_OVERFLOW,
    )
}

fn normalize_path(
    server: &Server,
    pid: i32,
    (path, length, follow): (i64, usize, bool),
    (buffer, capacity): (i64, usize),
) -> Result<(), Status> {
    let process = caller(server, pid)?;
    let input = read_string(&process, path, length)?;
    let (root, path) = guest_path(server, pid, HAIKU_AT_FDCWD, &input, follow)?;
    let shown = path.relative_to_root(&root);
    write_c_string(
        &process,
        buffer,
        capacity,
        shown.as_bytes(),
        BUFFER_OVERFLOW,
    )
}

fn vchroot_expandat(
    server: &Server,
    pid: i32,
    (fd, path, length, follow): (i32, i64, usize, bool),
    (buffer, capacity): (i64, usize),
) -> Result<i64, Status> {
    let process = caller(server, pid)?;
    let input = read_string(&process, path, length)?;
    let (root, path) = guest_path(server, pid, fd, &input, follow)?;
    let host = server.vfs()?.host_path(&root, path, follow)?;
    write_c_string(&process, buffer, capacity, &host.path, NAME_TOO_LONG)?;
    if host.exists {
        Ok(0)
    } else {
        Err(ENTRY_NOT_FOUND)
    }
}

fn register_entry_ref(server: &Server, pid: i32, key: (u64, u64), fd: i32) -> Result<(), Status> {
    let path = fd_path(server, pid, fd)?;
    server.vfs()?.register_ref(key, path);
    Ok(())
}

fn register_entry_ref_child(
    server: &Server,
    pid: i32,
    (parent, key): ((u64, u64), (u64, u64)),
    (name, length): (i64, usize),
) -> Result<(), Status> {
    let name = read_string(&caller(server, pid)?, name, length)?;
    let vfs = server.vfs()?;
    let path = vfs.entry_ref(parent).ok_or(ENTRY_NOT_FOUND)?.join(&name)?;
    vfs.register_ref(key, path);
    Ok(())
}

fn get_entry_ref(
    server: &Server,
    pid: i32,
    key: (u64, u64),
    (name, path_pair): (i64, i64),
    follow: bool,
) -> Result<i64, Status> {
    let process = caller(server, pid)?;
    let name = read_pair_string(&process, name)?;
    let root = root_of(server, pid)?;
    let vfs = server.vfs()?;
    let mut path = vfs.entry_ref(key).ok_or(ENTRY_NOT_FOUND)?;
    if !name.is_empty() && name != b"." {
        path = path.join(&name)?;
        if follow {
            path = vfs.real_path(&root, path);
        }
    }
    let text = path.relative_to_root(&root);
    let (buffer, capacity) = read_pair(&process, path_pair)?;
    write_c_string(&process, buffer, capacity, text.as_bytes(), BUFFER_OVERFLOW)?;
    i64::try_from(text.as_bytes().len() + 1).map_err(|_| Status::BAD_VALUE)
}

/// `haiku_attr_info` as read from and written to guests.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct AttrInfoAbi {
    kind: u32,
    padding: u32,
    size: i64,
}

const _: () = {
    use haiku_abi::haiku_attr_info as C;
    assert!(size_of::<AttrInfoAbi>() == size_of::<C>());
    assert!(offset_of!(AttrInfoAbi, kind) == offset_of!(C, type_));
    assert!(offset_of!(AttrInfoAbi, size) == offset_of!(C, size));
};

// SAFETY: integers, with the C layout's padding gap as a field (the asserts
// above pin it): no padding, every bit pattern valid.
unsafe impl Plain for AttrInfoAbi {}

fn get_attr_path(
    server: &Server,
    pid: i32,
    (fd, path, name): (i32, i64, i64),
    (kind, open_mode): (u32, i32),
    host_pair: i64,
) -> Result<(), Status> {
    let process = caller(server, pid)?;
    let input = read_pair_string(&process, path)?;
    let name = read_pair_string(&process, name)?;
    let create = open_mode & HAIKU_O_CREAT != 0;
    // The system never follows a link when opening an attribute.
    let (root, path) = guest_path(server, pid, fd, &input, false)?;
    let vfs = server.vfs()?;
    let attribute = vfs.attribute_path(&root, path, &name, kind, create)?;
    let host = vfs.host_path(&root, attribute, false)?;
    if !host.exists && !create {
        return Err(ENTRY_NOT_FOUND);
    }
    let (buffer, capacity) = read_pair(&process, host_pair)?;
    write_c_string(&process, buffer, capacity, &host.path, NAME_TOO_LONG)
}

fn register_attr_fd(
    server: &Server,
    pid: i32,
    (fd, parent): (i32, i32),
    (path, name): (i64, i64),
    follow: bool,
) -> Result<(), Status> {
    let process = caller(server, pid)?;
    let input = read_pair_string(&process, path)?;
    let name = read_pair_string(&process, name)?;
    let (root, path) = guest_path(server, pid, parent, &input, follow)?;
    let attribute = server.vfs()?.attribute_path(&root, path, &name, 0, false)?;
    server.with_io(pid, |io| io.register(fd, attribute))?
}

fn stat_attr(
    server: &Server,
    pid: i32,
    fd: i32,
    (name, length): (i64, usize),
    address: i64,
) -> Result<(), Status> {
    let process = caller(server, pid)?;
    let name = read_string(&process, name, length)?;
    let given: AttrInfoAbi = process
        .read(RemotePtr::new(size(address)))
        .map_err(|_| Status::BAD_ADDRESS)?;
    let path = fd_path(server, pid, fd)?;
    let info = server.vfs()?.stat_attribute(path, &name)?;
    let out = AttrInfoAbi {
        // Without a type file the C++ server leaves the guest's value.
        kind: info.kind.unwrap_or(given.kind),
        padding: given.padding,
        size: info.size,
    };
    write(&process, address, &out)
}

fn read_attr(
    server: &Server,
    pid: i32,
    (fd, name, length): (i32, i64, usize),
    position: u64,
    (buffer, capacity): (i64, usize),
) -> Result<i64, Status> {
    let process = caller(server, pid)?;
    let name = read_string(&process, name, length)?;
    let path = fd_path(server, pid, fd)?;
    let data = server
        .vfs()?
        .read_attribute(path, &name, position, capacity)?;
    process
        .write_bytes(size(buffer), &data)
        .map_err(|_| Status::BAD_ADDRESS)?;
    i64::try_from(data.len()).map_err(|_| Status::BAD_VALUE)
}

fn write_attr(
    server: &Server,
    pid: i32,
    (fd, name, kind): (i32, i64, u32),
    position: u64,
    (buffer, length): (i64, usize),
) -> Result<i64, Status> {
    if length > MAX_ATTR_SIZE {
        return Err(Status::from_code(B_NO_MEMORY));
    }
    let process = caller(server, pid)?;
    let path = fd_path(server, pid, fd)?;
    let name = read_pair_string(&process, name)?;
    let mut data = vec![0u8; length];
    process
        .read_bytes(size(buffer), &mut data)
        .map_err(|_| Status::BAD_ADDRESS)?;
    let written = server
        .vfs()?
        .write_attribute(path, &name, kind, position, &data)?;
    i64::try_from(written).map_err(|_| Status::BAD_VALUE)
}

fn remove_attr(
    server: &Server,
    pid: i32,
    fd: i32,
    (name, length): (i64, usize),
) -> Result<(), Status> {
    let name = read_string(&caller(server, pid)?, name, length)?;
    let path = fd_path(server, pid, fd)?;
    server.vfs()?.remove_attribute(path, &name)
}

#[cfg(test)]
mod tests {
    use hyclone_kernel::{GuestIds, TeamId, ThreadId};
    use hyclone_vfs::VfsPath;

    use hyclone_vfs::Activation;

    use super::{activation_changes, forked_locked, team_name};

    #[test]
    fn team_names_are_taken_as_the_cxx_server_takes_them() {
        assert_eq!(team_name(b"/boot/system/bin/bash -l\0"), b"bash");
        assert_eq!(team_name(b"app\0/x"), b"app");
        assert_eq!(team_name(b"a\\ b/c d"), b"c");
        assert_eq!(team_name(b""), b"");
    }
    use crate::server::Server;

    /// A request at guest address `base` with items (type, name offset).
    fn request(items: &[(u32, u64)], tail: &[u8]) -> Vec<u8> {
        let mut buffer = vec![0u8; 8 + 40 * items.len()];
        buffer[..4].copy_from_slice(&u32::try_from(items.len()).unwrap().to_ne_bytes());
        for (index, (kind, name)) in items.iter().enumerate() {
            let item = 8 + 40 * index;
            buffer[item..item + 4].copy_from_slice(&kind.to_ne_bytes());
            buffer[item + 32..item + 40]
                .copy_from_slice(&0x1000u64.wrapping_add(*name).to_ne_bytes());
        }
        buffer.extend_from_slice(tail);
        buffer
    }

    #[test]
    fn activation_requests_are_checked_before_use() {
        let names = b"a.hpkg\0b.hpkg\0";
        // Three items: the names start at 8 + 3 * 40.
        let ok = request(&[(0, 128), (2, 135), (9, 128)], names);
        assert_eq!(
            activation_changes(&ok, 0x1000).unwrap(),
            vec![
                (Activation::Activate, b"a.hpkg".to_vec()),
                (Activation::Reactivate, b"b.hpkg".to_vec()),
            ]
        );
        // Too short for its count, or for the count itself.
        let mut short = request(&[(0, 0)], b"");
        short[..4].copy_from_slice(&u32::MAX.to_ne_bytes());
        assert!(activation_changes(&short, 0x1000).is_err());
        assert!(activation_changes(&[0, 0], 0x1000).is_err());
        // A name before the request, past it, or without its NUL.
        for bad in [
            request(&[(0, u64::MAX - 0x1000 + 1)], names),
            request(&[(0, 4096)], names),
            request(&[(0, 48)], b"abc"),
        ] {
            assert!(activation_changes(&bad, 0x1000).is_err());
        }
        // An address below the request wraps to nothing valid.
        assert!(activation_changes(&ok, 0x2000).is_err());
    }

    #[test]
    fn a_forked_child_gets_a_copy_and_a_removed_team_loses_its_own() {
        let server = Server::new(1);
        {
            let mut teams = server.teams();
            for pid in [40, 41] {
                teams.add_team(TeamId(pid), GuestIds::default());
                teams.add_thread(TeamId(pid), ThreadId(pid));
            }
        }
        let cwd = VfsPath::parse(b"/boot").unwrap();
        server
            .with_io(40, |io| {
                io.cwd = Some(cwd.clone());
                io.register(3, cwd.clone())
            })
            .unwrap()
            .unwrap();
        forked_locked(&server, 40, 41);
        let child = server.io().get(&41).cloned().unwrap();
        assert_eq!(child.cwd, Some(cwd.clone()));
        assert_eq!(child.fds.get(&3), Some(&cwd));
        // The copy is the child's own.
        server.with_io(41, |io| io.fds.clear()).unwrap();
        assert!(server.io().get(&40).unwrap().fds.contains_key(&3));

        let mut teams = server.teams();
        drop(server.remove_team_locked(&mut teams, 40));
        drop(teams);
        assert!(server.io().get(&40).is_none());
        // A removed team cannot get a context back.
        assert!(server.with_io(40, |_| ()).is_err());
    }
}

/// `B_TEAM_INFO_BASIC`.
const TEAM_INFO_BASIC: u32 = 0x01;

/// A team's name from its arguments, as the C++ `Process::GetName`: the
/// first argument (up to an unescaped space), from after its last
/// unescaped `/`.
fn team_name(args: &[u8]) -> Vec<u8> {
    let mut name = Vec::new();
    let mut escaped = false;
    for &byte in args {
        if byte == 0 {
            break;
        }
        if escaped {
            escaped = false;
        } else {
            if byte == b'\\' {
                escaped = true;
            }
            if byte == b' ' {
                break;
            }
            if byte == b'/' {
                name.clear();
            }
        }
        name.push(byte);
    }
    if name.first() == Some(&b'/') {
        let last = name.iter().rposition(|&b| b == b'/').unwrap_or(0);
        name = name.get(last + 1..).unwrap_or_default().to_vec();
    }
    name
}

/// The process group and session of host process `pid`, from
/// `/proc/<pid>/stat` (`server_fill_extended_team_info`), or 0s.
fn group_and_session(pid: i32) -> (i32, i32) {
    use std::io::Read;
    let mut text = Vec::new();
    let read = std::fs::File::open(format!("/proc/{pid}/stat"))
        .and_then(|f| f.take(4096).read_to_end(&mut text));
    if read.is_err() {
        return (0, 0);
    }
    // After the name, in parentheses: state, ppid, pgrp, session.
    let rest = text
        .iter()
        .rposition(|&b| b == b')')
        .and_then(|end| text.get(end + 1..))
        .unwrap_or_default();
    let fields: Vec<i32> = rest
        .split(|b| b.is_ascii_whitespace())
        .filter(|f| !f.is_empty())
        .skip(2)
        .take(2)
        .map(|f| {
            std::str::from_utf8(f)
                .ok()
                .and_then(|f| f.parse().ok())
                .unwrap_or(0)
        })
        .collect();
    match fields.as_slice() {
        [group, session] => (*group, *session),
        _ => (0, 0),
    }
}

/// `get_extended_team_info`: a flat message with the team's id, name,
/// process group, session, ids and working directory (`B_TEAM_INFO_BASIC`;
/// no other flag adds anything, as in the C++ server). The size needed is
/// written first; a buffer too small is `B_BUFFER_OVERFLOW`. The working
/// directory is remembered as an entry ref.
fn get_extended_team_info(
    server: &Server,
    pid: i32,
    (team, flags): (i32, u32),
    (address, capacity): (i64, usize),
    size_needed: i64,
) -> Result<(), Status> {
    let target = if team == B_CURRENT_TEAM { pid } else { team };
    let mut message = KMessage::new(0);
    if flags & TEAM_INFO_BASIC != 0 {
        let (ids, args) = {
            let teams = server.teams();
            let found = teams.team(TeamId(target)).ok_or(Status::BAD_TEAM_ID)?;
            (found.ids, found.info.args)
        };
        let cwd = server.with_io(target, |io| io.cwd.clone())?;
        let (group, session) = group_and_session(target);
        let guest = |id: u32| i32::from_ne_bytes(id.to_ne_bytes());
        message.add_i32(b"id", target);
        message.add_string(b"name", &team_name(&args));
        message.add_i32(b"process group", group);
        message.add_i32(b"session", session);
        message.add_i32(b"uid", guest(ids.uid));
        message.add_i32(b"gid", guest(ids.gid));
        message.add_i32(b"euid", guest(ids.euid));
        message.add_i32(b"egid", guest(ids.egid));
        let cwd = cwd.ok_or(ENTRY_NOT_FOUND)?;
        let root = root_of(server, target)?;
        let vfs = server.vfs()?;
        let stat = vfs.read_stat(&root, cwd.clone(), true)?;
        vfs.register_ref(ref_key(stat.dev, stat.ino), cwd);
        message.add_i32(b"cwd device", stat.dev);
        message.add_i64(b"cwd directory", stat.ino);
    } else {
        server
            .teams()
            .team(TeamId(target))
            .ok_or(Status::BAD_TEAM_ID)?;
    }
    let process = caller(server, pid)?;
    let bytes = message.bytes();
    let needed = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    write(&process, size_needed, &needed)?;
    if bytes.len() > capacity {
        return Err(BUFFER_OVERFLOW);
    }
    process
        .write_bytes(size(address), bytes)
        .map_err(|_| Status::BAD_ADDRESS)
}

/// The largest `ioctl` buffer read (`B_NO_MEMORY` beyond; the C++ server
/// allocates whatever size the guest names).
pub const MAX_IOCTL_BUFFER: usize = 1 << 20;

/// packagefs's operations (`fs/packagefs.h`): after `B_DEVICE_OP_CODES_END`
/// (9999).
mod package_ops {
    /// `PACKAGE_FS_OPERATION_GET_VOLUME_INFO`.
    pub(super) const GET_VOLUME_INFO: u32 = 10_000;
    /// `PACKAGE_FS_OPERATION_GET_PACKAGE_INFOS`.
    pub(super) const GET_PACKAGE_INFOS: u32 = 10_001;
    /// `PACKAGE_FS_OPERATION_CHANGE_ACTIVATION`.
    pub(super) const CHANGE_ACTIVATION: u32 = 10_002;

    /// `PackageFSVolumeInfo` (one directory), x86-64 offsets:
    /// `mountType`, `rootDeviceID`, `rootDirectoryID`,
    /// `packagesDirectoryCount`, then `packagesDirectoryInfos[0]`'s
    /// `deviceID` and `nodeID`.
    pub(super) mod volume_info {
        pub(in super::super) const MOUNT_TYPE: usize = 0;
        pub(in super::super) const ROOT_DEVICE: usize = 4;
        pub(in super::super) const ROOT_DIRECTORY: usize = 8;
        pub(in super::super) const COUNT: usize = 16;
        pub(in super::super) const DEVICE: usize = 24;
        pub(in super::super) const NODE: usize = 32;
        pub(in super::super) const SIZE: usize = 40;
    }

    /// `PackageFSGetPackageInfosRequest`: `bufferSize`, `packageCount`,
    /// then `PackageFSPackageInfo`s of 32 bytes: `packageDeviceID`,
    /// `directoryDeviceID`, `packageNodeID`, `directoryNodeID`, `name`.
    pub(super) mod package_infos {
        pub(in super::super) const BUFFER_SIZE: usize = 0;
        pub(in super::super) const COUNT: usize = 4;
        pub(in super::super) const INFOS: usize = 8;
        pub(in super::super) const INFO_SIZE: usize = 32;
        pub(in super::super) const PACKAGE_DEVICE: usize = 0;
        pub(in super::super) const DIRECTORY_DEVICE: usize = 4;
        pub(in super::super) const PACKAGE_NODE: usize = 8;
        pub(in super::super) const DIRECTORY_NODE: usize = 16;
        pub(in super::super) const NAME: usize = 24;
        /// The request with one info, the least the C++ server accepts.
        pub(in super::super) const SIZE: usize = 40;
    }

    /// `PackageFSActivationChangeRequest`: `itemCount`, then items of 40
    /// bytes whose `type` is at 0 and `name` (a pointer into the request)
    /// at 32.
    pub(super) mod activation {
        pub(in super::super) const ITEMS: usize = 8;
        pub(in super::super) const ITEM_SIZE: usize = 40;
        pub(in super::super) const TYPE: usize = 0;
        pub(in super::super) const NAME: usize = 32;
    }
}

/// Writes `bytes` at `offset` of `buffer`, if they fit.
fn put(buffer: &mut [u8], offset: usize, bytes: &[u8]) {
    if let Some(slot) = offset
        .checked_add(bytes.len())
        .and_then(|end| buffer.get_mut(offset..end))
    {
        slot.copy_from_slice(bytes);
    }
}

/// The `N` bytes at `offset` of `buffer`, if there.
fn take<const N: usize>(buffer: &[u8], offset: usize) -> Option<[u8; N]> {
    let end = offset.checked_add(N)?;
    buffer.get(offset..end)?.try_into().ok()
}

/// `ioctl`: packagefs's three operations on the volume holding `fd`'s path;
/// anything else is `B_BAD_VALUE`, as on every other volume. The guest's
/// buffer is read whole, changed, and written back whole on success, as
/// the C++ server does.
fn ioctl(
    server: &Server,
    pid: i32,
    fd: i32,
    op: u32,
    (address, length): (i64, usize),
) -> Result<(), Status> {
    if length > MAX_IOCTL_BUFFER {
        return Err(Status::from_code(B_NO_MEMORY));
    }
    let process = caller(server, pid)?;
    let mut buffer = vec![0u8; length];
    process
        .read_bytes(size(address), &mut buffer)
        .map_err(|_| Status::BAD_ADDRESS)?;
    let path = fd_path(server, pid, fd)?;
    let root = root_of(server, pid)?;
    let vfs = server.vfs()?;
    match op {
        package_ops::GET_VOLUME_INFO => {
            use package_ops::volume_info as v;
            if length < v::SIZE {
                return Err(Status::BAD_VALUE);
            }
            let info = vfs.package_volume_info(&root, path)?;
            // The enum's discriminant is the C value.
            let kind: u32 = match info.kind {
                MountType::System => 0,
                MountType::Home => 1,
                MountType::Custom => 2,
            };
            put(&mut buffer, v::MOUNT_TYPE, &kind.to_ne_bytes());
            put(&mut buffer, v::ROOT_DEVICE, &info.scope.0.to_ne_bytes());
            put(&mut buffer, v::ROOT_DIRECTORY, &info.scope.1.to_ne_bytes());
            put(&mut buffer, v::COUNT, &1u32.to_ne_bytes());
            put(&mut buffer, v::DEVICE, &info.packages.0.to_ne_bytes());
            put(&mut buffer, v::NODE, &info.packages.1.to_ne_bytes());
        }
        package_ops::GET_PACKAGE_INFOS => {
            use package_ops::package_infos as p;
            if length < p::SIZE {
                return Err(Status::BAD_VALUE);
            }
            let (directory, packages) = vfs.package_infos(&root, path)?;
            let overflow = || Status::from_code(B_NO_MEMORY);
            let infos_end = packages
                .len()
                .checked_mul(p::INFO_SIZE)
                .and_then(|n| n.checked_add(p::INFOS))
                .ok_or_else(overflow)?;
            let mut name_at = infos_end;
            for (index, package) in packages.iter().enumerate() {
                let info = index
                    .checked_mul(p::INFO_SIZE)
                    .and_then(|n| n.checked_add(p::INFOS))
                    .ok_or_else(overflow)?;
                if info
                    .checked_add(p::INFO_SIZE)
                    .is_some_and(|end| end <= length)
                {
                    put(
                        &mut buffer,
                        info + p::DIRECTORY_DEVICE,
                        &directory.0.to_ne_bytes(),
                    );
                    put(
                        &mut buffer,
                        info + p::DIRECTORY_NODE,
                        &directory.1.to_ne_bytes(),
                    );
                    put(
                        &mut buffer,
                        info + p::PACKAGE_DEVICE,
                        &package.node.0.to_ne_bytes(),
                    );
                    put(
                        &mut buffer,
                        info + p::PACKAGE_NODE,
                        &package.node.1.to_ne_bytes(),
                    );
                }
                let name_end = name_at
                    .checked_add(package.name.len() + 1)
                    .ok_or_else(overflow)?;
                if name_end <= length {
                    put(&mut buffer, name_at, &package.name);
                    put(&mut buffer, name_at + package.name.len(), &[0]);
                    let pointer = address
                        .cast_unsigned()
                        .wrapping_add(u64::try_from(name_at).unwrap_or(u64::MAX));
                    put(&mut buffer, info + p::NAME, &pointer.to_ne_bytes());
                }
                name_at = name_end;
            }
            let needed = u32::try_from(name_at).unwrap_or(u32::MAX);
            let count = u32::try_from(packages.len()).unwrap_or(u32::MAX);
            put(&mut buffer, p::BUFFER_SIZE, &needed.to_ne_bytes());
            put(&mut buffer, p::COUNT, &count.to_ne_bytes());
        }
        package_ops::CHANGE_ACTIVATION => {
            let changes = activation_changes(&buffer, address)?;
            vfs.change_package_activation(&root, path, &changes)?;
        }
        _ => return Err(Status::BAD_VALUE),
    }
    process
        .write_bytes(size(address), &buffer)
        .map_err(|_| Status::BAD_ADDRESS)
}

/// The items of a `PackageFSActivationChangeRequest` the guest placed at
/// `address`: each name must point into the request and end there (the
/// C++ checks; it also reads `itemCount` from a request too short to hold
/// it). An unknown change type is skipped, as the C++ server logs it.
pub(crate) fn activation_changes(
    buffer: &[u8],
    address: i64,
) -> Result<Vec<(Activation, Vec<u8>)>, Status> {
    use package_ops::activation as a;
    let count = take::<4>(buffer, 0)
        .map(u32::from_ne_bytes)
        .ok_or(Status::BAD_VALUE)?;
    let count = usize::try_from(count).map_err(|_| Status::BAD_VALUE)?;
    let end = count
        .checked_mul(a::ITEM_SIZE)
        .and_then(|n| n.checked_add(a::ITEMS))
        .ok_or(Status::BAD_VALUE)?;
    if end > buffer.len() {
        return Err(Status::BAD_VALUE);
    }
    let mut changes = Vec::with_capacity(count);
    for index in 0..count {
        let item = a::ITEMS + index * a::ITEM_SIZE;
        let kind = take::<4>(buffer, item + a::TYPE)
            .map(u32::from_ne_bytes)
            .ok_or(Status::BAD_VALUE)?;
        let pointer = take::<8>(buffer, item + a::NAME)
            .map(u64::from_ne_bytes)
            .ok_or(Status::BAD_VALUE)?;
        let offset = pointer
            .checked_sub(address.cast_unsigned())
            .and_then(|o| usize::try_from(o).ok())
            .filter(|&o| o < buffer.len())
            .ok_or(Status::BAD_VALUE)?;
        let rest = buffer.get(offset..).unwrap_or_default();
        let name_length = rest.iter().position(|&b| b == 0).ok_or(Status::BAD_VALUE)?;
        let name = rest.get(..name_length).unwrap_or_default().to_vec();
        let change = match kind {
            0 => Activation::Activate,
            1 => Activation::Deactivate,
            2 => Activation::Reactivate,
            // Skipped without a log line: a guest decides how many.
            _ => continue,
        };
        changes.push((change, name));
    }
    Ok(changes)
}
