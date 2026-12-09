use core::fmt;

use thiserror::Error;

/// Why a package could not be read.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum Error {
    /// Reading the file failed.
    #[error("cannot read the package: {0}")]
    Io(#[from] std::io::Error),

    /// The file does not start with the `hpkg` magic.
    #[error("not an hpkg file")]
    NotHpkg,

    /// The file's data is inconsistent: a value is out of range, a length or
    /// offset points outside the data, or the structure is wrong. `part`
    /// says where; `problem` is for people.
    #[error("invalid package: {part}: {problem}")]
    Invalid {
        /// The part of the package that is broken.
        part: Part,
        /// What is wrong, in words.
        problem: &'static str,
    },

    /// The package may be well formed, but goes beyond what this reader
    /// accepts ([`crate::limits`]).
    #[error("package refused: {0}")]
    LimitExceeded(Limit),

    /// A heap chunk could not be decompressed.
    #[error("invalid package: heap chunk {chunk} does not decompress: {reason}")]
    Decompression {
        /// The chunk's index.
        chunk: usize,
        /// What went wrong.
        reason: String,
    },

    /// A TOC entry's name could escape its directory or is not a name.
    #[error("unsafe entry name {0:?}")]
    UnsafeName(String),
}

/// Where in a package the data is broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Part {
    /// The fixed header at the start of the file.
    Header,
    /// The heap: its chunks, their table, compression, or a range in it.
    Heap,
    /// A section's string table.
    Strings,
    /// The encoded attributes of a section.
    Attributes,
    /// The table of contents as a file tree (entries, names, types).
    Toc,
}

impl fmt::Display for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Header => "header",
            Self::Heap => "heap",
            Self::Strings => "string table",
            Self::Attributes => "attributes",
            Self::Toc => "table of contents",
        })
    }
}

/// Which of the reader's limits a package goes beyond.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Limit {
    /// Attributes nested deeper than [`crate::limits::MAX_DEPTH`].
    Depth,
    /// A heap larger than [`crate::limits::MAX_HEAP_SIZE`].
    HeapSize,
}

impl fmt::Display for Limit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Depth => "attributes are nested too deeply",
            Self::HeapSize => "heap is too large",
        })
    }
}

impl Error {
    pub(crate) const fn header(problem: &'static str) -> Self {
        Self::Invalid {
            part: Part::Header,
            problem,
        }
    }
    pub(crate) const fn heap(problem: &'static str) -> Self {
        Self::Invalid {
            part: Part::Heap,
            problem,
        }
    }
    pub(crate) const fn strings(problem: &'static str) -> Self {
        Self::Invalid {
            part: Part::Strings,
            problem,
        }
    }
    pub(crate) const fn attributes(problem: &'static str) -> Self {
        Self::Invalid {
            part: Part::Attributes,
            problem,
        }
    }
    pub(crate) const fn toc(problem: &'static str) -> Self {
        Self::Invalid {
            part: Part::Toc,
            problem,
        }
    }
}
