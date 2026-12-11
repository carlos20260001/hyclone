//! A reader for `.hpkg` package files.
//!
//! The same format reading as the C++ `libhpkg` in this repository, ported for
//! HyClone's Rust server (docs/rust/ARCHITECTURE.md §4.2), with one difference
//! in spirit: packages are untrusted input, so every offset, length, count and
//! index read from a file is checked, and an inconsistent file is an
//! [`Error`], never a panic or an out-of-bounds read.
//!
//! The layout: a fixed big-endian [`Header`], then the *heap*, a stream of
//! chunks that are each stored raw or compressed (zlib or zstd). At the end of
//! the uncompressed heap sit the table of contents (TOC: the file tree) and the
//! package attributes (name, version, dependencies, …), each preceded by its
//! string table. Both are trees of [`Attribute`]s.
//!
//! ```no_run
//! let mut package = hpkg::Package::open("bash-5.3-1-x86_64.hpkg")?;
//! for attribute in package.package_attributes()? {
//!     println!("{}", attribute.id.name());
//! }
//! for entry in package.toc_entries()? {
//!     println!("{}", String::from_utf8_lossy(&entry.name));
//! }
//! # Ok::<(), hpkg::Error>(())
//! ```

#![forbid(unsafe_code)]

mod attribute;
mod entry;
mod error;
mod header;
mod heap;
mod iterator;

use std::{
    borrow::Cow,
    fs::File,
    io::{BufReader, Read, Seek},
    path::Path,
};

pub use attribute::{Attribute, AttributeId, AttributeType, IntValue, Raw, Value};
pub use entry::{Entry, EntryKind, validate_entry_name, validate_toc};
pub use error::{Error, Limit, Part};
pub use header::{Compression, FORMAT_MINOR_VERSION, Header};
pub use heap::HeapCoordinates;

use heap::HeapReader;
use iterator::AttributeIterator;

/// Limits that bound the work a malformed or hostile file can cause.
pub mod limits {
    /// The deepest attribute nesting accepted (directories inside directories
    /// count one level each).
    pub const MAX_DEPTH: usize = 256;
    /// The largest uncompressed heap accepted, in bytes. Larger than any real
    /// package; the C++ reader stops at `i32::MAX`.
    pub const MAX_HEAP_SIZE: u64 = i32::MAX as u64;
    /// The largest heap chunk accepted, in bytes.
    pub const MAX_CHUNK_SIZE: u64 = 1 << 24;
}

/// An open package file.
#[derive(Debug)]
pub struct Package<R> {
    header: Header,
    heap: HeapReader<R>,
    toc_strings: Vec<Vec<u8>>,
    attribute_strings: Vec<Vec<u8>>,
}

impl Package<BufReader<File>> {
    /// Opens the package at `path`.
    ///
    /// # Errors
    ///
    /// The file cannot be read, or its header or string tables are invalid.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        Self::from_reader(BufReader::new(File::open(path)?))
    }
}

impl<R: Read + Seek> Package<R> {
    /// Reads a package from `reader`, which must be positioned anywhere: the
    /// header is read from offset 0.
    ///
    /// # Errors
    ///
    /// The data cannot be read, or its header or string tables are invalid.
    pub fn from_reader(mut reader: R) -> Result<Self, Error> {
        let header = Header::read(&mut reader)?;
        let mut heap = HeapReader::new(reader, &header)?;

        let toc_start = header.toc_offset()?;
        let toc_strings = read_string_table(
            &mut heap,
            toc_start,
            header.toc_strings_length,
            header.toc_strings_count,
        )?;
        let attributes_start = header.attributes_offset()?;
        let attribute_strings = read_string_table(
            &mut heap,
            attributes_start,
            header.attributes_strings_length,
            header.attributes_strings_count,
        )?;

        Ok(Self {
            header,
            heap,
            toc_strings,
            attribute_strings,
        })
    }

    /// The file's header.
    pub fn header(&self) -> &Header {
        &self.header
    }

    /// The package attributes: name, version, requirements and so on.
    ///
    /// # Errors
    ///
    /// The attribute data is invalid.
    pub fn package_attributes(&mut self) -> Result<Vec<Attribute>, Error> {
        let start = self.header.attributes_offset()?;
        let first = add(start, self.header.attributes_strings_length)?;
        let end = add(start, self.header.attributes_length)?;
        AttributeIterator::new(
            &mut self.heap,
            &self.attribute_strings,
            first,
            end,
            self.header.minor_version > header::FORMAT_MINOR_VERSION,
        )
        .read_all()
    }

    /// The table of contents: the package's file tree, as attributes.
    ///
    /// # Errors
    ///
    /// The TOC data is invalid.
    pub fn toc(&mut self) -> Result<Vec<Attribute>, Error> {
        let start = self.header.toc_offset()?;
        let first = add(start, self.header.toc_strings_length)?;
        let end = add(start, self.header.toc_length)?;
        AttributeIterator::new(
            &mut self.heap,
            &self.toc_strings,
            first,
            end,
            self.header.minor_version > header::FORMAT_MINOR_VERSION,
        )
        .read_all()
    }

    /// The table of contents as a tree of [`Entry`]s, with every entry name
    /// checked by [`validate_entry_name`].
    ///
    /// # Errors
    ///
    /// The TOC data is invalid, or an entry has an unsafe name or no name.
    pub fn toc_entries(&mut self) -> Result<Vec<Entry>, Error> {
        let toc = self.toc()?;
        toc.into_iter().map(Entry::from_attribute).collect()
    }

    /// The bytes of a raw attribute value, wherever they are stored: borrowed
    /// from `raw` when inline, read from the heap otherwise.
    ///
    /// # Errors
    ///
    /// The value lies outside the heap, or a chunk cannot be read.
    pub fn read_raw<'a>(&mut self, raw: &'a Raw) -> Result<Cow<'a, [u8]>, Error> {
        match raw {
            Raw::Inline(bytes) => Ok(Cow::Borrowed(bytes)),
            Raw::Heap(coordinates) => self.heap.read(*coordinates).map(Cow::Owned),
        }
    }
}

/// `a + b`, or an error if it overflows.
fn add(a: u64, b: u64) -> Result<u64, Error> {
    a.checked_add(b).ok_or(Error::header("offset overflow"))
}

/// Reads `count` NUL-terminated strings from `length` heap bytes at `offset`.
/// The table must end with an empty string (a lone NUL), as the C++ reader
/// requires, and hold exactly `count` strings.
fn read_string_table<R: Read + Seek>(
    heap: &mut HeapReader<R>,
    offset: u64,
    length: u64,
    count: u64,
) -> Result<Vec<Vec<u8>>, Error> {
    if length == 0 {
        return if count == 0 {
            Ok(Vec::new())
        } else {
            Err(Error::strings(
                "string table is empty but should hold strings",
            ))
        };
    }
    let data = heap.read(HeapCoordinates::new(offset, length))?;
    // Every string needs at least two bytes (a character and its NUL), so a
    // count larger than the data is invalid; this bounds the allocation.
    let count = usize::try_from(count).map_err(|_| Error::strings("string count"))?;
    if count > data.len() {
        return Err(Error::strings("more strings than the table can hold"));
    }

    let mut strings = Vec::with_capacity(count);
    let mut rest = data.as_slice();
    loop {
        let Some(end) = rest.iter().position(|&b| b == 0) else {
            return Err(Error::strings("string table is not terminated"));
        };
        if end == 0 {
            // The empty string ends the table, and the table's length: the
            // system refuses bytes after it (`ReaderImplBase.cpp`).
            if rest.len() != 1 {
                return Err(Error::strings("bytes after the string table's end"));
            }
            return if strings.len() == count {
                Ok(strings)
            } else {
                Err(Error::strings(
                    "string table holds the wrong number of strings",
                ))
            };
        }
        if strings.len() == count {
            return Err(Error::strings(
                "string table holds more strings than declared",
            ));
        }
        let (string, tail) = rest.split_at(end);
        strings.push(string.to_vec());
        rest = tail.get(1..).unwrap_or_default();
    }
}
