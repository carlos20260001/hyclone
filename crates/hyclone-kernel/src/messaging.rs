//! The kernel messaging areas' command ring (the C++ server's
//! `MessagingArea` and `MessagingService::_AllocateCommand`,
//! `server_messaging.cpp`, after the system's kernel `MessagingService`).
//!
//! The registrar registers itself as the messaging service with two
//! semaphores; the server then writes commands (notifications for the
//! registrar to forward to ports) into areas it shares with the registrar.
//! Each area is [`AREA_SIZE`] bytes: a header, then a ring of commands. The
//! header's first word is a lock counter both sides take as a benaphore
//! (the other side waits on the lock semaphore when the counter shows it
//! is held); the registrar takes commands out under that lock and
//! decrements the command count. When the last area is full, a new one is
//! linked after it (`next_kernel_area`); an empty area at the front that is
//! not the last is discarded, and the last one discarded is reused.
//!
//! Every field of an area is the registrar's to change too, so nothing read
//! from it is trusted: offsets and sizes are checked as the C++
//! `_CheckCommand` checks them, with checked arithmetic, and a bad header
//! makes the area count as full (a new one is linked), never a panic or a
//! write outside the area.
//!
//! The memory is behind [`AreaMemory`]: in the server a shared mapping
//! (with atomic word access and the benaphore's semaphore waits), in tests
//! a byte vector.
//!
//! # Where this differs from the C++ server
//!
//! - The areas come from a fixed pool, given when the service registers:
//!   when the pool is used up and no area was discarded, a message is
//!   dropped (`B_NO_MEMORY`). The C++ server creates areas without bound,
//!   so a registrar that stops reading makes it fill the shared-memory
//!   directory.
//! - A discarded area's `next_kernel_area` becomes -1 (no next area); the
//!   C++ `SetNextArea(NULL)` writes 0, which is a valid area id there.

use std::collections::VecDeque;

use crate::Status;

/// The size of one messaging area (`B_PAGE_SIZE * 4`).
pub const AREA_SIZE: usize = 4 * 4096;

/// The command code of a message to send (`MESSAGING_COMMAND_SEND_MESSAGE`).
pub const SEND_MESSAGE: u32 = 0;

/// The size of `messaging_area_header`: seven `int32`s.
const HEADER: usize = 28;
/// The size of `messaging_command` before its data.
const COMMAND_HEADER: usize = 12;

/// `lock_counter`.
pub const LOCK_COUNTER: usize = 0;
/// `size`: the area's size, 0 once discarded.
const SIZE: usize = 4;
/// `kernel_area`: the area's own id.
const KERNEL_AREA: usize = 8;
/// `next_kernel_area`: the next area's id, or -1.
const NEXT_KERNEL_AREA: usize = 12;
/// `command_count`.
const COMMAND_COUNT: usize = 16;
/// `first_command`: the offset of the oldest command.
const FIRST_COMMAND: usize = 20;
/// `last_command`: the offset of the newest command.
const LAST_COMMAND: usize = 24;

/// The memory of one area, as the ring sees it. Offsets are byte offsets
/// below [`AREA_SIZE`], words 4-byte aligned; an implementation ignores an
/// access outside the area (and reads 0), so a bug cannot reach past it.
pub trait AreaMemory {
    /// The `int32` at `offset`.
    fn load(&self, offset: usize) -> i32;
    /// Stores the `int32` `value` at `offset`.
    fn store(&mut self, offset: usize, value: i32);
    /// Copies `bytes` to `offset`.
    fn copy_in(&mut self, offset: usize, bytes: &[u8]);
    /// Takes the area's benaphore, waiting for the other side if it holds
    /// it. `false` when it could not be taken (its semaphore is gone).
    fn lock(&mut self) -> bool;
    /// Gives the benaphore back, waking the other side if it waits.
    fn unlock(&mut self);
}

/// Whether a command with `data` bytes fits in an empty area
/// (`MessagingArea::CheckCommandSize`).
#[must_use]
pub fn fits(data: usize) -> bool {
    data.checked_add(COMMAND_HEADER)
        .is_some_and(|size| size <= AREA_SIZE - HEADER)
}

/// The data of a send-message command (`messaging_command_send_message`):
/// the message's size, the target count, the targets (port, token) and
/// the message.
#[must_use]
pub fn send_message_data(message: &[u8], targets: &[(i32, i32)]) -> Option<Vec<u8>> {
    let message_size = i32::try_from(message.len()).ok()?;
    let target_count = i32::try_from(targets.len()).ok()?;
    let mut data = Vec::with_capacity(8 + targets.len() * 8 + message.len());
    data.extend_from_slice(&message_size.to_ne_bytes());
    data.extend_from_slice(&target_count.to_ne_bytes());
    for (port, token) in targets {
        data.extend_from_slice(&port.to_ne_bytes());
        data.extend_from_slice(&token.to_ne_bytes());
    }
    data.extend_from_slice(message);
    Some(data)
}

/// An offset or size the header stores, as a word.
fn word(value: usize) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

/// Sets up an area's header: locked (`lock_counter` 1), empty, with its id
/// and the next area's (`MessagingArea::InitHeader`).
pub fn init_header(memory: &mut impl AreaMemory, id: i32, next: i32) {
    memory.store(LOCK_COUNTER, 1);
    memory.store(SIZE, word(AREA_SIZE));
    memory.store(KERNEL_AREA, id);
    memory.store(NEXT_KERNEL_AREA, next);
    memory.store(COMMAND_COUNT, 0);
    memory.store(FIRST_COMMAND, 0);
    memory.store(LAST_COMMAND, 0);
}

/// The aligned size of the command at `offset`, if the offset and the size
/// stored there are plausible (`MessagingArea::_CheckCommand`).
fn check_command(memory: &impl AreaMemory, offset: i32) -> Option<usize> {
    let offset = usize::try_from(offset).ok()?;
    if offset < HEADER || offset.checked_add(COMMAND_HEADER)? > AREA_SIZE || offset % 4 != 0 {
        return None;
    }
    let size = usize::try_from(memory.load(offset + 8)).ok()?;
    if size < COMMAND_HEADER {
        return None;
    }
    let size = size.checked_next_multiple_of(4)?;
    (offset.checked_add(size)? <= AREA_SIZE).then_some(size)
}

/// Writes a command `what` with `data` into the area, whose benaphore the
/// caller holds (`MessagingArea::AllocateCommand`, and the copy of the data
/// its caller makes). Returns whether the area was empty before (the
/// registrar is then told by the counter semaphore), or `None` when there
/// is no room, or the header is not plausible.
fn allocate(memory: &mut impl AreaMemory, what: u32, data: &[u8]) -> Option<bool> {
    let size = data.len().checked_add(COMMAND_HEADER)?;
    if size > AREA_SIZE - HEADER {
        return None;
    }
    let count = memory.load(COMMAND_COUNT);
    let was_empty = count == 0;
    let offset = if was_empty {
        memory.store(COMMAND_COUNT, 1);
        memory.store(FIRST_COMMAND, word(HEADER));
        memory.store(LAST_COMMAND, word(HEADER));
        HEADER
    } else {
        let first = memory.load(FIRST_COMMAND);
        let last = memory.load(LAST_COMMAND);
        check_command(memory, first)?;
        let last_size = check_command(memory, last)?;
        let (first, last) = (usize::try_from(first).ok()?, usize::try_from(last).ok()?);
        let after_last = last.checked_add(last_size)?;
        let offset = if first <= last {
            if size <= AREA_SIZE.checked_sub(after_last)? {
                after_last
            } else if size <= first.checked_sub(HEADER)? {
                HEADER
            } else {
                return None;
            }
        } else if size <= first.checked_sub(after_last)? {
            after_last
        } else {
            return None;
        };
        memory.store(COMMAND_COUNT, count.checked_add(1)?);
        memory.store(last, word(offset));
        memory.store(LAST_COMMAND, word(offset));
        offset
    };
    memory.store(offset, 0);
    memory.store(offset + 4, what.cast_signed());
    memory.store(offset + 8, word(size));
    memory.copy_in(offset + COMMAND_HEADER, data);
    Some(was_empty)
}

/// The messaging areas of one service: a pool, the chain the registrar
/// reads (first to last), and the areas not in it.
#[derive(Debug)]
pub struct Ring<M> {
    /// Every area, with its id; indices stay fixed.
    areas: Vec<(i32, M)>,
    /// Indices into `areas`, oldest first; never empty.
    chain: VecDeque<usize>,
    /// Indices of areas not in the chain.
    free: Vec<usize>,
}

impl<M: AreaMemory> Ring<M> {
    /// A ring over `pool` (area id and memory); the first area starts the
    /// chain, set up and unlocked, as `RegisterService` leaves it. `None`
    /// for an empty pool.
    pub fn new(mut pool: Vec<(i32, M)>) -> Option<Self> {
        let (id, first) = pool.first_mut()?;
        init_header(first, *id, -1);
        first.unlock();
        let free = (1..pool.len()).rev().collect();
        Some(Self {
            areas: pool,
            chain: VecDeque::from([0]),
            free,
        })
    }

    /// The id of the first area: the one the registrar is given.
    #[must_use]
    pub fn first_id(&self) -> i32 {
        self.areas.first().map_or(-1, |(id, _)| *id)
    }

    /// The ids of every area of the pool.
    pub fn ids(&self) -> impl Iterator<Item = i32> + '_ {
        self.areas.iter().map(|(id, _)| *id)
    }

    fn memory(&mut self, index: usize) -> Option<&mut M> {
        self.areas.get_mut(index).map(|(_, memory)| memory)
    }

    fn id(&self, index: usize) -> i32 {
        self.areas.get(index).map_or(-1, |(id, _)| *id)
    }

    /// Writes the command `what` with `data` into the last area of the
    /// chain, linking a new one when it is full
    /// (`MessagingService::_AllocateCommand`, then the copy and the unlock
    /// of `SendMessage`). Returns whether the area it went into was empty:
    /// the caller then releases the counter semaphore (`CommitCommand`).
    ///
    /// # Errors
    ///
    /// `B_BAD_VALUE` for a command larger than an area holds; `B_NO_MEMORY`
    /// when no area has room (the pool is used up) or a benaphore could not
    /// be taken.
    pub fn send(&mut self, what: u32, data: &[u8]) -> Result<bool, Status> {
        if !fits(data.len()) {
            return Err(Status::BAD_VALUE);
        }
        // Discard the empty areas at the front, but the last; keep the
        // last one discarded for reuse.
        let mut discarded = None;
        while self.chain.len() > 1 {
            let Some(&index) = self.chain.front() else {
                break;
            };
            let memory = self.memory(index).ok_or(Status::NO_MEMORY)?;
            if !memory.lock() {
                return Err(Status::NO_MEMORY);
            }
            if memory.load(COMMAND_COUNT) != 0 {
                memory.unlock();
                break;
            }
            // Left locked: it is set up anew before it is used again.
            memory.store(NEXT_KERNEL_AREA, -1);
            self.chain.pop_front();
            if let Some(older) = discarded.replace(index) {
                self.free.push(older);
            }
        }
        let result = self.send_to_last(what, data, &mut discarded);
        if let Some(index) = discarded {
            self.free.push(index);
        }
        result
    }

    fn send_to_last(
        &mut self,
        what: u32,
        data: &[u8],
        discarded: &mut Option<usize>,
    ) -> Result<bool, Status> {
        let last = *self.chain.back().ok_or(Status::NO_MEMORY)?;
        let memory = self.memory(last).ok_or(Status::NO_MEMORY)?;
        if !memory.lock() {
            return Err(Status::NO_MEMORY);
        }
        if let Some(was_empty) = allocate(memory, what, data) {
            memory.unlock();
            return Ok(was_empty);
        }
        // No room: a discarded area, else one never used.
        let Some(next) = discarded.take().or_else(|| self.free.pop()) else {
            if let Some(memory) = self.memory(last) {
                memory.unlock();
            }
            return Err(Status::NO_MEMORY);
        };
        let next_id = self.id(next);
        let Some(fresh) = self.memory(next) else {
            if let Some(memory) = self.memory(last) {
                memory.unlock();
            }
            return Err(Status::NO_MEMORY);
        };
        init_header(fresh, next_id, -1);
        if let Some(memory) = self.memory(last) {
            memory.store(NEXT_KERNEL_AREA, next_id);
            memory.unlock();
        }
        self.chain.push_back(next);
        let fresh = self.memory(next).ok_or(Status::NO_MEMORY)?;
        let result = allocate(fresh, what, data);
        fresh.unlock();
        result.ok_or(Status::NO_MEMORY)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AREA_SIZE, AreaMemory, COMMAND_COUNT, FIRST_COMMAND, HEADER, LAST_COMMAND, LOCK_COUNTER,
        NEXT_KERNEL_AREA, Ring, SEND_MESSAGE, fits, send_message_data,
    };
    use crate::Status;

    /// An area in a byte vector; the benaphore only counts.
    #[derive(Debug)]
    struct Bytes(Vec<u8>);

    impl Bytes {
        fn new() -> Self {
            Self(vec![0; AREA_SIZE])
        }
    }

    impl AreaMemory for Bytes {
        fn load(&self, offset: usize) -> i32 {
            self.0
                .get(offset..offset + 4)
                .and_then(|b| b.try_into().ok())
                .map_or(0, i32::from_ne_bytes)
        }

        fn store(&mut self, offset: usize, value: i32) {
            if let Some(slot) = self.0.get_mut(offset..offset + 4) {
                slot.copy_from_slice(&value.to_ne_bytes());
            }
        }

        fn copy_in(&mut self, offset: usize, bytes: &[u8]) {
            if let Some(slot) = self.0.get_mut(offset..offset + bytes.len()) {
                slot.copy_from_slice(bytes);
            }
        }

        fn lock(&mut self) -> bool {
            let held = self.load(LOCK_COUNTER);
            self.store(LOCK_COUNTER, held + 1);
            true
        }

        fn unlock(&mut self) {
            let held = self.load(LOCK_COUNTER);
            self.store(LOCK_COUNTER, held - 1);
        }
    }

    /// Takes the oldest command out of `area`, as the registrar does:
    /// its code and data.
    fn pop(area: &mut Bytes) -> Option<(u32, Vec<u8>)> {
        let count = area.load(COMMAND_COUNT);
        if count == 0 {
            return None;
        }
        let first = usize::try_from(area.load(FIRST_COMMAND)).unwrap();
        let next = area.load(first);
        let what = area.load(first + 4).cast_unsigned();
        let size = usize::try_from(area.load(first + 8)).unwrap();
        let data = area.0[first + 12..first + size].to_vec();
        area.store(COMMAND_COUNT, count - 1);
        if count > 1 {
            area.store(FIRST_COMMAND, next);
        }
        Some((what, data))
    }

    fn ring(areas: i32) -> Ring<Bytes> {
        Ring::new((0..areas).map(|i| (10 + i, Bytes::new())).collect()).unwrap()
    }

    #[test]
    fn the_first_area_is_set_up_unlocked_and_commands_queue_in_it() {
        let mut ring = ring(2);
        assert_eq!(ring.first_id(), 10);
        let area = &ring.areas[0].1;
        assert_eq!(area.load(LOCK_COUNTER), 0);
        assert_eq!(area.load(NEXT_KERNEL_AREA), -1);
        assert_eq!(ring.send(SEND_MESSAGE, b"one"), Ok(true));
        assert_eq!(ring.send(SEND_MESSAGE, b"two!"), Ok(false));
        let area = &mut ring.areas[0].1;
        assert_eq!(area.load(LOCK_COUNTER), 0, "unlocked after each send");
        assert_eq!(area.load(LAST_COMMAND), i32::try_from(HEADER + 16).unwrap());
        assert_eq!(pop(area), Some((SEND_MESSAGE, b"one".to_vec())));
        assert_eq!(pop(area), Some((SEND_MESSAGE, b"two!".to_vec())));
        assert_eq!(pop(area), None);
    }

    #[test]
    fn a_full_area_links_the_next_and_the_pool_bounds_them() {
        let mut ring = ring(2);
        let big = vec![7u8; 6000];
        assert_eq!(ring.send(SEND_MESSAGE, &big), Ok(true));
        assert_eq!(ring.send(SEND_MESSAGE, &big), Ok(false));
        // The third does not fit: the second area is linked.
        assert_eq!(ring.send(SEND_MESSAGE, &big), Ok(true));
        assert_eq!(ring.areas[0].1.load(NEXT_KERNEL_AREA), 11);
        // Both full, the pool used up: dropped.
        assert_eq!(ring.send(SEND_MESSAGE, &big), Ok(false));
        assert_eq!(ring.send(SEND_MESSAGE, &big), Err(Status::NO_MEMORY));
        // The registrar empties the first area: it is discarded and
        // reused after the second.
        while pop(&mut ring.areas[0].1).is_some() {}
        assert_eq!(ring.send(SEND_MESSAGE, &big), Ok(true));
        assert_eq!(ring.areas[1].1.load(NEXT_KERNEL_AREA), 10);
        assert_eq!(ring.chain, [1, 0]);
    }

    #[test]
    fn the_ring_wraps_around_to_the_front() {
        let mut ring = ring(1);
        let piece = vec![1u8; 5000];
        assert_eq!(ring.send(SEND_MESSAGE, &piece), Ok(true));
        assert_eq!(ring.send(SEND_MESSAGE, &piece), Ok(false));
        assert_eq!(ring.send(SEND_MESSAGE, &piece), Ok(false));
        assert_eq!(ring.send(SEND_MESSAGE, &piece), Err(Status::NO_MEMORY));
        pop(&mut ring.areas[0].1);
        // Room before the first command now: the next goes at the front.
        assert_eq!(ring.send(SEND_MESSAGE, &piece), Ok(false));
        let area = &ring.areas[0].1;
        assert_eq!(area.load(LAST_COMMAND), i32::try_from(HEADER).unwrap());
    }

    #[test]
    fn a_hostile_header_counts_as_full_and_nothing_is_written_outside() {
        for (field, value) in [
            (FIRST_COMMAND, -4),
            (FIRST_COMMAND, i32::MAX),
            (LAST_COMMAND, 3),
            (LAST_COMMAND, i32::try_from(AREA_SIZE - 4).unwrap()),
        ] {
            let mut ring = ring(2);
            assert_eq!(ring.send(SEND_MESSAGE, b"x"), Ok(true));
            ring.areas[0].1.store(field, value);
            // The bad area is passed over: the message goes to the next.
            assert_eq!(ring.send(SEND_MESSAGE, b"y"), Ok(true));
            assert_eq!(ring.areas[0].1.0.len(), AREA_SIZE);
        }
        let mut ring = ring(1);
        assert_eq!(ring.send(SEND_MESSAGE, b"x"), Ok(true));
        // A size field that runs past the area.
        let first = usize::try_from(ring.areas[0].1.load(FIRST_COMMAND)).unwrap();
        ring.areas[0].1.store(first + 8, i32::MAX);
        assert_eq!(ring.send(SEND_MESSAGE, b"y"), Err(Status::NO_MEMORY));
        ring.areas[0].1.store(COMMAND_COUNT, i32::MAX);
        ring.areas[0].1.store(first + 8, 13);
        assert_eq!(ring.send(SEND_MESSAGE, b"y"), Err(Status::NO_MEMORY));
    }

    #[test]
    fn sizes_are_checked() {
        assert!(fits(AREA_SIZE - HEADER - 12));
        assert!(!fits(AREA_SIZE - HEADER - 11));
        assert!(!fits(usize::MAX));
        let mut ring = ring(1);
        assert_eq!(
            ring.send(SEND_MESSAGE, &vec![0; AREA_SIZE]),
            Err(Status::BAD_VALUE)
        );
        let data = send_message_data(b"msg", &[(5, 6), (7, -1)]).unwrap();
        assert_eq!(data.len(), 8 + 16 + 3);
        assert_eq!(&data[..4], &3i32.to_ne_bytes());
        assert_eq!(&data[4..8], &2i32.to_ne_bytes());
        assert_eq!(&data[16..20], &7i32.to_ne_bytes());
        assert_eq!(&data[24..], b"msg");
    }
}
