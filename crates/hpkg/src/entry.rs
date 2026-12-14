//! The table of contents as a file tree.

use crate::{Attribute, AttributeId, Error, Raw, Value};

/// What a TOC entry is (`file:type`; missing means a regular file).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    /// A regular file.
    File,
    /// A directory.
    Directory,
    /// A symbolic link.
    Symlink,
}

/// One file, directory or link from a package's TOC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The entry's name inside its directory, checked by [`validate_entry_name`].
    pub name: Vec<u8>,
    /// What the entry is.
    pub kind: EntryKind,
    /// `file:permissions`, if the package gives them.
    pub permissions: Option<u32>,
    /// `file:user`, if given.
    pub user: Option<Vec<u8>>,
    /// `file:group`, if given.
    pub group: Option<Vec<u8>>,
    /// `file:atime` and `file:atime:nanos`, in seconds and nanoseconds
    /// (0 when missing, as the C++ reader).
    pub accessed: (u64, u64),
    /// `file:mtime` and `file:mtime:nanos`, in seconds and nanoseconds.
    pub modified: (u64, u64),
    /// A file's contents (`data`); `None` means empty.
    pub data: Option<Raw>,
    /// A link's target (`symlink:path`), unchecked: a link may point anywhere.
    pub target: Option<Vec<u8>>,
    /// Extended attributes: name, type and data.
    pub attributes: Vec<(Vec<u8>, u32, Option<Raw>)>,
    /// A directory's entries.
    pub children: Vec<Entry>,
}

/// Checks that `name` is a single path component a package may create: not
/// empty, not `.` or `..`, and without `/` or NUL.
///
/// The C++ reader in this repository joins TOC names to a host path
/// unchecked; a crafted package could then name files outside the directory
/// it is extracted to.
///
/// # Errors
///
/// [`Error::UnsafeName`] for a name that is not a safe component.
pub fn validate_entry_name(name: &[u8]) -> Result<(), Error> {
    let unsafe_name = name.is_empty()
        || name == b"."
        || name == b".."
        || name.iter().any(|&b| b == b'/' || b == 0);
    if unsafe_name {
        return Err(Error::UnsafeName(
            String::from_utf8_lossy(name).into_owned(),
        ));
    }
    Ok(())
}

fn int_child(attribute: &Attribute, id: AttributeId) -> Option<u64> {
    attribute
        .child(id)
        .and_then(Attribute::as_int)
        .map(|v| v.as_u64())
}

/// `file:type` as a kind, or an error for an unknown type.
fn kind_of(attribute: &Attribute) -> Result<EntryKind, Error> {
    match int_child(attribute, AttributeId::FileType).unwrap_or(0) {
        0 => Ok(EntryKind::File),
        1 => Ok(EntryKind::Directory),
        2 => Ok(EntryKind::Symlink),
        _ => Err(Error::toc("unknown file type")),
    }
}

/// `file:permissions`, or an error if it does not fit a mode.
fn permissions_of(attribute: &Attribute) -> Result<Option<u32>, Error> {
    int_child(attribute, AttributeId::FilePermissions)
        .map(|p| u32::try_from(p).map_err(|_| Error::toc("permissions out of range")))
        .transpose()
}

/// An extended attribute's `file:attribute:type`, or an error if out of range.
fn attribute_type_of(xattr: &Attribute) -> Result<u32, Error> {
    let kind = int_child(xattr, AttributeId::FileAttributeType).unwrap_or(0);
    u32::try_from(kind).map_err(|_| Error::toc("attribute type out of range"))
}

/// Every check [`Entry`] makes on a `dir:entry` attribute and its subtree,
/// without copying anything.
fn check(attribute: &Attribute) -> Result<(), Error> {
    if attribute.id != AttributeId::DirectoryEntry {
        return Err(Error::toc(
            "TOC holds something other than a directory entry",
        ));
    }
    let name = attribute
        .as_bytes()
        .ok_or(Error::toc("directory entry without a name"))?;
    validate_entry_name(name)?;
    let kind = kind_of(attribute)?;
    permissions_of(attribute)?;
    for xattr in attribute.children_with(AttributeId::FileAttribute) {
        attribute_type_of(xattr)?;
    }
    let mut children = attribute
        .children_with(AttributeId::DirectoryEntry)
        .peekable();
    let has_children = children.peek().is_some();
    children.try_for_each(check)?;
    if kind != EntryKind::Directory && has_children {
        return Err(Error::toc("a non-directory entry has children"));
    }
    Ok(())
}

/// Checks a whole table of contents as [`Package::toc_entries`] does, for a
/// caller that needs the attributes themselves (the C++ front end).
///
/// [`Package::toc_entries`]: crate::Package::toc_entries
///
/// # Errors
///
/// As [`Package::toc_entries`]: something other than an entry, an entry
/// without a name or with an unsafe one, an unknown type, a value out of
/// range, or a non-directory with children.
pub fn validate_toc(toc: &[Attribute]) -> Result<(), Error> {
    toc.iter().try_for_each(check)
}

/// The value's bytes if it is a string.
fn into_string(value: Value) -> Option<Vec<u8>> {
    match value {
        Value::String(bytes) => Some(bytes),
        _ => None,
    }
}

/// The value as raw data, if it is.
fn into_raw(value: Value) -> Option<Raw> {
    match value {
        Value::Raw(raw) => Some(raw),
        _ => None,
    }
}

/// Keeps the first value offered, as [`Attribute::child`] picks the first
/// child with an id.
fn first<T>(slot: &mut Option<T>, value: impl FnOnce() -> T) {
    if slot.is_none() {
        *slot = Some(value());
    }
}

impl Entry {
    /// Builds an entry, and its children, from a `dir:entry` attribute,
    /// moving its bytes rather than copying them.
    pub(crate) fn from_attribute(attribute: Attribute) -> Result<Self, Error> {
        check(&attribute)?;
        Ok(Self::build(attribute))
    }

    /// Builds from an attribute that [`check`] accepted.
    fn build(attribute: Attribute) -> Self {
        // Cannot fail after `check`; the defaults are never used.
        let kind = kind_of(&attribute).unwrap_or(EntryKind::File);
        let permissions = permissions_of(&attribute).unwrap_or(None);
        let accessed = (
            int_child(&attribute, AttributeId::FileAtime).unwrap_or(0),
            int_child(&attribute, AttributeId::FileAtimeNanos).unwrap_or(0),
        );
        let modified = (
            int_child(&attribute, AttributeId::FileMtime).unwrap_or(0),
            int_child(&attribute, AttributeId::FileMtimeNanos).unwrap_or(0),
        );

        let Attribute {
            value, children, ..
        } = attribute;
        let mut user = None;
        let mut group = None;
        let mut data = None;
        let mut target = None;
        let mut attributes = Vec::new();
        let mut entries = Vec::new();
        for child in children {
            match child.id {
                AttributeId::FileUser => first(&mut user, || into_string(child.value)),
                AttributeId::FileGroup => first(&mut group, || into_string(child.value)),
                AttributeId::Data => first(&mut data, || into_raw(child.value)),
                AttributeId::SymlinkPath => first(&mut target, || into_string(child.value)),
                AttributeId::FileAttribute => {
                    let kind = attribute_type_of(&child).unwrap_or(0);
                    let Attribute {
                        value, children, ..
                    } = child;
                    let raw = children
                        .into_iter()
                        .find(|c| c.id == AttributeId::Data)
                        .and_then(|c| into_raw(c.value));
                    attributes.push((into_string(value).unwrap_or_default(), kind, raw));
                }
                AttributeId::DirectoryEntry => entries.push(Self::build(child)),
                _ => {}
            }
        }

        Self {
            name: into_string(value).unwrap_or_default(),
            kind,
            permissions,
            user: user.flatten(),
            group: group.flatten(),
            accessed,
            modified,
            data: data.flatten().filter(|_| kind == EntryKind::File),
            target: target.flatten().filter(|_| kind == EntryKind::Symlink),
            attributes,
            children: entries,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::validate_entry_name;

    #[test]
    fn names() {
        for good in [&b"bin"[..], b"libroot.so", b".hidden", b"..x", b"a b"] {
            assert!(validate_entry_name(good).is_ok(), "{good:?}");
        }
        for bad in [&b""[..], b".", b"..", b"a/b", b"/etc", b"../x", b"a\0b"] {
            assert!(validate_entry_name(bad).is_err(), "{bad:?}");
        }
    }
}
