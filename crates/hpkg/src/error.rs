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
    /// offset points outside the data, or the structure is wrong.
    #[error("invalid package: {0}")]
    Invalid(&'static str),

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
