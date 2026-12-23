//! Guest paths and host paths (`loader_vchroot.cpp`).
//!
//! The guest's `/` is the prefix; the host's `/` appears in the guest as
//! `/SystemRoot`, and the host's `/dev` is the guest's `/dev`. Paths are
//! bytes: neither side promises UTF-8.

use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::PathBuf};

/// Where the guest's host mount point is.
const HOST_MOUNT_POINT: &[u8] = b"/SystemRoot/";

/// How many symbolic links [`Vchroot::expand_link`] follows before it
/// stops: the kernel's `MAX_SYMLINKS` (16, `fs/vfs.cpp`). The C++ loader
/// followed a cycle for ever.
pub const MAX_LINKS: usize = 16;

/// What the path functions need from the host.
pub trait Host {
    /// The host's current directory.
    fn cwd(&self) -> Vec<u8>;
    /// The host path an open descriptor names (`/proc/self/fd/N`), or empty.
    fn fd_path(&self, fd: i32) -> Vec<u8>;
    /// The target of a symbolic link, or `None` when `path` is not one.
    fn read_link(&self, path: &[u8]) -> Option<Vec<u8>>;
}

/// The real host, through `std`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemHost;

impl Host for SystemHost {
    fn cwd(&self) -> Vec<u8> {
        std::env::current_dir()
            .map(|p| p.into_os_string().into_encoded_bytes())
            .unwrap_or_else(|_| b"/".to_vec())
    }

    fn fd_path(&self, fd: i32) -> Vec<u8> {
        std::fs::read_link(format!("/proc/self/fd/{fd}"))
            .map(|p| p.into_os_string().into_encoded_bytes())
            .unwrap_or_default()
    }

    fn read_link(&self, path: &[u8]) -> Option<Vec<u8>> {
        let path = OsStr::from_bytes(path);
        let meta = std::fs::symlink_metadata(path).ok()?;
        if !meta.file_type().is_symlink() {
            return None;
        }
        std::fs::read_link(path)
            .ok()
            .map(|p: PathBuf| p.into_os_string().into_encoded_bytes())
    }
}

/// The parts of an absolute path, as `GetParts` splits it: `.` dropped,
/// `..` removing the part before it, and the last part kept even when empty
/// (a trailing slash).
fn parts(path: &[u8]) -> Vec<&[u8]> {
    fn finish<'a>(part: &'a [u8], parts: &mut Vec<&'a [u8]>, last: bool) {
        match part {
            b".." => {
                parts.pop();
            }
            b"." if !last => {}
            b"." => parts.push(b""),
            b"" if !last => {}
            _ => parts.push(part),
        }
    }
    let mut parts: Vec<&[u8]> = Vec::new();
    let mut rest = path;
    while let Some(slash) = rest.iter().position(|&b| b == b'/') {
        let (part, tail) = rest.split_at(slash);
        finish(part, &mut parts, false);
        rest = tail.get(1..).unwrap_or_default();
    }
    finish(rest, &mut parts, true);
    parts
}

fn join(head: &[u8], parts: &[&[u8]]) -> Vec<u8> {
    let mut out = head.to_vec();
    for (i, part) in parts.iter().enumerate() {
        if i != 0 {
            out.push(b'/');
        }
        out.extend_from_slice(part);
    }
    out
}

/// `std::filesystem::path(a) / b` for a relative `b`.
fn append(dir: &[u8], name: &[u8]) -> Vec<u8> {
    if name.first() == Some(&b'/') {
        return name.to_vec();
    }
    let mut out = dir.to_vec();
    if !out.is_empty() && out.last() != Some(&b'/') {
        out.push(b'/');
    }
    out.extend_from_slice(name);
    out
}

/// `std::filesystem::path::parent_path`.
fn parent(path: &[u8]) -> &[u8] {
    match path.iter().rposition(|&b| b == b'/') {
        Some(0) => b"/",
        Some(i) => path.get(..i).unwrap_or_default(),
        None => b"",
    }
}

/// The prefix and the path functions over it.
#[derive(Debug, Clone)]
pub struct Vchroot<H: Host = SystemHost> {
    prefix: Vec<u8>,
    host: H,
}

impl Vchroot<SystemHost> {
    /// The prefix at `prefix`, made canonical (it must exist).
    ///
    /// # Errors
    ///
    /// When the prefix cannot be resolved.
    pub fn open(prefix: &[u8]) -> std::io::Result<Self> {
        let canonical = std::fs::canonicalize(OsStr::from_bytes(prefix))?;
        Ok(Self::with_host(
            canonical.as_os_str().as_bytes(),
            SystemHost,
        ))
    }
}

impl<H: Host> Vchroot<H> {
    /// A prefix taken as given (already canonical), with `host`.
    pub fn with_host(prefix: &[u8], host: H) -> Self {
        let mut prefix = prefix.to_vec();
        if prefix.len() > 1 && prefix.last() == Some(&b'/') {
            prefix.pop();
        }
        Self { prefix, host }
    }

    /// The host path of the prefix.
    pub fn prefix(&self) -> &[u8] {
        &self.prefix
    }

    /// The host path for the guest path `path` (`loader_vchroot_expand`).
    pub fn expand(&self, path: &[u8]) -> Vec<u8> {
        let guest = if path.first() == Some(&b'/') {
            path.to_vec()
        } else {
            append(&self.unexpand(&self.host.cwd()), path)
        };
        let guest_parts = parts(&guest);
        match guest_parts.first() {
            Some(&b"SystemRoot") => join(b"/", guest_parts.get(1..).unwrap_or_default()),
            // The host's devices are the guest's.
            Some(&b"dev") => guest,
            _ => {
                let mut head = self.prefix.clone();
                head.push(b'/');
                join(&head, &guest_parts)
            }
        }
    }

    /// The guest path for the host path `host_path`
    /// (`loader_vchroot_unexpand`).
    pub fn unexpand(&self, host_path: &[u8]) -> Vec<u8> {
        let real = if host_path.first() == Some(&b'/') {
            host_path.to_vec()
        } else {
            append(&self.host.cwd(), host_path)
        };
        let host_parts = parts(&real);
        let prefix_parts = parts(&self.prefix);
        if host_parts.len() >= prefix_parts.len() && host_parts.starts_with(&prefix_parts) {
            join(
                b"/",
                host_parts.get(prefix_parts.len()..).unwrap_or_default(),
            )
        } else if host_parts.first() == Some(&&b"dev"[..]) {
            real
        } else {
            join(HOST_MOUNT_POINT, &host_parts)
        }
    }

    /// The guest path of `path` relative to descriptor `fd`
    /// (`HaikuPathFromFdAndPath`).
    fn guest_path_at(&self, fd: i32, path: &[u8]) -> Vec<u8> {
        if path.first() == Some(&b'/') {
            path.to_vec()
        } else if fd >= 0 {
            let mut dir = self.unexpand(&self.host.fd_path(fd));
            if dir.last() != Some(&b'/') {
                dir.push(b'/');
            }
            dir.extend_from_slice(path);
            dir
        } else {
            path.to_vec()
        }
    }

    /// `loader_vchroot_expandat`.
    pub fn expand_at(&self, fd: i32, path: &[u8]) -> Vec<u8> {
        self.expand(&self.guest_path_at(fd, path))
    }

    /// `loader_vchroot_unexpandat`.
    pub fn unexpand_at(&self, fd: i32, host_path: &[u8]) -> Vec<u8> {
        let real = if host_path.first() == Some(&b'/') || fd < 0 {
            host_path.to_vec()
        } else {
            let mut dir = self.host.fd_path(fd);
            if dir.last() != Some(&b'/') {
                dir.push(b'/');
            }
            dir.extend_from_slice(host_path);
            dir
        };
        self.unexpand(&real)
    }

    /// The host path of `path` with its symbolic links followed, each
    /// target read as a guest path (`loader_vchroot_expandlink`), at most
    /// [`MAX_LINKS`] of them.
    pub fn expand_link(&self, path: &[u8]) -> Vec<u8> {
        let mut path = path.to_vec();
        let mut host = self.expand(&path);
        for _ in 0..MAX_LINKS {
            let Some(target) = self.host.read_link(&host) else {
                return host;
            };
            path = if target.first() == Some(&b'/') {
                target
            } else {
                append(parent(&path), &target)
            };
            host = self.expand(&path);
        }
        host
    }

    /// `loader_vchroot_expandlinkat`: as the C++ loader, the same as
    /// [`Self::expand_at`] (links are not followed).
    pub fn expand_link_at(&self, fd: i32, path: &[u8]) -> Vec<u8> {
        self.expand_at(fd, path)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[derive(Default)]
    struct Fake {
        cwd: Vec<u8>,
        fds: HashMap<i32, Vec<u8>>,
        links: HashMap<Vec<u8>, Vec<u8>>,
    }

    impl Host for Fake {
        fn cwd(&self) -> Vec<u8> {
            self.cwd.clone()
        }
        fn fd_path(&self, fd: i32) -> Vec<u8> {
            self.fds.get(&fd).cloned().unwrap_or_default()
        }
        fn read_link(&self, path: &[u8]) -> Option<Vec<u8>> {
            self.links.get(path).cloned()
        }
    }

    fn v(fake: Fake) -> Vchroot<Fake> {
        Vchroot::with_host(b"/home/u/.hprefix", fake)
    }

    #[test]
    fn parts_follow_getparts() {
        assert_eq!(parts(b"/"), vec![&b""[..]]);
        assert_eq!(parts(b"/a/b"), vec![&b"a"[..], b"b"]);
        assert_eq!(parts(b"/a/b/"), vec![&b"a"[..], b"b", b""]);
        assert_eq!(parts(b"/a/./b/../c"), vec![&b"a"[..], b"c"]);
        assert_eq!(parts(b"/a/.."), vec![&b""[..]; 0]);
        assert_eq!(parts(b"/a/."), vec![&b"a"[..], b""]);
        assert_eq!(parts(b"/../.."), Vec::<&[u8]>::new());
    }

    #[test]
    fn expand_maps_the_prefix_the_host_and_dev() {
        let v = v(Fake::default());
        assert_eq!(v.expand(b"/boot/home"), b"/home/u/.hprefix/boot/home");
        assert_eq!(v.expand(b"/"), b"/home/u/.hprefix/");
        assert_eq!(v.expand(b"/SystemRoot/etc/passwd"), b"/etc/passwd");
        assert_eq!(v.expand(b"/SystemRoot"), b"/");
        assert_eq!(v.expand(b"/dev/null"), b"/dev/null");
        assert_eq!(v.expand(b"/boot/../.."), b"/home/u/.hprefix/");
    }

    #[test]
    fn unexpand_is_the_reverse() {
        let v = v(Fake::default());
        assert_eq!(v.unexpand(b"/home/u/.hprefix/boot/home"), b"/boot/home");
        assert_eq!(v.unexpand(b"/home/u/.hprefix"), b"/");
        assert_eq!(v.unexpand(b"/etc/passwd"), b"/SystemRoot/etc/passwd");
        assert_eq!(v.unexpand(b"/"), b"/SystemRoot/");
        assert_eq!(v.unexpand(b"/dev/tty"), b"/dev/tty");
        assert_eq!(
            v.unexpand(b"/home/u/.hprefixx"),
            b"/SystemRoot/home/u/.hprefixx"
        );
    }

    #[test]
    fn relative_paths_use_the_cwd_and_descriptors() {
        let mut fake = Fake {
            cwd: b"/home/u/.hprefix/boot/home".to_vec(),
            ..Fake::default()
        };
        fake.fds.insert(3, b"/tmp".to_vec());
        let v = v(fake);
        assert_eq!(v.expand(b"x"), b"/home/u/.hprefix/boot/home/x");
        assert_eq!(v.unexpand(b"y"), b"/boot/home/y");
        assert_eq!(v.expand_at(3, b"z"), b"/tmp/z");
        assert_eq!(v.expand_at(-1, b"z"), b"/home/u/.hprefix/boot/home/z");
        assert_eq!(v.unexpand_at(3, b"z"), b"/SystemRoot/tmp/z");
        assert_eq!(v.expand_at(3, b"/abs"), b"/home/u/.hprefix/abs");
    }

    #[test]
    fn links_are_followed_as_guest_paths_and_cycles_end() {
        let mut fake = Fake::default();
        fake.links
            .insert(b"/home/u/.hprefix/bin/sh".to_vec(), b"bash".to_vec());
        fake.links.insert(
            b"/home/u/.hprefix/bin/bash".to_vec(),
            b"/boot/system/bin/bash".to_vec(),
        );
        fake.links
            .insert(b"/home/u/.hprefix/loop".to_vec(), b"loop".to_vec());
        let v = v(fake);
        assert_eq!(
            v.expand_link(b"/bin/sh"),
            b"/home/u/.hprefix/boot/system/bin/bash"
        );
        assert_eq!(v.expand_link(b"/loop"), b"/home/u/.hprefix/loop");
    }
}
