//! Directory streams for the guest's descriptors (`loader_readdir.cpp`):
//! the host stream and the directory's own device and inode, for the
//! records' parent fields.
//!
//! No servercall and no guest memory access happens under the table's
//! lock: a stream is taken out of the table for a `readdir` (its slot marked
//! busy) and put back after.

use std::{
    collections::HashMap,
    ffi::{c_int, c_void},
};

use hyclone_loader_core::abi;
use hyclone_proto::ServercallId;

use crate::{
    locks::SignalMutex,
    servercalls::{self, ptr_mut, size},
    sys::{dir, guest, signals},
};

/// A stream and its directory's device and inode.
#[derive(Debug)]
pub struct OpenDir {
    stream: dir::Dir,
    dev: i32,
    ino: i64,
}

/// A table slot: a stream, or one taken out by a `readdir` in progress.
#[derive(Debug)]
pub enum Slot {
    /// The stream is here.
    Open(OpenDir),
    /// A `readdir` has it.
    Busy,
}

/// The open streams, by guest descriptor.
pub static DIRS: SignalMutex<Option<HashMap<c_int, Slot>>> = SignalMutex::new(None);

/// `sizeof(haiku_stat)`.
const STAT_SIZE: usize = size_of::<haiku_abi::haiku_stat>();

/// A stream over guest descriptor `fd`, or `None` if it is not a directory.
fn open(fd: c_int) -> Option<OpenDir> {
    let stream = dir::Dir::open(dir::duplicate(fd)?)?;
    let mut st = vec![0u8; STAT_SIZE];
    let _ = servercalls::call(
        ServercallId::ReadStat,
        &[
            fd.into(),
            0,
            0,
            0,
            ptr_mut(st.as_mut_ptr()),
            size(STAT_SIZE),
        ],
    );
    let dev = st
        .get(0..4)
        .and_then(|b| b.try_into().ok())
        .map_or(0, i32::from_ne_bytes);
    let ino = st
        .get(8..16)
        .and_then(|b| b.try_into().ok())
        .map_or(0, i64::from_ne_bytes);
    Some(OpenDir { stream, dev, ino })
}

fn insert(fd: c_int, open: OpenDir) {
    let old = DIRS
        .lock()
        .get_or_insert_with(HashMap::new)
        .insert(fd, Slot::Open(open));
    drop(old);
}

/// Hostcall `opendir`.
pub extern "C" fn opendir(fd: c_int) {
    let _b = signals::Blocked::new();
    if let Some(open) = open(fd) {
        insert(fd, open);
    }
}

/// Hostcall `closedir`: whether `fd` had a stream; then the guest's
/// descriptor is closed too, as monika expects (it closes it itself only
/// when this answers false).
pub extern "C" fn closedir(fd: c_int) -> bool {
    let _b = signals::Blocked::new();
    let removed = DIRS.lock().as_mut().and_then(|t| t.remove(&fd));
    let had = removed.is_some();
    drop(removed);
    if had {
        dir::close_guest(fd, servercalls::protected_floor());
    }
    had
}

/// Hostcall `dupdir`: `new_fd` became a copy of `old_fd` (monika duplicated
/// the descriptor already).
pub extern "C" fn dupdir(old_fd: c_int, new_fd: c_int) {
    let _b = signals::Blocked::new();
    let (replaced, had_old) = {
        let mut table = DIRS.lock();
        let table = table.get_or_insert_with(HashMap::new);
        (table.remove(&new_fd), table.contains_key(&old_fd))
    };
    drop(replaced);
    if had_old && let Some(open) = open(new_fd) {
        insert(new_fd, open);
    }
}

/// Hostcall `readdir`: up to `max` records into the guest's buffer, each
/// rewritten by the server (`transform_dirent`), which may drop one.
pub extern "C" fn readdir(fd: c_int, buffer: *mut c_void, buffer_size: usize, max: c_int) -> c_int {
    let _b = signals::Blocked::new();
    let taken = {
        let mut table = DIRS.lock();
        match table.as_mut().and_then(|t| t.get_mut(&fd)) {
            Some(slot @ Slot::Open(_)) => match std::mem::replace(slot, Slot::Busy) {
                Slot::Open(open) => Ok(open),
                Slot::Busy => Err(haiku_abi::B_BUSY),
            },
            Some(Slot::Busy) => Err(haiku_abi::B_BUSY),
            None => Err(haiku_abi::HAIKU_POSIX_ENOTDIR),
        }
    };
    let mut open = match taken {
        Ok(open) => open,
        Err(status) => return status,
    };
    let result = read_into(&mut open, fd, buffer, buffer_size, max);
    // Back in its slot, unless the descriptor was closed meanwhile.
    let mut table = DIRS.lock();
    if let Some(slot @ Slot::Busy) = table.as_mut().and_then(|t| t.get_mut(&fd)) {
        *slot = Slot::Open(open);
    }
    result
}

fn read_into(
    open: &mut OpenDir,
    fd: c_int,
    buffer: *mut c_void,
    buffer_size: usize,
    max: c_int,
) -> c_int {
    let mut written = 0usize;
    let mut count: c_int = 0;
    while count < max {
        let Some(entry) = open.stream.read() else {
            break;
        };
        let record = abi::dirent_size(&entry.name);
        if record > buffer_size.saturating_sub(written) {
            open.stream.seek(entry.before);
            break;
        }
        let mut bytes = abi::dirent(open.dev, open.ino, &entry.name);
        bytes.resize(record, 0);
        let at = buffer.wrapping_byte_add(written);
        if !guest::write_bytes(at, &bytes) {
            return haiku_abi::B_BAD_ADDRESS;
        }
        let size = servercalls::call(
            ServercallId::TransformDirent,
            &[
                fd.into(),
                servercalls::ptr_mut(at),
                servercalls::size(record),
            ],
        );
        let Ok(size) = usize::try_from(size) else {
            // Hidden by the server.
            continue;
        };
        written = written.saturating_add(size);
        count = count.saturating_add(1);
    }
    count
}

/// Hostcall `rewinddir`.
pub extern "C" fn rewinddir(fd: c_int) {
    if let Some(Slot::Open(open)) = DIRS.lock().as_mut().and_then(|t| t.get_mut(&fd)) {
        open.stream.rewind();
    }
}
