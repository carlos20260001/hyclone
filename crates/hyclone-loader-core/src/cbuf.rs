//! Copies into C buffers, with the C library's semantics the guest ABI
//! expects.

/// `strncpy(dst, src, dst.len())` followed by the length of `src`, as the
/// loader's path calls answer: copies at most `dst.len()` bytes, pads the
/// rest with zeros, and does not terminate a string that fills the buffer.
/// The caller compares the returned length with the buffer's size.
pub fn fill(dst: &mut [u8], src: &[u8]) -> usize {
    let n = src.len().min(dst.len());
    let (head, tail) = dst.split_at_mut(n);
    head.copy_from_slice(src.get(..n).unwrap_or_default());
    tail.fill(0);
    src.len()
}

/// Copies `src` into a fixed-size name field, truncated and always
/// terminated (an empty field stays untouched).
pub fn set_name(dst: &mut [u8], src: &[u8]) {
    let Some(room) = dst.len().checked_sub(1) else {
        return;
    };
    let n = src.len().min(room);
    let (head, tail) = dst.split_at_mut(n);
    head.copy_from_slice(src.get(..n).unwrap_or_default());
    tail.fill(0);
}

/// `c_char` buffers as bytes, for the ABI's `char name[N]` fields.
pub fn set_c_name(dst: &mut [core::ffi::c_char], src: &[u8]) {
    let mut bytes = vec![0u8; dst.len()];
    set_name(&mut bytes, src);
    for (d, b) in dst.iter_mut().zip(bytes) {
        *d = core::ffi::c_char::from_ne_bytes([b]);
    }
}

/// The bytes of a NUL-terminated `c_char` field, without the terminator.
pub fn c_name(src: &[core::ffi::c_char]) -> Vec<u8> {
    src.iter()
        .map(|c| c.to_ne_bytes()[0])
        .take_while(|&b| b != 0)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_is_strncpy() {
        let mut buf = [0xffu8; 6];
        assert_eq!(fill(&mut buf, b"abc"), 3);
        assert_eq!(&buf, b"abc\0\0\0");
        assert_eq!(fill(&mut buf, b"abcdefgh"), 8);
        assert_eq!(&buf, b"abcdef");
        assert_eq!(fill(&mut [], b"abc"), 3);
    }

    #[test]
    fn names_are_terminated() {
        let mut buf = [0xffu8; 4];
        set_name(&mut buf, b"abcdef");
        assert_eq!(&buf, b"abc\0");
        set_name(&mut buf, b"a");
        assert_eq!(&buf, b"a\0\0\0");
        let mut c = [0 as core::ffi::c_char; 5];
        set_c_name(&mut c, b"xy");
        assert_eq!(c_name(&c), b"xy");
    }
}
