//! The standard volumes of a prefix (the C++ `server_setup_filesystem`
//! and `server_setup_prefix`).
//!
//! | Mount point | File system | Host directory |
//! |---|---|---|
//! | `/` | rootfs | the prefix |
//! | `/dev` | devfs | `/dev` |
//! | `/boot` | systemfs | `<prefix>/boot` |
//! | `/boot/system` | packagefs | `<prefix>/boot/system` |
//! | `<home>/config` | packagefs | `<prefix><home>/config` |
//! | `/SystemRoot` | systemfs | `/` |
//!
//! Device ids follow that order from 1, as in the C++ server.
//!
//! Everything this module creates in the prefix is created through
//! descriptors, one component at a time, with no symlink followed (a guest
//! can put symlinks in its own prefix).

use std::{
    ffi::OsStr,
    io::{self, Read, Write},
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::{Path, PathBuf},
};

use haiku_abi::{B_FS_HAS_ATTR, B_FS_IS_PERSISTENT, B_FS_IS_SHARED};

use crate::{
    packages::{MountType, PACKAGES, PackageVolume},
    path::VfsPath,
    stat::FsInfo,
    sys::{self, Unlink},
    users::{HostDb, MAX_DB, UserMap},
    vfs::{ATTRIBUTES, Hidden, INSTALLED_PACKAGES, Vfs},
};

/// The links the system's kernel creates in its root file system at boot,
/// plus `lib` (the C++ `RootfsDevice` constructor).
const ROOT_LINKS: [(&[u8], &[u8]); 7] = [
    (b"system", b"boot/system"),
    (b"bin", b"boot/system/bin"),
    (b"lib", b"boot/system/lib"),
    (b"etc", b"boot/system/etc"),
    (b"tmp", b"boot/system/cache/tmp"),
    (b"var", b"boot/system/var"),
    (b"packages", b"boot/system/package-links"),
];

/// The home directory used when the prefix's `passwd` names none for
/// user 0. (The C++ server refuses to start then.)
const DEFAULT_HOME: &[u8] = b"/boot/home";

/// The largest `passwd` read.
const MAX_PASSWD: u64 = 1 << 20;

/// The host files copied into `boot/system/settings/network`.
const NETWORK_FILES: [&str; 3] = ["/etc/hostname", "/etc/hosts", "/etc/resolv.conf"];

/// The largest host file copied into the prefix.
const MAX_COPY: u64 = 1 << 20;

fn flags(bits: &[i32]) -> u32 {
    bits.iter().fold(0, |all, bit| all | bit.cast_unsigned())
}

/// Opens (creating) the directory `components` below `dir`, one component
/// at a time, never through a symlink.
pub(crate) fn make_dirs(dir: BorrowedFd<'_>, components: &[&[u8]]) -> io::Result<OwnedFd> {
    let mut current = dir.try_clone_to_owned()?;
    for name in components {
        match sys::mkdir_at(current.as_fd(), name, 0o755) {
            Ok(()) => {}
            Err(e) if e.raw_os_error() == Some(libc::EEXIST) => {}
            Err(e) => return Err(e),
        }
        current = sys::open_child(current.as_fd(), name, libc::O_PATH | libc::O_DIRECTORY)?;
    }
    Ok(current)
}

/// Whether `name` in `dir` is a regular file (not through a symlink)
/// holding exactly `bytes`.
fn holds(dir: BorrowedFd<'_>, name: &[u8], bytes: &[u8]) -> bool {
    let Ok(file) = sys::open_file(dir, name, false) else {
        return false;
    };
    let limit = u64::try_from(bytes.len()).map_or(u64::MAX, |n| n.saturating_add(1));
    let mut current = Vec::new();
    file.take(limit).read_to_end(&mut current).is_ok() && current == bytes
}

/// Replaces the file `name` in `dir` with `bytes` (a symlink there is
/// removed, not followed). A file that already holds them is left alone:
/// rewriting identical bytes still dirties the data and its times.
fn replace_file(dir: BorrowedFd<'_>, name: &[u8], bytes: &[u8]) -> io::Result<()> {
    if holds(dir, name, bytes) {
        return Ok(());
    }
    match sys::unlink_at(dir, name, Unlink::File) {
        Ok(()) => {}
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {}
        Err(e) => return Err(e),
    }
    sys::create_file(dir, name, 0o644)?.write_all(bytes)
}

/// Rewrites the prefix's `boot/system/etc/passwd` and `group` from the
/// user map (the C++ `server_setup_usermap`; see `users`). Runs before the
/// volumes are mounted, as in the C++ server, so the home directory comes
/// from the new `passwd`. The files are read and replaced through
/// descriptors: a symlink in their place is replaced, never followed, and
/// a file that is not a regular one counts as empty.
///
/// # Errors
///
/// The `etc` directory cannot be made, or a file cannot be written.
pub fn write_user_files(prefix: &Path, users: &UserMap, db: &HostDb) -> io::Result<()> {
    std::fs::create_dir_all(prefix)?;
    let prefix_fd = sys::open_root(prefix)?;
    let etc = make_dirs(prefix_fd.as_fd(), &[b"boot", b"system", b"etc"])?;
    let read = |name: &[u8]| -> Vec<u8> {
        let mut text = Vec::new();
        if let Ok(file) = sys::open_file(etc.as_fd(), name, false)
            && file.take(MAX_DB).read_to_end(&mut text).is_err()
        {
            text.clear();
        }
        text
    };
    let (passwd, group) = users.prefix_files(db, &read(b"passwd"), &read(b"group"));
    replace_file(etc.as_fd(), b"passwd", &passwd)?;
    replace_file(etc.as_fd(), b"group", &group)
}

/// The home directory of user 0 in the prefix's `passwd`.
fn home_dir(prefix: BorrowedFd<'_>) -> Vec<u8> {
    let read = || -> io::Result<Vec<u8>> {
        let etc = [&b"boot"[..], b"system", b"etc"]
            .iter()
            .try_fold(prefix.try_clone_to_owned()?, |dir, name| {
                sys::open_child(dir.as_fd(), name, libc::O_PATH | libc::O_DIRECTORY)
            })?;
        let mut text = Vec::new();
        sys::open_file(etc.as_fd(), b"passwd", false)?
            .take(MAX_PASSWD)
            .read_to_end(&mut text)?;
        Ok(text)
    };
    let text = read().unwrap_or_default();
    text.split(|&b| b == b'\n')
        .find_map(|line| {
            let fields: Vec<&[u8]> = line.split(|&b| b == b':').collect();
            match fields.as_slice() {
                [_, _, b"0", _, _, home, ..] if home.first() == Some(&b'/') => Some(home.to_vec()),
                _ => None,
            }
        })
        .unwrap_or_else(|| DEFAULT_HOME.to_vec())
}

/// (Re)creates the root links in the prefix: a link there is replaced
/// unless it already points where it should, a real file or directory
/// kept.
fn root_links(prefix: BorrowedFd<'_>) {
    for (name, target) in ROOT_LINKS {
        if let Ok(existing) = sys::open_child(prefix, name, libc::O_PATH) {
            let is_link = sys::fstat(existing.as_fd())
                .is_ok_and(|st| st.st_mode & libc::S_IFMT == libc::S_IFLNK);
            if is_link && sys::read_link(existing.as_fd()).is_ok_and(|t| t == target) {
                continue;
            }
            if !is_link {
                eprintln!(
                    "rootfs: keeping {}, which is not a symlink",
                    String::from_utf8_lossy(name)
                );
                continue;
            }
            let _ = sys::unlink_at(prefix, name, Unlink::File);
        }
        if let Err(e) = sys::symlink_at(target, prefix, name) {
            eprintln!("rootfs: cannot link {}: {e}", String::from_utf8_lossy(name));
        }
    }
}

/// A packagefs volume's own directories (the C++ `PackagefsDevice`
/// constructor): the attributes, the extracted packages, and `packages`,
/// made with the volume's root writable for the moment.
/// Returns the root's mode.
pub(crate) fn package_state(prefix: BorrowedFd<'_>, volume: &[&[u8]]) -> io::Result<u32> {
    let root = make_dirs(prefix, volume)?;
    let mode = sys::fstat(root.as_fd())?.st_mode & 0o7777;
    // Changed only when a directory must be made: a chmod writes the
    // directory's metadata (its change time) even with the same mode.
    let missing = [ATTRIBUTES, INSTALLED_PACKAGES, PACKAGES]
        .iter()
        .any(|name| sys::open_child(root.as_fd(), name, libc::O_PATH | libc::O_DIRECTORY).is_err());
    if !missing {
        return Ok(mode);
    }
    let writable = mode & 0o200 != 0;
    if !writable {
        let _ = sys::chmod_node(root.as_fd(), mode | 0o200);
    }
    let made = [ATTRIBUTES, INSTALLED_PACKAGES, PACKAGES]
        .iter()
        .try_for_each(|name| make_dirs(root.as_fd(), &[name]).map(drop));
    if !writable {
        let _ = sys::chmod_node(root.as_fd(), mode);
    }
    made.map(|()| mode)
}

/// `server_setup_prefix`: the host's network settings copied in, and
/// `etc/shadow` made to exist.
fn prepare_system(prefix: BorrowedFd<'_>) -> io::Result<()> {
    let network = make_dirs(prefix, &[b"boot", b"system", b"settings", b"network"])?;
    for host in NETWORK_FILES {
        let mut bytes = Vec::new();
        if std::fs::File::open(host)
            .and_then(|f| f.take(MAX_COPY).read_to_end(&mut bytes))
            .is_err()
        {
            continue;
        }
        let name = host.rsplit('/').next().unwrap_or(host);
        if let Err(e) = replace_file(network.as_fd(), name.as_bytes(), &bytes) {
            eprintln!("prefix: cannot copy {host}: {e}");
        }
    }
    let system = make_dirs(prefix, &[b"boot", b"system"])?;
    // boot/system may be read-only (a packagefs root): writable while etc
    // is made.
    // Only when needed: a chmod writes the directory's metadata.
    let etc = match sys::open_child(system.as_fd(), b"etc", libc::O_PATH | libc::O_DIRECTORY) {
        Ok(etc) => etc,
        Err(_) => {
            let mode = sys::fstat(system.as_fd())?.st_mode & 0o7777;
            let _ = sys::chmod_node(system.as_fd(), mode | 0o200);
            let etc = make_dirs(system.as_fd(), &[b"etc"]);
            let _ = sys::chmod_node(system.as_fd(), mode);
            etc?
        }
    };
    match sys::create_file(etc.as_fd(), b"shadow", 0o600) {
        Ok(_) => Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::EEXIST) => Ok(()),
        Err(e) => Err(e),
    }
}

impl Vfs {
    /// The standard volumes of the prefix at the host directory `prefix`
    /// (canonical, as the C++ server makes `HPREFIX`).
    ///
    /// # Errors
    ///
    /// The prefix or one of its standard directories cannot be opened or
    /// created.
    pub fn standard(prefix: &Path, users: UserMap) -> io::Result<Self> {
        let vfs = Self::new(users);
        vfs.mount_standard(prefix)?;
        Ok(vfs)
    }

    /// Mounts the standard volumes of `prefix` into this (empty) VFS.
    ///
    /// # Errors
    ///
    /// As [`Vfs::standard`].
    pub fn mount_standard(&self, prefix: &Path) -> io::Result<()> {
        let to_io = |status: hyclone_kernel::Status| io::Error::other(format!("{status:?}"));
        std::fs::create_dir_all(prefix)?;
        let prefix_fd = sys::open_root(prefix)?;
        let home = VfsPath::parse(&home_dir(prefix_fd.as_fd())).map_err(to_io)?;
        let config = home.join(b"config").map_err(to_io)?;
        make_dirs(prefix_fd.as_fd(), &[b"dev"])?;
        make_dirs(prefix_fd.as_fd(), &[b"boot", b"system"])?;
        let config_components: Vec<&[u8]> = config.components().collect();
        make_dirs(prefix_fd.as_fd(), &config_components)?;
        root_links(prefix_fd.as_fd());
        let mut root_modes = Vec::new();
        for volume in [vec![&b"boot"[..], b"system"], config_components.clone()] {
            let mode = package_state(prefix_fd.as_fd(), &volume).unwrap_or_else(|e| {
                eprintln!("packagefs: cannot prepare its state directories: {e}");
                0o755
            });
            root_modes.push(mode);
        }
        let volume = |kind, index: usize| {
            Some(PackageVolume::new(
                kind,
                root_modes.get(index).copied().unwrap_or(0o755),
                false,
            ))
        };

        let root = VfsPath::root();
        let path = |p: &[u8]| VfsPath::parse(p).map_err(to_io);
        let host = |p: &VfsPath| -> PathBuf {
            let mut host = prefix.as_os_str().as_bytes().to_vec();
            if !p.is_root() {
                host.extend_from_slice(p.as_bytes());
            }
            PathBuf::from(OsStr::from_bytes(&host))
        };

        self.mount_host(
            root.clone(),
            prefix,
            FsInfo::new(b"rootfs", b"", 0),
            Hidden::HycloneFiles,
            false,
            None,
        )
        .map_err(to_io)?;
        self.mount_host(
            path(b"/dev")?,
            Path::new("/dev"),
            FsInfo::new(b"devfs", b"", 0),
            Hidden::Nothing,
            false,
            None,
        )
        .map_err(to_io)?;
        let shared = flags(&[B_FS_IS_PERSISTENT, B_FS_IS_SHARED]);
        let boot = path(b"/boot")?;
        self.mount_host(
            boot.clone(),
            &host(&boot),
            FsInfo::new(b"systemfs", b"boot", shared),
            Hidden::Nothing,
            true,
            None,
        )
        .map_err(to_io)?;
        let packages = flags(&[B_FS_IS_PERSISTENT, B_FS_IS_SHARED, B_FS_HAS_ATTR]);
        let system = path(b"/boot/system")?;
        let system_id = self
            .mount_host(
                system.clone(),
                &host(&system),
                FsInfo::new(b"packagefs", b"system", packages),
                Hidden::PackageState,
                true,
                volume(MountType::System, 0),
            )
            .map_err(to_io)?;
        let config_id = self
            .mount_host(
                config.clone(),
                &host(&config),
                FsInfo::new(b"packagefs", b"config", packages),
                Hidden::PackageState,
                true,
                volume(MountType::Home, 1),
            )
            .map_err(to_io)?;
        self.mount_host(
            path(b"/SystemRoot")?,
            Path::new("/"),
            FsInfo::new(b"systemfs", b"SystemRoot", shared),
            Hidden::Nothing,
            true,
            None,
        )
        .map_err(to_io)?;

        // Extracted once every volume is mounted, so links in `packages/`
        // resolve in the whole tree.
        for id in [system_id, config_id] {
            if let Some(mount) = self.mount_by_id(id)
                && let Err(e) = self.extract_packages(&mount)
            {
                eprintln!("packagefs: cannot extract {:?}: {e}", mount.point);
            }
        }

        if let Err(e) = prepare_system(prefix_fd.as_fd()) {
            eprintln!("prefix: failed to set up system files: {e}");
        }
        Ok(())
    }
}
