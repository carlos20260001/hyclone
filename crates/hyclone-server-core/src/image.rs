//! Images and app-load notifications (R2c,
//! docs/goals/specs/R2c-images-teams.md): the servercalls of the C++
//! server's `image.cpp` and `server_apploadnotification.cpp`.
//!
//! A team's images live in its [`Team`](hyclone_kernel::Team) record, under
//! the teams lock, so they go with the team: when the team is removed, or
//! its image ends in `exec`, its images go too. Ids are the team's own, as
//! in the C++ server, so a forked child keeps its parent's (see
//! `team_calls::forked_locked`). The server records an image's path; it
//! never opens it.
//!
//! # Locks
//!
//! The teams lock only (images), and [`AppLoads`]' own mutex, a leaf taken
//! with no other lock held. Guest memory is read and written with no lock
//! held. `wait_for_app_load` waits on [`AppLoads`] with its worker slot given
//! back, for at most [`APP_LOAD_TIMEOUT`].
//!
//! # Where this differs from the C++ server
//!
//! Each is deliberate and listed in ARCHITECTURE.md §20:
//!
//! - Image ids start at 1 and are not reused until they wrap (the C++
//!   `IdMap` starts at 0 and reuses the lowest free id at once).
//! - A team holds at most [`MAX_IMAGES`] images; beyond that
//!   `register_image` fails with `B_NO_MEMORY`.
//! - `get_image_info` and `unregister_image` of an id the team does not
//!   have fail with `B_ENTRY_NOT_FOUND`, as the kernel's do
//!   (`image.cpp:_get_image_info`, `unregister_image`); `image_relocated`
//!   of one fails with `B_BAD_VALUE` (the kernel's returns nothing). The
//!   C++ server indexes its table with the id unchecked.
//! - `get_next_image_info` walks as the kernel does
//!   (`image.cpp:_get_next_image_info`): the cookie is an index, the walk
//!   ends with `B_ENTRY_NOT_FOUND` and an unknown team is `B_BAD_TEAM_ID`.
//!   The info calls accept a size up to `image_info`'s and write that many
//!   bytes (`_user_get_image_info`).
//! - `get_image_info` looks the id up in the caller's team only. The
//!   kernel's `image.cpp:_get_image_info` looks it up in the global
//!   `sImageTable` with no team check, so a team can read another team's
//!   image. Here ids are per team (a forked child keeps its parent's), and
//!   another team's id is `B_ENTRY_NOT_FOUND`: more restrictive. Matching
//!   the kernel would need global image ids, a design decision.
//! - On a failed `get_image_info` or `get_next_image_info` the server
//!   writes zeros where the kernel copies an uninitialised buffer
//!   (`_user_get_image_info`), so nothing leaks.
//! - `notify_loading_app` passes the failure it is given on to the waiter
//!   (the C++ server always reports `B_OK`, so a parent waiting for a child
//!   that failed to load was told it loaded).
//! - A notification no one collects expires after [`APP_LOAD_TIMEOUT`]
//!   without a thread polling for a waiter, as the C++ server's does.

use std::{
    collections::HashMap,
    mem::offset_of,
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use haiku_abi::{B_ENTRY_NOT_FOUND, B_OK, haiku_image_type_B_APP_IMAGE};
use hyclone_auth::{Plain, RemotePtr};
use hyclone_kernel::{
    IdTable, Image, MAX_IMAGE_NAME, MAX_IMAGES, Status, TeamId, Workers, image_name,
};

use crate::{
    guest::{self, Process},
    ipc::{caller, int, size, write},
    server::Server,
};

/// How long an app-load notification waits to be collected, and how long
/// `wait_for_app_load` waits for one (`kDefaultNotificationTimeout`).
pub const APP_LOAD_TIMEOUT: Duration = Duration::from_secs(3);

/// `B_ENTRY_NOT_FOUND`: no such image (`image.cpp:_get_image_info`,
/// `_get_next_image_info`, `unregister_image`).
const ENTRY_NOT_FOUND: Status = Status::from_code(B_ENTRY_NOT_FOUND);

/// `haiku_image_info` as read from and written into a guest, its padding
/// made a field and its pointers integers.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ImageInfoAbi {
    id: i32,
    kind: u32,
    sequence: i32,
    init_order: i32,
    init_routine: u64,
    term_routine: u64,
    device: i32,
    padding: u32,
    node: i64,
    name: [u8; 1024],
    text: u64,
    data: u64,
    text_size: i32,
    data_size: i32,
    api_version: i32,
    abi: i32,
}

const _: () = {
    use haiku_abi::haiku_image_info as C;
    assert!(size_of::<ImageInfoAbi>() == size_of::<C>());
    assert!(offset_of!(ImageInfoAbi, id) == offset_of!(C, id));
    assert!(offset_of!(ImageInfoAbi, kind) == offset_of!(C, type_));
    assert!(offset_of!(ImageInfoAbi, sequence) == offset_of!(C, sequence));
    assert!(offset_of!(ImageInfoAbi, init_order) == offset_of!(C, init_order));
    assert!(offset_of!(ImageInfoAbi, init_routine) == offset_of!(C, init_routine));
    assert!(offset_of!(ImageInfoAbi, term_routine) == offset_of!(C, term_routine));
    assert!(offset_of!(ImageInfoAbi, device) == offset_of!(C, device));
    assert!(offset_of!(ImageInfoAbi, node) == offset_of!(C, node));
    assert!(offset_of!(ImageInfoAbi, name) == offset_of!(C, name));
    assert!(offset_of!(ImageInfoAbi, text) == offset_of!(C, text));
    assert!(offset_of!(ImageInfoAbi, data) == offset_of!(C, data));
    assert!(offset_of!(ImageInfoAbi, text_size) == offset_of!(C, text_size));
    assert!(offset_of!(ImageInfoAbi, data_size) == offset_of!(C, data_size));
    assert!(offset_of!(ImageInfoAbi, api_version) == offset_of!(C, api_version));
    assert!(offset_of!(ImageInfoAbi, abi) == offset_of!(C, abi));
};

// SAFETY: integers and a byte array, with the one padding gap (after
// `device`) made an explicit field; the asserts above pin the C layout. No
// padding bytes, every bit pattern valid.
unsafe impl Plain for ImageInfoAbi {}

/// `haiku_extended_image_info` as read from a guest.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ExtendedImageInfoAbi {
    basic: ImageInfoAbi,
    text_delta: i64,
    symbol_table: u64,
    symbol_hash: u64,
    string_table: u64,
}

const _: () = {
    use haiku_abi::haiku_extended_image_info as C;
    assert!(size_of::<ExtendedImageInfoAbi>() == size_of::<C>());
    assert!(offset_of!(ExtendedImageInfoAbi, basic) == offset_of!(C, basic_info));
    assert!(offset_of!(ExtendedImageInfoAbi, text_delta) == offset_of!(C, text_delta));
    assert!(offset_of!(ExtendedImageInfoAbi, symbol_table) == offset_of!(C, symbol_table));
    assert!(offset_of!(ExtendedImageInfoAbi, symbol_hash) == offset_of!(C, symbol_hash));
    assert!(offset_of!(ExtendedImageInfoAbi, string_table) == offset_of!(C, string_table));
};

// SAFETY: a Plain structure and integers, 8-byte aligned with no gaps (the
// asserts above pin the C layout): no padding, every bit pattern valid.
unsafe impl Plain for ExtendedImageInfoAbi {}

impl ExtendedImageInfoAbi {
    /// The image this describes; the name is cut at its first NUL.
    fn image(&self) -> Image {
        let b = &self.basic;
        Image {
            kind: b.kind,
            sequence: b.sequence,
            init_order: b.init_order,
            init_routine: b.init_routine,
            term_routine: b.term_routine,
            device: b.device,
            node: b.node,
            name: image_name(&b.name),
            text: b.text,
            data: b.data,
            text_size: b.text_size,
            data_size: b.data_size,
            api_version: b.api_version,
            abi: b.abi,
            text_delta: self.text_delta,
            symbol_table: self.symbol_table,
            symbol_hash: self.symbol_hash,
            string_table: self.string_table,
        }
    }
}

impl ImageInfoAbi {
    /// What a failed `get_image_info` writes: zeros, where the kernel
    /// copies an unset buffer (`image.cpp:_user_get_image_info`).
    fn empty() -> Self {
        Self::new(0, &Image::default())
    }

    /// The structure's bytes, field by field in the C layout (the padding
    /// field included), so a prefix of them can be written.
    fn to_bytes(self) -> Vec<u8> {
        let mut out = Vec::with_capacity(size_of::<Self>());
        out.extend_from_slice(&self.id.to_ne_bytes());
        out.extend_from_slice(&self.kind.to_ne_bytes());
        out.extend_from_slice(&self.sequence.to_ne_bytes());
        out.extend_from_slice(&self.init_order.to_ne_bytes());
        out.extend_from_slice(&self.init_routine.to_ne_bytes());
        out.extend_from_slice(&self.term_routine.to_ne_bytes());
        out.extend_from_slice(&self.device.to_ne_bytes());
        out.extend_from_slice(&self.padding.to_ne_bytes());
        out.extend_from_slice(&self.node.to_ne_bytes());
        out.extend_from_slice(&self.name);
        out.extend_from_slice(&self.text.to_ne_bytes());
        out.extend_from_slice(&self.data.to_ne_bytes());
        out.extend_from_slice(&self.text_size.to_ne_bytes());
        out.extend_from_slice(&self.data_size.to_ne_bytes());
        out.extend_from_slice(&self.api_version.to_ne_bytes());
        out.extend_from_slice(&self.abi.to_ne_bytes());
        out
    }

    /// What `get_image_info` reports for image `id`.
    fn new(id: i32, image: &Image) -> Self {
        let mut name = [0u8; 1024];
        // At most MAX_IMAGE_NAME (1023) bytes: the last stays NUL.
        let length = image.name.len().min(MAX_IMAGE_NAME);
        name[..length].copy_from_slice(&image.name[..length]);
        Self {
            id,
            kind: image.kind,
            sequence: image.sequence,
            init_order: image.init_order,
            init_routine: image.init_routine,
            term_routine: image.term_routine,
            device: image.device,
            padding: 0,
            node: image.node,
            name,
            text: image.text,
            data: image.data,
            text_size: image.text_size,
            data_size: image.data_size,
            api_version: image.api_version,
            abi: image.abi,
        }
    }
}

/// App-load notifications (`AppLoadNotificationService`): a team that has
/// loaded (or failed to) posts its status; a parent that spawned it with
/// `B_WAIT_TILL_LOADED` collects it. Only that parent: the C++ server lets
/// any team take a notice, so a third team could make the parent's spawn
/// time out (antipattern pass 29).
#[derive(Debug, Default)]
pub(crate) struct AppLoads {
    /// Status, expiry and the poster's parent (the only team that may
    /// collect it), by the posting team's id. One per team, and each
    /// expires after [`APP_LOAD_TIMEOUT`], so the table is bounded by the
    /// teams that posted in that time.
    pending: Mutex<HashMap<i32, Notice>>,
    posted: Condvar,
}

/// One posted load status.
#[derive(Debug, Clone, Copy)]
struct Notice {
    status: i32,
    expires: Instant,
    /// The poster's parent when it posted.
    parent: Option<i32>,
}

impl AppLoads {
    fn lock(&self) -> MutexGuard<'_, HashMap<i32, Notice>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Posts team `pid`'s load status, for its parent `parent` to collect.
    pub(crate) fn notify(&self, pid: i32, parent: Option<i32>, status: i32) {
        let now = Instant::now();
        let mut pending = self.lock();
        pending.retain(|_, notice| notice.expires > now);
        let expires = now.checked_add(APP_LOAD_TIMEOUT).unwrap_or(now);
        pending.insert(
            pid,
            Notice {
                status,
                expires,
                parent,
            },
        );
        self.posted.notify_all();
    }

    /// Waits up to `timeout` ([`APP_LOAD_TIMEOUT`] in the server) for team
    /// `pid`'s load status, with the worker slot given back, and takes it.
    /// Only the poster's parent (or the poster itself) sees the notice; to
    /// any other `caller` it never comes.
    ///
    /// # Errors
    ///
    /// `ESRCH` when none comes in time.
    pub(crate) fn wait(
        &self,
        pid: i32,
        caller: i32,
        timeout: Duration,
        workers: &Workers,
    ) -> Result<i32, Status> {
        let deadline = Instant::now().checked_add(timeout);
        let mut pending = self.lock();
        loop {
            let now = Instant::now();
            if let Some(&notice) = pending.get(&pid)
                && (notice.parent == Some(caller) || pid == caller)
            {
                pending.remove(&pid);
                if notice.expires > now {
                    return Ok(notice.status);
                }
            }
            let left = deadline.map_or(Duration::ZERO, |d| d.saturating_duration_since(now));
            if left.is_zero() {
                return Err(Status::NO_SUCH_PROCESS);
            }
            let posted = &self.posted;
            workers.blocking(move || drop(posted.wait_timeout(pending, left)));
            pending = self.lock();
        }
    }
}

/// `register_image`: records the image the caller describes and returns its
/// id.
pub(crate) fn register_image(
    server: &Server,
    pid: i32,
    address: i64,
    length: usize,
) -> Result<i64, Status> {
    if length != size_of::<ExtendedImageInfoAbi>() {
        return Err(Status::BAD_VALUE);
    }
    let info: ExtendedImageInfoAbi = caller(server, pid)?
        .read(RemotePtr::new(size(address)))
        .map_err(|_| Status::BAD_ADDRESS)?;
    let image = info.image();
    let mut teams = server.teams();
    let team = teams.team_mut(TeamId(pid)).ok_or(Status::BAD_TEAM_ID)?;
    if team.images.len() >= MAX_IMAGES {
        return Err(Status::NO_MEMORY);
    }
    let id = team.images.add(image).ok_or(Status::NO_MEMORY)?;
    Ok(i64::from(id))
}

/// `get_image_info`: one of the caller's images. As the kernel
/// (`image.cpp:_user_get_image_info`): a size above `image_info` is
/// `B_BAD_VALUE` and a shorter one is accepted, its first `length` bytes
/// written and no more. The info is written even when the id is unknown
/// (zeros here, where the kernel copies an unset buffer), so a bad address
/// is `B_BAD_ADDRESS` before `B_ENTRY_NOT_FOUND`.
pub(crate) fn get_image_info(
    server: &Server,
    pid: i32,
    id: i32,
    address: i64,
    length: usize,
) -> Result<(), Status> {
    // image.cpp:_user_get_image_info: only a size above image_info fails.
    if length > size_of::<ImageInfoAbi>() {
        return Err(Status::BAD_VALUE);
    }
    // image.cpp:_get_image_info: an unknown id is B_ENTRY_NOT_FOUND.
    let found = {
        let teams = server.teams();
        teams
            .team(TeamId(pid))
            .and_then(|team| team.images.get(id))
            .map(|image| ImageInfoAbi::new(id, image))
            .ok_or(ENTRY_NOT_FOUND)
    };
    let info = found.unwrap_or_else(|_| ImageInfoAbi::empty());
    write_prefix(&caller(server, pid)?, address, &info, length)?;
    found.map(drop)
}

/// `get_next_image_info`: iterates a team's images by cookie, as the
/// kernel does (`image.cpp:_get_next_image_info`): the cookie is the index
/// of the next image in registration order, moved on by one for each image
/// found and left as it was at the end (`B_ENTRY_NOT_FOUND`). Team 0 is the
/// caller (`B_CURRENT_TEAM`). As `image.cpp:_user_get_next_image_info`, the
/// info (its first `length` bytes) and the cookie are written back whatever
/// the walk found.
pub(crate) fn get_next_image_info(
    server: &Server,
    pid: i32,
    (team, cookie, address, length): (i32, i64, i64, usize),
) -> Result<(), Status> {
    // image.cpp:_user_get_next_image_info: only a size above image_info
    // fails, before anything else.
    if length > size_of::<ImageInfoAbi>() {
        return Err(Status::BAD_VALUE);
    }
    let process = caller(server, pid)?;
    let mut index: i32 = process
        .read(RemotePtr::new(size(cookie)))
        .map_err(|_| Status::BAD_ADDRESS)?;
    let team = if team == 0 { pid } else { team };
    let found = {
        let teams = server.teams();
        // image.cpp:_get_next_image_info: Team::Get fails, B_BAD_TEAM_ID.
        teams
            .team(TeamId(team))
            .ok_or(Status::BAD_TEAM_ID)
            .and_then(|team| next_image(&team.images, &mut index))
    };
    let info = found.unwrap_or_else(|_| ImageInfoAbi::empty());
    write_prefix(&process, address, &info, length)?;
    write(&process, cookie, &index)?;
    found.map(drop)
}

/// The image at index `*index` of `images`, in registration order, with
/// `*index` moved on by one (`image.cpp:_get_next_image_info`). No image
/// there (a negative index, or one past the last) is `B_ENTRY_NOT_FOUND`,
/// and `*index` is left as it was. The index is checked against the count
/// first, so the walk is bounded by the team's images whatever the guest
/// passes.
fn next_image(images: &IdTable<Image>, index: &mut i32) -> Result<ImageInfoAbi, Status> {
    let (id, image) = usize::try_from(*index)
        .ok()
        .filter(|&at| at < images.len())
        .and_then(|at| images.iter().nth(at))
        .ok_or(ENTRY_NOT_FOUND)?;
    // (*cookie)++: below the image count, so it cannot wrap.
    *index = index.checked_add(1).ok_or(ENTRY_NOT_FOUND)?;
    Ok(ImageInfoAbi::new(id, image))
}

/// Writes the first `length` bytes of `info` (at most the whole of it) at
/// the guest `address`, and nothing past them, as the kernel's
/// `user_memcpy(userInfo, &info, size)` does.
fn write_prefix(
    process: &Process,
    address: i64,
    info: &ImageInfoAbi,
    length: usize,
) -> Result<(), Status> {
    let bytes = info.to_bytes();
    let prefix = bytes.get(..length).ok_or(Status::BAD_VALUE)?;
    process
        .write_bytes(size(address), prefix)
        .map_err(|_| Status::BAD_ADDRESS)
}

/// `unregister_image`: forgets one of the caller's images; an id the team
/// does not have is `B_ENTRY_NOT_FOUND` (`image.cpp:unregister_image`).
pub(crate) fn unregister_image(server: &Server, pid: i32, id: i32) -> Result<(), Status> {
    server
        .teams()
        .team_mut(TeamId(pid))
        .and_then(|team| team.images.remove(id))
        .map(drop)
        .ok_or(ENTRY_NOT_FOUND)
}

/// `image_relocated`: when the caller's application image is relocated, the
/// application has loaded; a parent waiting for that is told.
pub(crate) fn image_relocated(server: &Server, pid: i32, id: i32) -> Result<(), Status> {
    let kind = server
        .teams()
        .team(TeamId(pid))
        .and_then(|team| team.images.get(id))
        .map(|image| image.kind)
        .ok_or(Status::BAD_VALUE)?;
    if kind == haiku_image_type_B_APP_IMAGE {
        server
            .app_loads
            .notify(pid, guest::parent_of(server, pid), B_OK);
    }
    Ok(())
}

/// `notify_loading_app`: the caller failed to load (monika sends this only
/// with an error); its parent is told. A status that is not an error is
/// reported as `B_OK`.
pub(crate) fn notify_loading_app(server: &Server, pid: i32, status: i64) {
    let status = int(status);
    server
        .app_loads
        .notify(pid, guest::parent_of(server, pid), status.min(B_OK));
}

/// `wait_for_app_load`: waits for team `team` to load, and returns its
/// status (`B_OK` or the failure), or `ESRCH` after [`APP_LOAD_TIMEOUT`].
pub(crate) fn wait_for_app_load(server: &Server, pid: i32, team: i32) -> Result<i64, Status> {
    server
        .app_loads
        .wait(
            team,
            pid,
            guest::limit_duration(server, APP_LOAD_TIMEOUT),
            &server.workers,
        )
        .map(i64::from)
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, thread, time::Duration};

    use hyclone_kernel::Workers;

    use super::{APP_LOAD_TIMEOUT, AppLoads, ExtendedImageInfoAbi, ImageInfoAbi};

    #[test]
    fn an_image_round_trips_through_the_abi() {
        let mut basic = ImageInfoAbi::new(0, &hyclone_kernel::Image::default());
        basic.kind = 2;
        basic.name[..4].copy_from_slice(b"/lib");
        basic.node = 42;
        let raw = ExtendedImageInfoAbi {
            basic,
            text_delta: -16,
            symbol_table: 0,
            symbol_hash: 0,
            string_table: 0,
        };
        let image = raw.image();
        assert_eq!(image.name, b"/lib");
        assert_eq!((image.kind, image.node, image.text_delta), (2, 42, -16));
        let back = ImageInfoAbi::new(7, &image);
        assert_eq!(back.id, 7);
        assert_eq!(&back.name[..5], b"/lib\0");
    }

    #[test]
    fn the_bytes_follow_the_c_layout() {
        use std::mem::offset_of;
        let mut info = ImageInfoAbi::new(9, &hyclone_kernel::Image::default());
        info.node = 0x0102_0304_0506_0708;
        info.name[..3].copy_from_slice(b"lib");
        info.abi = 7;
        let bytes = info.to_bytes();
        assert_eq!(bytes.len(), size_of::<ImageInfoAbi>());
        assert_eq!(bytes[..4], 9i32.to_ne_bytes());
        let node = offset_of!(ImageInfoAbi, node);
        assert_eq!(bytes[node..node + 8], info.node.to_ne_bytes());
        let name = offset_of!(ImageInfoAbi, name);
        assert_eq!(&bytes[name..name + 4], b"lib\0");
        let abi = offset_of!(ImageInfoAbi, abi);
        assert_eq!(bytes[abi..abi + 4], 7i32.to_ne_bytes());
    }

    #[test]
    fn a_notification_is_collected_once() {
        let loads = Arc::new(AppLoads::default());
        let workers = Workers::new(1);
        loads.notify(5, Some(1), -3);
        assert_eq!(
            workers.run(|| loads.wait(5, 1, APP_LOAD_TIMEOUT, &workers)),
            Ok(-3)
        );
        // A waiter that comes first is woken by the notification.
        let waiter = {
            let (loads, workers) = (Arc::clone(&loads), workers.clone());
            thread::spawn(move || workers.run(|| loads.wait(6, 1, APP_LOAD_TIMEOUT, &workers)))
        };
        thread::sleep(Duration::from_millis(30));
        loads.notify(6, Some(1), 0);
        assert_eq!(waiter.join().unwrap(), Ok(0));
    }

    #[test]
    fn only_the_parent_takes_a_notification() {
        let loads = Arc::new(AppLoads::default());
        let workers = Workers::new(2);
        // A third team waits first: it must not take the parent's notice.
        {
            let (loads, workers) = (Arc::clone(&loads), workers.clone());
            thread::spawn(move || workers.run(|| loads.wait(7, 99, APP_LOAD_TIMEOUT, &workers)));
        }
        thread::sleep(Duration::from_millis(30));
        loads.notify(7, Some(1), -5);
        thread::sleep(Duration::from_millis(30));
        assert_eq!(
            workers.run(|| loads.wait(7, 1, APP_LOAD_TIMEOUT, &workers)),
            Ok(-5)
        );
    }
}
