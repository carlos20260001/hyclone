//! Emulated attributes on packagefs volumes (the C++ `PackagefsDevice`
//! attribute functions). Other volumes have none (`B_UNSUPPORTED`, as the
//! C++ `VfsDevice` defaults); a bind mount passes them to the bound path.
//!
//! An attribute of the node at `a/b` (below the volume's root) is the file
//! `.hyclone.pkgfsattrs/fa/fb/a<name>` in the volume's host root, and its
//! type the 4-byte file `t<name>` next to it. The root's own attributes are
//! under `f.`. The name's encoding is the C++ server's, quirk included
//! (below), so attributes it wrote stay readable.
//!
//! Every file is reached from the volume's root descriptor one component at
//! a time with no symlink followed, created with `O_EXCL`, and read or
//! written through its own descriptor.

use std::{
    fs::File,
    io,
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::fs::FileExt,
    },
    sync::Arc,
};

use haiku_abi::{B_NO_MEMORY, B_UNSUPPORTED};
use hyclone_kernel::Status;

use crate::{
    path::VfsPath,
    setup::make_dirs,
    sys::{self, Unlink, status_of},
    vfs::{ATTRIBUTES, ENTRY_NOT_FOUND, Fs, Hidden, MAX_LINK_HOPS, Mount, Vfs},
};

/// The largest attribute read or written at once, and the furthest
/// position (`B_NO_MEMORY` beyond; the C++ server allocates what the guest
/// names).
pub const MAX_ATTR_SIZE: usize = 16 << 20;

/// `B_UNSUPPORTED`.
const UNSUPPORTED: Status = Status::from_code(B_UNSUPPORTED);

/// The prefix of a node's directory in the attribute tree.
const FILE: u8 = b'f';
/// The prefix of an attribute's data file.
const ATTR: u8 = b'a';
/// The prefix of an attribute's type file.
const TYPE: u8 = b't';

/// An attribute name as the C++ server encodes it: `/` as `_s`, `.` as
/// `_d`, and `_` as `_u_` (a missing `break` in the C++ `switch` adds the
/// `_` itself after `_u`). Kept so attributes the C++ server wrote are
/// found.
fn encode(name: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(name.len() + 1);
    for &byte in name {
        match byte {
            b'/' => out.extend_from_slice(b"_s"),
            b'.' => out.extend_from_slice(b"_d"),
            b'_' => out.extend_from_slice(b"_u_"),
            other => out.push(other),
        }
    }
    out
}

/// The name of an attribute file, decoded as the C++ `_UnescapeAttrName`
/// (the first byte, the prefix, skipped).
#[must_use]
pub fn decode_attribute_file(file: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(file.len());
    let mut bytes = file.iter().skip(1).copied().peekable();
    while let Some(byte) = bytes.next() {
        if byte != b'_' {
            out.push(byte);
            continue;
        }
        match bytes.next() {
            None => out.push(b'_'),
            Some(b's') => out.push(b'/'),
            Some(b'd') => out.push(b'.'),
            Some(b'u') => out.push(b'_'),
            Some(other) => out.extend_from_slice(&[b'_', other]),
        }
    }
    out
}

/// Where a node's attributes are: the packagefs volume and the node's
/// components below its root.
struct Place {
    mount: Arc<Mount>,
    components: Vec<Vec<u8>>,
}

impl Place {
    /// The attribute directory's components below the volume's host root.
    fn directory(&self) -> Vec<Vec<u8>> {
        attribute_directory(&self.components)
    }

    /// The attribute directory, opened (and created when `create`).
    fn open_directory(&self, create: bool) -> Result<OwnedFd, Status> {
        let Fs::Host { tree, .. } = &self.mount.fs else {
            return Err(UNSUPPORTED);
        };
        let directory = self.directory();
        let components: Vec<&[u8]> = directory.iter().map(Vec::as_slice).collect();
        let result = if create {
            make_dirs(tree.root().as_fd(), &components)
        } else {
            tree.root().try_clone().and_then(|start| {
                components.iter().try_fold(start, |dir, name| {
                    sys::open_child(dir.as_fd(), name, libc::O_PATH | libc::O_DIRECTORY)
                })
            })
        };
        result.map_err(|e| {
            if e.raw_os_error() == Some(libc::ENOENT) {
                ENTRY_NOT_FOUND
            } else {
                status_of(&e)
            }
        })
    }

    /// The attribute's data and type file names.
    fn names(name: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let encoded = encode(name);
        let mut data = vec![ATTR];
        data.extend_from_slice(&encoded);
        let mut kind = vec![TYPE];
        kind.extend_from_slice(&encoded);
        (data, kind)
    }

    /// The VFS path of the attribute (or of the attribute directory, for an
    /// empty name).
    fn vfs_path(&self, name: &[u8]) -> Result<VfsPath, Status> {
        let mut path = self
            .mount
            .point
            .join_components(self.directory().iter().map(Vec::as_slice))?;
        if !name.is_empty() {
            path = path.join_components([Self::names(name).0.as_slice()])?;
        }
        Ok(path)
    }
}

fn not_found_or(e: &io::Error) -> Status {
    if e.raw_os_error() == Some(libc::ENOENT) {
        ENTRY_NOT_FOUND
    } else {
        status_of(e)
    }
}

/// The components, below a packagefs volume's host root, of the attribute
/// directory of the node at `components` below that root.
fn attribute_directory(components: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut path = vec![ATTRIBUTES.to_vec()];
    if components.is_empty() {
        // The C++ `lexically_relative` of the root itself is ".".
        path.push(vec![FILE, b'.']);
    }
    for component in components {
        let mut name = vec![FILE];
        name.extend_from_slice(component);
        path.push(name);
    }
    path
}

/// Writes extracted attributes (name, type, data) of the node at `path`
/// below the packagefs volume whose host root is `root`, replacing any of
/// the same names (the C++ `PackagefsEntryWriter`, which calls `WriteAttr`
/// at position 0).
///
/// # Errors
///
/// The attribute directory or a file cannot be made or written.
pub(crate) fn write_extracted(
    root: BorrowedFd<'_>,
    path: &[Vec<u8>],
    attributes: &[(Vec<u8>, u32, Vec<u8>)],
) -> io::Result<()> {
    let directory = attribute_directory(path);
    let components: Vec<&[u8]> = directory.iter().map(Vec::as_slice).collect();
    let dir = make_dirs(root, &components)?;
    for (name, kind, data) in attributes {
        let (data_name, type_name) = Place::names(name);
        match sys::unlink_at(dir.as_fd(), &data_name, Unlink::File) {
            Ok(()) => {}
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {}
            Err(e) => return Err(e),
        }
        sys::create_file(dir.as_fd(), &data_name, 0o644)?.write_all_at(data, 0)?;
        write_type(&dir, &type_name, *kind)?;
    }
    Ok(())
}

/// Reads an attribute's type file.
fn read_type(dir: &OwnedFd, name: &[u8]) -> Option<u32> {
    let file = sys::open_file(dir.as_fd(), name, false).ok()?;
    let mut bytes = [0u8; 4];
    file.read_exact_at(&mut bytes, 0).ok()?;
    Some(u32::from_ne_bytes(bytes))
}

/// Writes an attribute's type file, replacing it.
fn write_type(dir: &OwnedFd, name: &[u8], kind: u32) -> io::Result<()> {
    match sys::unlink_at(dir.as_fd(), name, Unlink::File) {
        Ok(()) => {}
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {}
        Err(e) => return Err(e),
    }
    sys::create_file(dir.as_fd(), name, 0o644)?.write_all_at(&kind.to_ne_bytes(), 0)
}

/// An attribute's information.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttrInfo {
    /// Its type, if a type file is there.
    pub kind: Option<u32>,
    /// Its size.
    pub size: i64,
}

impl Vfs {
    /// The packagefs volume and components of `path` itself (no symlink
    /// followed; bind mounts crossed), as the C++ attribute calls find the
    /// device of a descriptor's path.
    fn attribute_place(&self, path: VfsPath) -> Result<Place, Status> {
        let mut path = path;
        for _ in 0..=MAX_LINK_HOPS {
            let mount = self.mount_of(&path).ok_or(ENTRY_NOT_FOUND)?;
            let rest: Vec<Vec<u8>> = path
                .strip_prefix(&mount.point)
                .unwrap_or_default()
                .into_iter()
                .map(<[u8]>::to_vec)
                .collect();
            match &mount.fs {
                Fs::Bind { bound } => {
                    path = bound.join_components(rest.iter().map(Vec::as_slice))?;
                }
                Fs::Host {
                    hidden: Hidden::PackageState,
                    ..
                } => {
                    return Ok(Place {
                        mount,
                        components: rest,
                    });
                }
                Fs::Host { .. } => return Err(UNSUPPORTED),
            }
        }
        Err(Status::from_code(haiku_abi::B_LINK_LIMIT))
    }

    /// The VFS path of the attribute `name` of the node at `path` (or of
    /// its attribute directory, for an empty name), creating the directory
    /// and, with `create`, the attribute's type (`get_attr_path`). The
    /// node's path is resolved without following its last component, as
    /// the C++ server never traverses for attributes.
    ///
    /// # Errors
    ///
    /// `B_UNSUPPORTED` off packagefs; resolution errors; the host's.
    pub fn attribute_path(
        &self,
        root: &VfsPath,
        path: VfsPath,
        name: &[u8],
        kind: u32,
        create: bool,
    ) -> Result<VfsPath, Status> {
        let resolution = self.resolve(root, path, false)?;
        let place = self.attribute_place(resolution.path)?;
        if name.is_empty() {
            place.open_directory(true)?;
        } else if create {
            let dir = place.open_directory(true)?;
            let (data, type_name) = Place::names(name);
            if sys::open_child(dir.as_fd(), &data, libc::O_PATH).is_err() {
                write_type(&dir, &type_name, kind).map_err(|e| status_of(&e))?;
            }
        }
        place.vfs_path(name)
    }

    /// The type and size of the attribute `name` of the node at `path`
    /// (`stat_attr`).
    ///
    /// # Errors
    ///
    /// `B_UNSUPPORTED` off packagefs; `B_ENTRY_NOT_FOUND` if it is not
    /// there.
    pub fn stat_attribute(&self, path: VfsPath, name: &[u8]) -> Result<AttrInfo, Status> {
        let place = self.attribute_place(path)?;
        let dir = place.open_directory(false)?;
        let (data, type_name) = Place::names(name);
        let file = sys::open_file(dir.as_fd(), &data, false).map_err(|e| not_found_or(&e))?;
        let size = file.metadata().map_err(|e| status_of(&e))?.len();
        Ok(AttrInfo {
            kind: read_type(&dir, &type_name),
            size: i64::try_from(size).unwrap_or(i64::MAX),
        })
    }

    /// Up to `length` bytes of the attribute at `position` (`read_attr`).
    ///
    /// # Errors
    ///
    /// As [`Vfs::stat_attribute`]; `B_NO_MEMORY` past [`MAX_ATTR_SIZE`].
    pub fn read_attribute(
        &self,
        path: VfsPath,
        name: &[u8],
        position: u64,
        length: usize,
    ) -> Result<Vec<u8>, Status> {
        let place = self.attribute_place(path)?;
        let dir = place.open_directory(false)?;
        let (data, _) = Place::names(name);
        let file = sys::open_file(dir.as_fd(), &data, false).map_err(|e| not_found_or(&e))?;
        let size = file.metadata().map_err(|e| status_of(&e))?.len();
        let available = usize::try_from(size.saturating_sub(position)).unwrap_or(usize::MAX);
        let length = length.min(available).min(MAX_ATTR_SIZE);
        let mut buffer = vec![0u8; length];
        let read = read_at_most(&file, &mut buffer, position).map_err(|e| status_of(&e))?;
        buffer.truncate(read);
        Ok(buffer)
    }

    /// Writes `bytes` at `position` of the attribute (created if missing),
    /// and its type (`write_attr`). At position 0 the attribute is replaced.
    ///
    /// # Errors
    ///
    /// As [`Vfs::stat_attribute`]; `B_NO_MEMORY` past [`MAX_ATTR_SIZE`].
    pub fn write_attribute(
        &self,
        path: VfsPath,
        name: &[u8],
        kind: u32,
        position: u64,
        bytes: &[u8],
    ) -> Result<usize, Status> {
        let end = usize::try_from(position)
            .ok()
            .and_then(|p| p.checked_add(bytes.len()));
        if end.is_none_or(|end| end > MAX_ATTR_SIZE) {
            return Err(Status::from_code(B_NO_MEMORY));
        }
        let place = self.attribute_place(path)?;
        let dir = place.open_directory(true)?;
        let (data, type_name) = Place::names(name);
        let file = match sys::open_file(dir.as_fd(), &data, true) {
            Ok(file) => file,
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => {
                sys::create_file(dir.as_fd(), &data, 0o644).map_err(|e| status_of(&e))?
            }
            Err(e) => return Err(status_of(&e)),
        };
        if position == 0 {
            file.set_len(0).map_err(|e| status_of(&e))?;
        }
        file.write_all_at(bytes, position)
            .map_err(|e| status_of(&e))?;
        write_type(&dir, &type_name, kind).map_err(|e| status_of(&e))?;
        Ok(bytes.len())
    }

    /// Removes the attribute (`remove_attr`).
    ///
    /// # Errors
    ///
    /// As [`Vfs::stat_attribute`].
    pub fn remove_attribute(&self, path: VfsPath, name: &[u8]) -> Result<(), Status> {
        let place = self.attribute_place(path)?;
        let dir = place.open_directory(false)?;
        let (data, type_name) = Place::names(name);
        sys::unlink_at(dir.as_fd(), &data, Unlink::File).map_err(|e| not_found_or(&e))?;
        let _ = sys::unlink_at(dir.as_fd(), &type_name, Unlink::File);
        Ok(())
    }

    /// Whether `dir` is inside a packagefs volume's attribute tree, where a
    /// listing shows attribute names (the C++ `PackagefsDevice::TransformDirent`).
    #[must_use]
    pub fn is_attribute_directory(&self, dir: &VfsPath) -> bool {
        self.attribute_place(dir.clone())
            .is_ok_and(|place| place.components.first().map(Vec::as_slice) == Some(ATTRIBUTES))
    }
}

/// Reads into `buffer` at `position` until it is full or the file ends.
fn read_at_most(file: &File, buffer: &mut [u8], position: u64) -> io::Result<usize> {
    let mut done = 0;
    while let Some(rest) = buffer.get_mut(done..) {
        if rest.is_empty() {
            break;
        }
        let at = position.saturating_add(u64::try_from(done).unwrap_or(u64::MAX));
        match file.read_at(rest, at) {
            Ok(0) => break,
            Ok(read) => done += read,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::{decode_attribute_file, encode};

    #[test]
    fn names_encode_as_the_cpp_server_does() {
        assert_eq!(encode(b"BEOS:TYPE"), b"BEOS:TYPE");
        assert_eq!(encode(b"a.b/c"), b"a_db_sc");
        // The C++ fall-through: `_` becomes `_u_`.
        assert_eq!(encode(b"a_b"), b"a_u_b");
        assert_eq!(decode_attribute_file(b"aa_db_sc"), b"a.b/c");
        // And decodes as the C++ code does, `_` doubled.
        assert_eq!(decode_attribute_file(b"aa_u_b"), b"a__b");
        assert_eq!(decode_attribute_file(b"ax_"), b"x_");
    }
}
