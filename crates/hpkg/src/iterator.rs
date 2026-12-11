//! Reads attribute trees from the heap.
//!
//! An attribute starts with a tag, an unsigned LEB128 number. Tag 0 ends a
//! list of attributes. Otherwise `tag - 1` holds the id (bits 0–6), the type
//! (bits 7–9), whether children follow (bit 10) and the encoding (bits 11–12).
//! The value follows, then, if bit 10 is set, the children up to their own
//! tag 0.

use std::io::{Read, Seek};

use crate::{
    Attribute, AttributeId, AttributeType, Error, HeapCoordinates, IntValue, Limit, Raw, Value,
    heap::HeapReader, limits,
};

const TYPE_INT: u64 = 1;
const TYPE_UINT: u64 = 2;
const TYPE_STRING: u64 = 3;
const TYPE_RAW: u64 = 4;

const ENCODING_STRING_INLINE: u64 = 0;
const ENCODING_STRING_TABLE: u64 = 1;
const ENCODING_RAW_INLINE: u64 = 0;
const ENCODING_RAW_HEAP: u64 = 1;

pub(crate) struct AttributeIterator<'a, R> {
    heap: &'a mut HeapReader<R>,
    strings: &'a [Vec<u8>],
    offset: u64,
    end: u64,
    /// Whether attribute ids this reader does not know are skipped (the
    /// package is of a newer minor version) rather than refused.
    skip_unknown: bool,
}

impl<'a, R: Read + Seek> AttributeIterator<'a, R> {
    /// Attributes starting at `offset`, which must not be read past `end`.
    pub(crate) fn new(
        heap: &'a mut HeapReader<R>,
        strings: &'a [Vec<u8>],
        offset: u64,
        end: u64,
        skip_unknown: bool,
    ) -> Self {
        Self {
            heap,
            strings,
            offset,
            end,
            skip_unknown,
        }
    }

    pub(crate) fn read_all(mut self) -> Result<Vec<Attribute>, Error> {
        self.read_list(0)
    }

    fn read_list(&mut self, depth: usize) -> Result<Vec<Attribute>, Error> {
        if depth > limits::MAX_DEPTH {
            return Err(Error::LimitExceeded(Limit::Depth));
        }
        let mut list = Vec::new();
        loop {
            let tag = self.leb128()?;
            if tag == 0 {
                return Ok(list);
            }
            if let Some(attribute) = self.read_attribute(tag - 1, depth)? {
                list.push(attribute);
            }
        }
    }

    /// One attribute, or `None` for one skipped (an id from a newer minor
    /// version of the format, with its children).
    fn read_attribute(&mut self, tag: u64, depth: usize) -> Result<Option<Attribute>, Error> {
        let kind = (tag >> 7) & 0x7;
        let has_children = (tag >> 10) & 0x1 != 0;
        let encoding = (tag >> 11) & 0x3;
        let Some(id) = AttributeId::from_number(tag & 0x7f) else {
            // As the system's reader (`ReaderImplBase.cpp`): an id it does
            // not know is an error, unless the package is of a newer minor
            // version, whose new attributes are read and ignored.
            if !self.skip_unknown {
                return Err(Error::attributes("unknown attribute id"));
            }
            self.read_value(kind, encoding)?;
            if has_children {
                self.read_list(depth + 1)?;
            }
            return Ok(None);
        };

        let value = self.read_value(kind, encoding)?;

        let expected = id.value_type();
        let actual = match value {
            Value::Int(_) => AttributeType::Int,
            Value::String(_) => AttributeType::String,
            Value::Raw(_) => AttributeType::Raw,
        };
        // Every integer attribute the format defines is unsigned (`UINT` in
        // the system's `PackageAttributes.h`), and the system's reader
        // refuses any other type for them; so does this one.
        let signed = matches!(value, Value::Int(IntValue { signed: true, .. }));
        if expected != actual || signed {
            return Err(Error::attributes("attribute has the wrong type for its id"));
        }

        let children = if has_children {
            self.read_list(depth + 1)?
        } else {
            Vec::new()
        };
        Ok(Some(Attribute {
            id,
            value,
            children,
        }))
    }

    /// Decodes a value of type `kind` in `encoding`.
    fn read_value(&mut self, kind: u64, encoding: u64) -> Result<Value, Error> {
        let value = match kind {
            TYPE_INT | TYPE_UINT => {
                let width = 1u8 << encoding;
                let bytes = self.read_bytes(u64::from(width))?;
                let bits = bytes.iter().fold(0u64, |acc, &b| (acc << 8) | u64::from(b));
                Value::Int(IntValue {
                    bits,
                    width,
                    signed: kind == TYPE_INT,
                })
            }
            TYPE_STRING => match encoding {
                ENCODING_STRING_INLINE => Value::String(self.read_c_string()?),
                ENCODING_STRING_TABLE => {
                    let index = usize::try_from(self.leb128()?)
                        .map_err(|_| Error::attributes("string index"))?;
                    let string = self
                        .strings
                        .get(index)
                        .ok_or(Error::attributes("string index outside the table"))?;
                    Value::String(string.clone())
                }
                _ => return Err(Error::attributes("unknown string encoding")),
            },
            TYPE_RAW => match encoding {
                ENCODING_RAW_INLINE => {
                    let length = self.leb128()?;
                    Value::Raw(Raw::Inline(self.read_bytes(length)?))
                }
                ENCODING_RAW_HEAP => {
                    let length = self.leb128()?;
                    let offset = self.leb128()?;
                    Value::Raw(Raw::Heap(HeapCoordinates::new(offset, length)))
                }
                _ => return Err(Error::attributes("unknown raw encoding")),
            },
            _ => return Err(Error::attributes("unknown attribute type")),
        };
        Ok(value)
    }

    fn next_byte(&mut self) -> Result<u8, Error> {
        if self.offset >= self.end {
            return Err(Error::attributes("attribute data runs past its section"));
        }
        let byte = self.heap.byte(self.offset)?;
        self.offset += 1;
        Ok(byte)
    }

    fn read_bytes(&mut self, length: u64) -> Result<Vec<u8>, Error> {
        let end = self.offset.checked_add(length).filter(|&e| e <= self.end);
        if end.is_none() {
            return Err(Error::attributes("attribute data runs past its section"));
        }
        let bytes = self.heap.read(HeapCoordinates::new(self.offset, length))?;
        self.offset += length;
        Ok(bytes)
    }

    fn read_c_string(&mut self) -> Result<Vec<u8>, Error> {
        let mut string = Vec::new();
        loop {
            match self.next_byte()? {
                0 => return Ok(string),
                b => string.push(b),
            }
        }
    }

    /// An unsigned LEB128 number. The C++ reader accepts any size; values
    /// that do not fit 64 bits are refused here.
    fn leb128(&mut self) -> Result<u64, Error> {
        let mut result = 0u64;
        let mut shift = 0u32;
        loop {
            let byte = self.next_byte()?;
            let part = u64::from(byte & 0x7f);
            if shift >= 64 || (shift == 63 && part > 1) {
                return Err(Error::attributes("number does not fit 64 bits"));
            }
            result |= part << shift;
            if byte & 0x80 == 0 {
                return Ok(result);
            }
            shift += 7;
        }
    }
}
