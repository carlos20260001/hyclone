//! Writing the tree out (the C++ `Entry::WriteToDisk` and `EntryWriter`).
//!
//! The decisions are the C++ code's, node by node:
//!
//! - A node already on disk is skipped, with everything below it.
//! - A directory is made if missing (a non-directory in its place is
//!   removed first: the C++ `create_directories` follows a symlink there,
//!   or throws). Then the removed directories below it are visited, the
//!   names whose active node changed are cleared on disk (except, in a
//!   shine-through directory, a writable file or directory: the user's
//!   settings survive package changes), and the active children written.
//! - A file is kept if it exists and the node is writable, or if it
//!   exists and is not older than the node; otherwise it is replaced.
//! - A link is always replaced.
//! - Then the permissions (without write permission outside shine-through
//!   directories; none for links), the times and the attributes are set.
//!
//! Errors are reported to the caller and leave the node (and so its
//! ancestors) off disk, for the next write; the rest of the tree is still
//! written.

use std::io::{self, Write};

use hpkg::Raw;

use crate::tree::{Contents, Directory, Kind, Node, Time, Tree};

/// Owner write permission.
const OWNER_WRITE: u32 = 0o200;
/// Everyone's write permission.
const WRITE_BITS: u32 = 0o222;
/// Set-user-id and set-group-id.
const SET_ID_BITS: u32 = 0o6000;
/// The permission bits a mode is written with.
const PERMISSION_BITS: u32 = 0o7777;

/// What is on disk at a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileType {
    /// A regular file.
    File,
    /// A directory.
    Directory,
    /// A symbolic link.
    Symlink,
    /// Anything else.
    Other,
}

/// A node on disk, as [`Disk::status`] reports it (without following a
/// link).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeStatus {
    /// What it is.
    pub kind: FileType,
    /// Its permission bits.
    pub mode: u32,
    /// Its modification time.
    pub modified: Time,
}

/// Where the tree is written: directories reached from the volume's root,
/// and names in them. An implementation must never follow a link at a
/// name, nor accept a name that is not one component.
pub trait Disk {
    /// An open directory.
    type Dir;
    /// A file being written.
    type File: Write;

    /// What is at `name` in `dir`, if anything.
    ///
    /// # Errors
    ///
    /// It cannot be looked at.
    fn status(&mut self, dir: &Self::Dir, name: &[u8]) -> io::Result<Option<NodeStatus>>;

    /// Gives the node at `name` owner write permission, so it can be
    /// replaced or written into; a link is left as it is.
    ///
    /// # Errors
    ///
    /// The mode cannot be changed.
    fn allow_writes(&mut self, dir: &Self::Dir, name: &[u8]) -> io::Result<()>;

    /// Gives the open directory `dir` owner write permission.
    ///
    /// # Errors
    ///
    /// The mode cannot be changed.
    fn allow_directory_writes(&mut self, dir: &Self::Dir) -> io::Result<()>;

    /// Opens the directory `name` in `dir`, creating it if nothing is there.
    ///
    /// # Errors
    ///
    /// It cannot be made or opened, or is not a directory.
    fn directory(&mut self, dir: &Self::Dir, name: &[u8]) -> io::Result<Self::Dir>;

    /// Removes the file, link or empty directory `name` in `dir`.
    ///
    /// # Errors
    ///
    /// It cannot be removed (a directory that is not empty, for one).
    fn remove(&mut self, dir: &Self::Dir, name: &[u8]) -> io::Result<()>;

    /// Creates the file `name` in `dir`, where nothing is.
    ///
    /// # Errors
    ///
    /// Something is there, or it cannot be created.
    fn create_file(&mut self, dir: &Self::Dir, name: &[u8]) -> io::Result<Self::File>;

    /// Creates the link `name` in `dir` pointing to `target`.
    ///
    /// # Errors
    ///
    /// Something is there, or it cannot be created.
    fn create_symlink(&mut self, dir: &Self::Dir, name: &[u8], target: &[u8]) -> io::Result<()>;

    /// Sets the permission bits of `name` in `dir` (never a link).
    ///
    /// # Errors
    ///
    /// The mode cannot be changed.
    fn set_mode(&mut self, dir: &Self::Dir, name: &[u8], mode: u32) -> io::Result<()>;

    /// Sets the permission bits of the open directory `dir`.
    ///
    /// # Errors
    ///
    /// The mode cannot be changed.
    fn set_directory_mode(&mut self, dir: &Self::Dir, mode: u32) -> io::Result<()>;

    /// Sets the times of `name` in `dir` without following a link; `None`
    /// leaves a time as it is.
    ///
    /// # Errors
    ///
    /// The times cannot be set.
    fn set_times(
        &mut self,
        dir: &Self::Dir,
        name: &[u8],
        accessed: Option<Time>,
        modified: Option<Time>,
    ) -> io::Result<()>;

    /// Writes the attributes (name, type, data) of the node at `path` below
    /// the volume's root.
    ///
    /// # Errors
    ///
    /// They cannot be written.
    fn write_attributes(
        &mut self,
        path: &[Vec<u8>],
        attributes: &[(Vec<u8>, u32, Vec<u8>)],
    ) -> io::Result<()>;
}

/// The packages' data: what files and attributes hold.
pub trait Source {
    /// Writes `contents`, which belong to `package`, into `out`.
    ///
    /// # Errors
    ///
    /// The package or its data cannot be read, or `out` cannot be written.
    fn copy(&mut self, package: &[u8], contents: &Contents, out: &mut dyn Write) -> io::Result<()>;

    /// An attribute's data, which belongs to `package`.
    ///
    /// # Errors
    ///
    /// The package or its data cannot be read, or the data is too large.
    fn attribute(&mut self, package: &[u8], data: &Raw) -> io::Result<Vec<u8>>;
}

/// The state of one write.
struct Writer<'a, D: Disk> {
    disk: &'a mut D,
    source: &'a mut dyn Source,
    report: &'a mut dyn FnMut(&[Vec<u8>], &io::Error),
    /// The current node's path below the volume's root.
    path: Vec<Vec<u8>>,
}

impl<D: Disk> Writer<'_, D> {
    fn fail(&mut self, error: &io::Error) {
        (self.report)(&self.path, error);
    }

    /// Writes `node`, the child of `dir` (whose shine-through state is
    /// `parent_shine_through`), and what it holds.
    fn node(&mut self, node: &mut Node, dir: &D::Dir, parent_shine_through: bool) {
        if node.on_disk {
            return;
        }
        node.shine_through |= parent_shine_through;
        self.path.push(node.name.clone());
        if let Err(error) = self.write(node, dir) {
            self.fail(&error);
        }
        self.path.pop();
    }

    fn write(&mut self, node: &mut Node, dir: &D::Dir) -> io::Result<()> {
        let name = node.name.clone();
        let status = self.disk.status(dir, &name)?;
        if let Some(status) = status
            && status.kind != FileType::Symlink
        {
            self.disk.allow_writes(dir, &name)?;
        }
        let shine_through = node.shine_through;
        match &mut node.kind {
            Kind::Directory(directory) => {
                if status.is_some_and(|s| s.kind != FileType::Directory) {
                    self.disk.remove(dir, &name)?;
                }
                let handle = self.disk.directory(dir, &name)?;
                if !self.contents(directory, &handle, shine_through) {
                    // Something below failed: this directory is not done.
                    return Ok(());
                }
            }
            Kind::File(contents) => {
                let writable = node.mode & OWNER_WRITE != 0;
                let keep = match status {
                    Some(_) if writable => true,
                    Some(s) if s.kind == FileType::File => node.modified <= Some(s.modified),
                    _ => false,
                };
                if !keep {
                    if status.is_some() {
                        self.disk.remove(dir, &name)?;
                    }
                    let mut file = self.disk.create_file(dir, &name)?;
                    self.source.copy(&node.origin, contents, &mut file)?;
                    file.flush()?;
                }
            }
            Kind::Symlink(target) => {
                if status.is_some() {
                    self.disk.remove(dir, &name)?;
                }
                self.disk.create_symlink(dir, &name, target)?;
            }
        }

        let is_link = matches!(node.kind, Kind::Symlink(_));
        if node.mode != 0 && !is_link {
            let mut mode = node.mode & PERMISSION_BITS;
            if !shine_through {
                mode &= !WRITE_BITS;
            }
            if matches!(node.kind, Kind::File(_)) {
                // No set-user-id or set-group-id file comes out of a
                // package, as with the C++ writer, whose `lchown` cleared
                // them.
                mode &= !SET_ID_BITS;
            }
            self.disk.set_mode(dir, &name, mode)?;
        }
        if node.accessed.is_some() || node.modified.is_some() {
            self.disk
                .set_times(dir, &name, node.accessed, node.modified)?;
        }
        if !node.attributes.is_empty() {
            let mut attributes = Vec::with_capacity(node.attributes.len());
            for attribute in &node.attributes {
                let data = match &attribute.data {
                    Some(raw) => self.source.attribute(&node.origin, raw)?,
                    None => Vec::new(),
                };
                attributes.push((attribute.name.clone(), attribute.kind, data));
            }
            self.disk.write_attributes(&self.path, &attributes)?;
        }
        node.on_disk = true;
        Ok(())
    }

    /// Writes what the directory `handle` holds; returns whether all of it
    /// is now on disk.
    fn contents(
        &mut self,
        directory: &mut Directory,
        handle: &D::Dir,
        shine_through: bool,
    ) -> bool {
        // Removed directories: what they held goes (they themselves are
        // cleared below, as changed names).
        let deleted = std::mem::take(&mut directory.deleted);
        for mut gone in deleted {
            if !gone.is_directory() {
                continue;
            }
            match self.disk.status(handle, &gone.name) {
                Ok(Some(status)) if status.kind == FileType::Directory => {
                    self.node(&mut gone, handle, shine_through);
                }
                Ok(_) => {}
                Err(error) => self.fail(&error),
            }
        }
        // Changed names: what is on disk goes, but a writable file or
        // directory in a shine-through directory stays (a link always
        // goes). A directory that is not empty stays too, as in the C++
        // code; errors are ignored there.
        let changed = std::mem::take(&mut directory.changed);
        for name in changed {
            if let Ok(Some(status)) = self.disk.status(handle, &name) {
                let user_file = shine_through
                    && status.kind != FileType::Symlink
                    && status.mode & OWNER_WRITE != 0;
                if !user_file {
                    let _ = self.disk.remove(handle, &name);
                }
            }
        }
        let mut done = true;
        for candidates in directory.children.values_mut() {
            if let Some(active) = candidates.first_mut() {
                self.node(active, handle, shine_through);
                done &= active.on_disk;
            }
        }
        done
    }
}

impl Tree {
    /// Writes what is not on disk yet into the volume whose root is the
    /// open directory `root`, reading file contents and attributes from
    /// `source`. Each node that cannot be written is passed to `report`
    /// with its path and the error, and stays off disk.
    pub fn write<D: Disk>(
        &mut self,
        disk: &mut D,
        root: &D::Dir,
        source: &mut dyn Source,
        report: &mut dyn FnMut(&[Vec<u8>], &io::Error),
    ) {
        if self.root.on_disk {
            return;
        }
        let mut writer = Writer {
            disk,
            source,
            report,
            path: Vec::new(),
        };
        if let Err(error) = writer.disk.allow_directory_writes(root) {
            writer.fail(&error);
            return;
        }
        let shine_through = self.root.shine_through;
        let mode = self.root.mode & PERMISSION_BITS;
        let done = match &mut self.root.kind {
            Kind::Directory(directory) => writer.contents(directory, root, shine_through),
            _ => true,
        };
        let mode = if shine_through {
            mode
        } else {
            mode & !WRITE_BITS
        };
        if let Err(error) = writer.disk.set_directory_mode(root, mode) {
            writer.fail(&error);
            return;
        }
        self.root.on_disk = done;
    }
}
