//! The heap: chunks that are each stored raw or compressed, read on demand and
//! kept once decompressed.

use std::io::{Read, Seek, SeekFrom};

use crate::{Compression, Error, Header};

/// A range of the uncompressed heap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HeapCoordinates {
    /// Offset in the uncompressed heap.
    pub offset: u64,
    /// Length in bytes.
    pub length: u64,
}

impl HeapCoordinates {
    /// A range of `length` bytes at `offset`.
    #[must_use]
    pub const fn new(offset: u64, length: u64) -> Self {
        Self { offset, length }
    }
}

#[derive(Debug)]
struct Chunk {
    /// Where the chunk's stored bytes start in the file.
    file_offset: u64,
    /// How many bytes the chunk takes in the file.
    stored_length: u64,
    /// How many bytes it has once decompressed.
    length: u64,
    /// The decompressed bytes, once read.
    data: Option<Vec<u8>>,
}

/// The chunk size of an uncompressed heap (the system's `kChunkSize`).
const UNCOMPRESSED_CHUNK_SIZE: u64 = 64 * 1024;

#[derive(Debug)]
pub(crate) struct HeapReader<R> {
    reader: R,
    compression: Compression,
    chunk_size: u64,
    size: u64,
    chunks: Vec<Chunk>,
}

impl<R: Read + Seek> HeapReader<R> {
    /// Lays out the heap's chunks.
    ///
    /// A compressed heap ends with a table of chunk sizes: the last
    /// `2 * (count - 1)` bytes of the stored heap hold, for every chunk but
    /// the last, its stored length minus one (big-endian `u16`); the last
    /// chunk's stored length is what remains. An uncompressed heap has no
    /// table (the system's writer omits it, `PackageFileHeapWriter.cpp`):
    /// its chunks are stored one after another, at their full size.
    pub(crate) fn new(mut reader: R, header: &Header) -> Result<Self, Error> {
        let size = header.heap_size_uncompressed;
        // Uncompressed data is contiguous, so chunk boundaries do not change
        // what is read; the system's reader always uses 64 KiB there,
        // whatever the header says, and so does this one. That also bounds
        // the chunk count by the file's size, with no table to check it.
        let chunk_size = if header.compression == Compression::None {
            UNCOMPRESSED_CHUNK_SIZE
        } else {
            header.chunk_size
        };
        let count = size.div_ceil(chunk_size);
        let count_usize = usize::try_from(count).map_err(|_| Error::heap("chunk count"))?;
        let stored_size = header.heap_size_compressed;
        let heap_start = u64::from(header.header_size);

        // Everything below is sized from the header's claims; check them
        // against the data that is really there first, so a few bytes of
        // header cannot demand gigabytes (found by fuzzing).
        let file_length = reader.seek(SeekFrom::End(0))?;
        let heap_end = heap_start
            .checked_add(stored_size)
            .ok_or(Error::heap("heap offset overflows"))?;
        if heap_end > file_length {
            return Err(Error::heap("heap is larger than the file"));
        }

        let mut chunks = Vec::new();
        if count > 0 && header.compression == Compression::None {
            if stored_size != size {
                return Err(Error::heap(
                    "an uncompressed heap is stored at a size other than its own",
                ));
            }
            // At most one per 64 KiB of the heap, which is in the file.
            chunks.reserve_exact(count_usize);
            let mut file_offset = heap_start;
            for index in 0..count {
                let length = chunk_length(index, count, chunk_size, size);
                chunks.push(Chunk {
                    file_offset,
                    stored_length: length,
                    length,
                    data: None,
                });
                file_offset += length;
            }
        } else if count > 0 {
            let table_length = 2 * (count - 1);
            let table_start = stored_size
                .checked_sub(table_length)
                .ok_or(Error::heap("chunk size table does not fit the heap"))?;
            // Only now is the count known to be backed by data in the file
            // (two bytes per chunk), so it may size an allocation.
            chunks.reserve_exact(count_usize);
            reader.seek(SeekFrom::Start(
                heap_start
                    .checked_add(table_start)
                    .ok_or(Error::heap("heap offset"))?,
            ))?;
            let mut table =
                vec![0u8; usize::try_from(table_length).map_err(|_| Error::heap("chunk table"))?];
            reader.read_exact(&mut table).map_err(truncated)?;

            let mut file_offset = heap_start;
            let mut total_stored = 0u64;
            let (pairs, _) = table.as_chunks::<2>();
            for (index, pair) in pairs.iter().enumerate() {
                let stored_length = u64::from(u16::from_be_bytes(*pair)) + 1;
                if stored_length > size {
                    return Err(Error::heap("chunk is larger than the heap"));
                }
                chunks.push(Chunk {
                    file_offset,
                    stored_length,
                    length: chunk_length(index as u64, count, chunk_size, size),
                    data: None,
                });
                file_offset += stored_length;
                total_stored += stored_length;
            }
            let last_stored = table_start
                .checked_sub(total_stored)
                .ok_or(Error::heap("chunk sizes exceed the heap"))?;
            if last_stored > size {
                return Err(Error::heap("last chunk is larger than the heap"));
            }
            chunks.push(Chunk {
                file_offset,
                stored_length: last_stored,
                length: chunk_length(count - 1, count, chunk_size, size),
                data: None,
            });
        }

        Ok(Self {
            reader,
            compression: header.compression,
            chunk_size,
            size,
            chunks,
        })
    }

    /// Reads `coordinates` from the uncompressed heap.
    pub(crate) fn read(&mut self, coordinates: HeapCoordinates) -> Result<Vec<u8>, Error> {
        let end = coordinates
            .offset
            .checked_add(coordinates.length)
            .filter(|&end| end <= self.size)
            .ok_or(Error::heap("range outside the heap"))?;
        let length =
            usize::try_from(coordinates.length).map_err(|_| Error::heap("range length"))?;
        // Grown as chunks are read: the length is the file's claim, and the
        // chunks may turn out not to hold that much.
        let mut out = Vec::with_capacity(length.min(1 << 20));
        let mut position = coordinates.offset;
        while position < end {
            let index =
                usize::try_from(position / self.chunk_size).map_err(|_| Error::heap("chunk"))?;
            let within =
                usize::try_from(position % self.chunk_size).map_err(|_| Error::heap("chunk"))?;
            let data = self.chunk(index)?;
            let available = data
                .get(within..)
                .ok_or(Error::heap("offset outside its chunk"))?;
            let wanted = usize::try_from(end - position)
                .unwrap_or(usize::MAX)
                .min(available.len());
            out.extend_from_slice(&available[..wanted]);
            position += wanted as u64;
            if wanted == 0 {
                return Err(Error::heap("empty heap chunk"));
            }
        }
        Ok(out)
    }

    /// One byte of the uncompressed heap.
    pub(crate) fn byte(&mut self, offset: u64) -> Result<u8, Error> {
        if offset >= self.size {
            return Err(Error::heap("read past the end of the heap"));
        }
        let index = usize::try_from(offset / self.chunk_size).map_err(|_| Error::heap("chunk"))?;
        let within = usize::try_from(offset % self.chunk_size).map_err(|_| Error::heap("chunk"))?;
        self.chunk(index)?
            .get(within)
            .copied()
            .ok_or(Error::heap("offset outside its chunk"))
    }

    /// The decompressed bytes of chunk `index`, read on first use.
    fn chunk(&mut self, index: usize) -> Result<&[u8], Error> {
        let compression = self.compression;
        let chunk = self
            .chunks
            .get_mut(index)
            .ok_or(Error::heap("chunk index"))?;
        if chunk.data.is_none() {
            let stored_length =
                usize::try_from(chunk.stored_length).map_err(|_| Error::heap("chunk length"))?;
            let length = usize::try_from(chunk.length).map_err(|_| Error::heap("chunk length"))?;
            self.reader.seek(SeekFrom::Start(chunk.file_offset))?;
            let mut stored = vec![0u8; stored_length];
            self.reader.read_exact(&mut stored).map_err(truncated)?;

            // A chunk is compressed when it is stored in fewer bytes than it
            // has; a chunk that compression would not shrink is stored raw.
            let data = if stored_length < length {
                decompress(compression, &stored, length, index)?
            } else if stored_length == length {
                stored
            } else {
                return Err(Error::heap("chunk is stored larger than it is"));
            };
            if data.len() != length {
                return Err(Error::Decompression {
                    chunk: index,
                    reason: format!("{} bytes instead of {length}", data.len()),
                });
            }
            chunk.data = Some(data);
        }
        Ok(chunk.data.as_deref().unwrap_or_default())
    }
}

/// The uncompressed length of chunk `index` of `count`.
fn chunk_length(index: u64, count: u64, chunk_size: u64, size: u64) -> u64 {
    if index + 1 < count {
        chunk_size
    } else {
        size - chunk_size * (count - 1)
    }
}

fn truncated(error: std::io::Error) -> Error {
    match error.kind() {
        std::io::ErrorKind::UnexpectedEof => Error::heap("heap is truncated"),
        _ => Error::Io(error),
    }
}

/// Decompresses one chunk, which must hold exactly `length` bytes.
fn decompress(
    compression: Compression,
    stored: &[u8],
    length: usize,
    index: usize,
) -> Result<Vec<u8>, Error> {
    let failed = |reason: String| Error::Decompression {
        chunk: index,
        reason,
    };
    match compression {
        Compression::None => Err(Error::heap("compressed chunk in an uncompressed heap")),
        Compression::Zlib => {
            miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(stored, length)
                .map_err(|e| failed(format!("{:?}", e.status)))
        }
        Compression::Zstd => {
            let mut decoder = ruzstd::decoding::StreamingDecoder::new(stored)
                .map_err(|e| failed(e.to_string()))?;
            let mut out = Vec::with_capacity(length);
            // One byte more than allowed, to notice a chunk that is too long.
            let limit = u64::try_from(length).unwrap_or(u64::MAX).saturating_add(1);
            (&mut decoder)
                .take(limit)
                .read_to_end(&mut out)
                .map_err(|e| failed(e.to_string()))?;
            Ok(out)
        }
    }
}
