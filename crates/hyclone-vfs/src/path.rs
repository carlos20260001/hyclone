//! Paths in the guest's file system tree (the *VFS*), as bytes.
//!
//! A [`VfsPath`] is always absolute and lexically normal: it starts with
//! `/`, and has no empty, `.` or `..` components and no trailing `/`. The
//! C++ server keeps `std::filesystem::path` values in the same form
//! (`lexically_normal()` of an absolute path). Components are bytes: a
//! guest name need not be UTF-8.
//!
//! Because a normal path has no `..`, joining its components under a
//! directory can never name anything outside that directory: this is what
//! keeps a mount's host files beneath its host root (see `host`).

use std::fmt;

use haiku_abi::B_NAME_TOO_LONG;
use hyclone_kernel::Status;

/// The longest path the VFS handles, in bytes (Linux's `PATH_MAX`). A
/// guest path or a path after symlinks are followed that grows beyond it
/// is `B_NAME_TOO_LONG`. The C++ server has no bound.
pub const MAX_PATH: usize = 4096;

/// `B_NAME_TOO_LONG`.
pub(crate) const NAME_TOO_LONG: Status = Status::from_code(B_NAME_TOO_LONG);

/// An absolute, lexically normal path in the VFS.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VfsPath(Vec<u8>);

impl fmt::Debug for VfsPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", String::from_utf8_lossy(&self.0))
    }
}

impl VfsPath {
    /// `/`.
    #[must_use]
    pub fn root() -> Self {
        Self(vec![b'/'])
    }

    /// The path `input` names, made absolute and normal: relative to `/`
    /// if it is not absolute, `.` and empty components dropped, `..`
    /// removing the component before it (at `/`, nothing), as
    /// `lexically_normal`. Stops at the first NUL, as a C string does.
    ///
    /// # Errors
    ///
    /// `B_NAME_TOO_LONG` if the result is longer than [`MAX_PATH`].
    pub fn parse(input: &[u8]) -> Result<Self, Status> {
        Self::root().join(input)
    }

    /// `self` followed by `relative`, normalized (see [`VfsPath::parse`]).
    /// An absolute `relative` is still taken relative to `self`, as the C++
    /// server's `root / path.relative_path()`.
    ///
    /// # Errors
    ///
    /// `B_NAME_TOO_LONG` if the result is longer than [`MAX_PATH`].
    pub fn join(&self, relative: &[u8]) -> Result<Self, Status> {
        let relative = relative
            .iter()
            .position(|&b| b == 0)
            .map_or(relative, |end| relative.get(..end).unwrap_or_default());
        let mut path = self.clone();
        for component in relative.split(|&b| b == b'/') {
            path.push_component(component)?;
        }
        Ok(path)
    }

    /// `self` followed by each of `components`, normalized.
    ///
    /// # Errors
    ///
    /// `B_NAME_TOO_LONG` if the result is longer than [`MAX_PATH`].
    pub fn join_components<'a>(
        &self,
        components: impl IntoIterator<Item = &'a [u8]>,
    ) -> Result<Self, Status> {
        let mut path = self.clone();
        for component in components {
            path.push_component(component)?;
        }
        Ok(path)
    }

    /// Appends one component: `.` and empty do nothing, `..` goes up (not
    /// above `/`), anything else is a name. A component holding `/` is
    /// split.
    fn push_component(&mut self, component: &[u8]) -> Result<(), Status> {
        match component {
            b"" | b"." => Ok(()),
            b".." => {
                self.pop();
                Ok(())
            }
            name if name.contains(&b'/') => {
                for part in name.split(|&b| b == b'/') {
                    self.push_component(part)?;
                }
                Ok(())
            }
            name => {
                let extra = name.len() + usize::from(!self.is_root());
                if self.0.len().saturating_add(extra) > MAX_PATH {
                    return Err(NAME_TOO_LONG);
                }
                if !self.is_root() {
                    self.0.push(b'/');
                }
                self.0.extend_from_slice(name);
                Ok(())
            }
        }
    }

    /// Removes the last component; `/` stays `/`.
    fn pop(&mut self) {
        let cut = self.0.iter().rposition(|&b| b == b'/').unwrap_or(0);
        self.0.truncate(cut.max(1));
    }

    /// Whether this is `/`.
    #[must_use]
    pub fn is_root(&self) -> bool {
        self.0 == b"/"
    }

    /// The path's bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The path's components (none for `/`).
    pub fn components(&self) -> impl DoubleEndedIterator<Item = &[u8]> + Clone {
        self.0
            .get(1..)
            .unwrap_or_default()
            .split(|&b| b == b'/')
            .filter(|c| !c.is_empty())
    }

    /// The number of components.
    #[must_use]
    pub fn depth(&self) -> usize {
        self.components().count()
    }

    /// The last component, if any.
    #[must_use]
    pub fn file_name(&self) -> Option<&[u8]> {
        self.components().next_back()
    }

    /// The path without its last component (`/` for `/`).
    #[must_use]
    pub fn parent(&self) -> Self {
        let mut parent = self.clone();
        parent.pop();
        parent
    }

    /// Whether `prefix` is this path or one of its ancestors (by
    /// components: `/a` is not a prefix of `/ab`).
    #[must_use]
    pub fn starts_with(&self, prefix: &Self) -> bool {
        self.strip_prefix(prefix).is_some()
    }

    /// The components after `prefix`, if `prefix` is this path or an
    /// ancestor.
    #[must_use]
    pub fn strip_prefix(&self, prefix: &Self) -> Option<Vec<&[u8]>> {
        let mut mine = self.components();
        for theirs in prefix.components() {
            if mine.next()? != theirs {
                return None;
            }
        }
        Some(mine.collect())
    }

    /// The path as the guest sees it from inside the chroot `root`: `/` and
    /// the part after `root` if it is inside, otherwise unchanged (the C++
    /// server's `"/" / path.lexically_relative(root)`).
    #[must_use]
    pub fn relative_to_root(&self, root: &Self) -> Self {
        match self.strip_prefix(root) {
            // Components of a normal path are names, so this cannot fail.
            Some(rest) => Self::root()
                .join_components(rest)
                .unwrap_or_else(|_| self.clone()),
            None => self.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_PATH, VfsPath};

    fn p(s: &str) -> VfsPath {
        VfsPath::parse(s.as_bytes()).unwrap()
    }

    #[test]
    fn normalizes_as_lexically_normal() {
        for (input, normal) in [
            ("", "/"),
            ("/", "/"),
            ("//a//b/", "/a/b"),
            ("/a/./b/.", "/a/b"),
            ("/a/b/../c", "/a/c"),
            ("/../../x", "/x"),
            ("a/b", "/a/b"),
            ("/a/..", "/"),
            ("/a\0/b", "/a"),
        ] {
            assert_eq!(p(input).as_bytes(), normal.as_bytes(), "{input:?}");
        }
    }

    #[test]
    fn prefixes_are_by_component() {
        assert!(p("/a/b").starts_with(&p("/a")));
        assert!(p("/a").starts_with(&p("/a")));
        assert!(p("/a").starts_with(&p("/")));
        assert!(!p("/ab").starts_with(&p("/a")));
        assert_eq!(p("/a/b/c").strip_prefix(&p("/a")).unwrap(), [b"b", b"c"]);
        assert_eq!(p("/x/y").relative_to_root(&p("/x")), p("/y"));
        assert_eq!(p("/x").relative_to_root(&p("/x")), p("/"));
        assert_eq!(p("/z/y").relative_to_root(&p("/x")), p("/z/y"));
    }

    #[test]
    fn long_paths_are_refused() {
        let long = vec![b'a'; MAX_PATH];
        assert!(VfsPath::parse(&long).is_err());
        let fits = vec![b'a'; MAX_PATH - 1];
        assert_eq!(VfsPath::parse(&fits).unwrap().as_bytes().len(), MAX_PATH);
        // `..` past a long name shrinks it again.
        let mut back = fits.clone();
        back.extend_from_slice(b"/..");
        assert!(VfsPath::parse(&back).unwrap().is_root());
    }

    #[test]
    fn parents_and_names() {
        assert_eq!(p("/a/b").parent(), p("/a"));
        assert_eq!(p("/a").parent(), p("/"));
        assert_eq!(p("/").parent(), p("/"));
        assert_eq!(p("/a/b").file_name(), Some(&b"b"[..]));
        assert_eq!(p("/").file_name(), None);
        assert_eq!(p("/a/b").depth(), 2);
    }
}
