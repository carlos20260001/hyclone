//! A tree of host files behind a mount (the C++ `HostfsDevice`): rootfs,
//! devfs, systemfs, ramfs and packagefs all serve one.
//!
//! The tree is held as a descriptor of its host root, opened once when it
//! is mounted. A lookup walks the VFS path's components from that
//! descriptor one at a time ([`sys::open_child`]), stopping at the first
//! symlink: the VFS follows symlinks itself, in its own namespace (an
//! absolute target is taken from the caller's root, a relative one from
//! the link's directory), and starts again with the new VFS path. The
//! components of a VFS path are names (never `..`), so a walk cannot leave
//! the tree, and no symlink is ever followed by the kernel on the server's
//! behalf.

use std::{
    io,
    os::fd::{AsFd, OwnedFd},
    path::{Path, PathBuf},
};

use hyclone_kernel::Status;

use crate::sys::{self, status_of};

/// A host directory serving a mount.
#[derive(Debug)]
pub(crate) struct HostTree {
    /// `O_PATH` descriptor of the host root.
    root: OwnedFd,
    /// The host root's path, for the host paths handed to guests.
    path: PathBuf,
}

/// A node found by a walk.
#[derive(Debug)]
pub(crate) struct Node {
    /// `O_PATH|O_NOFOLLOW` descriptor of the node itself.
    pub fd: OwnedFd,
    /// Its host information.
    pub stat: libc::stat,
    /// Its directory and its name there; `None` for the tree's root.
    pub parent: Option<(OwnedFd, Vec<u8>)>,
}

impl Node {
    /// Whether the node is a symlink.
    pub(crate) fn is_symlink(&self) -> bool {
        self.stat.st_mode & libc::S_IFMT == libc::S_IFLNK
    }

    /// Whether the node is a directory.
    pub(crate) fn is_dir(&self) -> bool {
        self.stat.st_mode & libc::S_IFMT == libc::S_IFDIR
    }
}

/// What a walk found.
#[derive(Debug)]
pub(crate) enum Walk {
    /// The node.
    Found(Node),
    /// A component does not exist.
    Missing,
    /// Component `at` is a symlink to `target`, to be followed.
    Link {
        /// The index of the link among the components walked.
        at: usize,
        /// Its target, as stored.
        target: Vec<u8>,
    },
}

impl HostTree {
    /// The tree at the host directory `path` (a path the server chose,
    /// never a guest's).
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        Ok(Self {
            root: sys::open_root(path)?,
            path: path.to_path_buf(),
        })
    }

    /// The tree whose root is the directory `root` (an `O_PATH` descriptor
    /// a walk found), at the host path `path`.
    pub(crate) fn from_fd(root: OwnedFd, path: PathBuf) -> Self {
        Self { root, path }
    }

    /// The host root's descriptor.
    pub(crate) fn root(&self) -> &OwnedFd {
        &self.root
    }

    /// The host path of `components` below the root (for guests, which
    /// open host paths themselves).
    pub(crate) fn host_path(&self, components: &[&[u8]]) -> Vec<u8> {
        use std::os::unix::ffi::OsStrExt;
        let mut path = self.path.as_os_str().as_bytes().to_vec();
        for component in components {
            if path.last() != Some(&b'/') {
                path.push(b'/');
            }
            path.extend_from_slice(component);
        }
        path
    }

    /// Walks `components` (names, as a normal VFS path has) from the root.
    /// A symlink is reported before the last component, and at the last one
    /// when `follow_last`. A missing component is [`Walk::Missing`]; other
    /// errors (a component that is not a directory, no permission) are the
    /// guest's status for them, as the C++ walk returns.
    pub(crate) fn walk(&self, components: &[&[u8]], follow_last: bool) -> Result<Walk, Status> {
        let mut current = self.root.try_clone().map_err(|e| status_of(&e))?;
        let Some(last) = components.len().checked_sub(1) else {
            let stat = sys::fstat(current.as_fd()).map_err(|e| status_of(&e))?;
            return Ok(Walk::Found(Node {
                fd: current,
                stat,
                parent: None,
            }));
        };
        for (index, name) in components.iter().enumerate() {
            let child = match sys::open_child(current.as_fd(), name, libc::O_PATH) {
                Ok(child) => child,
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(Walk::Missing),
                Err(e) => return Err(status_of(&e)),
            };
            let stat = sys::fstat(child.as_fd()).map_err(|e| status_of(&e))?;
            let node = Node {
                fd: child,
                stat,
                parent: None,
            };
            if node.is_symlink() && (index < last || follow_last) {
                let target = sys::read_link(node.fd.as_fd()).map_err(|e| status_of(&e))?;
                return Ok(Walk::Link { at: index, target });
            }
            if index == last {
                return Ok(Walk::Found(Node {
                    parent: Some((current, name.to_vec())),
                    ..node
                }));
            }
            current = node.fd;
        }
        // Not reached: the loop returns at the last component.
        Ok(Walk::Missing)
    }
}
