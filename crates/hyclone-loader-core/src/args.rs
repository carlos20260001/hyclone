//! The guest program's arguments and environment (`loader_build_args`).
//!
//! The block runtime_loader gets: `argc + 1` pointers to the arguments
//! (null-terminated), `envc + 1` pointers to the environment, then the
//! strings, the whole rounded up to pages. `PATH` is rewritten into guest
//! paths (`HPATH` first) and `HOME` is `/boot/home`.

/// The page size of the guest ABI.
pub const PAGE_SIZE: usize = 4096;

/// What replaces the host's `HOME`: the system has one user, whose home is
/// `/boot/home`.
pub const HOME: &[u8] = b"HOME=/boot/home";

/// The value `PATH` takes for the guest (`loader_build_path`): with
/// `expand`, `HPATH` (when set) followed by each part of the host's `PATH`
/// as a guest path; without it, the host's `PATH` as it is.
pub fn guest_path(
    host_path: Option<&[u8]>,
    hpath: Option<&[u8]>,
    expand: bool,
    unexpand: impl Fn(&[u8]) -> Vec<u8>,
) -> Vec<u8> {
    let mut out = b"PATH=".to_vec();
    if !expand {
        out.extend_from_slice(host_path.unwrap_or_default());
        return out;
    }
    if let Some(hpath) = hpath {
        out.extend_from_slice(hpath);
        out.push(b':');
    }
    for part in host_path.unwrap_or_default().split(|&b| b == b':') {
        if !part.is_empty() {
            out.extend(unexpand(part));
            out.push(b':');
        }
    }
    if out.last() == Some(&b':') {
        out.pop();
    }
    out
}

/// The environment the guest gets: `PATH` and `HOME` replaced.
pub fn guest_env(env: &[Vec<u8>], path: &[u8]) -> Vec<Vec<u8>> {
    env.iter()
        .map(|entry| {
            if entry.starts_with(b"PATH=") {
                path.to_vec()
            } else if entry.starts_with(b"HOME=") {
                HOME.to_vec()
            } else {
                entry.clone()
            }
        })
        .collect()
}

/// A built argument block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArgBlock {
    /// The bytes to place at the block's address, a multiple of the page
    /// size long.
    pub bytes: Vec<u8>,
    /// The number of arguments.
    pub arg_count: usize,
    /// The number of environment entries.
    pub env_count: usize,
    /// Where the environment's pointers start, from the block's start.
    pub env_offset: usize,
}

/// The size of the block for `args` and `env`, or `None` on overflow.
pub fn block_size(args: &[Vec<u8>], env: &[Vec<u8>]) -> Option<usize> {
    let pointers = args
        .len()
        .checked_add(env.len())?
        .checked_add(2)?
        .checked_mul(8)?;
    let strings = args
        .iter()
        .chain(env)
        .try_fold(0usize, |sum, s| sum.checked_add(s.len())?.checked_add(1))?;
    pointers
        .checked_add(strings)?
        .checked_next_multiple_of(PAGE_SIZE)
}

/// The block for `args` and `env`, to be placed at address `base`.
/// Strings with a NUL byte end there (they came from C strings).
pub fn build(base: usize, args: &[Vec<u8>], env: &[Vec<u8>]) -> Option<ArgBlock> {
    let size = block_size(args, env)?;
    let mut bytes = vec![0u8; size];
    let pointer_bytes = args
        .len()
        .checked_add(env.len())?
        .checked_add(2)?
        .checked_mul(8)?;
    let mut string = pointer_bytes;
    let mut slot = 0usize;
    let mut put_pointer = |bytes: &mut Vec<u8>, value: usize| -> Option<()> {
        let end = slot.checked_add(8)?;
        bytes
            .get_mut(slot..end)?
            .copy_from_slice(&value.to_ne_bytes());
        slot = end;
        Some(())
    };
    for list in [args, env] {
        for s in list {
            put_pointer(&mut bytes, base.checked_add(string)?)?;
            let len = s.iter().position(|&b| b == 0).unwrap_or(s.len());
            let end = string.checked_add(len)?;
            bytes.get_mut(string..end)?.copy_from_slice(s.get(..len)?);
            string = end.checked_add(1)?;
        }
        put_pointer(&mut bytes, 0)?;
    }
    Some(ArgBlock {
        bytes,
        arg_count: args.len(),
        env_count: env.len(),
        env_offset: args.len().checked_add(1)?.checked_mul(8)?,
    })
}

/// GNU `basename`: what follows the last `/` (empty after a trailing one).
pub fn basename(path: &[u8]) -> &[u8] {
    match path.iter().rposition(|&b| b == b'/') {
        Some(i) => path.get(i.saturating_add(1)..).unwrap_or_default(),
        None => path,
    }
}

/// The team's argument string for `register_team_info` (`team_info::args`):
/// the arguments joined by spaces, cut to fit `size` bytes with a
/// terminator.
pub fn team_args(args: &[Vec<u8>], size: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, arg) in args.iter().enumerate() {
        if i != 0 {
            out.push(b' ');
        }
        out.extend_from_slice(arg);
    }
    out.truncate(size.saturating_sub(1));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(list: &[&str]) -> Vec<Vec<u8>> {
        list.iter().map(|s| s.as_bytes().to_vec()).collect()
    }

    #[test]
    fn path_is_rewritten() {
        let un = |p: &[u8]| [b"/SystemRoot", p].concat();
        assert_eq!(
            guest_path(Some(b"/usr/bin::/bin"), Some(b"/boot/bin"), true, un),
            b"PATH=/boot/bin:/SystemRoot/usr/bin:/SystemRoot/bin"
        );
        assert_eq!(guest_path(None, Some(b"/b"), true, un), b"PATH=/b");
        assert_eq!(guest_path(Some(b"/x"), Some(b"/b"), false, un), b"PATH=/x");
        assert_eq!(
            guest_env(&v(&["A=1", "PATH=/x", "HOME=/root"]), b"PATH=/g"),
            v(&["A=1", "PATH=/g", "HOME=/boot/home"])
        );
    }

    #[test]
    fn the_block_has_pointers_then_strings() {
        let block =
            build(0x1000, &v(&["prog", "-c"]), &v(&["A=1"])).unwrap_or_else(|| panic!("fits"));
        assert_eq!(block.bytes.len(), PAGE_SIZE);
        assert_eq!(block.env_offset, 24);
        let word = |i: usize| {
            let mut w = [0u8; 8];
            w.copy_from_slice(block.bytes.get(i * 8..i * 8 + 8).unwrap_or_default());
            usize::from_ne_bytes(w)
        };
        // 5 pointers (40 bytes) then "prog\0-c\0A=1\0".
        assert_eq!(
            [word(0), word(1), word(2), word(3), word(4)],
            [0x1000 + 40, 0x1000 + 45, 0, 0x1000 + 48, 0]
        );
        assert_eq!(block.bytes.get(40..52), Some(&b"prog\0-c\0A=1\0"[..]));
    }

    #[test]
    fn names() {
        assert_eq!(basename(b"/boot/bin/bash"), b"bash");
        assert_eq!(basename(b"bash"), b"bash");
        assert_eq!(basename(b"/a/"), b"");
        assert_eq!(team_args(&v(&["a", "bc"]), 4), b"a b");
    }
}
