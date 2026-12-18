//! Any bytes, read as two packages that are merged into one `hpkgvfs` tree,
//! walked, one of them removed, and the rest written to a disk stand-in.
//! The tree must never panic or grow without bound, and every name it asks
//! the disk to create must be a single component, so no package can make
//! extraction write outside the directory it is given.

#![no_main]

use std::io::{self, Cursor, Sink};

use hpkg::{Package, Raw};
use hpkgvfs::{Contents, Disk, NodeStatus, PackageInfo, Source, Time, Tree};
use libfuzzer_sys::fuzz_target;

/// A volume that keeps nothing, but checks every name it is given.
struct CheckingDisk;

/// Fails the run if `name` is anything but one plain path component.
fn component(name: &[u8]) {
    assert!(
        !(name.is_empty()
            || name == b"."
            || name == b".."
            || name.iter().any(|&b| b == b'/' || b == 0)),
        "a package made the tree name {name:?} on disk"
    );
}

impl Disk for CheckingDisk {
    type Dir = ();
    type File = Sink;

    fn status(&mut self, (): &(), name: &[u8]) -> io::Result<Option<NodeStatus>> {
        component(name);
        Ok(None)
    }
    fn allow_writes(&mut self, (): &(), name: &[u8]) -> io::Result<()> {
        component(name);
        Ok(())
    }
    fn allow_directory_writes(&mut self, (): &()) -> io::Result<()> {
        Ok(())
    }
    fn directory(&mut self, (): &(), name: &[u8]) -> io::Result<()> {
        component(name);
        Ok(())
    }
    fn remove(&mut self, (): &(), name: &[u8]) -> io::Result<()> {
        component(name);
        Ok(())
    }
    fn create_file(&mut self, (): &(), name: &[u8]) -> io::Result<Sink> {
        component(name);
        Ok(io::sink())
    }
    fn create_symlink(&mut self, (): &(), name: &[u8], _target: &[u8]) -> io::Result<()> {
        // The target is data: a link may point anywhere, and following it
        // is the VFS's business. Only its own name matters here.
        component(name);
        Ok(())
    }
    fn set_mode(&mut self, (): &(), name: &[u8], _mode: u32) -> io::Result<()> {
        component(name);
        Ok(())
    }
    fn set_directory_mode(&mut self, (): &(), _mode: u32) -> io::Result<()> {
        Ok(())
    }
    fn set_times(
        &mut self,
        (): &(),
        name: &[u8],
        _accessed: Option<Time>,
        _modified: Option<Time>,
    ) -> io::Result<()> {
        component(name);
        Ok(())
    }
    fn write_attributes(
        &mut self,
        path: &[Vec<u8>],
        _attributes: &[(Vec<u8>, u32, Vec<u8>)],
    ) -> io::Result<()> {
        for name in path {
            component(name);
        }
        Ok(())
    }
}

/// File contents and attributes: none (the reader is fuzzed on its own, by
/// `hpkg_package`).
struct EmptySource;

impl Source for EmptySource {
    fn copy(&mut self, _package: &[u8], _contents: &Contents, _out: &mut dyn io::Write) -> io::Result<()> {
        Ok(())
    }
    fn attribute(&mut self, _package: &[u8], _data: &Raw) -> io::Result<Vec<u8>> {
        Ok(Vec::new())
    }
}

/// The package `bytes` as a tree, if it reads as one.
fn package_tree(file_name: &[u8], bytes: &[u8]) -> Option<hpkgvfs::Node> {
    let mut package = Package::from_reader(Cursor::new(bytes)).ok()?;
    let attributes = package.package_attributes().ok()?;
    let toc = package.toc_entries().ok()?;
    let info = PackageInfo::from_attributes(file_name, &attributes);
    // Both ways: to extract, and as an installed package already on disk.
    info.tree(toc.clone(), None, false).ok()?;
    info.tree(toc, None, true).ok()
}

/// Every node of the tree, depth first, as the VFS lists them.
fn walk(node: &hpkgvfs::Node, depth: usize) {
    assert!(depth <= 512, "a tree deeper than any package can make");
    let _ = (node.name(), node.kind(), node.mode(), node.modified());
    let _ = node.owners().count();
    if let Some(directory) = node.directory() {
        for name in directory.names() {
            for child in directory.candidates(name) {
                walk(child, depth + 1);
            }
        }
    }
}

fuzz_target!(|data: &[u8]| {
    // The first two bytes say where the first package ends.
    let Some((split, rest)) = data.split_first_chunk::<2>() else {
        return;
    };
    let at = usize::from(u16::from_le_bytes(*split)).min(rest.len());
    let (first, second) = rest.split_at(at);

    let mut tree = Tree::new();
    for (name, bytes) in [(&b"first.hpkg"[..], first), (&b"second.hpkg"[..], second)] {
        if let Some(node) = package_tree(name, bytes) {
            tree.merge(node);
        }
    }
    walk(tree.root(), 0);
    let _ = tree.find(&[b"bin", b"x"]);

    tree.remove_package(b"first.hpkg");
    walk(tree.root(), 0);
    tree.write(&mut CheckingDisk, &(), &mut EmptySource, &mut |_, _| {});
});
