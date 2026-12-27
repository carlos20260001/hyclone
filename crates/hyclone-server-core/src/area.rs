//! Areas and shared memory (R2b, docs/goals/specs/R2b-areas.md): the
//! servercalls of the C++ server's `area.cpp`, over the records of
//! `hyclone_kernel::Areas`, and the shared files of `server_memory.cpp`.
//!
//! A guest maps its memory itself and registers the range; the server only
//! keeps the records. An area other teams may clone is *shared*: the server
//! creates a file named after the area in `<runtime dir>/shm/`
//! (`O_CREAT|O_EXCL|O_NOFOLLOW`, never truncating anything there) and
//! writes its path into the guest, which maps it over its memory; a clone
//! asks for the path (`get_shared_area_path`) and maps the same file. A
//! guest that maps one of its own files shares the area with the
//! descriptor instead: the server takes a copy of it through the process's
//! pidfd (`pidfd_getfd`) and holds it, as the C++ server holds the one it
//! reopens through `/proc/<pid>/fd`. No descriptor is ever passed to a
//! client.
//!
//! # Locks
//!
//! `Server::areas` is the third registry. The order is **teams → areas →
//! pins**; the areas lock is never held together with the objects lock
//! (ports and semaphores), nor across guest memory I/O, a file being
//! created, copied or removed, or a wait. Calls that create an area hold
//! the teams lock around its registration, so a team being removed cannot
//! miss it ([`Server::remove_team_locked`] takes a team's areas under the
//! teams lock).
//!
//! An area the server copies into from another process
//! (`write_debugger_area`) is *pinned* for the copy ([`Pins`]), which runs
//! with no lock held. While it is pinned, `unregister_area`, `resize_area`
//! and an `unmap_memory` over it wait for the copy to end, with no lock
//! held and the worker slot given back: the guest unmaps an area's memory
//! only after one of these calls returns, so the copy writes only into the
//! area the check found. These are the only area calls that wait.
//!
//! # Ownership
//!
//! Each area records its team. When the team goes, its areas go, and each
//! backing file whose last area that was is removed (a name) or closed (a
//! held descriptor) once the locks are released ([`Released`]).
//!
//! # Where this differs from the C++ server
//!
//! Each is deliberate and listed in ARCHITECTURE.md §19, besides those of
//! `hyclone_kernel::Areas`:
//!
//! - `share_area` only shares the caller's own areas. The C++ server
//!   shares any team's, so a team could point another team's area at a
//!   fresh, empty file, which its clones would then map.
//! - `get_shared_area_path` gives another team's area only if it is
//!   cloneable (`B_CLONEABLE_AREA`), else `B_NOT_ALLOWED` whether it is
//!   shared or not, as the system's `vm_clone_area` refuses it. The
//!   caller's own areas need not be cloneable: the guest library shares
//!   one that is not shared yet (`B_BAD_VALUE` here) before cloning it.
//! - A guest's descriptor is copied with `pidfd_getfd`, not reopened
//!   through `/proc/<pid>/fd`: no `open` of a device or FIFO in the server,
//!   and no window for a reused PID. Whether it could be reopened writable,
//!   which decides as in the C++ server, is asked with `faccessat`.
//! - A forked child's copy of a shared file is made without filling its
//!   holes, so a large sparse area costs no memory to copy, and is created
//!   with `O_EXCL` (the C++ server truncates whatever has that name).
//! - `transfer_area` (R2d) gives the caller the area the target cloned
//!   and its address, after checking that the area the target names is
//!   one of the target's team. The C++ server returns the target's answer
//!   before ever writing the address (its success test is `status !=
//!   B_OK` on an area id), and would look up any team's area.

use std::{
    fs::File,
    mem::offset_of,
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::{
            ffi::OsStrExt,
            fs::{FileExt, MetadataExt},
        },
    },
    path::Path,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
};

use haiku_abi::{
    B_32_BIT_FULL_LOCK, B_BUFFER_OVERFLOW, B_ENTRY_NOT_FOUND, B_FULL_LOCK, B_LAZY_LOCK,
    B_NAME_TOO_LONG, B_NO_LOCK, B_NO_MEMORY,
};
use hyclone_auth::{Plain, RemotePtr};
use hyclone_kernel::{
    AREA_NAME_LENGTH, AreaInfo, Areas, B_KERNEL_READ_AREA, B_KERNEL_WRITE_AREA, B_USER_AREA_FLAGS,
    B_USER_PROTECTION, Backing, FileKey, ForkCopy, PAGE_ACCESS, PAGE_SIZE, Status, TeamId,
    ThreadId,
};
use hyclone_proto::ServercallId;

use crate::{
    guest::Process,
    ipc::{caller, int, size, uint, write},
    server::Server,
    sys::{self, OpenAt, Unlink},
};

/// `B_NO_MEMORY`.
const NO_MEMORY: Status = Status::from_code(B_NO_MEMORY);
/// `B_ENTRY_NOT_FOUND`.
const ENTRY_NOT_FOUND: Status = Status::from_code(B_ENTRY_NOT_FOUND);

/// The registry of areas, with the descriptors held for guests' files.
pub(crate) type AreaTable = Areas<OwnedFd>;

/// The shared-memory directory: open, and its path as guests open it.
#[derive(Debug)]
pub(crate) struct SharedMemory {
    dir: OwnedFd,
    path: Vec<u8>,
}

impl SharedMemory {
    /// The directory `dir`, which guests reach at `path`.
    pub(crate) fn new(dir: OwnedFd, path: &Path) -> Self {
        Self {
            dir,
            path: path.as_os_str().as_bytes().to_vec(),
        }
    }

    /// The path of the file `name` in it.
    fn path_of(&self, name: &[u8]) -> Vec<u8> {
        let mut path = self.path.clone();
        path.push(b'/');
        path.extend_from_slice(name);
        path
    }

    fn remove(&self, name: &[u8]) {
        let _ = sys::unlink_at(self.dir.as_fd(), name, Unlink::File);
    }
}

/// Backing files no area uses any more. Dropping it removes each name from
/// the shared-memory directory and closes each held descriptor; callers
/// drop it after releasing their locks (removing a large file frees its
/// pages, which takes time).
#[derive(Debug)]
pub(crate) struct Released {
    shm: Option<Arc<SharedMemory>>,
    files: hyclone_kernel::Released<OwnedFd>,
}

impl Released {
    /// Removes and closes the files now (dropping does it too).
    pub(crate) fn release(&mut self) {
        for file in self.files.drain(..) {
            match (file, &self.shm) {
                (Backing::Name(name), Some(shm)) => shm.remove(&name),
                // A descriptor closes as it drops.
                (Backing::Name(_) | Backing::Handle(_), _) => {}
            }
        }
    }
}

impl Released {
    /// Takes `other`'s files into this one.
    pub(crate) fn absorb(&mut self, mut other: Released) {
        self.files.append(&mut other.files);
    }
}

impl Drop for Released {
    fn drop(&mut self) {
        self.release();
    }
}

/// The areas cross-process copies write into now, each with its team and
/// range (see the module's documentation): a copy pins its area while it
/// holds the areas lock and unpins it when the copy ends; the calls that
/// would take an area's memory away look at the pins under the areas lock
/// and wait while theirs is pinned. Its lock is a leaf, taken after the
/// areas lock or alone.
#[derive(Debug, Default)]
pub(crate) struct Pins {
    pinned: Mutex<Vec<Pinned>>,
    unpinned: Condvar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pinned {
    area: i32,
    team: i32,
    start: usize,
    end: usize,
}

/// What a call would take from `team`'s memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Taken {
    /// Area `id` (`unregister_area`, `resize_area`).
    Area(i32),
    /// The range `[start, end)` (`unmap_memory`).
    Range(usize, usize),
}

impl Pinned {
    fn blocks(&self, team: i32, taken: Taken) -> bool {
        self.team == team
            && match taken {
                Taken::Area(id) => self.area == id,
                Taken::Range(start, end) => start < self.end && self.start < end,
            }
    }
}

/// A pinned area, unpinned on drop.
#[derive(Debug)]
pub(crate) struct Pin<'a> {
    pins: &'a Pins,
    pinned: Pinned,
}

impl Drop for Pin<'_> {
    fn drop(&mut self) {
        let mut pinned = self.pins.lock();
        if let Some(at) = pinned.iter().position(|p| *p == self.pinned) {
            pinned.swap_remove(at);
        }
        drop(pinned);
        self.pins.unpinned.notify_all();
    }
}

impl Pins {
    fn lock(&self) -> MutexGuard<'_, Vec<Pinned>> {
        self.pinned.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Pins `team`'s area `area`, `length` bytes at `address`, while its
    /// record is checked under the areas lock (`_areas`, held).
    pub(crate) fn pin(
        &self,
        _areas: &AreaTable,
        (team, area): (i32, i32),
        address: usize,
        length: usize,
    ) -> Pin<'_> {
        let pinned = Pinned {
            area,
            team,
            start: address,
            end: address.saturating_add(length),
        };
        self.lock().push(pinned);
        Pin { pins: self, pinned }
    }

    fn blocks(pinned: &[Pinned], team: i32, taken: Taken) -> bool {
        pinned.iter().any(|p| p.blocks(team, taken))
    }
}

/// Runs `change` on the areas once no copy writes into what it takes from
/// `team` ([`Pins`]): under the areas lock, after the pins were checked
/// under it too; otherwise waits for an unpin with no lock held and the
/// worker slot given back, and checks again.
fn when_unpinned<R>(
    server: &Server,
    team: i32,
    taken: Taken,
    change: impl FnOnce(&mut AreaTable) -> R,
) -> R {
    loop {
        let mut areas = server.areas();
        let pinned = server.area_pins.lock();
        if !Pins::blocks(&pinned, team, taken) {
            drop(pinned);
            return change(&mut areas);
        }
        drop(areas);
        server.workers.blocking(|| {
            drop(
                server
                    .area_pins
                    .unpinned
                    .wait_while(pinned, |p| Pins::blocks(p, team, taken))
                    .unwrap_or_else(PoisonError::into_inner),
            );
        });
    }
}

impl Server {
    pub(crate) fn areas(&self) -> MutexGuard<'_, AreaTable> {
        self.areas.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What the kernel records handed back, to be removed or closed when
    /// dropped.
    pub(crate) fn released(&self, files: hyclone_kernel::Released<OwnedFd>) -> Released {
        Released {
            shm: self.shm.clone(),
            files,
        }
    }
}

/// The team the server's own areas belong to (the messaging areas): the
/// kernel's, 0, as the C++ server registers them. No guest is team 0, so
/// no guest can unregister, resize, share or transfer them; any team may
/// read their information and clone them (they are `B_CLONEABLE_AREA`).
pub(crate) const KERNEL_TEAM: i32 = 0;

/// Registers a cloneable area of `size` bytes named `name` for the kernel
/// team, as the C++ `MessagingArea::Create` does with `RegisterArea` and
/// `CreateSharedFile`, and returns its id and the open file, for the
/// server to map. The memory is a sealed memfd whose size cannot change,
/// reached from the shared-memory directory through a link to the
/// server's descriptor: **the caller must keep the file open for as long
/// as the area exists.** Nothing is left behind on failure.
///
/// # Errors
///
/// `B_NO_MEMORY`: no shared-memory directory, no area id, or the file
/// cannot be made.
pub(crate) fn create_kernel_area(
    server: &Server,
    name: &[u8],
    size: usize,
) -> Result<(i32, File), Status> {
    let shm = server.shm.as_ref().ok_or(NO_MEMORY)?;
    let mut area_name = [0u8; AREA_NAME_LENGTH];
    let length = name.len().min(AREA_NAME_LENGTH - 1);
    area_name[..length].copy_from_slice(&name[..length]);
    let info = AreaInfo {
        name: area_name,
        size,
        lock: B_FULL_LOCK.cast_unsigned(),
        // As the kernel creates the messaging area
        // (messaging/MessagingService.cpp:MessagingArea::Create): the
        // kernel's read and write access, so a team may clone it writable
        // (vm/vm.cpp:vm_clone_area refuses a writable clone of an area
        // without write access).
        protection: B_KERNEL_READ_AREA
            | B_KERNEL_WRITE_AREA
            | haiku_abi::B_CLONEABLE_AREA.cast_unsigned(),
        team: KERNEL_TEAM,
        ram_size: 0,
        copy_count: 0,
        in_count: 0,
        out_count: 0,
        address: 0,
    };
    let id = server
        .areas()
        .register(KERNEL_TEAM, info, haiku_abi::REGION_NO_PRIVATE_MAP)?;
    let file_name = id.to_string().into_bytes();
    // The memory is a sealed memfd, so no guest can shrink it under the
    // server's mapping (a guest of the user can open anything in `shm/`;
    // `ftruncate` of a plain file there made the server's next access
    // fault). Its name in `shm/` is a link to the server's descriptor,
    // `/proc/<server>/fd/<n>`, so guests open it by the same path as
    // before; the caller keeps the returned file open while the area
    // exists, or the link leads nowhere.
    let made = || -> Result<(FileKey, File), Status> {
        let length = u64::try_from(size).map_err(|_| NO_MEMORY)?;
        let file = sys::sealed_memory_file(b"kernel-area", length).map_err(|_| NO_MEMORY)?;
        let key = identity(&file).map_err(|_| NO_MEMORY)?;
        let target = format!("/proc/{}/fd/{}", std::process::id(), file.as_raw_fd());
        sys::symlink_at(target.as_bytes(), shm.dir.as_fd(), &file_name).map_err(|_| NO_MEMORY)?;
        Ok((key, file))
    };
    let (key, file) = match made() {
        Ok(made) => made,
        Err(status) => {
            delete_kernel_areas(server, &[id]);
            return Err(status);
        }
    };
    let shared = server
        .areas()
        .share(KERNEL_TEAM, id, key, Backing::Name(file_name), true, 0);
    match shared {
        Ok(files) => drop(server.released(files)),
        Err((status, backing)) => {
            drop(server.released(vec![backing]));
            delete_kernel_areas(server, &[id]);
            return Err(status);
        }
    }
    Ok((id, file))
}

/// Unregisters the kernel team's areas `ids` and removes their files once
/// the lock is released.
pub(crate) fn delete_kernel_areas(server: &Server, ids: &[i32]) {
    let released = take_kernel_areas(server, ids);
    drop(released);
}

/// Takes the kernel team's areas `ids` out of the registry and returns
/// their files, for the caller to drop once its locks are released.
pub(crate) fn take_kernel_areas(server: &Server, ids: &[i32]) -> Released {
    let mut files = Vec::new();
    {
        let mut areas = server.areas();
        for &id in ids {
            if let Ok(released) = areas.unregister(KERNEL_TEAM, id) {
                files.extend(released);
            }
        }
    }
    server.released(files)
}

/// `haiku_area_info` as read from and written into a guest, its padding
/// made fields.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AreaInfoAbi {
    area: i32,
    name: [u8; AREA_NAME_LENGTH],
    padding0: u32,
    size: usize,
    lock: u32,
    protection: u32,
    team: i32,
    ram_size: u32,
    copy_count: u32,
    in_count: u32,
    out_count: u32,
    padding1: u32,
    address: usize,
}

const _: () = {
    use haiku_abi::haiku_area_info as C;
    assert!(size_of::<AreaInfoAbi>() == size_of::<C>());
    assert!(offset_of!(AreaInfoAbi, area) == offset_of!(C, area));
    assert!(offset_of!(AreaInfoAbi, name) == offset_of!(C, name));
    assert!(offset_of!(AreaInfoAbi, size) == offset_of!(C, size));
    assert!(offset_of!(AreaInfoAbi, lock) == offset_of!(C, lock));
    assert!(offset_of!(AreaInfoAbi, protection) == offset_of!(C, protection));
    assert!(offset_of!(AreaInfoAbi, team) == offset_of!(C, team));
    assert!(offset_of!(AreaInfoAbi, ram_size) == offset_of!(C, ram_size));
    assert!(offset_of!(AreaInfoAbi, copy_count) == offset_of!(C, copy_count));
    assert!(offset_of!(AreaInfoAbi, in_count) == offset_of!(C, in_count));
    assert!(offset_of!(AreaInfoAbi, out_count) == offset_of!(C, out_count));
    assert!(offset_of!(AreaInfoAbi, address) == offset_of!(C, address));
};

// SAFETY: integers and a byte array, with the two padding gaps of the C
// layout made explicit fields (the asserts above pin it): no padding, every
// bit pattern valid.
unsafe impl Plain for AreaInfoAbi {}

impl AreaInfoAbi {
    fn new(id: i32, info: &AreaInfo) -> Self {
        Self {
            area: id,
            name: info.name,
            padding0: 0,
            size: info.size,
            lock: info.lock,
            protection: info.protection,
            team: info.team,
            ram_size: info.ram_size,
            copy_count: info.copy_count,
            in_count: info.in_count,
            out_count: info.out_count,
            padding1: 0,
            address: info.address,
        }
    }

    fn info(&self) -> AreaInfo {
        AreaInfo {
            name: self.name,
            size: self.size,
            lock: self.lock,
            protection: self.protection,
            team: self.team,
            ram_size: self.ram_size,
            copy_count: self.copy_count,
            in_count: self.in_count,
            out_count: self.out_count,
            address: self.address,
        }
    }
}

/// Runs one area call, or `None` if `call` is not one.
pub(crate) fn dispatch(
    server: &Server,
    pid: i32,
    call: ServercallId,
    args: [i64; 6],
) -> Option<Result<i64, Status>> {
    let [a1, a2, a3, a4, a5, _] = args;
    let done = |r: Result<(), Status>| r.map(|()| 0);
    Some(match call {
        ServercallId::RegisterArea => register_area(server, pid, a1, uint(a2)),
        ServercallId::ShareArea => done(share_area(
            server,
            pid,
            int(a1),
            a2,
            size(a3),
            (a4, size(a5)),
        )),
        ServercallId::GetSharedAreaPath => {
            done(get_shared_area_path(server, pid, int(a1), (a2, size(a3))))
        }
        ServercallId::TransferArea => {
            transfer_area(server, pid, (int(a1), int(a4)), (a2, uint(a3)), int(a5))
        }
        ServercallId::GetAreaInfo => done(get_area_info(server, pid, int(a1), a2)),
        ServercallId::GetNextAreaInfo => {
            done(get_next_area_info(server, pid, int(a1), a2, (a3, a4)))
        }
        ServercallId::UnregisterArea => done(unregister_area(server, pid, int(a1))),
        ServercallId::SetAreaProtection => {
            done(set_area_protection(server, pid, int(a1), uint(a2)))
        }
        ServercallId::ResizeArea => {
            done(when_unpinned(server, pid, Taken::Area(int(a1)), |areas| {
                areas.resize(pid, int(a1), size(a2))
            }))
        }
        ServercallId::AreaFor => Ok(i64::from(server.areas().area_for(pid, size(a1)))),
        ServercallId::UnmapMemory => done(unmap_memory(server, pid, size(a1), size(a2))),
        ServercallId::SetMemoryProtection => done(set_memory_protection(
            server,
            pid,
            size(a1),
            size(a2),
            uint(a3),
        )),
        ServercallId::SetMemoryLock => {
            done(set_memory_lock(server, pid, size(a1), size(a2), int(a3)))
        }
        _ => return None,
    })
}

/// `register_area`: records the range the guest describes at `address`,
/// with `mapping`, for the caller's team.
fn register_area(server: &Server, pid: i32, address: i64, mapping: u32) -> Result<i64, Status> {
    let raw: AreaInfoAbi = caller(server, pid)?
        .read(RemotePtr::new(size(address)))
        .map_err(|_| Status::BAD_ADDRESS)?;
    // Under the teams lock (teams → areas), so a team being removed either
    // is gone already or takes this area with it.
    let teams = server.teams();
    if teams.team(TeamId(pid)).is_none() {
        return Err(Status::BAD_VALUE);
    }
    let id = server.areas().register(pid, raw.info(), mapping)?;
    drop(teams);
    Ok(i64::from(id))
}

fn unregister_area(server: &Server, pid: i32, id: i32) -> Result<(), Status> {
    let files = when_unpinned(server, pid, Taken::Area(id), |areas| {
        areas.unregister(pid, id)
    })?;
    drop(server.released(files));
    Ok(())
}

fn unmap_memory(server: &Server, pid: i32, address: usize, length: usize) -> Result<(), Status> {
    let end = address.saturating_add(length);
    let files = when_unpinned(server, pid, Taken::Range(address, end), |areas| {
        areas.unmap_range(pid, address, length)
    })?;
    drop(server.released(files));
    Ok(())
}

/// `set_area_protection` (`vm/vm.cpp:_user_set_area_protection`): bits
/// other than the user's access and `B_CLONEABLE_AREA` are `B_BAD_VALUE`;
/// then `vm_set_area_protection` (`Areas::set_protection`).
fn set_area_protection(server: &Server, pid: i32, id: i32, protection: u32) -> Result<(), Status> {
    if protection & !(B_USER_PROTECTION | haiku_abi::B_CLONEABLE_AREA.cast_unsigned()) != 0 {
        return Err(Status::BAD_VALUE);
    }
    server.areas().set_protection(pid, id, protection)
}

/// `set_memory_protection` (`vm/vm.cpp:_user_set_memory_protection`):
/// the length is rounded up to whole pages (`PAGE_ALIGN`, which makes a
/// length within a page of the largest one 0); an address not on a page
/// boundary is `B_BAD_VALUE`; a range whose end does not fit in an address
/// or that is not in user space is `ENOMEM` (`is_user_address_range`;
/// `ENOMEM` is `B_NO_MEMORY`); bits other than read, write and execute are
/// `B_BAD_VALUE`. Then the records ([`Areas::protect_range`]): a page in no
/// area is `B_NO_MEMORY` before anything changes. The guest applies the
/// protection to its pages after this call succeeds, and only then.
///
/// User space is the host's ([`is_user_address`]), not the system's
/// `USER_BASE..=USER_TOP`: a guest's addresses are host addresses.
fn set_memory_protection(
    server: &Server,
    pid: i32,
    address: usize,
    length: usize,
    protection: u32,
) -> Result<(), Status> {
    let length = length.checked_next_multiple_of(PAGE_SIZE).unwrap_or(0);
    if !address.is_multiple_of(PAGE_SIZE) {
        return Err(Status::BAD_VALUE);
    }
    if !is_user_address_range(address, length) {
        return Err(NO_MEMORY);
    }
    if protection & !PAGE_ACCESS != 0 {
        return Err(Status::BAD_VALUE);
    }
    server
        .areas()
        .protect_range(pid, address, length, protection)
}

/// The lowest address Linux maps for a process when
/// `/proc/sys/vm/mmap_min_addr` cannot be read: its usual default.
const DEFAULT_MMAP_MIN_ADDR: usize = 0x1_0000;

/// One past the highest user-space address of an x86_64 host process
/// (Linux's `TASK_SIZE` with 4-level paging, `TASK_SIZE_MAX`).
const TASK_SIZE: usize = 0x7fff_ffff_f000;

/// The lowest address a guest can have mapped: the host's
/// `vm.mmap_min_addr`, read once, never below 1.
fn mmap_min_addr() -> usize {
    static MIN: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *MIN.get_or_init(|| {
        std::fs::read_to_string("/proc/sys/vm/mmap_min_addr")
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or(DEFAULT_MMAP_MIN_ADDR)
            .max(1)
    })
}

/// Whether `address` can be a user address of a guest (the kernel's
/// `IS_USER_ADDRESS`, kernel.h), with the host's layout: at or above
/// `vm.mmap_min_addr` and below `TASK_SIZE`. The same bounds as the guest
/// pointer checks of the port calls.
fn is_user_address(address: usize) -> bool {
    mmap_min_addr() <= address && address < TASK_SIZE
}

/// `is_user_address_range` (kernel.h): the range does not wrap, and its
/// first and last bytes are user addresses (for an empty range, the byte
/// before it, as the kernel computes `address + size - 1`).
fn is_user_address_range(address: usize, length: usize) -> bool {
    address
        .checked_add(length)
        .is_some_and(|end| is_user_address(address) && is_user_address(end.wrapping_sub(1)))
}

fn set_memory_lock(
    server: &Server,
    pid: i32,
    address: usize,
    length: usize,
    lock: i32,
) -> Result<(), Status> {
    if ![B_NO_LOCK, B_LAZY_LOCK, B_FULL_LOCK, B_32_BIT_FULL_LOCK].contains(&lock) {
        return Err(Status::BAD_VALUE);
    }
    server
        .areas()
        .lock_range(pid, address, length, lock.cast_unsigned());
    Ok(())
}

/// A file's identity.
fn identity(file: &File) -> std::io::Result<FileKey> {
    let metadata = file.metadata()?;
    Ok(FileKey {
        dev: metadata.dev(),
        ino: metadata.ino(),
    })
}

/// `share_area`: backs the caller's area `id` with a new file the server
/// creates (`handle` -1, the path written to `path`), or with the caller's
/// descriptor `handle` (one NUL written to `path`).
fn share_area(
    server: &Server,
    pid: i32,
    id: i32,
    handle: i64,
    offset: usize,
    path: (i64, usize),
) -> Result<(), Status> {
    if handle == -1 {
        share_new_file(server, pid, id, offset, path)
    } else {
        share_descriptor(server, pid, id, int(handle), offset, path)
    }
}

fn share_new_file(
    server: &Server,
    pid: i32,
    id: i32,
    offset: usize,
    (address, capacity): (i64, usize),
) -> Result<(), Status> {
    let shm = server.shm.as_ref().ok_or(NO_MEMORY)?;
    let area_size = server
        .areas()
        .get_own(pid, id)
        .ok_or(Status::BAD_VALUE)?
        .info
        .size;
    let name = id.to_string().into_bytes();
    // No lock is held from here until the area is looked up again.
    let file = File::from(
        sys::open_file_at(shm.dir.as_fd(), &name, OpenAt::CreateNew).map_err(|_| NO_MEMORY)?,
    );
    let created = || -> Result<FileKey, Status> {
        file.set_len(u64::try_from(area_size).map_err(|_| NO_MEMORY)?)
            .map_err(|_| NO_MEMORY)?;
        let key = identity(&file).map_err(|_| NO_MEMORY)?;
        let mut full = shm.path_of(&name);
        if full.len() > capacity {
            return Err(Status::from_code(B_NAME_TOO_LONG));
        }
        // With room, a NUL ends it, so the guest can tell it from what was
        // in its buffer before (as the C++ server writes it).
        full.push(0);
        full.truncate(capacity);
        caller(server, pid)?
            .write_bytes(size(address), &full)
            .map_err(|_| Status::BAD_ADDRESS)?;
        Ok(key)
    };
    let key = match created() {
        Ok(key) => key,
        Err(status) => {
            shm.remove(&name);
            return Err(status);
        }
    };
    drop(file);
    let shared = server
        .areas()
        .share(pid, id, key, Backing::Name(name), true, offset);
    match shared {
        Ok(files) => {
            drop(server.released(files));
            Ok(())
        }
        // The area went meanwhile: the file is removed again.
        Err((status, backing)) => {
            drop(server.released(vec![backing]));
            Err(status)
        }
    }
}

fn share_descriptor(
    server: &Server,
    pid: i32,
    id: i32,
    handle: i32,
    offset: usize,
    (address, capacity): (i64, usize),
) -> Result<(), Status> {
    let writable_area = server
        .areas()
        .get_own(pid, id)
        .ok_or(Status::BAD_VALUE)?
        .info
        .is_writable();
    let process = caller(server, pid).map_err(|_| ENTRY_NOT_FOUND)?;
    let fd = process.duplicate_fd(handle).map_err(|_| ENTRY_NOT_FOUND)?;
    // As the C++ server: writable if it could be reopened so; a writable
    // area needs that, any other at least reading.
    let writable = if sys::may_open(fd.as_fd(), true) {
        true
    } else if writable_area || !sys::may_open(fd.as_fd(), false) {
        return Err(ENTRY_NOT_FOUND);
    } else {
        false
    };
    let file = File::from(fd);
    // Only a regular file backs an area. pidfd_getfd copies any descriptor
    // (a socket, a pipe, a pidfd); the C++ server's reopen through /proc
    // refuses a socket but takes a pipe (differential harness). Held, the
    // guest's own server socket would keep its connection from ever seeing
    // the guest go (antipattern pass 29).
    if !file.metadata().is_ok_and(|m| m.file_type().is_file()) {
        return Err(ENTRY_NOT_FOUND);
    }
    let key = identity(&file).map_err(|_| ENTRY_NOT_FOUND)?;
    let shared = server.areas().share(
        pid,
        id,
        key,
        Backing::Handle(OwnedFd::from(file)),
        writable,
        offset,
    );
    match shared {
        Ok(files) => drop(server.released(files)),
        // A descriptor: it just closes.
        Err((status, backing)) => {
            drop(backing);
            return Err(status);
        }
    }
    if capacity >= 1 {
        write(&process, address, &0u8)?;
    }
    Ok(())
}

/// `get_shared_area_path`: the path of the file the server created for
/// area `id`, NUL included.
fn get_shared_area_path(
    server: &Server,
    pid: i32,
    id: i32,
    (address, capacity): (i64, usize),
) -> Result<(), Status> {
    let shm = server.shm.as_ref().ok_or(ENTRY_NOT_FOUND)?;
    let mut path = {
        let areas = server.areas();
        let area = areas.get(id).ok_or(Status::BAD_VALUE)?;
        // Another team's area that is not cloneable is refused before
        // anything else, shared or not (vm/vm.cpp:vm_clone_area); one of the
        // caller's own that is not shared yet is `B_BAD_VALUE`, and the
        // guest shares it first.
        if area.info.team != pid && !area.info.is_cloneable() {
            return Err(Status::NOT_ALLOWED);
        }
        shm.path_of(areas.shared_name(id)?)
    };
    path.push(0);
    if path.len() > capacity {
        return Err(Status::from_code(B_BUFFER_OVERFLOW));
    }
    caller(server, pid)?
        .write_bytes(size(address), &path)
        .map_err(|_| Status::BAD_ADDRESS)
}

/// The arguments of a transfer request, as the loader reads them
/// (`TransferAreaRequestArgs` in `requests.h`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TransferAreaRequest {
    /// `REQUEST_ID_transfer_area`.
    id: u32,
    /// The shared area to clone.
    transferred: i32,
    /// The area whose name and protection the clone takes.
    base: i32,
    /// Where to put the clone.
    address_spec: u32,
    /// The address the caller asked for.
    address: u64,
}

/// `REQUEST_ID_transfer_area`.
const REQUEST_ID_TRANSFER_AREA: u32 = 0;

const _: () = {
    assert!(size_of::<TransferAreaRequest>() == 24);
    assert!(offset_of!(TransferAreaRequest, address) == 16);
};

impl TransferAreaRequest {
    /// The request's bytes, in the order the loader reads them.
    fn to_bytes(self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(size_of::<Self>());
        bytes.extend_from_slice(&self.id.to_ne_bytes());
        bytes.extend_from_slice(&self.transferred.to_ne_bytes());
        bytes.extend_from_slice(&self.base.to_ne_bytes());
        bytes.extend_from_slice(&self.address_spec.to_ne_bytes());
        bytes.extend_from_slice(&self.address.to_ne_bytes());
        bytes
    }
}

/// `transfer_area`: asks thread `target` (a team id names its main thread)
/// to clone the caller's shared area `id`, named and protected as `base`,
/// at the address in the caller's `*address` (with `address_spec`). On
/// success the caller's `*address` gets the clone's address, and the reply
/// is its id; the target's error otherwise.
fn transfer_area(
    server: &Server,
    pid: i32,
    (id, base): (i32, i32),
    (address, address_spec): (i64, u32),
    target: i32,
) -> Result<i64, Status> {
    {
        let areas = server.areas();
        let area = areas.get_own(pid, id).ok_or(Status::BAD_VALUE)?;
        areas.get_own(pid, base).ok_or(Status::BAD_VALUE)?;
        if area.share.is_none() {
            return Err(Status::BAD_VALUE);
        }
    }
    let process = caller(server, pid)?;
    let wanted: u64 = process
        .read(RemotePtr::new(size(address)))
        .map_err(|_| Status::BAD_ADDRESS)?;
    let target_team = server
        .teams()
        .thread(ThreadId(target))
        .map(|thread| thread.team())
        .ok_or(Status::BAD_VALUE)?;
    let request = TransferAreaRequest {
        id: REQUEST_ID_TRANSFER_AREA,
        transferred: id,
        base,
        address_spec,
        address: wanted,
    };
    let answer = crate::requests::send(server, target, request.to_bytes())?;
    // The answer is the target's word: an area id, or an error status.
    let clone = i32::try_from(answer).map_err(|_| Status::BAD_VALUE)?;
    if clone < 0 {
        return Err(Status::new(clone).unwrap_or(Status::BAD_VALUE));
    }
    let at = {
        let areas = server.areas();
        let area = areas
            .get_own(target_team.0, clone)
            .ok_or(Status::BAD_VALUE)?;
        u64::try_from(area.info.address).map_err(|_| Status::BAD_VALUE)?
    };
    process
        .write(RemotePtr::new(size(address)), &at)
        .map_err(|_| Status::BAD_ADDRESS)?;
    Ok(i64::from(clone))
}

/// An area's description as the caller sees it (`vm/vm.cpp:
/// _user_get_area_info`, `_user_get_next_area_info`): whole for a caller
/// running as root, its protection cut to `B_USER_AREA_FLAGS` (no kernel
/// access bits, no `B_SHARED_AREA`) otherwise. Guests normally run as
/// root, so they see the bits `fix_protection` added.
///
/// The kernel also refuses a caller that is not root another team's area
/// whose team runs as another user (`B_NOT_ALLOWED`); here monika itself
/// asks for the areas it clones, so that check is not made.
fn as_seen_by(server: &Server, pid: i32, mut info: AreaInfoAbi) -> Result<AreaInfoAbi, Status> {
    let euid = server
        .teams()
        .team(TeamId(pid))
        .map(|team| team.ids.euid)
        .ok_or(Status::BAD_VALUE)?;
    if euid != 0 {
        info.protection &= B_USER_AREA_FLAGS;
    }
    Ok(info)
}

fn get_area_info(server: &Server, pid: i32, id: i32, address: i64) -> Result<(), Status> {
    let info = {
        let areas = server.areas();
        let area = areas.get(id).ok_or(Status::BAD_VALUE)?;
        AreaInfoAbi::new(id, &area.info)
    };
    let info = as_seen_by(server, pid, info)?;
    write(&caller(server, pid)?, address, &info)
}

/// `B_CURRENT_TEAM`.
const CURRENT_TEAM: i32 = 0;

/// `get_next_area_info` (`vm/vm.cpp:_user_get_next_area_info` and
/// `_get_next_area_info`): reads the cookie (`B_BAD_ADDRESS`); a cookie of
/// -1 is `B_ENTRY_NOT_FOUND`; `team` (0: the caller's) must exist
/// (`B_BAD_TEAM_ID`); its area with the lowest address at or above the
/// cookie is described, or `B_ENTRY_NOT_FOUND` with the cookie left as it
/// was (the kernel returns before copying it back). Otherwise the cookie
/// gets the area's base + 1, the description is written, and `extended`,
/// unless null, gets the area's mapping (a HyClone addition the loader
/// uses after `fork`).
fn get_next_area_info(
    server: &Server,
    pid: i32,
    team: i32,
    cookie: i64,
    (address, extended): (i64, i64),
) -> Result<(), Status> {
    let process: Process = caller(server, pid)?;
    // The cookie is an ssize_t holding an address.
    let from: u64 = process
        .read(RemotePtr::new(size(cookie)))
        .map_err(|_| Status::BAD_ADDRESS)?;
    if from == u64::MAX {
        return Err(ENTRY_NOT_FOUND);
    }
    let team = if team == CURRENT_TEAM { pid } else { team };
    if server.teams().team(TeamId(team)).is_none() {
        return Err(Status::BAD_TEAM_ID);
    }
    let from = usize::try_from(from).map_err(|_| ENTRY_NOT_FOUND)?;
    let (info, mapping) = {
        let areas = server.areas();
        let (id, area) = areas.next_from(team, from).ok_or(ENTRY_NOT_FOUND)?;
        (AreaInfoAbi::new(id, &area.info), area.mapping)
    };
    let info = as_seen_by(server, pid, info)?;
    // The base + 1. Only a record at the very last address has none; -1
    // then ends the walk at the next call.
    let next = info
        .address
        .checked_add(1)
        .and_then(|next| u64::try_from(next).ok())
        .unwrap_or(u64::MAX);
    write(&process, cookie, &next)?;
    write(&process, address, &info)?;
    if extended != 0 {
        write(&process, extended, &mapping)?;
    }
    Ok(())
}

/// Gives a forked `child` copies of `parent`'s areas, under the teams lock
/// (teams → areas), as `fork` registers the child. Returns the files to
/// copy for it, which [`finish_fork`] does once the lock is released.
pub(crate) fn fork_locked(server: &Server, parent: i32, child: i32) -> Vec<ForkCopy> {
    server.areas().fork(parent, child)
}

/// Copies each file a forked child's area gets, with no lock held, and
/// records it. A copy that fails leaves the area unshared, as in the C++
/// server; one whose area went meanwhile is removed.
pub(crate) fn finish_fork(server: &Server, child: i32, copies: Vec<ForkCopy>) {
    let Some(shm) = server.shm.as_ref() else {
        return;
    };
    for copy in copies {
        let name = copy.area.to_string().into_bytes();
        let Ok(key) = copy_file(shm, &copy.source, &name) else {
            continue;
        };
        let attached = server
            .areas()
            .attach_copy(child, copy.area, key, name.clone(), copy.offset);
        match attached {
            Ok(files) => drop(server.released(files)),
            Err(_) => shm.remove(&name),
        }
    }
}

/// Copies `source` to the new file `target` in the shared-memory
/// directory, holes left as holes; removes `target` on failure.
fn copy_file(shm: &SharedMemory, source: &[u8], target: &[u8]) -> std::io::Result<FileKey> {
    let from = File::from(sys::open_file_at(shm.dir.as_fd(), source, OpenAt::Read)?);
    let to = File::from(sys::open_file_at(
        shm.dir.as_fd(),
        target,
        OpenAt::CreateNew,
    )?);
    let copied = copy_data(&from, &to).and_then(|()| identity(&to));
    if copied.is_err() {
        shm.remove(target);
    }
    copied
}

/// Copies the data of `from` into `to` at the same offsets, skipping holes,
/// and gives `to` the same length.
fn copy_data(from: &File, to: &File) -> std::io::Result<()> {
    const CHUNK: usize = 64 * 1024;
    let length = from.metadata()?.len();
    let mut buffer = vec![0u8; CHUNK];
    let mut position = 0;
    while let Some((start, end)) = sys::next_data(from.as_fd(), position)? {
        let mut at = start;
        while at < end {
            let want = usize::try_from(end - at).unwrap_or(CHUNK).min(CHUNK);
            let chunk = buffer.get_mut(..want).unwrap_or_default();
            let got = from.read_at(chunk, at)?;
            let Some(data) = chunk.get(..got).filter(|data| !data.is_empty()) else {
                break;
            };
            to.write_all_at(data, at)?;
            at = at.saturating_add(u64::try_from(got).unwrap_or(u64::MAX));
        }
        if end <= position {
            break;
        }
        position = end;
    }
    to.set_len(length)
}

#[cfg(test)]
mod tests {
    use std::{
        fs::File,
        io::{Seek, SeekFrom, Write},
        os::fd::OwnedFd,
    };

    use super::{
        AreaTable, Pinned, Pins, TASK_SIZE, Taken, copy_data, is_user_address_range, mmap_min_addr,
    };

    /// The host's user space, not the system's USER_BASE..=USER_TOP: a
    /// range just below TASK_SIZE (where Linux puts the main stack) is
    /// one; one reaching TASK_SIZE, starting below vm.mmap_min_addr, or
    /// wrapping, is not.
    #[test]
    fn user_ranges_are_the_hosts() {
        let min = mmap_min_addr();
        assert!(is_user_address_range(TASK_SIZE - 0x1000, 0x1000));
        assert!(is_user_address_range(0x7fff_fffd_e000, 0x2_0000));
        assert!(!is_user_address_range(TASK_SIZE - 0x1000, 0x2000));
        assert!(!is_user_address_range(TASK_SIZE, 0));
        assert!(is_user_address_range(min, 0x1000));
        assert!(!is_user_address_range(min - 1, 0x1000));
        assert!(!is_user_address_range(0, 0x1000));
        assert!(!is_user_address_range(0x1000_0000, usize::MAX));
        assert!(is_user_address_range(0x1000_0000, 0));
        assert!(!is_user_address_range(min, 0));
    }

    #[test]
    fn a_pin_holds_its_area_and_its_range_for_its_team_only() {
        let pinned = Pinned {
            area: 5,
            team: 1,
            start: 0x1000,
            end: 0x2000,
        };
        assert!(pinned.blocks(1, Taken::Area(5)));
        assert!(!pinned.blocks(1, Taken::Area(6)));
        assert!(!pinned.blocks(2, Taken::Area(5)));
        assert!(pinned.blocks(1, Taken::Range(0x1fff, 0x3000)));
        assert!(pinned.blocks(1, Taken::Range(0, 0x1001)));
        assert!(!pinned.blocks(1, Taken::Range(0x2000, 0x3000)));
        assert!(!pinned.blocks(1, Taken::Range(0, 0x1000)));
        assert!(!pinned.blocks(2, Taken::Range(0, 0x3000)));
    }

    #[test]
    fn a_dropped_pin_holds_nothing_and_two_pins_of_one_area_count() {
        let pins = Pins::default();
        let areas = AreaTable::new();
        let first = pins.pin(&areas, (1, 5), 0x1000, 8);
        let second = pins.pin(&areas, (1, 5), 0x1000, 8);
        drop(first);
        assert!(Pins::blocks(&pins.lock(), 1, Taken::Area(5)));
        drop(second);
        assert!(!Pins::blocks(&pins.lock(), 1, Taken::Area(5)));
    }

    #[test]
    fn a_copy_keeps_data_and_holes() {
        let dir = std::env::temp_dir().join(format!("hcarea-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut from = File::create(dir.join("from")).unwrap();
        from.write_all(b"head").unwrap();
        from.seek(SeekFrom::Start(8 << 20)).unwrap();
        from.write_all(b"tail").unwrap();
        from.set_len(16 << 20).unwrap();
        let from = File::open(dir.join("from")).unwrap();
        let to = File::create(dir.join("to")).unwrap();
        copy_data(&from, &to).unwrap();
        let copied = std::fs::read(dir.join("to")).unwrap();
        assert_eq!(copied.len(), 16 << 20);
        assert_eq!(&copied[..4], b"head");
        assert_eq!(&copied[8 << 20..(8 << 20) + 4], b"tail");
        // Holes stayed holes: far fewer blocks than the length.
        let to: OwnedFd = to.into();
        let blocks = {
            use std::os::unix::fs::MetadataExt;
            File::from(to).metadata().unwrap().blocks()
        };
        assert!(blocks < 1024, "{blocks} blocks");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
