//! Areas (`area.cpp`, the area parts of `process.cpp` and `system.cpp`, and
//! the shared-file bookkeeping of `server_memory.cpp`).
//!
//! The server does not create guest memory: a guest maps it itself and then
//! *registers* the range as an area. The server keeps the records (name,
//! range, protection, lock, owning team) and, for areas other teams may
//! clone, which file backs them. This module is that bookkeeping, with no
//! system calls: backing files are opened, created and removed by the
//! server, which hands their identity ([`FileKey`]) and an owned handle in.
//!
//! # Backing files
//!
//! Every file that backs a shared area is counted once, by identity (device
//! and inode), however many areas use it, as `MemoryService` does. A file is
//! either one the server created in its shared-memory directory
//! ([`Backing::Name`]) or a guest's descriptor the server took a copy of
//! ([`Backing::Handle`]). When its last area goes, the backing is handed back
//! to the caller ([`Released`]), which removes the name or closes the handle
//! once its locks are released.
//!
//! # Where this differs from the C++ server
//!
//! Each is deliberate and listed in ARCHITECTURE.md §19:
//!
//! - Counts are bounded: [`MAX_AREAS_PER_TEAM`], [`MAX_AREAS`] and
//!   [`MAX_HELD_FILES`]. Beyond them a call fails with `B_NO_MEMORY` (the
//!   C++ server's failure for `register_area`) before anything changes.
//! - A range whose end does not fit in an address is `B_BAD_VALUE` (the C++
//!   server computes past the end of the address space).
//! - Per-page protections are bounded too ([`MAX_PROTECTION_RUNS_PER_TEAM`],
//!   [`MAX_PROTECTION_RUNS`]), counted as runs of pages with one
//!   protection; beyond them a call fails with `B_NO_MEMORY` before
//!   anything changes, as the system's kernel fails when it cannot
//!   allocate an area's page protections.
//!
//! # Where this follows the system's kernel and the C++ server does not
//!
//! - Protections are stored as `vm/vm.cpp:fix_protection` makes them: an
//!   area with user read or write access also has the kernel's
//!   (`B_KERNEL_READ_AREA`, `B_KERNEL_WRITE_AREA`).
//! - `set_memory_protection` over part of an area does not split it
//!   (`vm/vm.cpp:_user_set_memory_protection`): the area gets per-page
//!   protections (`allocate_area_page_protections`, `VMArea::
//!   page_protections`), which clear the area's own access bits; its
//!   protection changes only when the call covers it whole and it has no
//!   per-page protections. A range with a page in no area is refused with
//!   `B_NO_MEMORY` before anything changes. The C++ server split the area
//!   and dropped a piece.
//! - The walk (`get_next_area_info`) finds the area at or above the
//!   cookie, which then holds that area's base + 1
//!   (`vm/vm.cpp:_get_next_area_info`).
//! - Sharing an area that is already shared drops its previous file's
//!   reference (the C++ server leaks it, so the file is never removed).
//! - A stored name always ends in NUL.

use std::collections::{BTreeMap, BTreeSet, HashMap, hash_map::Entry};

use crate::{IdTable, Status};

/// The most areas one team may have. A guest's areas are its mappings, and
/// the host allows a process about 65530 of them (`vm.max_map_count`).
pub const MAX_AREAS_PER_TEAM: usize = 65_536;

/// The most areas in the server, all teams together.
pub const MAX_AREAS: usize = 1 << 20;

/// The most guest descriptors the server holds for file-backed areas, all
/// teams together. Each is one of the server's own descriptors.
pub const MAX_HELD_FILES: usize = 4096;

/// The length of an area's name buffer, NUL included (`B_OS_NAME_LENGTH`).
pub const AREA_NAME_LENGTH: usize = 32;

/// `B_NO_MEMORY`.
const NO_MEMORY: Status = Status::from_code(haiku_abi::B_NO_MEMORY);

/// `REGION_PRIVATE_MAP`: the mapping of an area a guest mapped privately.
pub const REGION_PRIVATE_MAP: u32 = haiku_abi::REGION_PRIVATE_MAP;

/// `REGION_NO_PRIVATE_MAP`: a shared mapping.
pub const REGION_NO_PRIVATE_MAP: u32 = haiku_abi::REGION_NO_PRIVATE_MAP;

/// The size of a page (`B_PAGE_SIZE`).
pub const PAGE_SIZE: usize = 4096;

/// `B_READ_AREA`.
const READ: u32 = haiku_abi::B_READ_AREA.cast_unsigned();
/// `B_WRITE_AREA`.
const WRITE: u32 = haiku_abi::B_WRITE_AREA.cast_unsigned();
/// `B_EXECUTE_AREA`.
const EXECUTE: u32 = haiku_abi::B_EXECUTE_AREA.cast_unsigned();
/// The access a page protection holds (`set_area_page_protection`).
pub const PAGE_ACCESS: u32 = READ | WRITE | EXECUTE;
/// `B_KERNEL_READ_AREA` (`KernelExport.h`).
pub const B_KERNEL_READ_AREA: u32 = 1 << 4;
/// `B_KERNEL_WRITE_AREA`.
pub const B_KERNEL_WRITE_AREA: u32 = 1 << 5;
/// `B_KERNEL_EXECUTE_AREA`.
pub const B_KERNEL_EXECUTE_AREA: u32 = 1 << 6;
/// `B_KERNEL_STACK_AREA`.
pub const B_KERNEL_STACK_AREA: u32 = 1 << 7;
/// The kernel access bits `allocate_area_page_protections` clears.
const KERNEL_ACCESS: u32 = B_KERNEL_READ_AREA | B_KERNEL_WRITE_AREA | B_KERNEL_EXECUTE_AREA;
/// `B_KERNEL_PROTECTION` (`vm_defs.h`).
pub const B_KERNEL_PROTECTION: u32 =
    B_KERNEL_READ_AREA | B_KERNEL_WRITE_AREA | B_KERNEL_EXECUTE_AREA | B_KERNEL_STACK_AREA;
/// `B_USER_PROTECTION` (`vm_defs.h`).
pub const B_USER_PROTECTION: u32 = PAGE_ACCESS | haiku_abi::B_STACK_AREA.cast_unsigned();
/// `B_SHARED_AREA` (`vm_defs.h`): an area whose cache others map too.
pub const B_SHARED_AREA: u32 = 1 << 13;
/// `B_USER_AREA_FLAGS` (`vm_defs.h`): what a caller that is not root sees
/// of an area's protection (`vm/vm.cpp:_user_get_area_info`).
pub const B_USER_AREA_FLAGS: u32 = B_USER_PROTECTION
    | (1 << 12) // B_OVERCOMMITTING_AREA
    | haiku_abi::B_CLONEABLE_AREA.cast_unsigned()
    | (1 << 15); // B_LARGE_PAGES_AREA

/// `vm/vm.cpp:fix_protection`: a protection with no kernel access gets the
/// kernel's read and write access along with the user's.
#[must_use]
pub const fn fix_protection(protection: u32) -> u32 {
    let mut fixed = protection;
    if protection & B_KERNEL_PROTECTION == 0 {
        if protection & WRITE != 0 {
            fixed |= B_KERNEL_WRITE_AREA;
        }
        if protection & READ != 0 {
            fixed |= B_KERNEL_READ_AREA;
        }
    }
    fixed
}

/// The most runs of per-page protections one team's areas may have
/// together; a run is one host mapping, as an area is.
pub const MAX_PROTECTION_RUNS_PER_TEAM: usize = 65_536;

/// The most runs of per-page protections in the server.
pub const MAX_PROTECTION_RUNS: usize = 1 << 20;

/// The number of pages of `size` bytes, the last one partial.
const fn page_count(size: usize) -> usize {
    size.div_ceil(PAGE_SIZE)
}

/// An area's per-page protections (`VMArea::page_protections`,
/// `vm/vm.cpp:allocate_area_page_protections`): each page's access
/// (`B_READ_AREA`, `B_WRITE_AREA`, `B_EXECUTE_AREA`), kept as runs of
/// pages with the same access, so a large area costs one entry per run
/// rather than per page.
///
/// Invariants: a run starts at page 0, every run starts below `pages` (or
/// at 0), and no two neighbours have the same access.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageProtections {
    pages: usize,
    /// Each run's first page and its access.
    runs: BTreeMap<usize, u32>,
}

/// The most runs one change of [`PageProtections::set`] adds.
const RUNS_PER_CHANGE: usize = 2;

impl PageProtections {
    /// `pages` pages, each with `access` (`allocate_area_page_protections`
    /// initialises them to the area's).
    fn uniform(pages: usize, access: u32) -> Self {
        Self {
            pages,
            runs: BTreeMap::from([(0, access & PAGE_ACCESS)]),
        }
    }

    /// The number of runs.
    #[must_use]
    pub fn runs(&self) -> usize {
        self.runs.len()
    }

    /// The number of pages.
    #[must_use]
    pub fn pages(&self) -> usize {
        self.pages
    }

    /// The access of page `page` (`get_area_page_protection`'s user bits);
    /// 0 past the end.
    #[must_use]
    pub fn get(&self, page: usize) -> u32 {
        if page >= self.pages {
            return 0;
        }
        self.runs
            .range(..=page)
            .next_back()
            .map_or(0, |(_, &access)| access)
    }

    /// The runs, as the first page of each and its access.
    pub fn iter(&self) -> impl Iterator<Item = (usize, u32)> + '_ {
        self.runs.iter().map(|(&first, &access)| (first, access))
    }

    /// Gives pages `[from, to)` `access` (`set_area_page_protection` for
    /// each); adds at most [`RUNS_PER_CHANGE`] runs.
    fn set(&mut self, from: usize, to: usize, access: u32) {
        let to = to.min(self.pages);
        if from >= to {
            return;
        }
        let access = access & PAGE_ACCESS;
        let after = self.get(to);
        let before = from.checked_sub(1).map(|page| self.get(page));
        let inside: Vec<usize> = self.runs.range(from..to).map(|(&first, _)| first).collect();
        for first in inside {
            self.runs.remove(&first);
        }
        if before != Some(access) {
            self.runs.insert(from, access);
        }
        if to < self.pages {
            if after == access {
                self.runs.remove(&to);
            } else {
                self.runs.insert(to, after);
            }
        }
    }

    /// Pages `[from, to)`, as their own protections from page 0 on.
    fn slice(&self, from: usize, to: usize) -> Self {
        let to = to.min(self.pages);
        let from = from.min(to);
        let mut runs = BTreeMap::from([(0, self.get(from))]);
        if let Some(next) = from.checked_add(1).filter(|&next| next < to) {
            runs.extend(
                self.runs
                    .range(next..to)
                    .map(|(&first, &access)| (first - from, access)),
            );
        }
        Self {
            pages: to - from,
            runs,
        }
    }

    /// Cut to `pages` pages, or grown to them with pages of `access`
    /// (`vm/vm.cpp:vm_resize_area` gives new pages the area's access); adds
    /// at most one run.
    fn resize(&mut self, pages: usize, access: u32) {
        let access = access & PAGE_ACCESS;
        if self.pages == 0 {
            self.runs = BTreeMap::from([(0, access)]);
        } else if pages < self.pages {
            let _cut = self.runs.split_off(&pages.max(1));
        } else if pages > self.pages && self.get(self.pages - 1) != access {
            self.runs.insert(self.pages, access);
        }
        self.pages = pages;
    }
}

/// What a guest says about an area (`haiku_area_info` without the id).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AreaInfo {
    /// The name, NUL-padded.
    pub name: [u8; AREA_NAME_LENGTH],
    /// Its size in bytes.
    pub size: usize,
    /// Its locking (`B_NO_LOCK`, `B_FULL_LOCK`, …).
    pub lock: u32,
    /// Its protection (`B_READ_AREA`, `B_WRITE_AREA`, …).
    pub protection: u32,
    /// The owning team.
    pub team: i32,
    /// Statistics the guest supplies; kept as given.
    pub ram_size: u32,
    /// As above.
    pub copy_count: u32,
    /// As above.
    pub in_count: u32,
    /// As above.
    pub out_count: u32,
    /// Its first address in the team.
    pub address: usize,
}

impl AreaInfo {
    /// The first address past the area. Checked when the area is
    /// registered or resized, so it does not overflow.
    #[must_use]
    pub fn end(&self) -> usize {
        self.address.saturating_add(self.size)
    }

    /// Whether the area is writable.
    #[must_use]
    pub fn is_writable(&self) -> bool {
        self.protection & haiku_abi::B_WRITE_AREA.cast_unsigned() != 0
    }

    /// Whether other teams may clone it.
    #[must_use]
    pub fn is_cloneable(&self) -> bool {
        self.protection & haiku_abi::B_CLONEABLE_AREA.cast_unsigned() != 0
    }
}

/// A backing file's identity: its device and inode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileKey {
    /// `st_dev`.
    pub dev: u64,
    /// `st_ino`.
    pub ino: u64,
}

/// Where an area's memory lives, for clones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Share {
    /// The backing file.
    pub file: FileKey,
    /// The area's first byte in it.
    pub offset: usize,
}

/// One area.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Area {
    /// What the guest said about it.
    pub info: AreaInfo,
    /// `REGION_PRIVATE_MAP` or `REGION_NO_PRIVATE_MAP`, as registered.
    pub mapping: u32,
    /// Its backing file, once shared.
    pub share: Option<Share>,
    /// Its per-page protections, once part of it was given its own
    /// (`set_memory_protection`).
    pub page_protections: Option<PageProtections>,
}

impl Area {
    /// The number of runs of its per-page protections.
    fn runs(&self) -> usize {
        self.page_protections
            .as_ref()
            .map_or(0, PageProtections::runs)
    }
}

/// A file that backs shared areas.
#[derive(Debug, PartialEq, Eq)]
pub enum Backing<H> {
    /// A file the server created, by its name in the shared-memory
    /// directory.
    Name(Vec<u8>),
    /// A descriptor the server holds for a guest's file.
    Handle(H),
}

/// Backings no area uses any more: the caller removes each name and closes
/// each handle once its locks are released.
pub type Released<H> = Vec<Backing<H>>;

#[derive(Debug)]
struct SharedFile<H> {
    backing: Backing<H>,
    writable: bool,
    refs: usize,
}

/// An area of a parent team whose file a forked child gets a copy of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForkCopy {
    /// The child's area.
    pub area: i32,
    /// The name of the parent's file, in the shared-memory directory.
    pub source: Vec<u8>,
    /// The offset to keep.
    pub offset: usize,
}

/// Every area, by id, with each team's ids and the backing files.
#[derive(Debug)]
pub struct Areas<H> {
    areas: IdTable<Area>,
    by_team: HashMap<i32, BTreeSet<i32>>,
    files: HashMap<FileKey, SharedFile<H>>,
    held: usize,
    /// The runs of per-page protections of each team's areas, and of all.
    runs_by_team: HashMap<i32, usize>,
    runs: usize,
}

impl<H> Default for Areas<H> {
    fn default() -> Self {
        Self {
            areas: IdTable::new(),
            by_team: HashMap::new(),
            files: HashMap::new(),
            held: 0,
            runs_by_team: HashMap::new(),
            runs: 0,
        }
    }
}

/// A change `set_memory_protection` makes to one area: its id, the pages
/// changed, and the area's new protection if it is covered whole (no
/// per-page protections) or `None` for its pages.
type Protected = (i32, (usize, usize), Option<u32>);

/// `[start, end)` cut into what lies before `[from, to)`, inside it, and
/// after it; empty pieces are `None`.
type Pieces = (
    Option<(usize, usize)>,
    Option<(usize, usize)>,
    Option<(usize, usize)>,
);

fn pieces(start: usize, end: usize, from: usize, to: usize) -> Pieces {
    let inside_start = start.max(from);
    let inside_end = end.min(to);
    let before = (from > start).then(|| (start, from.min(end)));
    let inside = (inside_start < inside_end).then_some((inside_start, inside_end));
    let after = (to < end).then(|| (to.max(start), end));
    (before, inside, after)
}

/// The piece `[start, end)` of `area`: its file offset moved along, and
/// its per-page protections those of its pages.
fn piece_of(area: &Area, (start, end): (usize, usize)) -> Area {
    let mut piece = area.clone();
    let skipped = start.saturating_sub(area.info.address);
    piece.info.address = start;
    piece.info.size = end.saturating_sub(start);
    if let Some(share) = &mut piece.share {
        share.offset = share.offset.saturating_add(skipped);
    }
    piece.page_protections = area.page_protections.as_ref().map(|p| {
        p.slice(
            skipped / PAGE_SIZE,
            page_count(end.saturating_sub(area.info.address)),
        )
    });
    piece
}

impl<H> Areas<H> {
    /// No areas.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The number of areas.
    #[must_use]
    pub fn len(&self) -> usize {
        self.areas.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.areas.is_empty()
    }

    /// The number of shared files.
    #[must_use]
    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    /// The area with `id`.
    #[must_use]
    pub fn get(&self, id: i32) -> Option<&Area> {
        self.areas.get(id)
    }

    /// `team`'s area with `id`.
    #[must_use]
    pub fn get_own(&self, team: i32, id: i32) -> Option<&Area> {
        self.areas.get(id).filter(|area| area.info.team == team)
    }

    fn get_own_mut(&mut self, team: i32, id: i32) -> Option<&mut Area> {
        self.areas.get_mut(id).filter(|area| area.info.team == team)
    }

    fn team_count(&self, team: i32) -> usize {
        self.by_team.get(&team).map_or(0, BTreeSet::len)
    }

    /// Whether `team` may have `more` areas besides its current ones.
    fn room_for(&self, team: i32, more: usize) -> bool {
        self.team_count(team).saturating_add(more) <= MAX_AREAS_PER_TEAM
            && self.areas.len().saturating_add(more) <= MAX_AREAS
    }

    /// Whether `team` may have `more` runs of per-page protections besides
    /// its current ones, after `fewer` of them go.
    fn room_for_runs(&self, team: i32, more: usize, fewer: usize) -> bool {
        let mine = self.runs_by_team.get(&team).copied().unwrap_or(0);
        mine.saturating_sub(fewer).saturating_add(more) <= MAX_PROTECTION_RUNS_PER_TEAM
            && self.runs.saturating_sub(fewer).saturating_add(more) <= MAX_PROTECTION_RUNS
    }

    /// Counts `team`'s runs changed from `before` to `after`.
    fn count_runs(&mut self, team: i32, before: usize, after: usize) {
        let mine = self.runs_by_team.entry(team).or_default();
        *mine = mine.saturating_sub(before).saturating_add(after);
        if *mine == 0 {
            self.runs_by_team.remove(&team);
        }
        self.runs = self.runs.saturating_sub(before).saturating_add(after);
    }

    /// Area `id`'s per-page protections replaced with `protections`.
    fn set_page_protections(&mut self, id: i32, protections: Option<PageProtections>) {
        let Some(area) = self.areas.get_mut(id) else {
            return;
        };
        let team = area.info.team;
        let before = area.runs();
        area.page_protections = protections;
        let after = area.runs();
        self.count_runs(team, before, after);
    }

    /// Files `area` and counts its file's reference.
    fn insert(&mut self, area: Area) -> Option<i32> {
        let team = area.info.team;
        let file = area.share.map(|share| share.file);
        let runs = area.runs();
        let id = self.areas.add(area)?;
        self.count_runs(team, 0, runs);
        self.by_team.entry(team).or_default().insert(id);
        if let Some(file) = file.and_then(|key| self.files.get_mut(&key)) {
            file.refs += 1;
        }
        Some(id)
    }

    /// Takes area `id` out of the records; its file's reference goes too.
    fn remove(&mut self, id: i32, released: &mut Released<H>) -> Option<Area> {
        let area = self.areas.remove(id)?;
        self.count_runs(area.info.team, area.runs(), 0);
        if let Entry::Occupied(mut ids) = self.by_team.entry(area.info.team) {
            ids.get_mut().remove(&id);
            if ids.get().is_empty() {
                ids.remove();
            }
        }
        if let Some(share) = area.share {
            self.release_file(share.file, released);
        }
        Some(area)
    }

    fn release_file(&mut self, key: FileKey, released: &mut Released<H>) {
        if let Entry::Occupied(mut file) = self.files.entry(key) {
            file.get_mut().refs = file.get().refs.saturating_sub(1);
            if file.get().refs == 0 {
                let file = file.remove();
                if matches!(file.backing, Backing::Handle(_)) {
                    self.held = self.held.saturating_sub(1);
                }
                released.push(file.backing);
            }
        }
    }

    /// Registers an area for `team` (`register_area`): the id, or
    /// `B_BAD_VALUE` for a range past the end of the address space, or
    /// `B_NO_MEMORY` beyond the limits. The protection is stored as
    /// `vm/vm.cpp:fix_protection` makes it, as `create_area` and
    /// `_vm_map_file` store it.
    ///
    /// # Errors
    ///
    /// As above.
    pub fn register(&mut self, team: i32, mut info: AreaInfo, mapping: u32) -> Result<i32, Status> {
        if info.address.checked_add(info.size).is_none() {
            return Err(Status::BAD_VALUE);
        }
        if !self.room_for(team, 1) {
            return Err(NO_MEMORY);
        }
        info.team = team;
        info.protection = fix_protection(info.protection);
        if let Some(last) = info.name.last_mut() {
            *last = 0;
        }
        self.insert(Area {
            info,
            mapping,
            share: None,
            page_protections: None,
        })
        .ok_or(NO_MEMORY)
    }

    /// Unregisters `team`'s area `id` (`unregister_area`).
    ///
    /// # Errors
    ///
    /// `B_BAD_VALUE`: the team has no such area.
    pub fn unregister(&mut self, team: i32, id: i32) -> Result<Released<H>, Status> {
        self.get_own(team, id).ok_or(Status::BAD_VALUE)?;
        let mut released = Vec::new();
        self.remove(id, &mut released);
        Ok(released)
    }

    /// Changes the recorded size of `team`'s area `id` (`resize_area`).
    /// Its per-page protections, if any, are cut or grown with it, the new
    /// pages getting the area's access (`vm/vm.cpp:vm_resize_area`).
    ///
    /// # Errors
    ///
    /// `B_BAD_VALUE`: no such area, or the new end would not fit;
    /// `B_NO_MEMORY`: the grown protections would exceed the limits.
    pub fn resize(&mut self, team: i32, id: i32, size: usize) -> Result<(), Status> {
        let area = self.get_own(team, id).ok_or(Status::BAD_VALUE)?;
        if area.info.address.checked_add(size).is_none() {
            return Err(Status::BAD_VALUE);
        }
        // Growing adds at most one run.
        let grows = page_count(size) > page_count(area.info.size);
        if grows && area.page_protections.is_some() && !self.room_for_runs(team, 1, 0) {
            return Err(NO_MEMORY);
        }
        let Some(area) = self.areas.get_mut(id) else {
            return Err(Status::BAD_VALUE);
        };
        area.info.size = size;
        let access = area.info.protection;
        let Some(protections) = area.page_protections.as_mut() else {
            return Ok(());
        };
        let before = protections.runs();
        protections.resize(page_count(size), access);
        let after = protections.runs();
        self.count_runs(team, before, after);
        Ok(())
    }

    /// Changes the protection of `team`'s area `id` to `protection`, as
    /// `vm/vm.cpp:fix_protection` makes it (`set_area_protection`,
    /// `vm/vm.cpp:vm_set_area_protection`): nothing changes if the area has
    /// that protection already; otherwise its per-page protections go and
    /// the whole area gets it.
    ///
    /// # Errors
    ///
    /// `B_BAD_VALUE`: no such area.
    pub fn set_protection(&mut self, team: i32, id: i32, protection: u32) -> Result<(), Status> {
        let protection = fix_protection(protection);
        let area = self.get_own_mut(team, id).ok_or(Status::BAD_VALUE)?;
        if area.info.protection == protection {
            return Ok(());
        }
        area.info.protection = protection;
        self.set_page_protections(id, None);
        Ok(())
    }

    /// The id of `team`'s area holding `address`, the lowest id if several
    /// do, or -1 (`area_for`).
    #[must_use]
    pub fn area_for(&self, team: i32, address: usize) -> i32 {
        self.team_areas(team)
            .find(|(_, area)| area.info.address <= address && address < area.info.end())
            .map_or(-1, |(id, _)| id)
    }

    /// `team`'s areas in id order.
    fn team_areas(&self, team: i32) -> impl Iterator<Item = (i32, &Area)> {
        self.by_team
            .get(&team)
            .into_iter()
            .flatten()
            .filter_map(|&id| Some((id, self.areas.get(id)?)))
    }

    /// `team`'s area with the lowest address at or above `from`, the
    /// lowest id among equals (`get_next_area_info`:
    /// `VMUserAddressSpace::FindClosestArea(nextBase, false)`).
    #[must_use]
    pub fn next_from(&self, team: i32, from: usize) -> Option<(i32, &Area)> {
        let mut found: Option<(i32, &Area)> = None;
        for (id, area) in self.team_areas(team) {
            if area.info.address >= from
                && found.is_none_or(|(_, best)| area.info.address < best.info.address)
            {
                found = Some((id, area));
            }
        }
        found
    }

    /// Takes out everything `team` owns, for its removal.
    pub fn take_team(&mut self, team: i32) -> Released<H> {
        let ids: Vec<i32> = self
            .by_team
            .get(&team)
            .map(|ids| ids.iter().copied().collect())
            .unwrap_or_default();
        let mut released = Vec::new();
        for id in ids {
            self.remove(id, &mut released);
        }
        released
    }

    /// Records that area `id` is backed by the file `key` from `offset` on
    /// (`share_area`). `backing` is the file: adopted if no area uses that
    /// file yet, or if it is writable and the recorded one is not (as the
    /// C++ server upgrades it); otherwise handed back in the result. The
    /// area's previous file, if any, loses its reference.
    ///
    /// # Errors
    ///
    /// `B_BAD_VALUE`: `team` has no area `id`; `B_NO_MEMORY`: a new handle
    /// would exceed [`MAX_HELD_FILES`]. In both cases `backing` comes back.
    pub fn share(
        &mut self,
        team: i32,
        id: i32,
        key: FileKey,
        backing: Backing<H>,
        writable: bool,
        offset: usize,
    ) -> Result<Released<H>, (Status, Backing<H>)> {
        if self.get_own(team, id).is_none() {
            return Err((Status::BAD_VALUE, backing));
        }
        let is_handle = matches!(backing, Backing::Handle(_));
        let mut released = Vec::new();
        match self.files.entry(key) {
            Entry::Occupied(mut file) => {
                let file = file.get_mut();
                if writable && !file.writable {
                    let was_handle = matches!(file.backing, Backing::Handle(_));
                    if is_handle && !was_handle && self.held >= MAX_HELD_FILES {
                        return Err((NO_MEMORY, backing));
                    }
                    released.push(std::mem::replace(&mut file.backing, backing));
                    file.writable = true;
                    match (was_handle, is_handle) {
                        (false, true) => self.held += 1,
                        (true, false) => self.held = self.held.saturating_sub(1),
                        _ => {}
                    }
                } else {
                    released.push(backing);
                }
                file.refs += 1;
            }
            Entry::Vacant(slot) => {
                if is_handle {
                    if self.held >= MAX_HELD_FILES {
                        return Err((NO_MEMORY, backing));
                    }
                    self.held += 1;
                }
                slot.insert(SharedFile {
                    backing,
                    writable,
                    refs: 1,
                });
            }
        }
        let previous = self.areas.get_mut(id).and_then(|area| {
            // A shared mapping of a file is B_SHARED_AREA
            // (vm/vm.cpp:_vm_map_file, REGION_NO_PRIVATE_MAP).
            if area.mapping == REGION_NO_PRIVATE_MAP {
                area.info.protection |= B_SHARED_AREA;
            }
            area.share.replace(Share { file: key, offset })
        });
        if let Some(previous) = previous {
            self.release_file(previous.file, &mut released);
        }
        Ok(released)
    }

    /// The name of the file backing area `id`, if it is one the server
    /// created (`get_shared_area_path`).
    ///
    /// # Errors
    ///
    /// `B_BAD_VALUE`: no such area, or it is not shared;
    /// `B_ENTRY_NOT_FOUND`: its file is a guest's descriptor, which has no
    /// name to give.
    pub fn shared_name(&self, id: i32) -> Result<&[u8], Status> {
        let share = self
            .get(id)
            .and_then(|area| area.share)
            .ok_or(Status::BAD_VALUE)?;
        match self.files.get(&share.file).map(|file| &file.backing) {
            Some(Backing::Name(name)) => Ok(name),
            _ => Err(Status::from_code(haiku_abi::B_ENTRY_NOT_FOUND)),
        }
    }

    /// Gives `child` a copy of each of `parent`'s areas (`Process::Fork`),
    /// unshared, with the source's protection and per-page protections
    /// (`vm/vm.cpp:vm_copy_area`), and returns the copies whose memory the
    /// child gets its own file for: the shared, privately mapped areas
    /// backed by a file the server created. Stops at the limits; the areas
    /// copied so far stay.
    pub fn fork(&mut self, parent: i32, child: i32) -> Vec<ForkCopy> {
        let originals: Vec<Area> = self.team_areas(parent).map(|(_, a)| a.clone()).collect();
        let mut copies = Vec::new();
        for original in originals {
            if !self.room_for(child, 1) || !self.room_for_runs(child, original.runs(), 0) {
                break;
            }
            let mut info = original.info;
            info.team = child;
            let Some(id) = self.insert(Area {
                info,
                mapping: original.mapping,
                share: None,
                page_protections: original.page_protections.clone(),
            }) else {
                break;
            };
            let Some(share) = original.share else {
                continue;
            };
            if original.mapping != REGION_PRIVATE_MAP {
                continue;
            }
            if let Some(SharedFile {
                backing: Backing::Name(name),
                ..
            }) = self.files.get(&share.file)
            {
                copies.push(ForkCopy {
                    area: id,
                    source: name.clone(),
                    offset: share.offset,
                });
            }
        }
        copies
    }

    /// Sets the protection of `[address, address + size)` in `team`'s
    /// areas (`set_memory_protection`, `vm/vm.cpp:
    /// _user_set_memory_protection`) to `protection`, as `fix_protection`
    /// makes it. The range is checked first: a page in no area is
    /// `B_NO_MEMORY`, and nothing changes. Then, for each area it covers:
    ///
    /// - one without per-page protections that has this protection already
    ///   is left alone;
    /// - one it covers whole and that has none gets the protection;
    /// - otherwise the area gets per-page protections, initialised to its
    ///   access, which it loses itself (`allocate_area_page_protections`
    ///   clears the user and kernel access bits), and the pages in the
    ///   range get the new access. The area's protection then no longer
    ///   changes with `set_memory_protection`, only with
    ///   `set_area_protection`.
    ///
    /// The caller checks the arguments (alignment, range, bits).
    ///
    /// # Errors
    ///
    /// `B_NO_MEMORY`: a page of the range is in no area, or the per-page
    /// protections would exceed the limits; nothing changes.
    pub fn protect_range(
        &mut self,
        team: i32,
        address: usize,
        size: usize,
        protection: u32,
    ) -> Result<(), Status> {
        let protection = fix_protection(protection);
        let mut changes: Vec<Protected> = Vec::new();
        let mut more = 0usize;
        for (id, offset, length) in self.cover(team, address, size)? {
            let Some(area) = self.areas.get(id) else {
                return Err(NO_MEMORY);
            };
            let pages = page_count(area.info.size);
            let first = offset / PAGE_SIZE;
            let last = page_count(offset.saturating_add(length)).min(pages);
            match &area.page_protections {
                Some(_) => {
                    more = more.saturating_add(RUNS_PER_CHANGE);
                    changes.push((id, (first, last), None));
                }
                None if area.info.protection == protection => {}
                None if offset == 0 && length == area.info.size => {
                    changes.push((id, (first, last), Some(protection)));
                }
                None => {
                    more = more.saturating_add(1 + RUNS_PER_CHANGE);
                    changes.push((id, (first, last), None));
                }
            }
        }
        // Counted at the most each change can add, before any is made.
        if !self.room_for_runs(team, more, 0) {
            return Err(NO_MEMORY);
        }
        for (id, (first, last), whole) in changes {
            let Some(area) = self.areas.get_mut(id) else {
                continue;
            };
            if let Some(protection) = whole {
                area.info.protection = protection;
                continue;
            }
            let before = area.runs();
            let mut protections = area.page_protections.take().unwrap_or_else(|| {
                let pages = page_count(area.info.size);
                let initial = PageProtections::uniform(pages, area.info.protection);
                area.info.protection &= !(PAGE_ACCESS | KERNEL_ACCESS);
                initial
            });
            protections.set(first, last, protection);
            let after = protections.runs();
            area.page_protections = Some(protections);
            let team = area.info.team;
            self.count_runs(team, before, after);
        }
        Ok(())
    }

    /// The first pass of `_user_set_memory_protection`: `team`'s areas
    /// covering `[address, address + size)` in order, each as its id, the
    /// offset of the range's part in it and that part's length. Where
    /// records overlap, the area with the lowest id holding an address
    /// counts, as for [`area_for`](Self::area_for).
    ///
    /// # Errors
    ///
    /// `B_NO_MEMORY`: an address of the range is in no area
    /// (`LookupArea` finds none).
    fn cover(
        &self,
        team: i32,
        address: usize,
        size: usize,
    ) -> Result<Vec<(i32, usize, usize)>, Status> {
        let end = address.checked_add(size).ok_or(NO_MEMORY)?;
        let mut candidates: Vec<(usize, usize, i32)> = self
            .team_areas(team)
            .filter(|(_, area)| area.info.address < end && address < area.info.end())
            .map(|(id, area)| (area.info.address, area.info.end(), id))
            .collect();
        candidates.sort_unstable();
        // A sweep by address: the areas begun so far, by id, with their
        // ends; each is added and dropped once.
        let mut open: std::collections::BTreeMap<i32, (usize, usize)> =
            std::collections::BTreeMap::new();
        let mut next = candidates.into_iter().peekable();
        let mut cover = Vec::new();
        let mut at = address;
        while at < end {
            while let Some(&(start, area_end, id)) = next.peek() {
                if start > at {
                    break;
                }
                open.insert(id, (start, area_end));
                next.next();
            }
            open.retain(|_, &mut (_, area_end)| area_end > at);
            let Some((&id, &(start, area_end))) = open.iter().next() else {
                return Err(NO_MEMORY);
            };
            let length = area_end.min(end) - at;
            cover.push((id, at - start, length));
            at += length;
        }
        Ok(cover)
    }

    /// Forgets `[address, address + size)` of `team`'s areas
    /// (`unmap_memory`): an area wholly inside goes, one partly inside
    /// keeps what lies outside (the first piece keeps its id), each piece
    /// with its pages' protections (`vm/vm.cpp:cut_area`).
    ///
    /// # Errors
    ///
    /// `B_NO_MEMORY`: the pieces would exceed the limits; nothing changes.
    pub fn unmap_range(
        &mut self,
        team: i32,
        address: usize,
        size: usize,
    ) -> Result<Released<H>, Status> {
        let to = address.saturating_add(size);
        let affected: Vec<(i32, Pieces)> = self
            .team_areas(team)
            .map(|(id, area)| (id, pieces(area.info.address, area.info.end(), address, to)))
            .filter(|(_, (_, inside, _))| inside.is_some())
            .collect();
        // A cut in the middle makes one more area, and its per-page
        // protections at most one more run.
        let (mut more, mut more_runs) = (0usize, 0usize);
        for &(id, (before, _, after)) in &affected {
            if before.is_some() && after.is_some() {
                more = more.saturating_add(1);
                if self
                    .areas
                    .get(id)
                    .is_some_and(|a| a.page_protections.is_some())
                {
                    more_runs = more_runs.saturating_add(1);
                }
            }
        }
        if !self.room_for(team, more) || !self.room_for_runs(team, more_runs, 0) {
            return Err(NO_MEMORY);
        }
        let mut released = Vec::new();
        for (id, (before, _, after)) in affected {
            let outside: Vec<(usize, usize)> = before.into_iter().chain(after).collect();
            let Some((&first, rest)) = outside.split_first() else {
                self.remove(id, &mut released);
                continue;
            };
            let Some(original) = self.cut(id, first) else {
                continue;
            };
            for &range in rest {
                self.add_piece(&original, range);
            }
        }
        Ok(released)
    }

    /// Sets the lock of each of `team`'s areas overlapping
    /// `[address, address + size)`, whole (`set_memory_lock`; the C++
    /// server does not cut areas here).
    pub fn lock_range(&mut self, team: i32, address: usize, size: usize, lock: u32) {
        let to = address.saturating_add(size);
        let ids: Vec<i32> = self
            .team_areas(team)
            .filter(|(_, area)| area.info.end() > address && area.info.address < to)
            .map(|(id, _)| id)
            .collect();
        for id in ids {
            if let Some(area) = self.areas.get_mut(id) {
                area.info.lock = lock;
            }
        }
    }

    /// Shrinks area `id` to `[start, end)` and returns it as it was.
    fn cut(&mut self, id: i32, range: (usize, usize)) -> Option<Area> {
        let original = self.areas.get(id)?.clone();
        let piece = piece_of(&original, range);
        if let Some(area) = self.areas.get_mut(id) {
            area.info = piece.info;
            area.share = piece.share;
        }
        self.set_page_protections(id, piece.page_protections);
        Some(original)
    }

    /// Registers the piece `[start, end)` of `original` under a new id.
    /// The limits were checked by the caller.
    fn add_piece(&mut self, original: &Area, range: (usize, usize)) {
        self.insert(piece_of(original, range));
    }

    /// Records the file a forked child's area `id` got (see [`fork`]):
    /// a new file the server created, under `name`.
    ///
    /// [`fork`]: Self::fork
    ///
    /// # Errors
    ///
    /// `B_BAD_VALUE`: the area is gone (its team went meanwhile); the
    /// caller removes the file.
    pub fn attach_copy(
        &mut self,
        team: i32,
        id: i32,
        key: FileKey,
        name: Vec<u8>,
        offset: usize,
    ) -> Result<Released<H>, Status> {
        // A fresh file: no area uses it yet, so the name is adopted. The
        // server opens its own files read-write, so they count as writable.
        self.share(team, id, key, Backing::Name(name), true, offset)
            .map_err(|(status, _)| status)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AREA_NAME_LENGTH, AreaInfo, Areas, B_SHARED_AREA, Backing, FileKey, MAX_AREAS_PER_TEAM,
        MAX_HELD_FILES, MAX_PROTECTION_RUNS_PER_TEAM, PageProtections, REGION_NO_PRIVATE_MAP,
        REGION_PRIVATE_MAP, fix_protection, pieces,
    };
    use crate::Status;

    const RW: u32 = 3;
    /// `RW` as stored (`vm/vm.cpp:fix_protection`).
    const RW_FIXED: u32 = 0x33;
    /// `B_READ_AREA` as stored.
    const R_FIXED: u32 = 0x11;

    fn info(address: usize, size: usize) -> AreaInfo {
        AreaInfo {
            name: [b'a'; AREA_NAME_LENGTH],
            size,
            lock: 0,
            protection: RW,
            team: 0,
            ram_size: 0,
            copy_count: 0,
            in_count: 0,
            out_count: 0,
            address,
        }
    }

    fn key(ino: u64) -> FileKey {
        FileKey { dev: 1, ino }
    }

    /// (address, size, protection) of `team`'s areas, by address, walked as
    /// `vm/vm.cpp:_get_next_area_info` walks them (the cookie is the base
    /// + 1).
    fn layout(areas: &Areas<u32>, team: i32) -> Vec<(usize, usize, u32)> {
        let mut out = Vec::new();
        let mut cookie = 0;
        while let Some((_, area)) = areas.next_from(team, cookie) {
            out.push((area.info.address, area.info.size, area.info.protection));
            cookie = area.info.address + 1;
        }
        out
    }

    /// The access of each page of area `id`, or `None` without per-page
    /// protections.
    fn page_access(areas: &Areas<u32>, id: i32) -> Option<Vec<u32>> {
        let protections = areas.get(id)?.page_protections.as_ref()?;
        Some(
            (0..protections.pages())
                .map(|p| protections.get(p))
                .collect(),
        )
    }

    #[test]
    fn fix_protection_adds_the_kernel_access_unless_some_is_given() {
        assert_eq!(fix_protection(0), 0);
        assert_eq!(fix_protection(1), 0x11);
        assert_eq!(fix_protection(2), 0x22);
        assert_eq!(fix_protection(3 | 0x100), 0x133);
        assert_eq!(fix_protection(4), 4);
        assert_eq!(fix_protection(3 | 0x10), 0x13);
    }

    #[test]
    fn page_protections_keep_runs() {
        let with = |p: &PageProtections, from, to, access| {
            let mut p = p.clone();
            p.set(from, to, access);
            p
        };
        let runs = |p: &PageProtections| p.iter().collect::<Vec<_>>();
        let p = PageProtections::uniform(8, 0x33);
        assert_eq!((p.runs(), p.get(0), p.get(7), p.get(8)), (1, 3, 3, 0));
        let q = with(&p, 2, 4, 1);
        assert_eq!(
            (0..8).map(|i| q.get(i)).collect::<Vec<_>>(),
            [3, 3, 1, 1, 3, 3, 3, 3]
        );
        assert_eq!(q.runs(), 3);
        // Back to the neighbours' access: one run again.
        assert_eq!(with(&q, 2, 4, 3), p);
        assert_eq!(runs(&with(&q, 1, 3, 1)), [(0, 3), (1, 1), (4, 3)]);
        assert_eq!(runs(&with(&q, 3, 5, 3)), [(0, 3), (2, 1), (3, 3)]);
        // At the ends, past the end (cut there), and empty.
        assert_eq!(runs(&with(&q, 0, 1, 5)), [(0, 5), (1, 3), (2, 1), (4, 3)]);
        assert_eq!(
            runs(&with(&q, 6, usize::MAX, 0)),
            [(0, 3), (2, 1), (4, 3), (6, 0)]
        );
        assert_eq!(runs(&with(&q, 0, usize::MAX, 0)), [(0, 0)]);
        assert_eq!(with(&q, 5, 5, 0), q);
        assert_eq!(with(&q, usize::MAX, usize::MAX, 0), q);
        // Slices start at page 0 with the first page's access.
        let tail = q.slice(3, 8);
        assert_eq!((tail.pages(), runs(&tail)), (5, vec![(0, 1), (1, 3)]));
        assert_eq!(q.slice(0, 2), PageProtections::uniform(2, 3));
        assert_eq!(q.slice(usize::MAX, usize::MAX).pages(), 0);
        // Resized: cut, or grown with the given access.
        let resized = |pages, access| {
            let mut r = q.clone();
            r.resize(pages, access);
            r
        };
        assert_eq!(runs(&resized(3, 0)), [(0, 3), (2, 1)]);
        assert_eq!(resized(10, 0).get(9), 0);
        assert_eq!(resized(10, 3).runs(), 3);
        assert_eq!(resized(0, 3).pages(), 0);
    }

    #[test]
    fn pieces_cut_at_the_range_ends() {
        assert_eq!(
            pieces(10, 20, 12, 15),
            (Some((10, 12)), Some((12, 15)), Some((15, 20)))
        );
        assert_eq!(pieces(10, 20, 0, 30), (None, Some((10, 20)), None));
        assert_eq!(
            pieces(10, 20, 15, 30),
            (Some((10, 15)), Some((15, 20)), None)
        );
        assert_eq!(pieces(10, 20, 20, 30).1, None);
        assert_eq!(pieces(10, 20, 0, 10).1, None);
    }

    #[test]
    fn register_records_the_team_and_ends_the_name() {
        let mut areas = Areas::<u32>::new();
        let id = areas.register(7, info(0x1000, 0x2000), 0).unwrap();
        let area = areas.get(id).unwrap();
        assert_eq!(area.info.team, 7);
        assert_eq!(area.info.name[AREA_NAME_LENGTH - 1], 0);
        assert_eq!(areas.area_for(7, 0x1000), id);
        assert_eq!(areas.area_for(7, 0x2fff), id);
        assert_eq!(areas.area_for(7, 0x3000), -1);
        assert_eq!(areas.area_for(8, 0x1000), -1);
        assert_eq!(
            areas.register(7, info(usize::MAX, 2), 0),
            Err(Status::BAD_VALUE)
        );
    }

    #[test]
    fn only_the_owner_changes_an_area() {
        let mut areas = Areas::<u32>::new();
        let id = areas.register(1, info(0x1000, 0x1000), 0).unwrap();
        assert_eq!(areas.resize(2, id, 1), Err(Status::BAD_VALUE));
        assert_eq!(areas.set_protection(2, id, 0), Err(Status::BAD_VALUE));
        assert_eq!(areas.unregister(2, id), Err(Status::BAD_VALUE));
        assert!(
            areas
                .share(2, id, key(1), Backing::Handle(5), true, 0)
                .is_err()
        );
        assert_eq!(areas.resize(1, id, usize::MAX), Err(Status::BAD_VALUE));
        assert_eq!(areas.resize(1, id, 0x3000), Ok(()));
        assert_eq!(areas.get(id).unwrap().info.size, 0x3000);
        assert!(areas.unregister(1, id).unwrap().is_empty());
        assert!(areas.is_empty());
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "fills a limit of thousands of entries: counting, not memory safety; too slow under Miri"
    )]
    fn a_team_has_at_most_its_limit() {
        let mut areas = Areas::<u32>::new();
        for i in 0..MAX_AREAS_PER_TEAM {
            areas.register(1, info(i * 0x1000, 0x1000), 0).unwrap();
        }
        let no_memory = Status::from_code(haiku_abi::B_NO_MEMORY);
        assert_eq!(areas.register(1, info(0, 1), 0), Err(no_memory));
        // Cutting is counted too, and refused whole. (Protecting part of an
        // area does not cut it: vm/vm.cpp:_user_set_memory_protection.)
        assert_eq!(areas.unmap_range(1, 0x800, 0x100).unwrap_err(), no_memory);
        assert_eq!(areas.get(1).unwrap().info.size, 0x1000);
        // Other teams are not affected.
        assert!(areas.register(2, info(0, 1), 0).is_ok());
        areas.take_team(1);
        assert_eq!(areas.len(), 1);
    }

    /// vm/vm.cpp:_user_set_memory_protection: part of an area gets per-page
    /// protections (allocate_area_page_protections clears the area's own
    /// access bits); the area stays one. (This test split the area in three
    /// before, as the C++ server did.)
    #[test]
    fn protecting_part_of_an_area_gives_its_pages_their_own_protection() {
        let mut areas = Areas::<u32>::new();
        let id = areas.register(1, info(0x1000, 0x3000), 0).unwrap();
        areas.protect_range(1, 0x2000, 0x1000, 1).unwrap();
        assert_eq!(layout(&areas, 1), [(0x1000, 0x3000, 0)]);
        assert_eq!(page_access(&areas, id), Some(vec![3, 1, 3]));
        assert_eq!(areas.area_for(1, 0x2000), id);
        // Now covered whole: the pages change, the area's protection not.
        areas.protect_range(1, 0x1000, 0x3000, 5).unwrap();
        assert_eq!(layout(&areas, 1), [(0x1000, 0x3000, 0)]);
        assert_eq!(page_access(&areas, id), Some(vec![5, 5, 5]));
        // set_area_protection drops them (vm/vm.cpp:vm_set_area_protection).
        areas.set_protection(1, id, 1).unwrap();
        assert_eq!(layout(&areas, 1), [(0x1000, 0x3000, R_FIXED)]);
        assert_eq!(page_access(&areas, id), None);
        // Covered whole without page protections: the area's protection.
        areas.protect_range(1, 0x1000, 0x3000, 3).unwrap();
        assert_eq!(
            (layout(&areas, 1), page_access(&areas, id)),
            (vec![(0x1000, 0x3000, RW_FIXED)], None)
        );
        // The same protection again over part: nothing to do.
        areas.protect_range(1, 0x1000, 0x1000, 3).unwrap();
        assert_eq!(page_access(&areas, id), None);
        assert_eq!(areas.len(), 1);
    }

    /// vm/vm.cpp:_user_set_memory_protection's first pass: a range with a
    /// page in no area is B_NO_MEMORY before anything changes; a range over
    /// several areas changes each.
    #[test]
    fn protecting_a_range_needs_every_page_in_an_area() {
        let mut areas = Areas::<u32>::new();
        let no_memory = Status::from_code(haiku_abi::B_NO_MEMORY);
        let a = areas.register(1, info(0x1000, 0x1000), 0).unwrap();
        let b = areas.register(1, info(0x2000, 0x2000), 0).unwrap();
        let c = areas.register(1, info(0x5000, 0x1000), 0).unwrap();
        for (address, size) in [
            (0, 0x2000),
            (0x3000, 0x3000),
            (0x5000, 0x2000),
            (usize::MAX - 0xfff, 0x1000),
        ] {
            assert_eq!(areas.protect_range(1, address, size, 1), Err(no_memory));
        }
        assert_eq!(
            areas.protect_range(1, 0x1000, usize::MAX, 1),
            Err(no_memory)
        );
        assert_eq!(areas.protect_range(2, 0x1000, 0x1000, 1), Err(no_memory));
        assert!(layout(&areas, 1).iter().all(|&(_, _, p)| p == RW_FIXED));
        assert!(
            [a, b, c]
                .iter()
                .all(|&id| page_access(&areas, id).is_none())
        );
        // Over a, all of b's first page: a whole, b in part.
        areas.protect_range(1, 0x1000, 0x2000, 1).unwrap();
        assert_eq!(areas.get(a).unwrap().info.protection, R_FIXED);
        assert_eq!(page_access(&areas, b), Some(vec![1, 3]));
        // Nothing at all: no area needed.
        assert_eq!(areas.protect_range(1, 0x9000, 0, 1), Ok(()));
    }

    #[test]
    fn page_protections_are_bounded_per_team() {
        let mut areas = Areas::<u32>::new();
        let no_memory = Status::from_code(haiku_abi::B_NO_MEMORY);
        let pages = MAX_PROTECTION_RUNS_PER_TEAM + 4;
        let id = areas.register(1, info(0, pages * 0x1000), 0).unwrap();
        // Every other page read-only: one run per page.
        let mut refused = None;
        for page in (0..pages).step_by(2) {
            if let Err(status) = areas.protect_range(1, page * 0x1000, 0x1000, 1) {
                refused = Some((page, status));
                break;
            }
        }
        let (page, status) = refused.unwrap();
        assert_eq!(status, no_memory);
        let protections = areas.get(id).unwrap().page_protections.clone().unwrap();
        assert!(protections.runs() <= MAX_PROTECTION_RUNS_PER_TEAM);
        assert_eq!(protections.get(page), 3);
        // Another team is not affected, and the runs go with the team.
        let other = areas.register(2, info(0, 0x3000), 0).unwrap();
        assert!(areas.protect_range(2, 0x1000, 0x1000, 1).is_ok());
        areas.take_team(1);
        assert_eq!(page_access(&areas, other), Some(vec![3, 1, 3]));
        let again = areas.register(1, info(0, 0x3000), 0).unwrap();
        assert!(areas.protect_range(1, 0x1000, 0x1000, 1).is_ok());
        assert_eq!(page_access(&areas, again), Some(vec![3, 1, 3]));
    }

    /// vm/vm.cpp:cut_area and vm_resize_area keep each page's protection;
    /// vm_copy_area copies them into a forked child's copy.
    #[test]
    fn cuts_resizes_and_forks_keep_page_protections() {
        let mut areas = Areas::<u32>::new();
        let id = areas.register(1, info(0x10000, 0x5000), 0).unwrap();
        areas.protect_range(1, 0x11000, 0x1000, 1).unwrap();
        areas.protect_range(1, 0x13000, 0x1000, 4).unwrap();
        // The middle page cut out: two areas, each with its pages.
        areas.unmap_range(1, 0x12000, 0x1000).unwrap();
        let after = areas.area_for(1, 0x13000);
        assert_eq!(page_access(&areas, id), Some(vec![3, 1]));
        assert_eq!(page_access(&areas, after), Some(vec![4, 3]));
        // Grown: the new pages get the area's access, which it lost.
        areas.resize(1, id, 0x4000).unwrap();
        assert_eq!(page_access(&areas, id), Some(vec![3, 1, 0, 0]));
        areas.resize(1, id, 0x1000).unwrap();
        assert_eq!(page_access(&areas, id), Some(vec![3]));
        let copies = areas.fork(1, 2);
        assert!(copies.is_empty());
        let copy = areas.area_for(2, 0x13000);
        assert_eq!(page_access(&areas, copy), Some(vec![4, 3]));
        assert_eq!(areas.get(copy).unwrap().info.protection, 0);
    }

    /// vm/vm.cpp:_vm_map_file: a shared mapping of a file is B_SHARED_AREA;
    /// vm_copy_area keeps it in a fork's copy.
    #[test]
    fn a_shared_file_mapping_is_a_shared_area() {
        let mut areas = Areas::<u32>::new();
        let public = areas
            .register(1, info(0x1000, 0x1000), REGION_NO_PRIVATE_MAP)
            .unwrap();
        let private = areas
            .register(1, info(0x8000, 0x1000), REGION_PRIVATE_MAP)
            .unwrap();
        areas
            .share(1, public, key(1), Backing::Handle(1), true, 0)
            .unwrap();
        areas
            .share(1, private, key(2), Backing::Handle(2), true, 0)
            .unwrap();
        assert_eq!(
            areas.get(public).unwrap().info.protection,
            RW_FIXED | B_SHARED_AREA
        );
        assert_eq!(areas.get(private).unwrap().info.protection, RW_FIXED);
        areas.fork(1, 2);
        let copy = areas.area_for(2, 0x1000);
        assert_eq!(
            areas.get(copy).unwrap().info.protection,
            RW_FIXED | B_SHARED_AREA
        );
    }

    #[test]
    fn unmapping_keeps_what_lies_outside() {
        let mut areas = Areas::<u32>::new();
        let id = areas.register(1, info(0x1000, 0x3000), 0).unwrap();
        areas.unmap_range(1, 0x2000, 0x1000).unwrap();
        assert_eq!(
            layout(&areas, 1),
            [(0x1000, 0x1000, RW_FIXED), (0x3000, 0x1000, RW_FIXED)]
        );
        assert_eq!(areas.area_for(1, 0x1000), id);
        areas.unmap_range(1, 0x3000, 0x1000).unwrap();
        assert_eq!(layout(&areas, 1), [(0x1000, 0x1000, RW_FIXED)]);
        areas.unmap_range(1, 0, usize::MAX).unwrap();
        assert!(areas.is_empty());
    }

    #[test]
    fn a_file_goes_with_its_last_area() {
        let mut areas = Areas::<u32>::new();
        let a = areas.register(1, info(0x1000, 0x2000), 0).unwrap();
        let b = areas.register(2, info(0x5000, 0x2000), 0).unwrap();
        let name = || Backing::Name(b"1".to_vec());
        assert!(
            areas
                .share(1, a, key(9), name(), true, 0)
                .unwrap()
                .is_empty()
        );
        // The same file through a guest's descriptor: counted, the handle
        // comes back unused.
        assert_eq!(
            areas.share(2, b, key(9), Backing::Handle(4), true, 0),
            Ok(vec![Backing::Handle(4)])
        );
        assert_eq!(areas.shared_name(b), Ok(&b"1"[..]));
        // Split pieces count as references too.
        areas.unmap_range(1, 0x1800, 0x100).unwrap();
        assert_eq!(areas.len(), 3);
        assert!(areas.unregister(1, a).unwrap().is_empty());
        assert_eq!(areas.take_team(1), Vec::new());
        assert_eq!(areas.take_team(2), vec![name()]);
        assert_eq!(areas.file_count(), 0);
    }

    #[test]
    fn sharing_again_drops_the_previous_file() {
        let mut areas = Areas::<u32>::new();
        let a = areas.register(1, info(0x1000, 0x1000), 0).unwrap();
        areas
            .share(1, a, key(1), Backing::Handle(1), false, 0)
            .unwrap();
        assert_eq!(
            areas.share(1, a, key(2), Backing::Handle(2), false, 0),
            Ok(vec![Backing::Handle(1)])
        );
        assert_eq!(areas.file_count(), 1);
        assert_eq!(
            areas.shared_name(a),
            Err(Status::from_code(haiku_abi::B_ENTRY_NOT_FOUND))
        );
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "fills a limit of thousands of entries: counting, not memory safety; too slow under Miri"
    )]
    fn held_descriptors_are_bounded() {
        let mut areas = Areas::<usize>::new();
        let a = areas.register(1, info(0x1000, 0x1000), 0).unwrap();
        for i in 0..MAX_HELD_FILES {
            let b = areas.register(1, info(0x1000, 0x1000), 0).unwrap();
            let ino = u64::try_from(i).unwrap();
            assert!(
                areas
                    .share(1, b, key(ino), Backing::Handle(i), false, 0)
                    .is_ok()
            );
        }
        let refused = areas.share(1, a, key(u64::MAX), Backing::Handle(7), false, 0);
        assert_eq!(
            refused,
            Err((
                Status::from_code(haiku_abi::B_NO_MEMORY),
                Backing::Handle(7)
            ))
        );
        // A name the server made is not a held descriptor.
        assert!(
            areas
                .share(1, a, key(u64::MAX), Backing::Name(b"n".to_vec()), true, 0)
                .is_ok()
        );
        assert_eq!(areas.take_team(1).len(), MAX_HELD_FILES + 1);
    }

    #[test]
    fn a_fork_copies_areas_and_names_the_files_to_clone() {
        let mut areas = Areas::<u32>::new();
        let shared = areas
            .register(1, info(0x1000, 0x1000), REGION_PRIVATE_MAP)
            .unwrap();
        let plain = areas.register(1, info(0x8000, 0x1000), 0).unwrap();
        areas
            .share(1, shared, key(3), Backing::Name(b"5".to_vec()), true, 16)
            .unwrap();
        let copies = areas.fork(1, 2);
        assert_eq!(copies.len(), 1);
        let copy = &copies[0];
        assert_eq!((copy.source.as_slice(), copy.offset), (&b"5"[..], 16));
        let child_area = areas.get(copy.area).unwrap();
        assert_eq!(child_area.info.team, 2);
        assert_eq!(child_area.share, None);
        assert_ne!(areas.area_for(2, 0x8000), plain);
        assert!(areas.area_for(2, 0x8000) > 0);
        areas
            .attach_copy(2, copy.area, key(4), b"9".to_vec(), copy.offset)
            .unwrap();
        assert_eq!(areas.shared_name(copy.area), Ok(&b"9"[..]));
        // The child's team gone: its copy's file goes, the parent's stays.
        assert_eq!(areas.take_team(2), vec![Backing::Name(b"9".to_vec())]);
        assert_eq!(areas.shared_name(shared), Ok(&b"5"[..]));
        assert_eq!(
            areas.attach_copy(2, copy.area, key(5), b"x".to_vec(), 0),
            Err(Status::BAD_VALUE)
        );
    }

    /// VMUserAddressSpace::FindClosestArea(nextBase, false): the area at or
    /// above the address. (This test asked for the area above it before.)
    #[test]
    fn the_walk_goes_by_address() {
        let mut areas = Areas::<u32>::new();
        let high = areas.register(1, info(0x9000, 1), 0).unwrap();
        let low = areas.register(1, info(0x2000, 1), 0).unwrap();
        assert_eq!(areas.next_from(1, 0).map(|(id, _)| id), Some(low));
        assert_eq!(areas.next_from(1, 0x2000).map(|(id, _)| id), Some(low));
        assert_eq!(areas.next_from(1, 0x2001).map(|(id, _)| id), Some(high));
        assert_eq!(areas.next_from(1, 0x9001).map(|(id, _)| id), None);
        assert_eq!(areas.next_from(1, usize::MAX).map(|(id, _)| id), None);
    }

    #[test]
    fn locks_apply_to_overlapping_areas_whole() {
        let mut areas = Areas::<u32>::new();
        let a = areas.register(1, info(0x1000, 0x1000), 0).unwrap();
        let b = areas.register(1, info(0x3000, 0x1000), 0).unwrap();
        areas.lock_range(1, 0x1800, 0x100, 2);
        assert_eq!(areas.get(a).unwrap().info.lock, 2);
        assert_eq!(areas.get(b).unwrap().info.lock, 0);
    }
}
