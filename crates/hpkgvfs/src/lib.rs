//! The merged file tree of a set of packages (the C++ `hpkgvfs` library of
//! `hpkgvfs_analyze/src/lib`, docs/rust/ARCHITECTURE.md §22b).
//!
//! A packagefs volume shows the files of every active package in one tree.
//! HyClone does not serve that tree from the packages: it writes it out to
//! the volume's host directory and lets guests open the files there. This
//! crate holds the tree and decides what to write; the writing itself goes
//! through the [`Disk`] trait, which `hyclone-vfs` implements with `*at()`
//! calls on descriptors (so this crate does no file I/O and has no
//! `unsafe`).
//!
//! # The model, as in the C++ code
//!
//! - A [`Tree`] starts with the volume's own directories
//!   ([`Tree::new`]: `non-packaged`, `settings`, `cache`, `packages`, `var`,
//!   which are *shine-through*: writable, and their writable files survive
//!   package changes; and `.hpkgvfsPackages`).
//! - Each package becomes a tree of its own ([`PackageInfo::tree`]): its
//!   table of contents, a copy of the package file in `.hpkgvfsPackages`,
//!   and `package-links/<name>-<version>/` with `.self` and one link per
//!   requirement. Its global writable files and directories get write
//!   permission.
//! - [`Tree::merge`] adds a package: directories merge, and files with the
//!   same name are *candidates*, ordered by precedence (newer modification
//!   time first; for two directories, more attributes first). The first
//!   candidate is the one on disk.
//! - [`Tree::remove_package`] removes a package's nodes, remembering which
//!   names changed and which directories went, so [`Tree::write`] can
//!   remove them on disk.
//! - Every node remembers whether it is on disk; [`Tree::write`] writes
//!   only what is not. A file holds where its data is in its package, not
//!   the data (the C++ code held the data, and dropped it once written).
//!
//! # Where this differs from the C++ code
//!
//! - **Times** (C1): a package time is `seconds` plus `nanos`; the C++ code
//!   multiplies the seconds by 1000, and its writer passes the whole time
//!   in nanoseconds as `tv_nsec`, so no time was ever set on disk.
//! - **Precedence on disk**: a candidate that is not on disk yet and
//!   becomes the first one records its name as changed, so the older file
//!   on disk is replaced. The C++ `AddChild` records nothing, and as most
//!   package files have owner write permission (the "keep a writable file"
//!   rule) the file of whichever package was extracted first stayed.
//! - **Errors are not fatal**: a duplicate name in one package keeps the
//!   first entry (the C++ code throws, ending the server); a writable-file
//!   path that is not in the package is skipped (the C++ code throws for a
//!   missing directory in it); every node that cannot be written is
//!   reported and left for the next write.
//! - **No set-id files**: a file's set-user-id and set-group-id bits are
//!   cleared on purpose; the C++ writer lost them as a side effect of its
//!   `lchown` (directories keep set-group-id in both).
//! - **Owners are not set**: the C++ writer looks the package's user and
//!   group names up in the *host's* user database and `lchown`s; those
//!   names are the guest's, and a normal user cannot give files away.
//! - **Nothing is written empty**: a file that must be written again (a
//!   candidate that becomes active when a newer package goes) is read from
//!   its package's installed copy; the C++ code had dropped its contents and
//!   wrote an empty file (or an empty link). An installed package's
//!   writable files are not rewritten at every start (the C++
//!   `AddPermissions` took them off disk, and recreated a file the user had
//!   removed, empty).
//!
//! # Untrusted input
//!
//! Packages are untrusted. Entry names come from `hpkg`, which checks each
//! is one safe path component; names this crate makes from package data
//! (`<name>-<version>`, requirements) are checked the same way and skipped
//! if unsafe; a package has at most [`MAX_ENTRIES`] entries; link targets
//! are data, never followed here. Nothing here panics on package data.

#![forbid(unsafe_code)]

mod package;
mod tree;
mod write;

pub use package::{MAX_ENTRIES, PackageInfo};
pub use tree::{Attribute, Contents, Kind, Node, PackageId, Time, Tree};
pub use write::{Disk, FileType, NodeStatus, Source};

/// Why a package cannot be turned into a tree.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The package has more than [`MAX_ENTRIES`] entries.
    #[error("the package has more than {MAX_ENTRIES} entries")]
    TooManyEntries,
}
