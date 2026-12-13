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
//! - `set_memory_protection` over part of an area registers every piece.
//!   The C++ server's loop stops one piece short, so the changed part of an
//!   area protected at its tail or middle was dropped from the records.
//! - Sharing an area that is already shared drops its previous file's
//!   reference (the C++ server leaks it, so the file is never removed).
//! - A stored name always ends in NUL.

use std::collections::{BTreeSet, HashMap, hash_map::Entry};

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
}

impl<H> Default for Areas<H> {
    fn default() -> Self {
        Self {
            areas: IdTable::new(),
            by_team: HashMap::new(),
            files: HashMap::new(),
            held: 0,
        }
    }
}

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

    /// Files `area` and counts its file's reference.
    fn insert(&mut self, area: Area) -> Option<i32> {
        let team = area.info.team;
        let file = area.share.map(|share| share.file);
        let id = self.areas.add(area)?;
        self.by_team.entry(team).or_default().insert(id);
        if let Some(file) = file.and_then(|key| self.files.get_mut(&key)) {
            file.refs += 1;
        }
        Some(id)
    }

    /// Takes area `id` out of the records; its file's reference goes too.
    fn remove(&mut self, id: i32, released: &mut Released<H>) -> Option<Area> {
        let area = self.areas.remove(id)?;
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
    /// `B_NO_MEMORY` beyond the limits.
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
        if let Some(last) = info.name.last_mut() {
            *last = 0;
        }
        self.insert(Area {
            info,
            mapping,
            share: None,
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
    ///
    /// # Errors
    ///
    /// `B_BAD_VALUE`: no such area, or the new end would not fit.
    pub fn resize(&mut self, team: i32, id: i32, size: usize) -> Result<(), Status> {
        let area = self.get_own_mut(team, id).ok_or(Status::BAD_VALUE)?;
        if area.info.address.checked_add(size).is_none() {
            return Err(Status::BAD_VALUE);
        }
        area.info.size = size;
        Ok(())
    }

    /// Changes the recorded protection of `team`'s area `id`
    /// (`set_area_protection`).
    ///
    /// # Errors
    ///
    /// `B_BAD_VALUE`: no such area.
    pub fn set_protection(&mut self, team: i32, id: i32, protection: u32) -> Result<(), Status> {
        let area = self.get_own_mut(team, id).ok_or(Status::BAD_VALUE)?;
        area.info.protection = protection;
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

    /// `team`'s area with the lowest address above `after`, the lowest id
    /// among equals (`get_next_area_info`, whose cookie is that address).
    #[must_use]
    pub fn next_by_address(&self, team: i32, after: usize) -> Option<(i32, &Area)> {
        let mut found: Option<(i32, &Area)> = None;
        for (id, area) in self.team_areas(team) {
            if area.info.address > after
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
        let previous = self
            .areas
            .get_mut(id)
            .and_then(|area| area.share.replace(Share { file: key, offset }));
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
    /// unshared, and returns the copies whose memory the child gets its
    /// own file for: the shared, privately mapped areas backed by a file
    /// the server created. Stops at the limits; the areas copied so far
    /// stay.
    pub fn fork(&mut self, parent: i32, child: i32) -> Vec<ForkCopy> {
        let originals: Vec<Area> = self.team_areas(parent).map(|(_, a)| a.clone()).collect();
        let mut copies = Vec::new();
        for original in originals {
            if !self.room_for(child, 1) {
                break;
            }
            let mut info = original.info;
            info.team = child;
            let Some(id) = self.insert(Area {
                info,
                mapping: original.mapping,
                share: None,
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

    /// Cuts each of `team`'s areas overlapping `[address, address + size)`
    /// at the range's ends, if `cut` says how many pieces it makes; checks
    /// the limits for all of them first.
    fn split_areas(
        &mut self,
        team: i32,
        address: usize,
        size: usize,
        mut apply: impl FnMut(&mut Self, i32, Pieces, &mut Released<H>),
        extra: impl Fn(Pieces) -> usize,
    ) -> Result<Released<H>, Status> {
        let to = address.saturating_add(size);
        let affected: Vec<(i32, Pieces)> = self
            .team_areas(team)
            .map(|(id, area)| (id, pieces(area.info.address, area.info.end(), address, to)))
            .filter(|(_, (_, inside, _))| inside.is_some())
            .collect();
        let more = affected
            .iter()
            .fold(0usize, |sum, &(_, p)| sum.saturating_add(extra(p)));
        if !self.room_for(team, more) {
            return Err(NO_MEMORY);
        }
        let mut released = Vec::new();
        for (id, p) in affected {
            apply(self, id, p, &mut released);
        }
        Ok(released)
    }

    /// Sets the protection of `[address, address + size)` in `team`'s
    /// areas (`set_memory_protection`), cutting an area that is only partly
    /// inside into pieces: the first outside piece keeps the area's id, the
    /// others get new ids.
    ///
    /// # Errors
    ///
    /// `B_NO_MEMORY`: the pieces would exceed the limits; nothing changes.
    pub fn protect_range(
        &mut self,
        team: i32,
        address: usize,
        size: usize,
        protection: u32,
    ) -> Result<(), Status> {
        self.split_areas(
            team,
            address,
            size,
            |areas, id, (before, inside, after), _| {
                let Some(inside) = inside else { return };
                let outside: Vec<(usize, usize)> = before.into_iter().chain(after).collect();
                let Some((&first, rest)) = outside.split_first() else {
                    if let Some(area) = areas.areas.get_mut(id) {
                        area.info.protection = protection;
                    }
                    return;
                };
                let Some(original) = areas.cut(id, first) else {
                    return;
                };
                for &range in rest {
                    areas.add_piece(&original, range, None);
                }
                areas.add_piece(&original, inside, Some(protection));
            },
            |(before, _, after)| usize::from(before.is_some()) + usize::from(after.is_some()),
        )?;
        Ok(())
    }

    /// Forgets `[address, address + size)` of `team`'s areas
    /// (`unmap_memory`): an area wholly inside goes, one partly inside
    /// keeps what lies outside (the first piece keeps its id).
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
        self.split_areas(
            team,
            address,
            size,
            |areas, id, (before, _, after), released| {
                let outside: Vec<(usize, usize)> = before.into_iter().chain(after).collect();
                let Some((&first, rest)) = outside.split_first() else {
                    areas.remove(id, released);
                    return;
                };
                let Some(original) = areas.cut(id, first) else {
                    return;
                };
                for &range in rest {
                    areas.add_piece(&original, range, None);
                }
            },
            |(before, _, after)| usize::from(before.is_some() && after.is_some()),
        )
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
    fn cut(&mut self, id: i32, (start, end): (usize, usize)) -> Option<Area> {
        let area = self.areas.get_mut(id)?;
        let original = area.clone();
        area.info.address = start;
        area.info.size = end - start;
        if let Some(share) = &mut area.share {
            share.offset = share.offset.saturating_add(start - original.info.address);
        }
        Some(original)
    }

    /// Registers the piece `[start, end)` of `original` under a new id,
    /// with `protection` if given. The limits were checked by the caller.
    fn add_piece(
        &mut self,
        original: &Area,
        (start, end): (usize, usize),
        protection: Option<u32>,
    ) {
        let mut piece = original.clone();
        piece.info.address = start;
        piece.info.size = end - start;
        if let Some(protection) = protection {
            piece.info.protection = protection;
        }
        if let Some(share) = &mut piece.share {
            share.offset = share.offset.saturating_add(start - original.info.address);
        }
        self.insert(piece);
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
        AREA_NAME_LENGTH, AreaInfo, Areas, Backing, FileKey, MAX_AREAS_PER_TEAM, MAX_HELD_FILES,
        REGION_PRIVATE_MAP, pieces,
    };
    use crate::Status;

    const RW: u32 = 3;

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

    /// (address, size, protection) of `team`'s areas, by address.
    fn layout(areas: &Areas<u32>, team: i32) -> Vec<(usize, usize, u32)> {
        let mut out = Vec::new();
        let mut after = 0;
        while let Some((_, area)) = areas.next_by_address(team, after) {
            out.push((area.info.address, area.info.size, area.info.protection));
            after = area.info.address;
        }
        out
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
        // Splitting is counted too, and refused whole.
        assert_eq!(areas.protect_range(1, 0x800, 0x100, 1), Err(no_memory));
        assert_eq!(areas.get(1).unwrap().info.size, 0x1000);
        // Other teams are not affected.
        assert!(areas.register(2, info(0, 1), 0).is_ok());
        areas.take_team(1);
        assert_eq!(areas.len(), 1);
    }

    #[test]
    fn protecting_the_middle_makes_three_areas() {
        let mut areas = Areas::<u32>::new();
        let id = areas.register(1, info(0x1000, 0x3000), 0).unwrap();
        areas.protect_range(1, 0x2000, 0x1000, 1).unwrap();
        assert_eq!(
            layout(&areas, 1),
            [
                (0x1000, 0x1000, RW),
                (0x2000, 0x1000, 1),
                (0x3000, 0x1000, RW)
            ]
        );
        assert_eq!(areas.area_for(1, 0x1000), id);
        // The tail: two areas (the C++ server lost the changed one).
        let tail = areas.register(1, info(0x10000, 0x2000), 0).unwrap();
        areas.protect_range(1, 0x11000, 0x5000, 1).unwrap();
        assert_eq!(areas.area_for(1, 0x10000), tail);
        let changed = areas.area_for(1, 0x11000);
        assert!(changed > 0 && changed != tail);
        assert_eq!(areas.get(changed).unwrap().info.protection, 1);
        // Wholly inside: changed in place.
        areas.protect_range(1, 0, 0x100_000, 4).unwrap();
        assert!(layout(&areas, 1).iter().all(|&(_, _, p)| p == 4));
        assert_eq!(areas.len(), 5);
    }

    #[test]
    fn unmapping_keeps_what_lies_outside() {
        let mut areas = Areas::<u32>::new();
        let id = areas.register(1, info(0x1000, 0x3000), 0).unwrap();
        areas.unmap_range(1, 0x2000, 0x1000).unwrap();
        assert_eq!(
            layout(&areas, 1),
            [(0x1000, 0x1000, RW), (0x3000, 0x1000, RW)]
        );
        assert_eq!(areas.area_for(1, 0x1000), id);
        areas.unmap_range(1, 0x3000, 0x1000).unwrap();
        assert_eq!(layout(&areas, 1), [(0x1000, 0x1000, RW)]);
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

    #[test]
    fn the_walk_goes_by_address() {
        let mut areas = Areas::<u32>::new();
        let high = areas.register(1, info(0x9000, 1), 0).unwrap();
        let low = areas.register(1, info(0x2000, 1), 0).unwrap();
        assert_eq!(areas.next_by_address(1, 0).map(|(id, _)| id), Some(low));
        assert_eq!(
            areas.next_by_address(1, 0x2000).map(|(id, _)| id),
            Some(high)
        );
        assert_eq!(areas.next_by_address(1, 0x9000).map(|(id, _)| id), None);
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
