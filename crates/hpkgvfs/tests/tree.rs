//! The merged tree against an in-memory disk: precedence, writable files,
//! shine-through directories, removal and restarts, as the C++ `hpkgvfs`
//! decides them (with the differences its crate documentation lists).

use std::{
    cell::RefCell,
    collections::BTreeMap,
    io::{self, Write},
    rc::Rc,
};

use hpkg::{Entry, EntryKind, Raw};
use hpkgvfs::{Contents, Disk, FileType, NodeStatus, PackageInfo, Source, Time, Tree};

/// One node of the in-memory disk.
#[derive(Debug, Clone)]
struct Mem {
    kind: FileType,
    mode: u32,
    modified: Time,
    data: Rc<RefCell<Vec<u8>>>,
    target: Vec<u8>,
    attributes: Vec<(Vec<u8>, u32, Vec<u8>)>,
}

/// A disk in memory, by path; every change counts the clock up.
#[derive(Debug, Default)]
struct MemDisk {
    nodes: BTreeMap<Vec<Vec<u8>>, Mem>,
    clock: i64,
}

type Path = Vec<Vec<u8>>;

fn join(dir: &Path, name: &[u8]) -> Path {
    let mut path = dir.clone();
    path.push(name.to_vec());
    path
}

struct MemFile(Rc<RefCell<Vec<u8>>>);

impl Write for MemFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl MemDisk {
    fn now(&mut self) -> Time {
        self.clock += 1;
        Time {
            seconds: 1_000_000_000 + self.clock,
            nanos: 0,
        }
    }

    fn add(&mut self, path: Path, kind: FileType, target: &[u8]) -> Rc<RefCell<Vec<u8>>> {
        let data = Rc::new(RefCell::new(Vec::new()));
        let modified = self.now();
        self.nodes.insert(
            path,
            Mem {
                kind,
                mode: 0o755,
                modified,
                data: Rc::clone(&data),
                target: target.to_vec(),
                attributes: Vec::new(),
            },
        );
        data
    }

    fn get(&self, path: &str) -> Option<&Mem> {
        let key: Path = path.split('/').map(|c| c.as_bytes().to_vec()).collect();
        self.nodes.get(&key)
    }

    fn data(&self, path: &str) -> Vec<u8> {
        self.get(path).unwrap().data.borrow().clone()
    }

    fn missing(&self, path: &str) -> bool {
        self.get(path).is_none()
    }
}

impl Disk for MemDisk {
    type Dir = Path;
    type File = MemFile;

    fn status(&mut self, dir: &Path, name: &[u8]) -> io::Result<Option<NodeStatus>> {
        Ok(self.nodes.get(&join(dir, name)).map(|m| NodeStatus {
            kind: m.kind,
            mode: m.mode,
            modified: m.modified,
        }))
    }
    fn allow_writes(&mut self, dir: &Path, name: &[u8]) -> io::Result<()> {
        if let Some(m) = self.nodes.get_mut(&join(dir, name)) {
            m.mode |= 0o200;
        }
        Ok(())
    }
    fn allow_directory_writes(&mut self, _: &Path) -> io::Result<()> {
        Ok(())
    }
    fn directory(&mut self, dir: &Path, name: &[u8]) -> io::Result<Path> {
        let path = join(dir, name);
        match self.nodes.get(&path) {
            Some(m) if m.kind == FileType::Directory => {}
            Some(_) => return Err(io::Error::from(io::ErrorKind::AlreadyExists)),
            None => {
                self.add(path.clone(), FileType::Directory, b"");
            }
        }
        Ok(path)
    }
    fn remove(&mut self, dir: &Path, name: &[u8]) -> io::Result<()> {
        let path = join(dir, name);
        if self
            .nodes
            .keys()
            .any(|k| k.len() > path.len() && k.starts_with(&path))
        {
            return Err(io::Error::from(io::ErrorKind::DirectoryNotEmpty));
        }
        self.nodes
            .remove(&path)
            .map(drop)
            .ok_or(io::Error::from(io::ErrorKind::NotFound))
    }
    fn create_file(&mut self, dir: &Path, name: &[u8]) -> io::Result<MemFile> {
        let path = join(dir, name);
        if self.nodes.contains_key(&path) {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists));
        }
        Ok(MemFile(self.add(path, FileType::File, b"")))
    }
    fn create_symlink(&mut self, dir: &Path, name: &[u8], target: &[u8]) -> io::Result<()> {
        let path = join(dir, name);
        if self.nodes.contains_key(&path) {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists));
        }
        self.add(path, FileType::Symlink, target);
        Ok(())
    }
    fn set_mode(&mut self, dir: &Path, name: &[u8], mode: u32) -> io::Result<()> {
        let m = self.nodes.get_mut(&join(dir, name)).unwrap();
        assert_ne!(m.kind, FileType::Symlink, "a link's mode is never set");
        m.mode = mode;
        Ok(())
    }
    fn set_directory_mode(&mut self, _: &Path, _: u32) -> io::Result<()> {
        Ok(())
    }
    fn set_times(
        &mut self,
        dir: &Path,
        name: &[u8],
        _: Option<Time>,
        modified: Option<Time>,
    ) -> io::Result<()> {
        if let (Some(m), Some(t)) = (self.nodes.get_mut(&join(dir, name)), modified) {
            m.modified = t;
        }
        Ok(())
    }
    fn write_attributes(
        &mut self,
        path: &[Vec<u8>],
        attributes: &[(Vec<u8>, u32, Vec<u8>)],
    ) -> io::Result<()> {
        self.nodes.get_mut(path).unwrap().attributes = attributes.to_vec();
        Ok(())
    }
}

/// Contents are inline bytes; the package file is `copy of <name>`.
struct Inline;

impl Source for Inline {
    fn copy(&mut self, package: &[u8], contents: &Contents, out: &mut dyn Write) -> io::Result<()> {
        match contents {
            Contents::Empty => Ok(()),
            Contents::Raw(Raw::Inline(bytes)) => out.write_all(bytes),
            Contents::Raw(Raw::Heap(_)) => Err(io::Error::other("no heap")),
            Contents::PackageFile => {
                out.write_all(b"copy of ")?;
                out.write_all(package)
            }
        }
    }
    fn attribute(&mut self, _: &[u8], data: &Raw) -> io::Result<Vec<u8>> {
        match data {
            Raw::Inline(bytes) => Ok(bytes.clone()),
            Raw::Heap(_) => Err(io::Error::other("no heap")),
        }
    }
}

fn entry(name: &str, kind: EntryKind, mtime: u64) -> Entry {
    Entry {
        name: name.as_bytes().to_vec(),
        kind,
        permissions: None,
        user: None,
        group: None,
        accessed: (mtime, 0),
        modified: (mtime, 0),
        data: None,
        target: None,
        attributes: Vec::new(),
        children: Vec::new(),
    }
}

fn file(name: &str, mtime: u64, data: &str) -> Entry {
    let mut e = entry(name, EntryKind::File, mtime);
    e.data = Some(Raw::Inline(data.as_bytes().to_vec()));
    e.permissions = Some(0o644);
    e
}

fn dir(name: &str, children: Vec<Entry>) -> Entry {
    let mut e = entry(name, EntryKind::Directory, 100);
    e.children = children;
    e
}

fn info(file_name: &str, name: &str) -> PackageInfo {
    PackageInfo {
        file_name: file_name.as_bytes().into(),
        name: name.as_bytes().to_vec(),
        version: b"1.0-1".to_vec(),
        architecture: "x86_64",
        install_path: b"../..".to_vec(),
        requires: vec![b"haiku".to_vec(), b"lib:libfoo".to_vec(), b"a/b".to_vec()],
        writable_files: Vec::new(),
        writable_directories: Vec::new(),
    }
}

fn package_time() -> Option<Time> {
    Some(Time {
        seconds: 500,
        nanos: 7,
    })
}

fn install(tree: &mut Tree, disk: &mut MemDisk, info: &PackageInfo, toc: Vec<Entry>) {
    tree.merge(info.tree(toc, package_time(), true).unwrap());
    write(tree, disk);
}

fn write(tree: &mut Tree, disk: &mut MemDisk) {
    let mut errors = Vec::new();
    tree.write(disk, &Vec::new(), &mut Inline, &mut |path, e| {
        errors.push(format!("{path:?}: {e}"));
    });
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn a_package_is_written_with_its_links_copy_and_times() {
    let mut disk = MemDisk::default();
    let mut tree = Tree::new();
    let mut bin = file("tool", 300, "tool v1");
    bin.attributes = vec![(b"BEOS:TYPE".to_vec(), 7, Some(Raw::Inline(b"x".to_vec())))];
    let toc = vec![dir("bin", vec![bin]), file(".PackageInfo", 1, "ignored"), {
        let mut link = entry("link", EntryKind::Symlink, 1);
        link.target = Some(b"/etc/passwd".to_vec());
        link
    }];
    install(&mut tree, &mut disk, &info("a-1.hpkg", "a"), toc);

    assert_eq!(disk.data("bin/tool"), b"tool v1");
    let tool = disk.get("bin/tool").unwrap();
    // Write permission goes outside shine-through directories.
    assert_eq!(tool.mode, 0o444);
    assert_eq!(
        tool.modified.seconds, 300,
        "the package's time, not 1000 times it"
    );
    assert_eq!(
        tool.attributes,
        vec![(b"BEOS:TYPE".to_vec(), 7, b"x".to_vec())]
    );
    assert_eq!(disk.get("bin").unwrap().mode, 0o555);
    assert!(disk.missing(".PackageInfo"));
    assert_eq!(disk.get("link").unwrap().target, b"/etc/passwd");
    assert_eq!(disk.data(".hpkgvfsPackages/a-1.hpkg"), b"copy of a-1.hpkg");
    assert_eq!(
        disk.get(".hpkgvfsPackages/a-1.hpkg").unwrap().modified,
        package_time().unwrap()
    );
    assert_eq!(
        disk.get("package-links/a-1.0-1/.self").unwrap().target,
        b"../.."
    );
    assert_eq!(
        disk.get("package-links/a-1.0-1/haiku").unwrap().target,
        b"../.."
    );
    assert!(disk.get("package-links/a-1.0-1/lib~libfoo").is_some());
    // A requirement that is not a name is skipped.
    assert!(
        disk.nodes
            .keys()
            .all(|k| k.iter().all(|c| c != b"a/b" && c != b"b"))
    );
    for shine in ["settings", "cache", "var", "packages", "non-packaged"] {
        assert_eq!(disk.get(shine).unwrap().mode, 0o751, "{shine}");
    }
    assert_eq!(disk.get(".hpkgvfsPackages").unwrap().mode, 0o551);
    assert!(tree.root().is_on_disk());
}

#[test]
fn the_newest_file_wins_whatever_the_order() {
    for newer_first in [false, true] {
        let mut disk = MemDisk::default();
        let mut tree = Tree::new();
        let old = (
            info("old.hpkg", "old"),
            vec![dir("lib", vec![file("x", 200, "old")])],
        );
        let new = (
            info("new.hpkg", "new"),
            vec![dir("lib", vec![file("x", 900, "new")])],
        );
        let (first, second) = if newer_first { (new, old) } else { (old, new) };
        install(&mut tree, &mut disk, &first.0, first.1);
        install(&mut tree, &mut disk, &second.0, second.1);
        assert_eq!(disk.data("lib/x"), b"new", "newer first: {newer_first}");

        // Removing the newer package brings the older file back.
        tree.remove_package(b"new.hpkg");
        write(&mut tree, &mut disk);
        assert_eq!(disk.data("lib/x"), b"old", "newer first: {newer_first}");
        assert!(disk.missing(".hpkgvfsPackages/new.hpkg"));
        assert!(disk.missing("package-links/new-1.0-1"));
    }
}

#[test]
fn removal_takes_files_and_emptied_directories() {
    let mut disk = MemDisk::default();
    let mut tree = Tree::new();
    install(
        &mut tree,
        &mut disk,
        &info("a.hpkg", "a"),
        vec![
            dir("lib", vec![file("a", 1, "a")]),
            dir("only", vec![dir("deep", vec![file("f", 1, "f")])]),
        ],
    );
    install(
        &mut tree,
        &mut disk,
        &info("b.hpkg", "b"),
        vec![dir("lib", vec![file("b", 1, "b")])],
    );
    tree.remove_package(b"a.hpkg");
    write(&mut tree, &mut disk);
    assert!(disk.missing("lib/a"));
    assert_eq!(disk.data("lib/b"), b"b");
    assert!(disk.missing("only/deep/f"));
    assert!(disk.missing("only/deep"));
    assert!(disk.missing("only"));
    assert!(tree.find(&[b"only"]).is_none());
}

#[test]
fn writable_files_in_shine_through_directories_survive() {
    let mut disk = MemDisk::default();
    let mut tree = Tree::new();
    let mut package = info("s.hpkg", "s");
    package.writable_files = vec![
        b"settings/conf".to_vec(),
        b"settings/missing/x".to_vec(),
        b"../x".to_vec(),
    ];
    let mut conf = file("conf", 1, "default");
    conf.permissions = Some(0o444);
    install(
        &mut tree,
        &mut disk,
        &package,
        vec![dir("settings", vec![conf, file("plain", 1, "plain")])],
    );
    let conf = disk.get("settings/conf").unwrap();
    assert_eq!(
        conf.mode, 0o666,
        "made writable for everyone, kept in a shine-through directory"
    );
    assert_eq!(disk.get("settings/plain").unwrap().mode, 0o644);
    // The user edits it; the package goes; the edit stays.
    *disk.get("settings/conf").unwrap().data.borrow_mut() = b"mine".to_vec();
    tree.remove_package(b"s.hpkg");
    write(&mut tree, &mut disk);
    assert_eq!(disk.data("settings/conf"), b"mine");
    assert!(disk.get("settings").is_some());
}

#[test]
fn a_restart_reads_installed_packages_without_contents() {
    let mut disk = MemDisk::default();
    let toc = || vec![dir("bin", vec![file("tool", 1, "tool")])];
    let mut tree = Tree::new();
    install(&mut tree, &mut disk, &info("a.hpkg", "a"), toc());

    // A new server: the installed package, without contents, writes nothing.
    let mut tree = Tree::new();
    tree.merge(
        info("a.hpkg", "a")
            .tree(toc(), package_time(), false)
            .unwrap(),
    );
    let before = disk.clock;
    write(&mut tree, &mut disk);
    assert_eq!(disk.clock, before, "nothing rewritten");
    // Its removal still removes its files.
    tree.remove_package(b"a.hpkg");
    write(&mut tree, &mut disk);
    assert!(disk.missing("bin/tool"));
    assert!(disk.missing(".hpkgvfsPackages/a.hpkg"));
}

#[test]
fn duplicates_in_one_package_keep_the_first() {
    let mut disk = MemDisk::default();
    let mut tree = Tree::new();
    install(
        &mut tree,
        &mut disk,
        &info("d.hpkg", "d"),
        vec![
            file("x", 5, "first"),
            file("x", 9, "second"),
            dir("d", vec![file("a", 1, "a")]),
            dir("d", vec![file("b", 1, "b")]),
        ],
    );
    assert_eq!(disk.data("x"), b"first");
    assert_eq!(disk.data("d/a"), b"a");
    assert_eq!(disk.data("d/b"), b"b");
}

#[test]
fn times_out_of_range_are_unset() {
    assert_eq!(Time::from_package((u64::MAX, 0)), None);
    assert_eq!(Time::from_package((5, 1_000_000_000)), None);
    assert_eq!(
        Time::from_package((5, 999_999_999)),
        Some(Time {
            seconds: 5,
            nanos: 999_999_999
        })
    );
}

#[test]
fn version_and_id_are_joined_as_the_cxx_code_does() {
    use hpkg::{Attribute, AttributeId, IntValue, Value};
    let string = |id, s: &str, children| Attribute {
        id,
        value: Value::String(s.as_bytes().to_vec()),
        children,
    };
    let int = |id, bits| Attribute {
        id,
        value: Value::Int(IntValue {
            bits,
            width: 1,
            signed: false,
        }),
        children: Vec::new(),
    };
    let attributes = vec![
        string(AttributeId::PackageName, "haiku", Vec::new()),
        int(AttributeId::PackageArchitecture, 4),
        string(
            AttributeId::PackageVersionMajor,
            "r1",
            vec![
                string(AttributeId::PackageVersionMinor, "", Vec::new()),
                string(AttributeId::PackageVersionPreRelease, "beta5", Vec::new()),
                int(AttributeId::PackageVersionRevision, 3),
            ],
        ),
        string(
            AttributeId::PackageGlobalWritableFile,
            "settings/d",
            vec![int(AttributeId::PackageIsWritableDirectory, 1)],
        ),
    ];
    let info = PackageInfo::from_attributes(b"haiku.hpkg", &attributes);
    assert_eq!(info.version, b"r1~beta5-3");
    assert_eq!(info.id(), b"haiku-r1~beta5-3-x86_64");
    assert_eq!(info.install_path, b"../..");
    assert_eq!(info.writable_directories, vec![b"settings/d".to_vec()]);
}
