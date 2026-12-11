use std::io::{Read, Seek, SeekFrom};

use crate::{Error, Limit, limits};

/// The format's minor version this reader knows (`B_HPKG_MINOR_VERSION`).
/// A package of a newer minor version may carry attributes it does not
/// know; they are skipped.
pub const FORMAT_MINOR_VERSION: u16 = 1;

/// How the heap's chunks are compressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    /// Chunks are stored raw.
    None,
    /// Chunks are zlib streams.
    Zlib,
    /// Chunks are zstd frames.
    Zstd,
}

/// The fixed header at the start of a package file (all fields big-endian).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    /// The header's size; the heap starts right after it.
    pub header_size: u16,
    /// The format version.
    pub version: u16,
    /// The file's total size.
    pub total_size: u64,
    /// The format's minor version.
    pub minor_version: u16,
    /// How the heap is compressed.
    pub compression: Compression,
    /// The uncompressed size of every heap chunk but the last.
    pub chunk_size: u64,
    /// The heap's size in the file, including the table of chunk sizes.
    pub heap_size_compressed: u64,
    /// The heap's size once decompressed.
    pub heap_size_uncompressed: u64,
    /// The package attributes section's size, its string table included.
    pub attributes_length: u64,
    /// The size of the package attributes' string table.
    pub attributes_strings_length: u64,
    /// The number of strings in the package attributes' string table.
    pub attributes_strings_count: u64,
    /// The TOC section's size, its string table included.
    pub toc_length: u64,
    /// The size of the TOC's string table.
    pub toc_strings_length: u64,
    /// The number of strings in the TOC's string table.
    pub toc_strings_count: u64,
}

/// The size of the fields the reader uses, from the magic to the TOC string
/// count.
const HEADER_FIELDS_SIZE: u64 = 80;

struct BigEndian<'a, R>(&'a mut R);

impl<R: Read> BigEndian<'_, R> {
    fn bytes<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let mut buffer = [0u8; N];
        self.0.read_exact(&mut buffer).map_err(|e| match e.kind() {
            std::io::ErrorKind::UnexpectedEof => Error::header("header is truncated"),
            _ => Error::Io(e),
        })?;
        Ok(buffer)
    }

    fn u16(&mut self) -> Result<u16, Error> {
        Ok(u16::from_be_bytes(self.bytes()?))
    }

    fn u32(&mut self) -> Result<u64, Error> {
        Ok(u64::from(u32::from_be_bytes(self.bytes()?)))
    }

    fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_be_bytes(self.bytes()?))
    }
}

impl Header {
    /// Reads and checks the header at the start of `reader`.
    pub(crate) fn read<R: Read + Seek>(reader: &mut R) -> Result<Self, Error> {
        reader.seek(SeekFrom::Start(0))?;
        let mut input = BigEndian(reader);
        if input.bytes::<4>()? != *b"hpkg" {
            return Err(Error::NotHpkg);
        }
        let header_size = input.u16()?;
        let version = input.u16()?;
        let total_size = input.u64()?;
        let minor_version = input.u16()?;
        let compression = match input.u16()? {
            0 => Compression::None,
            1 => Compression::Zlib,
            2 => Compression::Zstd,
            _ => return Err(Error::header("unknown heap compression")),
        };
        let chunk_size = input.u32()?;
        let heap_size_compressed = input.u64()?;
        let heap_size_uncompressed = input.u64()?;
        let attributes_length = input.u32()?;
        let attributes_strings_length = input.u32()?;
        let attributes_strings_count = input.u32()?;
        let _reserved = input.u32()?;
        let toc_length = input.u64()?;
        let toc_strings_length = input.u64()?;
        let toc_strings_count = input.u64()?;

        let header = Self {
            header_size,
            version,
            total_size,
            minor_version,
            compression,
            chunk_size,
            heap_size_compressed,
            heap_size_uncompressed,
            attributes_length,
            attributes_strings_length,
            attributes_strings_count,
            toc_length,
            toc_strings_length,
            toc_strings_count,
        };
        header.check()?;
        Ok(header)
    }

    fn check(&self) -> Result<(), Error> {
        if u64::from(self.header_size) < HEADER_FIELDS_SIZE {
            return Err(Error::header("header size is too small"));
        }
        if self.chunk_size == 0 || self.chunk_size > limits::MAX_CHUNK_SIZE {
            return Err(Error::header("heap chunk size out of range"));
        }
        if self.heap_size_uncompressed > limits::MAX_HEAP_SIZE {
            return Err(Error::LimitExceeded(Limit::HeapSize));
        }
        if self.attributes_strings_length > self.attributes_length
            || self.toc_strings_length > self.toc_length
        {
            return Err(Error::header("string table is larger than its section"));
        }
        let sections = self
            .attributes_length
            .checked_add(self.toc_length)
            .ok_or(Error::header("section sizes overflow"))?;
        if sections > self.heap_size_uncompressed {
            return Err(Error::header("sections are larger than the heap"));
        }
        Ok(())
    }

    /// Where the TOC section starts in the uncompressed heap: its string table
    /// comes first, then its attributes.
    pub(crate) fn toc_offset(&self) -> Result<u64, Error> {
        self.attributes_offset()?
            .checked_sub(self.toc_length)
            .ok_or(Error::header("TOC section does not fit the heap"))
    }

    /// Where the package attributes section starts: it ends the heap.
    pub(crate) fn attributes_offset(&self) -> Result<u64, Error> {
        self.heap_size_uncompressed
            .checked_sub(self.attributes_length)
            .ok_or(Error::header("attributes section does not fit the heap"))
    }
}
