//! The file-system layer of the HyClone server (docs/rust/ARCHITECTURE.md
//! §4.3, §22), ported from the C++ server's `server_vfs.cpp` and `fs/*`.
//!
//! Guests do their own file I/O on host paths; the server keeps the guest's
//! tree (the *VFS*) and translates. A guest path is resolved to a
//! [`VfsPath`] ([`Vfs::lookup`]), symlinks are followed in the VFS's own
//! namespace, and the result is a host path a guest opens
//! ([`Vfs::host_path`]) or a node the server reads or changes for it
//! ([`Vfs::read_stat`], [`Vfs::write_stat`]).
//!
//! # Not escaping a mount
//!
//! Every host file the server touches is reached from the descriptor of a
//! mount's host root, one component at a time, with `openat2`
//! (`RESOLVE_BENEATH`, `RESOLVE_NO_SYMLINKS`, `RESOLVE_NO_MAGICLINKS`). The
//! components come from a normal VFS path, so they are names, never `..`;
//! the VFS follows symlinks itself, in the VFS; and a node is changed
//! through its own descriptor, not its name again. A guest cannot make the
//! server reach outside what the mount table maps: `systemfs` volumes map
//! host directories on purpose (`/SystemRoot` is the host's `/`, as in the
//! C++ server).
//!
//! # Locks
//!
//! Written before the code, as HARDENING.md asks (the G1 deadlock between
//! the C++ VFS lock and the node monitor is the case to avoid):
//!
//! 1. `Vfs::mounts` (a `RwLock`): read to find a mount, an `Arc` cloned
//!    out and the guard dropped at once; written to add or remove one.
//! 2. `Vfs::refs` (a `Mutex`): the entry refs, a leaf.
//!
//! Neither is held across host file I/O, guest memory I/O, a wait, or a
//! call out of this crate, and they are never held together. The server's
//! own locks (teams, a team's I/O context) are never taken while one of
//! these is held: callers copy what they need (a root, a working directory,
//! a descriptor's path) out of their locks first. The node monitor (R2f) is
//! told about mounts by the caller after `Vfs::mount` returns, and must
//! never call into the VFS while holding its own lock.
//!
//! Every lookup takes the mounts lock once per symlink or bind crossed; a
//! mount or unmount in between is seen by the next step, as in the C++
//! server, which held one recursive lock for the whole call.

mod attrs;
mod host;
mod packages;
mod path;
mod refs;
mod setup;
mod stat;
mod sys;
mod users;
mod vfs;

pub use attrs::{AttrInfo, MAX_ATTR_SIZE, decode_attribute_file};
pub use packages::{Activation, MountType, PACKAGES, PackageEntry, VolumeInfo};
pub use path::{MAX_PATH, VfsPath};
pub use refs::{MAX_REF_BYTES, RefKey, ref_key};
pub use setup::write_user_files;
pub use stat::{FsInfo, Stat, StatChange, host_inode};
pub use users::{
    GroupEntry, HostDb, HostGroup, HostUser, MAX_DB, MIN_HOST_GID, MIN_HOST_UID, PasswdEntry,
    UserMap,
};
pub use vfs::{ATTRIBUTES, HostPath, INSTALLED_PACKAGES, MAX_LINK_HOPS, Mount, MountedOn, Vfs};
