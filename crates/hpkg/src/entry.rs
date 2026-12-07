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

fn string_child(attribute: &Attribute, id: AttributeId) -> Option<Vec<u8>> {
    attribute
        .child(id)
        .and_then(Attribute::as_bytes)
        .map(<[u8]>::to_vec)
}

fn raw_child(attribute: &Attribute) -> Option<Raw> {
    attribute
        .child(AttributeId::Data)
        .and_then(|a| match &a.value {
            Value::Raw(raw) => Some(raw.clone()),
            _ => None,
        })
}

impl Entry {
    /// Builds an entry, and its children, from a `dir:entry` attribute.
    pub(crate) fn from_attribute(attribute: &Attribute) -> Result<Self, Error> {
        if attribute.id != AttributeId::DirectoryEntry {
            return Err(Error::Invalid(
                "TOC holds something other than a directory entry",
            ));
        }
        let name = attribute
            .as_bytes()
            .ok_or(Error::Invalid("directory entry without a name"))?;
        validate_entry_name(name)?;

        let kind = match int_child(attribute, AttributeId::FileType).unwrap_or(0) {
            0 => EntryKind::File,
            1 => EntryKind::Directory,
            2 => EntryKind::Symlink,
            _ => return Err(Error::Invalid("unknown file type")),
        };
        let permissions = int_child(attribute, AttributeId::FilePermissions)
            .map(|p| u32::try_from(p).map_err(|_| Error::Invalid("permissions out of range")))
            .transpose()?;

        let attributes = attribute
            .children_with(AttributeId::FileAttribute)
            .map(|xattr| {
                let name = xattr.as_bytes().unwrap_or_default().to_vec();
                let kind = int_child(xattr, AttributeId::FileAttributeType).unwrap_or(0);
                let kind = u32::try_from(kind)
                    .map_err(|_| Error::Invalid("attribute type out of range"))?;
                Ok((name, kind, raw_child(xattr)))
            })
            .collect::<Result<Vec<_>, Error>>()?;

        let children = attribute
            .children_with(AttributeId::DirectoryEntry)
            .map(Entry::from_attribute)
            .collect::<Result<Vec<_>, Error>>()?;
        if kind != EntryKind::Directory && !children.is_empty() {
            return Err(Error::Invalid("a non-directory entry has children"));
        }

        Ok(Self {
            name: name.to_vec(),
            kind,
            permissions,
            user: string_child(attribute, AttributeId::FileUser),
            group: string_child(attribute, AttributeId::FileGroup),
            modified: (
                int_child(attribute, AttributeId::FileMtime).unwrap_or(0),
                int_child(attribute, AttributeId::FileMtimeNanos).unwrap_or(0),
            ),
            data: if kind == EntryKind::File {
                raw_child(attribute)
            } else {
                None
            },
            target: if kind == EntryKind::Symlink {
                string_child(attribute, AttributeId::SymlinkPath)
            } else {
                None
            },
            attributes,
            children,
        })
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
