//! A writer for the kernel's flat message format (the C++ `KMessage`,
//! `hyclone_server/kmessage.cpp`), for the replies that carry one
//! (`get_extended_team_info`).
//!
//! Layout: a 28-byte header (`magic` `'kMsG'`, `size`, `what`, `sender`,
//! `targetToken`, `replyPort`, `replyToken`), then the fields, each at a
//! 4-byte boundary: a header (`type`, `elementSize` — negative for
//! variable-size values —, `elementCount`, `fieldSize`, `headerSize` as an
//! `int16`, then the NUL-terminated name), padded to 4 bytes, then the
//! values: fixed-size ones packed after the header, variable-size ones each
//! as a 4-byte size and the bytes, at a 4-byte boundary. Every field here
//! has one value, added when the field is.

/// `kMessageHeaderMagic`.
const MAGIC: u32 = u32::from_be_bytes(*b"kMsG");
/// The header's size.
const HEADER: usize = 28;
/// The offset of `size` in the header.
const SIZE_AT: usize = 4;
/// `sizeof(FieldHeader)`: four `int32`s, an `int16`, one `char`, padded.
const FIELD_HEADER: usize = 20;
/// The offset of the name in a field header.
const NAME_AT: usize = 18;
/// `B_INT32_TYPE`.
const INT32_TYPE: u32 = u32::from_be_bytes(*b"LONG");
/// `B_INT64_TYPE`.
const INT64_TYPE: u32 = u32::from_be_bytes(*b"LLNG");
/// `B_STRING_TYPE`.
const STRING_TYPE: u32 = u32::from_be_bytes(*b"CSTR");

/// `offset` rounded up to 4.
fn align(offset: usize) -> usize {
    offset.next_multiple_of(4)
}

/// A message being built.
#[derive(Debug, Clone)]
pub(crate) struct KMessage {
    buffer: Vec<u8>,
}

impl KMessage {
    /// An empty message with code `what` and no sender or reply port.
    pub(crate) fn new(what: u32) -> Self {
        let mut buffer = Vec::with_capacity(256);
        buffer.extend_from_slice(&MAGIC.to_ne_bytes());
        buffer.extend_from_slice(&0i32.to_ne_bytes());
        buffer.extend_from_slice(&what.to_ne_bytes());
        for _ in 0..4 {
            buffer.extend_from_slice(&(-1i32).to_ne_bytes());
        }
        debug_assert_eq!(buffer.len(), HEADER);
        let mut message = Self { buffer };
        message.set_size();
        message
    }

    fn set_size(&mut self) {
        let size = i32::try_from(self.buffer.len()).unwrap_or(i32::MAX);
        if let Some(slot) = self.buffer.get_mut(SIZE_AT..SIZE_AT + 4) {
            slot.copy_from_slice(&size.to_ne_bytes());
        }
    }

    /// Pads the buffer to a 4-byte boundary.
    fn pad(&mut self) {
        self.buffer.resize(align(self.buffer.len()), 0);
    }

    /// Adds a field of one value. `fixed` gives fixed-size values (the
    /// value's size as the element size), else the value is stored with
    /// its size before it.
    fn add(&mut self, name: &[u8], kind: u32, value: &[u8], fixed: bool) {
        self.pad();
        let start = self.buffer.len();
        let header_size = align(FIELD_HEADER + name.len());
        self.buffer.resize(start + header_size, 0);
        let element_size = if fixed {
            i32::try_from(value.len()).unwrap_or(i32::MAX)
        } else {
            -1
        };
        let header_size_word = i16::try_from(header_size).unwrap_or(i16::MAX);
        let mut field = Vec::with_capacity(header_size);
        field.extend_from_slice(&kind.to_ne_bytes());
        field.extend_from_slice(&element_size.to_ne_bytes());
        field.extend_from_slice(&1i32.to_ne_bytes());
        field.extend_from_slice(&0i32.to_ne_bytes());
        field.extend_from_slice(&header_size_word.to_ne_bytes());
        debug_assert_eq!(field.len(), NAME_AT);
        field.extend_from_slice(name);
        field.push(0);
        if let Some(slot) = self.buffer.get_mut(start..start + field.len()) {
            slot.copy_from_slice(&field);
        }
        // The first value is at a 4-byte boundary (the header's end is).
        if !fixed {
            let size = i32::try_from(value.len()).unwrap_or(i32::MAX);
            self.buffer.extend_from_slice(&size.to_ne_bytes());
        }
        self.buffer.extend_from_slice(value);
        let field_size = i32::try_from(self.buffer.len() - start).unwrap_or(i32::MAX);
        if let Some(slot) = self.buffer.get_mut(start + 12..start + 16) {
            slot.copy_from_slice(&field_size.to_ne_bytes());
        }
        self.set_size();
    }

    /// `AddInt32`.
    pub(crate) fn add_i32(&mut self, name: &[u8], value: i32) {
        self.add(name, INT32_TYPE, &value.to_ne_bytes(), true);
    }

    /// `AddInt64`.
    pub(crate) fn add_i64(&mut self, name: &[u8], value: i64) {
        self.add(name, INT64_TYPE, &value.to_ne_bytes(), true);
    }

    /// `AddString`: the bytes up to the first NUL, and a NUL.
    pub(crate) fn add_string(&mut self, name: &[u8], value: &[u8]) {
        let end = value.iter().position(|&b| b == 0).unwrap_or(value.len());
        let mut text = value.get(..end).unwrap_or_default().to_vec();
        text.push(0);
        self.add(name, STRING_TYPE, &text, false);
    }

    /// The message's bytes (`ContentSize` of them).
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.buffer
    }
}

#[cfg(test)]
mod tests {
    use super::{HEADER, KMessage};

    #[test]
    fn fields_are_laid_out_as_the_cxx_kmessage_does() {
        let mut message = KMessage::new(0);
        assert_eq!(message.bytes().len(), HEADER);
        message.add_i32(b"id", 7);
        // Header 28; field header 20 + "id" = 22, padded to 24; value 4.
        assert_eq!(message.bytes().len(), 28 + 24 + 4);
        message.add_string(b"name", b"bash\0junk");
        // Field at 56: header 24, size 4, "bash\0" 5 → ends at 89.
        assert_eq!(message.bytes().len(), 56 + 24 + 4 + 5);
        message.add_i64(b"cwd directory", -2);
        // Field at 92 (aligned): header 20 + 13 = 33 → 36; value 8.
        assert_eq!(message.bytes().len(), 92 + 36 + 8);
        let bytes = message.bytes();
        assert_eq!(&bytes[..4], &u32::from_be_bytes(*b"kMsG").to_ne_bytes());
        assert_eq!(&bytes[4..8], &136i32.to_ne_bytes());
        // The string field's element size is -1, its field size 33.
        assert_eq!(&bytes[56 + 4..56 + 8], &(-1i32).to_ne_bytes());
        assert_eq!(&bytes[56 + 12..56 + 16], &33i32.to_ne_bytes());
        assert_eq!(&bytes[56 + 18..56 + 23], b"name\0");
        assert_eq!(&bytes[56 + 28..56 + 33], b"bash\0");
    }
}
