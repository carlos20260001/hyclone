//! Package extraction into a temporary prefix (R2e, ARCHITECTURE.md
//! §22b): the extracted tree against the package itself (names, types,
//! modes, sizes, contents, link targets, times, attributes), restarts,
//! removal, a hostile prefix, and against the golden tree manifest
//! recorded from the tree libhpkg's reader extracted
//! (`crates/hpkg/tests/fixtures/tipster.tree`).

use std::{
    fs,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};

use hpkg::{Entry, EntryKind};
use hyclone_vfs::{Activation, MountType, UserMap, Vfs, VfsPath};

/// The test package, from the reader's fixtures.
fn package_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../hpkg/tests/fixtures/tipster-1.1.1-1-x86_64.hpkg")
}

const PACKAGE: &str = "tipster-1.1.1-1-x86_64.hpkg";

/// A fresh directory with a prefix holding the test package.
struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hcextract-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        let packages = dir.join("prefix/boot/system/packages");
        fs::create_dir_all(&packages).unwrap();
        fs::copy(package_path(), packages.join(PACKAGE)).unwrap();
        // The checkout's mode is the umask's; the golden tree's is this.
        fs::set_permissions(packages.join(PACKAGE), fs::Permissions::from_mode(0o644)).unwrap();
        Self { dir }
    }

    fn prefix(&self) -> PathBuf {
        self.dir.join("prefix")
    }

    fn system(&self) -> PathBuf {
        self.prefix().join("boot/system")
    }

    fn vfs(&self) -> Vfs {
        let me = fs::metadata("/proc/self").unwrap();
        Vfs::standard(&self.prefix(), UserMap::owner(me.uid(), me.gid())).unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = Command::new("chmod")
            .args(["-R", "u+rwx"])
            .arg(&self.dir)
            .status();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Checks the extracted `entries` below `dir` (VFS path `vfs_dir`) against
/// the package; counts the files checked.
fn check(
    package: &mut hpkg::Package<std::io::BufReader<fs::File>>,
    vfs: &Vfs,
    dir: &Path,
    vfs_dir: &VfsPath,
    entries: &[Entry],
    checked: &mut usize,
) {
    for entry in entries {
        if entry.name == b".PackageInfo" && vfs_dir.as_bytes() == b"/boot/system" {
            continue;
        }
        let path = dir.join(std::ffi::OsStr::from_bytes(&entry.name));
        let vfs_path = vfs_dir.join(&entry.name).unwrap();
        let meta =
            fs::symlink_metadata(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let mode = meta.mode() & 0o7777;
        let default = if entry.kind == EntryKind::Directory {
            0o555
        } else {
            0o444
        };
        match entry.kind {
            EntryKind::Directory => assert!(meta.is_dir(), "{}", path.display()),
            EntryKind::File => {
                assert!(meta.is_file(), "{}", path.display());
                let expected = match &entry.data {
                    Some(raw) => package.read_raw(raw).unwrap().into_owned(),
                    None => Vec::new(),
                };
                assert_eq!(fs::read(&path).unwrap(), expected, "{}", path.display());
            }
            EntryKind::Symlink => {
                assert!(meta.file_type().is_symlink(), "{}", path.display());
                assert_eq!(
                    fs::read_link(&path).unwrap().as_os_str().as_bytes(),
                    entry.target.as_deref().unwrap_or_default()
                );
            }
        }
        if entry.kind != EntryKind::Symlink {
            // No write permission outside shine-through directories.
            assert_eq!(
                mode,
                entry.permissions.unwrap_or(default) & 0o7555,
                "{}",
                path.display()
            );
        }
        // C1: the package's own time, not a thousand times it.
        let (seconds, nanos) = entry.modified;
        assert_eq!(
            (meta.mtime(), meta.mtime_nsec()),
            (
                i64::try_from(seconds).unwrap(),
                i64::try_from(nanos).unwrap()
            ),
            "{}",
            path.display()
        );
        for (name, kind, raw) in &entry.attributes {
            let info = vfs.stat_attribute(vfs_path.clone(), name).unwrap();
            assert_eq!(info.kind, Some(*kind), "{} {name:?}", path.display());
            let expected = match raw {
                Some(raw) => package.read_raw(raw).unwrap().into_owned(),
                None => Vec::new(),
            };
            let data = vfs
                .read_attribute(vfs_path.clone(), name, 0, expected.len() + 1)
                .unwrap();
            assert_eq!(data, expected, "{} {name:?}", path.display());
        }
        *checked += 1;
        check(package, vfs, &path, &vfs_path, &entry.children, checked);
    }
}

#[test]
fn a_package_is_extracted_as_it_is_stored() {
    let scratch = Scratch::new();
    let vfs = scratch.vfs();
    let system = scratch.system();

    let mut package = hpkg::Package::open(package_path()).unwrap();
    let toc = package.toc_entries().unwrap();
    let mut checked = 0;
    let root = VfsPath::parse(b"/boot/system").unwrap();
    check(&mut package, &vfs, &system, &root, &toc, &mut checked);
    assert!(checked > 10, "only {checked} entries");

    // The package's copy, its links, and the volume's own directories.
    assert_eq!(
        fs::read(system.join(".hpkgvfsPackages").join(PACKAGE)).unwrap(),
        fs::read(package_path()).unwrap()
    );
    let copy = fs::metadata(system.join(".hpkgvfsPackages").join(PACKAGE)).unwrap();
    let original = fs::metadata(system.join("packages").join(PACKAGE)).unwrap();
    assert_eq!(copy.mode() & 0o7777, 0o444);
    assert_eq!(
        (copy.mtime(), copy.mtime_nsec()),
        (original.mtime(), original.mtime_nsec())
    );
    let links = system.join("package-links/tipster-1.1.1-1");
    assert_eq!(
        fs::read_link(links.join(".self")).unwrap(),
        Path::new("../..")
    );
    assert_eq!(
        fs::read_link(links.join("haiku")).unwrap(),
        Path::new("../..")
    );
    assert_eq!(fs::metadata(&system).unwrap().mode() & 0o7777, 0o551);
    for shine in ["settings", "cache", "var", "non-packaged", "packages"] {
        assert_eq!(
            fs::metadata(system.join(shine)).unwrap().mode() & 0o7777,
            0o751,
            "{shine}"
        );
    }
    assert!(!system.join(".PackageInfo").exists());
}

#[test]
fn a_restart_keeps_and_a_removal_takes() {
    let scratch = Scratch::new();
    drop(scratch.vfs());
    let tool = scratch.system().join("apps/Tipster");
    let before = fs::metadata(&tool).unwrap();

    // Nothing changed: nothing is written again.
    drop(scratch.vfs());
    let after = fs::metadata(&tool).unwrap();
    assert_eq!(before.ino(), after.ino());
    assert_eq!(before.ctime_nsec(), after.ctime_nsec());

    // A newer package file is extracted again.
    let packaged = scratch.system().join("packages").join(PACKAGE);
    filetime_now_plus(&packaged);
    drop(scratch.vfs());
    assert_ne!(fs::metadata(&tool).unwrap().ino(), before.ino());

    // Gone from packages/: its files, its copy and its attributes go.
    fs::remove_file(&packaged).unwrap();
    drop(scratch.vfs());
    let system = scratch.system();
    assert!(!tool.exists());
    assert!(!system.join("apps").exists());
    assert!(!system.join("data/Tipster").exists());
    assert!(!system.join(".hpkgvfsPackages").join(PACKAGE).exists());
    assert!(!system.join("package-links/tipster-1.1.1-1").exists());
    assert!(!system.join(".hyclone.pkgfsattrs/fapps").exists());
    // The volume's own directories stay.
    assert!(system.join("settings").is_dir());
}

/// Moves `path`'s modification time a minute later.
fn filetime_now_plus(path: &Path) {
    let status = Command::new("touch")
        .args(["-d", "+1 minute"])
        .arg(path)
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn links_in_the_prefix_are_not_followed() {
    let scratch = Scratch::new();
    let outside = scratch.dir.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("Tipster"), b"host").unwrap();
    fs::set_permissions(outside.join("Tipster"), fs::Permissions::from_mode(0o644)).unwrap();
    // A link where the package's directory goes, and one where its file
    // goes inside a real directory.
    symlink(&outside, scratch.system().join("apps")).unwrap();
    fs::create_dir_all(scratch.system().join("data")).unwrap();
    symlink(
        outside.join("Tipster"),
        scratch.system().join("data/Tipster"),
    )
    .unwrap();
    // A package name in packages/ that leads out of the prefix.
    symlink("/etc/passwd", scratch.system().join("packages/evil.hpkg")).unwrap();

    drop(scratch.vfs());
    assert_eq!(fs::read(outside.join("Tipster")).unwrap(), b"host");
    assert_eq!(
        fs::metadata(outside.join("Tipster")).unwrap().mode() & 0o7777,
        0o644
    );
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
    let apps = fs::symlink_metadata(scratch.system().join("apps")).unwrap();
    assert!(
        apps.is_dir(),
        "the link was replaced by the package's directory"
    );
    assert!(scratch.system().join("apps/Tipster").is_file());
    assert!(scratch.system().join("data/Tipster").is_dir());
    assert!(!scratch.system().join(".hpkgvfsPackages/evil.hpkg").exists());
}

/// The golden tree manifest of the test package, recorded once from the
/// tree the C++ server reading packages with libhpkg's parser extracted
/// (`xtask hpkg-tree`; the format is in its header).
const GOLDEN_TREE: &str = include_str!("../../hpkg/tests/fixtures/tipster.tree");

/// FNV-1a 64, the manifest's content hash (and the package dump's).
fn fnv1a(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf2_9ce4_8422_2325u64, |hash, &b| {
        (hash ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Paths the manifest leaves out, each for a documented reason
/// (ARCHITECTURE.md §22b).
fn left_out(path: &str) -> bool {
    // The attribute store's contents: the attributes are compared through
    // the VFS. The directory itself is compared.
    path.starts_with(".hyclone.pkgfsattrs/")
        // Not extraction: the C++ user map writes default `passwd` and
        // `group` files (not ported, §16), and the Rust set-up creates
        // `shadow` private (§22.2).
        || matches!(path, "etc/passwd" | "etc/group" | "etc/shadow")
}

/// The host file that the prefix set-up copies to `path`, if it is one:
/// the host's name and resolver (`setup.rs`, `NETWORK_FILES`). Their
/// contents depend on the host, so the manifest records them as `host`,
/// and the test compares them with the live host file, read at test time.
fn from_the_host(path: &str) -> Option<&'static str> {
    match path {
        "settings/network/hostname" => Some("/etc/hostname"),
        "settings/network/hosts" => Some("/etc/hosts"),
        "settings/network/resolv.conf" => Some("/etc/resolv.conf"),
        _ => None,
    }
}

/// The manifest's type lines of the tree below `system`: one per path,
/// with type, mode, size, content hash or link target.
fn tree_lines(system: &Path) -> Vec<String> {
    fn line(system: &Path, path: &Path) -> Option<String> {
        let name = path.strip_prefix(system).unwrap().to_str().unwrap();
        let name = if name.is_empty() { "." } else { name };
        if left_out(name) {
            return None;
        }
        let meta = fs::symlink_metadata(path).unwrap();
        let mode = meta.mode() & 0o7777;
        Some(if meta.file_type().is_symlink() {
            format!("{name}\tlink\t{}", fs::read_link(path).unwrap().display())
        } else if meta.is_dir() {
            format!("{name}\tdir\t{mode:o}")
        } else {
            let bytes = fs::read(path).unwrap();
            if from_the_host(name).is_some_and(|host| fs::read(host).ok() == Some(bytes.clone())) {
                return Some(format!("{name}\tfile\t{mode:o}\thost"));
            }
            // Anything else, a host file's copy that differs from it too,
            // by its contents.
            format!(
                "{name}\tfile\t{mode:o}\t{}\t{:016x}",
                bytes.len(),
                fnv1a(&bytes)
            )
        })
    }
    fn walk(system: &Path, dir: &Path, out: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            out.extend(line(system, &path));
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                walk(system, &path, out);
            }
        }
    }
    let mut out = Vec::from_iter(line(system, system));
    walk(system, system, &mut out);
    out
}

#[test]
fn the_tree_is_the_golden_one() {
    let scratch = Scratch::new();
    let vfs = scratch.vfs();
    let system = scratch.system();
    // A host file this host does not have is not copied: then its copy
    // must be absent, and its golden line is not expected.
    let golden: Vec<&str> = GOLDEN_TREE
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter(|l| {
            let path = l.split('\t').next().unwrap_or_default();
            match from_the_host(path) {
                Some(host) if fs::read(host).is_err() => {
                    assert!(
                        fs::symlink_metadata(system.join(path)).is_err(),
                        "{path} copied from {host}, which cannot be read"
                    );
                    false
                }
                _ => true,
            }
        })
        .collect();

    // Ours: the tree, then the time and each attribute the golden names,
    // read back (a missing one gives no line, so it shows as a difference).
    let mut ours = tree_lines(&system);
    for line in &golden {
        let fields: Vec<&str> = line.split('\t').collect();
        match fields.as_slice() {
            [path, "mtime", ..] => {
                if let Ok(meta) = fs::symlink_metadata(system.join(path)) {
                    ours.push(format!(
                        "{path}\tmtime\t{}\t{}",
                        meta.mtime(),
                        meta.mtime_nsec()
                    ));
                }
            }
            [path, "attr", name, ..] => {
                let node = VfsPath::parse(format!("/boot/system/{path}").as_bytes()).unwrap();
                if let Ok(info) = vfs.stat_attribute(node.clone(), name.as_bytes()) {
                    let size = usize::try_from(info.size).unwrap();
                    let data = vfs
                        .read_attribute(node, name.as_bytes(), 0, size + 1)
                        .unwrap();
                    let kind = info.kind.map_or("none".to_owned(), |k| k.to_string());
                    ours.push(format!(
                        "{path}\tattr\t{name}\t{kind}\t{}\t{:016x}",
                        data.len(),
                        fnv1a(&data)
                    ));
                }
            }
            _ => {}
        }
    }
    let ours: std::collections::BTreeSet<&str> = ours.iter().map(String::as_str).collect();
    let golden: std::collections::BTreeSet<&str> = golden.into_iter().collect();
    let mut differences: Vec<String> = golden
        .difference(&ours)
        .map(|l| format!("golden only: {l}"))
        .collect();
    differences.extend(
        ours.difference(&golden)
            .map(|l| format!("ours only:   {l}")),
    );
    println!("{} manifest lines compared", golden.len());
    assert!(golden.len() > 50, "only {} golden lines", golden.len());
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}

#[test]
fn volume_and_package_infos() {
    let scratch = Scratch::new();
    let vfs = scratch.vfs();
    let root = VfsPath::root();
    let system = VfsPath::parse(b"/boot/system/apps").unwrap();
    let info = vfs.package_volume_info(&root, system.clone()).unwrap();
    let boot = vfs
        .read_stat(&root, VfsPath::parse(b"/boot").unwrap(), false)
        .unwrap();
    let packages = vfs
        .read_stat(
            &root,
            VfsPath::parse(b"/boot/system/packages").unwrap(),
            false,
        )
        .unwrap();
    assert_eq!(info.kind, MountType::System);
    assert_eq!(info.scope, (boot.dev, boot.ino));
    assert_eq!(info.packages, (packages.dev, packages.ino));

    let (directory, listed) = vfs.package_infos(&root, system).unwrap();
    assert_eq!(directory, (packages.dev, packages.ino));
    let package = vfs
        .read_stat(
            &root,
            VfsPath::parse(format!("/boot/system/packages/{PACKAGE}").as_bytes()).unwrap(),
            true,
        )
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, PACKAGE.as_bytes());
    assert_eq!(listed[0].node, (package.dev, package.ino));

    // Off packagefs: B_BAD_VALUE.
    let bad = vfs.package_volume_info(&root, VfsPath::parse(b"/boot").unwrap());
    assert_eq!(bad.unwrap_err().code(), haiku_abi::B_BAD_VALUE);
}

#[test]
fn activation_changes_remove_and_extract() {
    let scratch = Scratch::new();
    let vfs = scratch.vfs();
    let root = VfsPath::root();
    let volume = VfsPath::parse(b"/boot/system").unwrap();
    let tool = scratch.system().join("apps/Tipster");
    let name = PACKAGE.as_bytes().to_vec();
    vfs.change_package_activation(
        &root,
        volume.clone(),
        &[
            (Activation::Deactivate, name.clone()),
            (Activation::Deactivate, b"missing.hpkg".to_vec()),
            (Activation::Activate, b"../../escape.hpkg".to_vec()),
        ],
    )
    .unwrap();
    assert!(!tool.exists());
    assert!(
        !scratch
            .system()
            .join(".hpkgvfsPackages")
            .join(PACKAGE)
            .exists()
    );
    vfs.change_package_activation(
        &root,
        volume.clone(),
        &[(Activation::Activate, name.clone())],
    )
    .unwrap();
    assert!(tool.is_file());
    // Held open, so its inode number cannot be reused by the new file.
    let old = fs::File::open(&tool).unwrap();
    let before = old.metadata().unwrap().ino();
    vfs.change_package_activation(&root, volume, &[(Activation::Reactivate, name)])
        .unwrap();
    assert_ne!(fs::metadata(&tool).unwrap().ino(), before);
    drop(old);
}

/// packagefs `Volume.cpp:_CreateUnpackingNode` gives every node of an
/// activated package a new id (`fNextNodeID++`), so a package deactivated
/// and activated again has new nodes, even when the host reuses the
/// removed files' inode numbers; and the old node's entry ref leads
/// nowhere, so it never reaches the new package's files.
#[test]
fn a_reactivated_package_has_new_nodes_and_its_old_refs_go() {
    let scratch = Scratch::new();
    let vfs = scratch.vfs();
    let root = VfsPath::root();
    let volume = VfsPath::parse(b"/boot/system").unwrap();
    let tool = VfsPath::parse(b"/boot/system/apps/Tipster").unwrap();
    let apps = VfsPath::parse(b"/boot/system/apps").unwrap();
    let name = PACKAGE.as_bytes().to_vec();
    for round in 0..10 {
        let old = vfs.read_stat(&root, tool.clone(), true).unwrap();
        let old_dir = vfs.read_stat(&root, apps.clone(), true).unwrap();
        let key = hyclone_vfs::ref_key(old.dev, old.ino);
        let dir_key = hyclone_vfs::ref_key(old_dir.dev, old_dir.ino);
        vfs.register_ref(key, tool.clone());
        vfs.register_ref(dir_key, apps.clone());
        vfs.change_package_activation(
            &root,
            volume.clone(),
            &[(Activation::Deactivate, name.clone())],
        )
        .unwrap();
        assert_eq!(vfs.entry_ref(key), None, "round {round}: the file's ref");
        vfs.change_package_activation(
            &root,
            volume.clone(),
            &[(Activation::Activate, name.clone())],
        )
        .unwrap();
        let new = vfs.read_stat(&root, tool.clone(), true).unwrap();
        assert_ne!(new.ino, old.ino, "round {round}: the file is a new node");
        let new_dir = vfs.read_stat(&root, apps.clone(), true).unwrap();
        assert_ne!(new_dir.ino, old_dir.ino, "round {round}: the directory too");
        assert_eq!(
            vfs.entry_ref(key),
            None,
            "round {round}: the old file's ref"
        );
        assert_eq!(
            vfs.entry_ref(dir_key),
            None,
            "round {round}: the old directory's ref"
        );
    }
}

#[test]
fn a_mounted_packagefs_extracts_and_cleans_up() {
    let scratch = Scratch::new();
    let vfs = scratch.vfs();
    let root = VfsPath::root();
    let host = scratch.prefix().join("boot/home/custom");
    fs::create_dir_all(host.join("packages")).unwrap();
    fs::copy(package_path(), host.join("packages").join(PACKAGE)).unwrap();
    fs::write(host.join("mine"), b"user file").unwrap();
    let point = VfsPath::parse(b"/boot/home/custom").unwrap();

    let refused = vfs.mount(&root, point.clone(), b"packagefs", b"type nonsense");
    assert_eq!(refused.unwrap_err().code(), haiku_abi::B_BAD_VALUE);

    vfs.mount(&root, point.clone(), b"packagefs", b"type custom")
        .unwrap();
    assert!(host.join("apps/Tipster").is_file());
    let info = vfs.package_volume_info(&root, point.clone()).unwrap();
    assert_eq!(info.kind, MountType::Custom);
    assert_eq!(info.scope, (-1, 0));
    let stat = vfs
        .read_stat(
            &root,
            VfsPath::parse(b"/boot/home/custom/apps/Tipster").unwrap(),
            false,
        )
        .unwrap();
    assert_eq!(Some(stat.dev), vfs.fs_info(stat.dev).map(|i| i.dev));
    let fs = vfs.fs_info(stat.dev).unwrap();
    assert_eq!(fs.fsh_name, b"packagefs");
    assert_eq!(fs.volume_name, b"custom");

    vfs.unmount(&root, point).unwrap();
    assert!(!host.join("apps").exists());
    assert!(!host.join(".hpkgvfsPackages").exists());
    assert!(!host.join(".hyclone.pkgfsattrs").exists());
    assert_eq!(fs::read(host.join("mine")).unwrap(), b"user file");
    assert!(host.join("packages").join(PACKAGE).is_file());
}
