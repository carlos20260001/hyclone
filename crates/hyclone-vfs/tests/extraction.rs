//! Package extraction into a temporary prefix (R2e, ARCHITECTURE.md
//! §22b): the extracted tree against the package itself (names, types,
//! modes, sizes, contents, link targets, times, attributes), restarts,
//! removal, a hostile prefix, and, with `HYCLONE_CXX_SERVER`, against the
//! tree the C++ server extracts from the same package.

use std::{
    collections::BTreeMap,
    fs,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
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

/// What a tree holds, path by path: type, mode, size, link target and a
/// digest of the contents (times are compared against the package
/// instead, C1).
fn listing(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            let meta = fs::symlink_metadata(&path).unwrap();
            let name = path.strip_prefix(root).unwrap().display().to_string();
            let mode = meta.mode() & 0o7777;
            let text = if meta.file_type().is_symlink() {
                format!("link -> {}", fs::read_link(&path).unwrap().display())
            } else if meta.is_dir() {
                format!("dir {mode:o}")
            } else {
                let bytes = fs::read(&path).unwrap_or_default();
                let sum = bytes.iter().fold(0u64, |h, &b| {
                    h.wrapping_mul(1_099_511_628_211) ^ u64::from(b)
                });
                format!("file {mode:o} {} {sum:x}", meta.len())
            };
            out.insert(name, text);
            if meta.is_dir() {
                walk(root, &path, out);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// Paths whose differences from the C++ server are expected, each for a
/// documented reason (ARCHITECTURE.md §22b).
fn expected_difference(path: &str) -> bool {
    // The server copies its own libroot.so; the test's has none.
    path.ends_with("lib/libroot.so")
        // The C++ server writes no extracted attributes (observed: none at
        // all after extracting this package, whose entries have 30); the
        // Rust ones are checked against the package by
        // `a_package_is_extracted_as_it_is_stored`.
        || path.starts_with(".hyclone.pkgfsattrs/")
        // Not extraction: the C++ user map writes default `passwd` and
        // `group` files (not ported, §16), and the Rust set-up creates
        // `shadow` private (§22.2).
        || matches!(path, "etc/passwd" | "etc/group" | "etc/shadow")
}

#[test]
fn the_tree_is_the_one_the_cxx_server_extracts() {
    let Some(cxx) = std::env::var_os("HYCLONE_CXX_SERVER") else {
        eprintln!("HYCLONE_CXX_SERVER is not set: the comparison with the C++ server is skipped");
        return;
    };
    let ours = Scratch::new();
    drop(ours.vfs());
    let theirs = Scratch::new();
    let run = theirs.dir.join("run");
    fs::create_dir_all(&run).unwrap();
    fs::set_permissions(&run, fs::Permissions::from_mode(0o700)).unwrap();
    let mut server = Command::new(cxx)
        .arg("--foreground")
        .env("HPREFIX", theirs.prefix())
        .env("HYCLONE_RUNTIME_DIR", run.join("h"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(theirs.dir.join("cxx.log")).unwrap())
        .spawn()
        .unwrap();
    // The C++ server listens once its volumes are extracted.
    let deadline = Instant::now() + Duration::from_secs(60);
    while !run.join("h/server.sock").exists() {
        assert!(Instant::now() < deadline, "the C++ server did not start");
        thread::sleep(Duration::from_millis(50));
    }
    let _ = server.kill();
    let _ = server.wait();
    println!(
        "{}",
        fs::read_to_string(theirs.dir.join("cxx.log")).unwrap_or_default()
    );

    let ours = listing(&ours.system());
    let theirs = listing(&theirs.system());
    let mut differences = Vec::new();
    for path in ours
        .keys()
        .chain(theirs.keys())
        .collect::<std::collections::BTreeSet<_>>()
    {
        let (a, b) = (ours.get(path), theirs.get(path));
        if a != b && !expected_difference(path) {
            differences.push(format!("{path}: rust {a:?} | c++ {b:?}"));
        }
    }
    println!("{} paths compared", ours.len());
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
