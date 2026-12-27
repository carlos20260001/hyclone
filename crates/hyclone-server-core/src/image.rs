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
//! - `unregister_image` and `image_relocated` of an id the team does not
//!   have fail with `B_BAD_VALUE`, as `get_image_info` does (the C++ server
//!   indexes its table with the id unchecked).
//! - `get_image_info` and `get_next_image_info` take any size up to
//!   `image_info`'s and write only that many bytes, as the system's kernel
//!   does (`image.cpp:_user_get_image_info`); the C++ server refuses any
//!   size but the full one.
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

use haiku_abi::{B_OK, haiku_image_type_B_APP_IMAGE};
use hyclone_auth::{Plain, RemotePtr};
use hyclone_kernel::{Image, MAX_IMAGE_NAME, MAX_IMAGES, Status, TeamId, Workers, image_name};

use crate::{
    guest,
    ipc::{caller, int, size, write},
    server::Server,
};

/// How long an app-load notification waits to be collected, and how long
/// `wait_for_app_load` waits for one (`kDefaultNotificationTimeout`).
pub const APP_LOAD_TIMEOUT: Duration = Duration::from_secs(3);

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

/// Writes the first `length` bytes of `info` (all of it, or the part an
/// older, smaller `image_info` has) at `address`.
fn write_info(
    process: &guest::Process,
    address: i64,
    info: &ImageInfoAbi,
    length: usize,
) -> Result<(), Status> {
    let bytes = crate::sys::plain_bytes(info);
    process
        .write_bytes(size(address), &bytes[..length.min(bytes.len())])
        .map_err(|_| Status::BAD_ADDRESS)
}

/// `get_image_info`: one of the caller's images. Any size up to
/// `image_info`'s is taken, and only that many bytes are written
/// (`image.cpp:_user_get_image_info`: "size > sizeof(image_info)" is
/// `B_BAD_VALUE`, then `user_memcpy(userInfo, &info, size)`).
pub(crate) fn get_image_info(
    server: &Server,
    pid: i32,
    id: i32,
    address: i64,
    length: usize,
) -> Result<(), Status> {
    if length > size_of::<ImageInfoAbi>() {
        return Err(Status::BAD_VALUE);
    }
    let info = {
        let teams = server.teams();
        let image = teams
            .team(TeamId(pid))
            .and_then(|team| team.images.get(id))
            .ok_or(Status::BAD_VALUE)?;
        ImageInfoAbi::new(id, image)
    };
    write_info(&caller(server, pid)?, address, &info, length)
}

/// `get_next_image_info`: iterates a team's images by cookie. The cookie is
/// the next id to look at; it is written back as the id after the image
/// found, or -1 after the last. Team 0 is the caller. Sizes as in
/// [`get_image_info`] (`image.cpp:_user_get_next_image_info`).
pub(crate) fn get_next_image_info(
    server: &Server,
    pid: i32,
    (team, cookie, address, length): (i32, i64, i64, usize),
) -> Result<(), Status> {
    let team = if team == 0 { pid } else { team };
    // As the C++ server: an unknown team (a host process, perhaps) is
    // B_BAD_VALUE, checked before the size.
    if server.teams().team(TeamId(team)).is_none() {
        return Err(Status::BAD_VALUE);
    }
    if length > size_of::<ImageInfoAbi>() {
        return Err(Status::BAD_VALUE);
    }
    let process = caller(server, pid)?;
    let from: i32 = process
        .read(RemotePtr::new(size(cookie)))
        .map_err(|_| Status::BAD_ADDRESS)?;
    if from < 0 {
        return Err(Status::BAD_VALUE);
    }
    let (info, next) = {
        let teams = server.teams();
        let images = &teams.team(TeamId(team)).ok_or(Status::BAD_VALUE)?.images;
        let (id, image) = images
            .next_after(from.checked_sub(1).ok_or(Status::BAD_VALUE)?)
            .ok_or(Status::BAD_VALUE)?;
        let next = images.next_after(id).map_or(-1, |(next, _)| next);
        (ImageInfoAbi::new(id, image), next)
    };
    write_info(&process, address, &info, length)?;
    write(&process, cookie, &next)
}

/// `unregister_image`: forgets one of the caller's images.
pub(crate) fn unregister_image(server: &Server, pid: i32, id: i32) -> Result<(), Status> {
    server
        .teams()
        .team_mut(TeamId(pid))
        .and_then(|team| team.images.remove(id))
        .map(drop)
        .ok_or(Status::BAD_VALUE)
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
