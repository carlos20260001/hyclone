//! Path resolution over a temporary prefix: the standard mounts, symlinks
//! followed in the VFS, and attempts to make the server reach host files
//! outside the prefix, each of which must fail to escape.

use std::{
    fs,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

use haiku_abi::{
    B_BAD_VALUE, B_BUSY, B_DEVICE_NOT_FOUND, B_ENTRY_NOT_FOUND, B_LINK_LIMIT, B_STAT_MODE,
    B_STAT_MODIFICATION_TIME, B_STAT_SIZE, HAIKU_POSIX_ENOTSUP,
};
use hyclone_kernel::Status;
use hyclone_vfs::{Stat, StatChange, UserMap, Vfs, VfsPath, ref_key};

/// A prefix in a fresh temporary directory, next to an "outside"
/// directory that nothing may reach.
struct Prefix {
    dir: PathBuf,
    prefix: PathBuf,
    outside: PathBuf,
    vfs: Vfs,
}

impl Prefix {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hcvfs-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        let prefix = dir.join("prefix");
        let outside = dir.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret"), b"host").unwrap();
        fs::set_permissions(outside.join("secret"), fs::Permissions::from_mode(0o600)).unwrap();
        let users = UserMap::owner(unsafe_free_uid(), 0);
        let vfs = Vfs::standard(&prefix, users).unwrap();
        Self {
            dir,
            prefix,
            outside,
            vfs,
        }
    }

    fn host(&self, relative: &str) -> PathBuf {
        self.prefix.join(relative)
    }

    fn path(text: &str) -> VfsPath {
        VfsPath::parse(text.as_bytes()).unwrap()
    }

    fn root() -> VfsPath {
        VfsPath::root()
    }

    fn host_path(&self, text: &str, follow: bool) -> Result<(PathBuf, bool), Status> {
        let found = self
            .vfs
            .host_path(&Self::root(), Self::path(text), follow)?;
        Ok((
            PathBuf::from(std::ffi::OsStr::from_bytes(&found.path)),
            found.exists,
        ))
    }

    fn stat(&self, text: &str, follow: bool) -> Result<Stat, Status> {
        self.vfs.read_stat(&Self::root(), Self::path(text), follow)
    }

    fn secret_mode(&self) -> u32 {
        fs::metadata(self.outside.join("secret")).unwrap().mode() & 0o7777
    }
}

impl Drop for Prefix {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// This process's uid, as the server's owner.
fn unsafe_free_uid() -> u32 {
    fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(0)
}

fn status(code: i32) -> Status {
    Status::from_code(code)
}

#[test]
fn the_standard_mounts_are_in_place() {
    let p = Prefix::new();
    for (path, dev) in [
        ("/", 1),
        ("/dev", 2),
        ("/boot", 3),
        ("/boot/system", 4),
        ("/boot/home/config", 5),
        ("/SystemRoot", 6),
    ] {
        let stat = p.stat(path, true).unwrap();
        assert_eq!(stat.dev, dev, "{path}");
        let info = p.vfs.fs_info(dev).unwrap();
        assert_eq!(info.root, stat.ino, "{path}");
        assert_eq!(
            p.vfs.entry_ref(ref_key(dev, stat.ino)),
            Some(Prefix::path(path))
        );
    }
    assert_eq!(p.vfs.next_device(0), Some((1, 2)));
    assert_eq!(p.vfs.next_device(6), Some((6, -1)));
    assert_eq!(p.vfs.next_device(7), None);
    // The root links point into boot/system.
    assert_eq!(
        fs::read_link(p.host("bin")).unwrap(),
        Path::new("boot/system/bin")
    );
    // The root user owns the prefix.
    assert_eq!(p.stat("/", true).unwrap().uid, 0);
}

#[test]
fn absolute_symlinks_start_at_the_guests_root() {
    let p = Prefix::new();
    let secret = p.outside.join("secret");
    symlink(&secret, p.host("abs")).unwrap();
    // The target, read in the VFS, is under the prefix: missing there.
    let (host, exists) = p.host_path("/abs", true).unwrap();
    assert!(host.starts_with(&p.prefix), "{host:?}");
    assert!(!exists);
    assert_eq!(p.stat("/abs", true), Err(status(B_ENTRY_NOT_FOUND)));
    // Not followed, it is the link itself.
    assert!(p.stat("/abs", false).is_ok());
}

#[test]
fn relative_symlinks_cannot_climb_out() {
    let p = Prefix::new();
    fs::create_dir_all(p.host("a/b")).unwrap();
    symlink("../../../../../../../outside/secret", p.host("a/b/up")).unwrap();
    let (host, exists) = p.host_path("/a/b/up", true).unwrap();
    assert!(host.starts_with(&p.prefix), "{host:?}");
    assert!(!exists);
    // `..` in a guest path cannot climb out either.
    let (host, _) = p.host_path("/../../../outside/secret", true).unwrap();
    assert!(host.starts_with(&p.prefix), "{host:?}");
}

#[test]
fn a_symlinked_directory_leads_back_into_the_prefix() {
    let p = Prefix::new();
    // A directory link to the outside, then a file below it: changed
    // through the VFS, the file changed must be the prefix's.
    symlink(&p.outside, p.host("door")).unwrap();
    let inside = p.host(p.outside.strip_prefix("/").unwrap().to_str().unwrap());
    // The prefix's own first component of that path may be a root link
    // (`tmp`): a real directory instead, for this test.
    let first = p.outside.components().nth(1).unwrap();
    let _ = fs::remove_file(p.prefix.join(first));
    fs::create_dir_all(&inside).unwrap();
    fs::write(inside.join("secret"), b"guest").unwrap();
    let wanted = Stat {
        mode: 0o640,
        ..Stat::default()
    };
    let change = StatChange::new(&wanted, B_STAT_MODE);
    p.vfs
        .write_stat(&Prefix::root(), Prefix::path("/door/secret"), true, &change)
        .unwrap();
    assert_eq!(
        fs::metadata(inside.join("secret")).unwrap().mode() & 0o7777,
        0o640
    );
    assert_eq!(p.secret_mode(), 0o600);
}

#[test]
fn the_last_symlink_is_never_followed_by_the_host() {
    let p = Prefix::new();
    symlink(p.outside.join("secret"), p.host("leaf")).unwrap();
    let wanted = Stat {
        mode: 0o666,
        size: 0,
        mtime: (1, 0),
        ..Stat::default()
    };
    // Not followed: the link itself, which has no mode on Linux.
    let mode = StatChange::new(&wanted, B_STAT_MODE);
    assert_eq!(
        p.vfs
            .write_stat(&Prefix::root(), Prefix::path("/leaf"), false, &mode),
        Err(status(HAIKU_POSIX_ENOTSUP))
    );
    // Its size is not the target's either.
    let size = StatChange::new(&wanted, B_STAT_SIZE);
    assert!(
        p.vfs
            .write_stat(&Prefix::root(), Prefix::path("/leaf"), false, &size)
            .is_err()
    );
    // Its time is its own.
    let time = StatChange::new(&wanted, B_STAT_MODIFICATION_TIME);
    p.vfs
        .write_stat(&Prefix::root(), Prefix::path("/leaf"), false, &time)
        .unwrap();
    assert_eq!(fs::symlink_metadata(p.host("leaf")).unwrap().mtime(), 1);
    assert_ne!(fs::metadata(p.outside.join("secret")).unwrap().mtime(), 1);
    assert_eq!(p.secret_mode(), 0o600);
    assert_eq!(fs::read(p.outside.join("secret")).unwrap(), b"host");
}

#[test]
fn magic_links_are_not_followed() {
    let p = Prefix::new();
    // /dev is the host's; /dev/fd is a link to /proc/self/fd, which the
    // VFS reads as the prefix's /proc: not there.
    if fs::symlink_metadata("/dev/fd").is_ok_and(|m| m.file_type().is_symlink()) {
        assert_eq!(p.stat("/dev/fd/0", true), Err(status(B_ENTRY_NOT_FOUND)));
    }
    // Through the host's root, a magic link is read as a VFS symlink
    // (a target like "pipe:[123]" or "/dev/pts/0"), never jumped through.
    let found = p.host_path("/SystemRoot/proc/self/root/etc", true).unwrap();
    assert!(found.0.starts_with(&p.prefix), "{found:?}");
}

#[test]
fn symlink_and_bind_cycles_end() {
    let p = Prefix::new();
    symlink("loop2", p.host("loop1")).unwrap();
    symlink("loop1", p.host("loop2")).unwrap();
    assert_eq!(p.stat("/loop1", true), Err(status(B_LINK_LIMIT)));
    assert!(p.stat("/loop1", false).is_ok());

    // A bind of a directory into itself: resolving below it crosses the
    // bind again and again.
    fs::create_dir_all(p.host("b/inner")).unwrap();
    p.vfs
        .mount(
            &Prefix::root(),
            Prefix::path("/b/inner"),
            b"bindfs",
            b"source /b",
        )
        .unwrap();
    assert!(p.stat("/b/inner/inner", true).is_ok());
    let deep = format!("/b{}", "/inner".repeat(50));
    assert_eq!(p.stat(&deep, true), Err(status(B_LINK_LIMIT)));
}

#[test]
fn hidden_names_are_not_found() {
    let p = Prefix::new();
    fs::create_dir_all(p.host(".hyclone/state")).unwrap();
    fs::create_dir_all(p.host("boot/system/.hpkgvfsPackages")).unwrap();
    assert_eq!(p.stat("/.hyclone", true), Err(status(B_ENTRY_NOT_FOUND)));
    assert_eq!(
        p.stat("/.hyclone/state", true),
        Err(status(B_ENTRY_NOT_FOUND))
    );
    assert_eq!(
        p.stat("/boot/system/.hpkgvfsPackages", true),
        Err(status(B_ENTRY_NOT_FOUND))
    );
    // A dirent of a hidden name is skipped too.
    assert!(
        p.vfs
            .dirent(&Prefix::root(), &Prefix::root(), b".hyclone")
            .is_err()
    );
}

#[test]
fn lookups_follow_links_before_dotdot_and_stay_in_the_root() {
    let p = Prefix::new();
    fs::create_dir_all(p.host("x/y/z")).unwrap();
    symlink("x/y/z", p.host("deep")).unwrap();
    let root = Prefix::root();
    // `deep/..` is z's parent, y, not the prefix root.
    assert_eq!(
        p.vfs.lookup(&root, &root, b"deep/..", true).unwrap(),
        Prefix::path("/x/y")
    );
    // Not following the last component keeps the link.
    assert_eq!(
        p.vfs.lookup(&root, &root, b"/deep", false).unwrap(),
        Prefix::path("/deep")
    );
    assert_eq!(
        p.vfs.lookup(&root, &root, b"/deep", true).unwrap(),
        Prefix::path("/x/y/z")
    );
    // In a chroot, `..` stops at the root, and absolute paths start there.
    let jail = Prefix::path("/x");
    assert_eq!(p.vfs.lookup(&jail, &jail, b"../../..", true).unwrap(), jail);
    assert_eq!(
        p.vfs.lookup(&jail, &jail, b"/y", true).unwrap(),
        Prefix::path("/x/y")
    );
    // A working directory outside the chroot is not clamped.
    assert_eq!(
        p.vfs
            .lookup(&jail, &Prefix::path("/boot"), b"..", true)
            .unwrap(),
        root
    );
}

#[test]
fn mounts_and_unmounts() {
    let p = Prefix::new();
    fs::create_dir_all(p.host("mnt")).unwrap();
    let root = Prefix::root();
    // An unknown file system, and a mount on a file.
    assert_eq!(
        p.vfs.mount(&root, Prefix::path("/mnt"), b"nofs", b""),
        Err(status(B_DEVICE_NOT_FOUND))
    );
    let outside = p.outside.as_os_str().as_bytes();
    let on = p
        .vfs
        .mount(&root, Prefix::path("/mnt"), b"systemfs", outside)
        .unwrap();
    assert_eq!(on.device, 7);
    assert_eq!(on.parent_device, 1);
    // A systemfs volume maps the host directory it was given (the mount
    // table grants it).
    let (host, exists) = p.host_path("/mnt/secret", true).unwrap();
    assert_eq!(host, p.outside.join("secret"));
    assert!(exists);
    assert_eq!(
        p.vfs
            .mount(&root, Prefix::path("/mnt"), b"systemfs", outside),
        Err(status(B_BUSY))
    );
    // fs/vfs.cpp:fs_unmount: a node that is no mount's root is
    // B_BAD_VALUE (it was B_DEVICE_NOT_FOUND here before), a path with
    // nothing behind it B_ENTRY_NOT_FOUND.
    assert_eq!(
        p.vfs.unmount(&root, Prefix::path("/mnt/secret")),
        Err(status(B_BAD_VALUE))
    );
    assert_eq!(p.vfs.unmount(&root, Prefix::path("/mnt")), Ok(7));
    assert_eq!(
        p.vfs.unmount(&root, Prefix::path("/mnt")),
        Err(status(B_BAD_VALUE))
    );
    fs::write(p.host("mnt/file"), b"").unwrap();
    assert_eq!(
        p.vfs.unmount(&root, Prefix::path("/mnt/file")),
        Err(status(B_BAD_VALUE))
    );
    assert_eq!(
        p.vfs.unmount(&root, Prefix::path("/mnt/nothing")),
        Err(status(B_ENTRY_NOT_FOUND))
    );
    assert_eq!(
        p.vfs.unmount(&root, Prefix::path("/no/such/dir")),
        Err(status(B_ENTRY_NOT_FOUND))
    );
    assert_eq!(p.vfs.unmount(&root, root.clone()), Err(status(B_BUSY)));
    assert!(p.vfs.fs_info(7).is_none());
    // Bad bindfs arguments (the C++ server throws on "source").
    for args in [&b""[..], b"source", b"src /x"] {
        assert!(
            p.vfs
                .mount(&root, Prefix::path("/mnt"), b"bindfs", args)
                .is_err()
        );
    }
}
