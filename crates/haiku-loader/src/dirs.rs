//! Directory streams for the guest's descriptors (`loader_readdir.cpp`):
//! the host stream and the directory's own device and inode, for the
//! records' parent fields.

use std::{
    collections::HashMap,
    ffi::{c_int, c_void},
};

use hyclone_loader_core::abi;
use hyclone_proto::ServercallId;

use crate::{
    locks::SignalMutex,
    servercalls::{self, ptr_mut, size},
    sys::{dir, guest},
};

struct Open {
    stream: dir::Dir,
    dev: i32,
    ino: i64,
}

/// The open streams, by guest descriptor.
pub static DIRS: SignalMutex<Option<HashMap<c_int, OpenDir>>> = SignalMutex::new(None);

/// An open stream (opaque outside this module).
pub struct OpenDir(Open);

impl std::fmt::Debug for OpenDir {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OpenDir")
    }
}

/// `sizeof(haiku_stat)`, and where `st_dev` and `st_ino` are in it.
const STAT_SIZE: usize = size_of::<haiku_abi::haiku_stat>();

fn open(table: &mut HashMap<c_int, OpenDir>, fd: c_int) {
    let Some(stream) = dir::Dir::open(fd) else {
        return;
    };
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
    table.insert(fd, OpenDir(Open { stream, dev, ino }));
}

/// Hostcall `opendir`.
pub extern "C" fn opendir(fd: c_int) {
    let mut table = DIRS.lock();
    open(table.get_or_insert_with(HashMap::new), fd);
}

/// Hostcall `closedir`: whether `fd` had a stream (closing it closes the
/// descriptor, as the C++ table's `closedir` did).
pub extern "C" fn closedir(fd: c_int) -> bool {
    DIRS.lock().as_mut().and_then(|t| t.remove(&fd)).is_some()
}

/// Hostcall `dupdir`: `new_fd` became a copy of `old_fd`.
pub extern "C" fn dupdir(old_fd: c_int, new_fd: c_int) {
    let mut table = DIRS.lock();
    let table = table.get_or_insert_with(HashMap::new);
    if table.contains_key(&new_fd) {
        // Dropping the old stream closes new_fd: keep the number open.
        let copy = dir::dup(new_fd);
        table.remove(&new_fd);
        dir::dup2(copy, new_fd);
        crate::sys::sock::close(copy);
    }
    if table.contains_key(&old_fd) {
        open(table, new_fd);
    }
}

/// Hostcall `readdir`: up to `max` records into the guest's buffer, each
/// rewritten by the server (`transform_dirent`), which may drop one.
pub extern "C" fn readdir(fd: c_int, buffer: *mut c_void, buffer_size: usize, max: c_int) -> c_int {
    let mut table = DIRS.lock();
    let Some(OpenDir(open)) = table.as_mut().and_then(|t| t.get_mut(&fd)) else {
        return haiku_abi::HAIKU_POSIX_ENOTDIR;
    };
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
        guest::write_bytes(at, &bytes);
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
    if let Some(OpenDir(open)) = DIRS.lock().as_mut().and_then(|t| t.get_mut(&fd)) {
        open.stream.rewind();
    }
}
