//! Node and volume information as guests see it: `struct stat` and
//! `fs_info` in the guest's terms, with the host's device and inode
//! numbers replaced by the VFS's.

use haiku_abi::{
    B_OS_NAME_LENGTH, B_STAT_ACCESS_TIME, B_STAT_GID, B_STAT_MODE, B_STAT_MODIFICATION_TIME,
    B_STAT_SIZE, B_STAT_UID, HAIKU_UTIME_NOW,
};

use crate::sys::Time;

/// A node's information (`haiku_stat`), with the VFS's device and inode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stat {
    /// The VFS device (`dev_t`) the node is on.
    pub dev: i32,
    /// The node's inode number in that device.
    pub ino: i64,
    /// Type and permissions (the guest's `S_IF*` values equal Linux's).
    pub mode: u32,
    /// Hard links.
    pub nlink: i32,
    /// The owner, as the guest sees it.
    pub uid: u32,
    /// The group, as the guest sees it.
    pub gid: u32,
    /// Size in bytes.
    pub size: i64,
    /// The device a special file stands for.
    pub rdev: i32,
    /// The preferred I/O size.
    pub blksize: i32,
    /// Access time (seconds, nanoseconds).
    pub atime: (i64, i64),
    /// Modification time.
    pub mtime: (i64, i64),
    /// Status change time.
    pub ctime: (i64, i64),
    /// Creation time (unknown on Linux: 0, as the C++ server).
    pub crtime: (i64, i64),
    /// Attribute type (0 for files).
    pub kind: u32,
    /// Blocks allocated (512 bytes each).
    pub blocks: i64,
}

/// The inode number a host file has in a VFS device: the C++ server's
/// `_Hash` of the host's device and inode numbers, bit for bit (each byte
/// taken as a signed `char`, as on x86-64).
#[must_use]
pub fn host_inode(dev: u64, ino: u64) -> i64 {
    let mut result: i64 = 0;
    for byte in dev.to_ne_bytes().into_iter().chain(ino.to_ne_bytes()) {
        let byte = i64::from(i8::from_ne_bytes([byte]));
        result = byte
            .wrapping_add(result.wrapping_shl(6))
            .wrapping_add(result.wrapping_shl(16))
            .wrapping_sub(result);
    }
    result
}

/// How host user and group ids map to the guest's: the server's own
/// user and group are the guest's 0 (`server_usermap.cpp` maps its owner
/// to the system's single user); others pass through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserMap {
    /// The host user the server runs as.
    pub uid: u32,
    /// The host group the server runs as.
    pub gid: u32,
}

impl UserMap {
    /// The map for a server running as this process's user and group.
    #[must_use]
    pub fn of_this_process() -> Self {
        let (uid, gid) = crate::sys::current_user();
        Self { uid, gid }
    }

    /// The guest's view of a host user.
    #[must_use]
    pub fn guest_uid(self, host: u32) -> u32 {
        if host == self.uid { 0 } else { host }
    }

    /// The guest's view of a host group.
    #[must_use]
    pub fn guest_gid(self, host: u32) -> u32 {
        if host == self.gid { 0 } else { host }
    }

    /// The host user for a guest's.
    #[must_use]
    pub fn host_uid(self, guest: u32) -> u32 {
        if guest == 0 { self.uid } else { guest }
    }

    /// The host group for a guest's.
    #[must_use]
    pub fn host_gid(self, guest: u32) -> u32 {
        if guest == 0 { self.gid } else { guest }
    }
}

/// Saturating conversion of a host count to the guest's `int64`.
fn wide(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

impl Stat {
    /// A host node's information in the device `dev`.
    pub(crate) fn from_host(host: &libc::stat, dev: i32, users: UserMap) -> Self {
        Self {
            dev,
            ino: host_inode(host.st_dev, host.st_ino),
            mode: host.st_mode,
            nlink: i32::try_from(host.st_nlink).unwrap_or(i32::MAX),
            uid: users.guest_uid(host.st_uid),
            gid: users.guest_gid(host.st_gid),
            size: host.st_size,
            // The guest's dev_t is 32 bits: the C++ assignment keeps the
            // low bits.
            rdev: i32::from_ne_bytes(
                u32::try_from(host.st_rdev & u64::from(u32::MAX))
                    .unwrap_or(0)
                    .to_ne_bytes(),
            ),
            blksize: i32::try_from(host.st_blksize).unwrap_or(i32::MAX),
            atime: (host.st_atime, host.st_atime_nsec),
            mtime: (host.st_mtime, host.st_mtime_nsec),
            ctime: (host.st_ctime, host.st_ctime_nsec),
            crtime: (0, 0),
            kind: 0,
            blocks: host.st_blocks,
        }
    }

    /// Whether the node is a directory.
    #[must_use]
    pub fn is_dir(&self) -> bool {
        self.mode & libc::S_IFMT == libc::S_IFDIR
    }

    /// This node as seen through a bind mount `dev` (the inode hashed
    /// again with the inner device, as `BindfsDevice::ReadStat`).
    pub(crate) fn through_bind(mut self, dev: i32) -> Self {
        let inner_dev = u64::from(self.dev.cast_unsigned());
        self.ino = host_inode(inner_dev, self.ino.cast_unsigned());
        self.dev = dev;
        self
    }
}

/// What `write_stat` changes, from the guest's `statMask` and `stat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatChange {
    /// New permissions (`B_STAT_MODE`).
    pub mode: Option<u32>,
    /// New owner, as the guest names it (`B_STAT_UID`).
    pub uid: Option<u32>,
    /// New group (`B_STAT_GID`).
    pub gid: Option<u32>,
    /// New size (`B_STAT_SIZE`).
    pub size: Option<i64>,
    /// New access time (`B_STAT_ACCESS_TIME`).
    pub(crate) atime: Time,
    /// New modification time (`B_STAT_MODIFICATION_TIME`).
    pub(crate) mtime: Time,
}

impl StatChange {
    /// The change a guest asks for with `mask` over `stat`. Bits the C++
    /// server ignores (creation and change times) are ignored.
    #[must_use]
    pub fn new(stat: &Stat, mask: u32) -> Self {
        let time = |bit: u32, (sec, nsec): (i64, i64)| {
            if mask & bit == 0 {
                Time::Omit
            } else if nsec == i64::from(HAIKU_UTIME_NOW) {
                Time::Now
            } else {
                Time::At(sec, nsec)
            }
        };
        Self {
            mode: (mask & B_STAT_MODE != 0).then_some(stat.mode),
            uid: (mask & B_STAT_UID != 0).then_some(stat.uid),
            gid: (mask & B_STAT_GID != 0).then_some(stat.gid),
            size: (mask & B_STAT_SIZE != 0).then_some(stat.size),
            atime: time(B_STAT_ACCESS_TIME, stat.atime),
            mtime: time(B_STAT_MODIFICATION_TIME, stat.mtime),
        }
    }

    /// Whether anything changes.
    pub(crate) fn changes_times(&self) -> bool {
        self.atime != Time::Omit || self.mtime != Time::Omit
    }
}

/// A volume's information (`haiku_fs_info`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FsInfo {
    /// The device id.
    pub dev: i32,
    /// The inode of its root directory.
    pub root: i64,
    /// `B_FS_*` flags.
    pub flags: u32,
    /// Block size.
    pub block_size: i64,
    /// Preferred I/O size.
    pub io_size: i64,
    /// Total blocks.
    pub total_blocks: i64,
    /// Free blocks.
    pub free_blocks: i64,
    /// Total nodes.
    pub total_nodes: i64,
    /// Free nodes.
    pub free_nodes: i64,
    /// The device holding it (empty for all of HyClone's).
    pub device_name: Vec<u8>,
    /// The volume's name, at most 255 bytes.
    pub volume_name: Vec<u8>,
    /// The file system's name (`rootfs`, `packagefs`, …).
    pub fsh_name: Vec<u8>,
}

/// The longest volume name kept: `volume_name` holds 256 bytes and a NUL.
const VOLUME_NAME: usize = 255;
/// The longest file-system name kept (`B_OS_NAME_LENGTH` with its NUL).
const FSH_NAME: usize = 31;
const _: () = assert!(B_OS_NAME_LENGTH == 32);

impl FsInfo {
    /// A volume named `volume` of the file system `fsh`, with `flags`.
    pub(crate) fn new(fsh: &[u8], volume: &[u8], flags: u32) -> Self {
        Self {
            flags,
            volume_name: volume.get(..VOLUME_NAME).unwrap_or(volume).to_vec(),
            fsh_name: fsh.get(..FSH_NAME).unwrap_or(fsh).to_vec(),
            ..Self::default()
        }
    }

    /// The sizes of the host file system behind it (`server_fill_fs_info`).
    pub(crate) fn fill_from(&mut self, host: &libc::statfs) {
        self.block_size = host.f_bsize;
        self.io_size = host.f_bsize;
        self.total_blocks = wide(host.f_blocks);
        self.free_blocks = wide(host.f_bfree);
        self.total_nodes = wide(host.f_files);
        self.free_nodes = wide(host.f_ffree);
    }
}

#[cfg(test)]
mod tests {
    use super::{UserMap, host_inode};

    #[test]
    fn inode_hash_matches_the_cpp_one() {
        // Values computed with the C++ `_Hash` (signed `char` bytes).
        assert_eq!(host_inode(0, 0), 0);
        // One byte 1 at the start, then fifteen zero bytes: each step
        // multiplies by 65599 (2^6 + 2^16 - 1).
        let mut expected: i64 = 1;
        for _ in 0..15 {
            expected = expected.wrapping_mul(65599);
        }
        assert_eq!(host_inode(1, 0), expected);
        // A byte >= 0x80 counts as negative.
        let mut expected: i64 = -1;
        for _ in 0..15 {
            expected = expected.wrapping_mul(65599);
        }
        assert_eq!(host_inode(0xff, 0), expected);
    }

    #[test]
    fn the_owner_is_the_guests_root() {
        let users = UserMap {
            uid: 1000,
            gid: 100,
        };
        assert_eq!(users.guest_uid(1000), 0);
        assert_eq!(users.guest_uid(5), 5);
        assert_eq!(users.host_uid(0), 1000);
        assert_eq!(users.guest_gid(100), 0);
        assert_eq!(users.host_gid(7), 7);
    }
}
