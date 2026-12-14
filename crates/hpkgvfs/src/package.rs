//! A package's own tree (the C++ `HpkgVfs::Package` and
//! `Entry::FromAttribute`).

use std::sync::Arc;

use hpkg::{Attribute as PackageAttribute, AttributeId, Entry, EntryKind, validate_entry_name};

use crate::{
    Error,
    tree::{Attribute, Contents, Directory, Kind, Node, PackageId, Time},
};

/// The most entries a package may have (its table of contents and the
/// nodes made for it). Far above any real package; it bounds the tree a
/// hostile one can build.
pub const MAX_ENTRIES: usize = 1 << 20;

/// owner read, exec | group read, exec | others exec: the directories and
/// links the server makes for a package.
const PACKAGE_DIRECTORY: u32 = 0o551;
/// Read for everyone: the package file's copy.
const READ_ONLY: u32 = 0o444;

/// What a package says about itself, as the C++ `Package` constructor reads
/// it from the package attributes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageInfo {
    /// The package file's name, which identifies the package in the tree.
    pub file_name: PackageId,
    /// `package:name`.
    pub name: Vec<u8>,
    /// The version: `major[.minor][.micro][~pre-release][-revision]`.
    pub version: Vec<u8>,
    /// The architecture's name, empty if unknown.
    pub architecture: &'static str,
    /// `package:install-path`, the target of `.self` (default `../..`).
    pub install_path: Vec<u8>,
    /// `package:requires`, the names only.
    pub requires: Vec<Vec<u8>>,
    /// `package:global-writable-file` entries that are files.
    pub writable_files: Vec<Vec<u8>>,
    /// `package:global-writable-file` entries marked as directories.
    pub writable_directories: Vec<Vec<u8>>,
}

/// The name of architecture number `value` (`PkgArchitecture`), as the C++
/// code names them; it names neither M68K nor SPARC.
fn architecture(value: u64) -> &'static str {
    match value {
        0 => "any",
        1 => "x86",
        2 => "x86_gcc2",
        3 => "source",
        4 => "x86_64",
        5 => "ppc",
        6 => "arm",
        9 => "arm64",
        10 => "riscv64",
        _ => "",
    }
}

impl PackageInfo {
    /// Reads the package attributes of the package file `file_name`.
    #[must_use]
    pub fn from_attributes(file_name: &[u8], attributes: &[PackageAttribute]) -> Self {
        let mut info = Self {
            file_name: Arc::from(file_name),
            name: Vec::new(),
            version: Vec::new(),
            architecture: "",
            install_path: b"../..".to_vec(),
            requires: Vec::new(),
            writable_files: Vec::new(),
            writable_directories: Vec::new(),
        };
        let text = |a: &PackageAttribute| a.as_bytes().unwrap_or_default().to_vec();
        for attribute in attributes {
            match attribute.id {
                AttributeId::PackageName => info.name = text(attribute),
                AttributeId::PackageArchitecture => {
                    info.architecture =
                        architecture(attribute.as_int().map_or(u64::MAX, |v| v.as_u64()));
                }
                AttributeId::PackageVersionMajor => info.version.extend(version(attribute)),
                AttributeId::PackageRequires => info.requires.push(text(attribute)),
                AttributeId::PackageGlobalWritableFile => {
                    let directory = attribute
                        .child(AttributeId::PackageIsWritableDirectory)
                        .and_then(PackageAttribute::as_int)
                        .is_some_and(|v| v.as_i64() == 1);
                    if directory {
                        info.writable_directories.push(text(attribute));
                    } else {
                        info.writable_files.push(text(attribute));
                    }
                }
                AttributeId::PackageInstallPath => info.install_path = text(attribute),
                _ => {}
            }
        }
        info
    }

    /// `<name>-<version>-<architecture>`.
    #[must_use]
    pub fn id(&self) -> Vec<u8> {
        let mut id = self.install_folder();
        id.push(b'-');
        id.extend_from_slice(self.architecture.as_bytes());
        id
    }

    /// `<name>-<version>`, the package's directory in `package-links`.
    #[must_use]
    pub fn install_folder(&self) -> Vec<u8> {
        let mut folder = self.name.clone();
        folder.push(b'-');
        folder.extend_from_slice(&self.version);
        folder
    }

    /// The package's tree (the C++ `GetRootEntry`): its table of contents
    /// `toc`, the copy of the package file in `.hpkgvfsPackages`, and
    /// `package-links/<name>-<version>/` with `.self` and the requirements.
    /// `modified` is the package file's modification time. With `extract`
    /// the nodes are to be written; without, they count as on disk already
    /// (an installed package, read to know its files). Either way a file
    /// keeps where its data is in the package (offsets, not the data), so
    /// it can be written later from the package's installed copy.
    ///
    /// # Errors
    ///
    /// More than [`MAX_ENTRIES`] entries.
    pub fn tree(
        &self,
        toc: Vec<Entry>,
        modified: Option<Time>,
        extract: bool,
    ) -> Result<Node, Error> {
        let owner = &self.file_name;
        let mut budget = MAX_ENTRIES;
        let made = |name: &[u8], kind: Kind, mode: u32| {
            let mut node = Node::new(name.to_vec(), kind, mode, Arc::clone(owner));
            node.modified = modified;
            node.on_disk = !extract;
            node
        };
        let directory = |name: &[u8]| {
            made(
                name,
                Kind::Directory(Directory::default()),
                PACKAGE_DIRECTORY,
            )
        };

        let mut root = directory(b"");
        let mut root_children = Directory::default();

        let mut cache = directory(b".hpkgvfsPackages");
        if validate_entry_name(owner).is_ok() {
            let copy = made(owner, Kind::File(Contents::PackageFile), READ_ONLY);
            add(&mut cache, copy);
        }
        root_children.add_child(cache, false);

        let folder = self.install_folder();
        if validate_entry_name(&folder).is_ok() {
            let mut current = directory(&folder);
            add(
                &mut current,
                made(
                    b".self",
                    Kind::Symlink(self.install_path.clone()),
                    PACKAGE_DIRECTORY,
                ),
            );
            for required in &self.requires {
                let name: Vec<u8> = required
                    .iter()
                    .map(|&b| if b == b':' { b'~' } else { b })
                    .collect();
                if validate_entry_name(&name).is_ok() {
                    add(
                        &mut current,
                        made(&name, Kind::Symlink(b"../..".to_vec()), PACKAGE_DIRECTORY),
                    );
                }
            }
            let mut links = directory(b"package-links");
            add(&mut links, current);
            root_children.add_child(links, false);
        }

        for entry in toc {
            if entry.name == b".PackageInfo" {
                // Kept in the package for convenience, ignored by packagefs:
                // the C++ code removes it, which marks the name changed.
                root_children.changed.insert(entry.name);
                continue;
            }
            root_children.add_child(node_of(entry, owner, extract, &mut budget)?, false);
        }
        root.kind = Kind::Directory(root_children);

        for path in self.writable_files.iter().chain(&self.writable_directories) {
            let components: Vec<&[u8]> = path.split(|&b| b == b'/').collect();
            root.add_write_permission(&components);
        }
        Ok(root)
    }
}

/// Adds `child` to the directory node `parent`.
fn add(parent: &mut Node, child: Node) {
    if let Kind::Directory(directory) = &mut parent.kind {
        directory.add_child(child, false);
    }
}

/// The version string of a `package:version.major` attribute and its
/// children, as the C++ code joins them.
fn version(major: &PackageAttribute) -> Vec<u8> {
    let part = |id| {
        major
            .child(id)
            .and_then(PackageAttribute::as_bytes)
            .filter(|s| !s.is_empty())
    };
    let mut version = major.as_bytes().unwrap_or_default().to_vec();
    if let Some(minor) = part(AttributeId::PackageVersionMinor) {
        version.push(b'.');
        version.extend_from_slice(minor);
    }
    if let Some(micro) = part(AttributeId::PackageVersionMicro) {
        version.push(b'.');
        version.extend_from_slice(micro);
    }
    if let Some(pre_release) = part(AttributeId::PackageVersionPreRelease) {
        version.push(b'~');
        version.extend_from_slice(pre_release);
    }
    if let Some(revision) = major
        .child(AttributeId::PackageVersionRevision)
        .and_then(PackageAttribute::as_int)
    {
        version.push(b'-');
        version.extend_from_slice(revision.as_i64().to_string().as_bytes());
    }
    version
}

/// A table-of-contents entry and its children as nodes of `owner` (the C++
/// `Entry::FromAttribute`).
fn node_of(
    entry: Entry,
    owner: &PackageId,
    extract: bool,
    budget: &mut usize,
) -> Result<Node, Error> {
    *budget = budget.checked_sub(1).ok_or(Error::TooManyEntries)?;
    let default_mode = match entry.kind {
        EntryKind::Directory => 0o555,
        EntryKind::File | EntryKind::Symlink => READ_ONLY,
    };
    let kind = match entry.kind {
        EntryKind::File => Kind::File(entry.data.map_or(Contents::Empty, Contents::Raw)),
        EntryKind::Directory => Kind::Directory(Directory::default()),
        EntryKind::Symlink => Kind::Symlink(entry.target.unwrap_or_default()),
    };
    let mut node = Node::new(
        entry.name,
        kind,
        entry.permissions.unwrap_or(default_mode),
        Arc::clone(owner),
    );
    node.accessed = Time::from_package(entry.accessed);
    node.modified = Time::from_package(entry.modified);
    node.attributes = entry
        .attributes
        .into_iter()
        .map(|(name, kind, data)| Attribute { name, kind, data })
        .collect();
    node.on_disk = !extract;
    if let Kind::Directory(directory) = &mut node.kind {
        for child in entry.children {
            directory.add_child(node_of(child, owner, extract, budget)?, false);
        }
    }
    Ok(node)
}
