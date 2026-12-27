use std::{
    collections::VecDeque,
    sync::{Arc, PoisonError},
    time::Instant,
};

use crate::{
    Status, Timeout,
    interrupt::{Wait, Wake},
    select::{EVENT_INVALID, EVENT_READ, EVENT_WRITE, Selection, Selectors},
    sync::{Condvar, Mutex, MutexGuard},
};

impl Wake for Port {
    fn wake(&self) {
        let _state = self.lock();
        self.readable.notify_all();
        self.writable.notify_all();
    }
}

/// The longest queue a port may have (`HAIKU_PORT_MAX_QUEUE_LENGTH`).
pub const MAX_QUEUE_LENGTH: i32 = 4096;

/// Who sent a message, and how big it is (`port_message_info`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MessageInfo {
    /// The message's size in bytes.
    pub size: usize,
    /// The sender's user id.
    pub sender: u32,
    /// The sender's group id.
    pub sender_group: u32,
    /// The sender's team.
    pub sender_team: i32,
}

/// One message in a port's queue.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Message {
    /// The message code.
    pub code: i32,
    /// The message body.
    pub data: Vec<u8>,
    /// Who sent it.
    pub info: MessageInfo,
}

/// What `get_port_info` reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortInfo {
    /// The owning team.
    pub team: i32,
    /// The port's name: bytes, as the guest gave them (not necessarily
    /// UTF-8), at most 31.
    pub name: Vec<u8>,
    /// The queue's capacity.
    pub capacity: i32,
    /// Messages waiting.
    pub queue_count: i32,
    /// Messages read so far.
    pub total_count: i32,
}

#[derive(Debug)]
struct State {
    team: i32,
    name: Vec<u8>,
    /// Checked to 1..=`MAX_QUEUE_LENGTH` by `Port::new`.
    capacity: usize,
    total_count: i32,
    messages: VecDeque<Message>,
    /// Places taken by writers that are copying their message
    /// ([`Slot`]): they count against the capacity, as the system's
    /// `write_count` does once a writer has its place.
    reserved: usize,
    closed: bool,
    deleted: bool,
    /// The `wait_for_objects` calls watching it (`select_infos`).
    selectors: Selectors,
}

impl State {
    /// Whether every place in the queue is taken, by a message or by a
    /// writer copying one.
    fn full(&self) -> bool {
        self.messages.len().saturating_add(self.reserved) >= self.capacity
    }

    /// What is true of the port now, for a selection (`select_port`).
    fn events(&self) -> u16 {
        let mut events = 0;
        if !self.messages.is_empty() {
            events |= EVENT_READ;
        }
        if !self.full() {
            events |= EVENT_WRITE;
        }
        events
    }
}

/// A writer's place in a port's queue, taken by [`Port::reserve`] once
/// there is room, before the message is copied, as the system's
/// `port.cpp:writev_port_etc` takes its place (`write_count--`), waiting
/// if it must, and only then copies the buffer. [`Slot::fill`] queues the
/// message; dropping the slot unfilled (a failed copy) gives the place
/// back and wakes the next writer, as `writev_port_etc`'s error path does.
/// No lock is held while a slot lives.
#[derive(Debug)]
#[must_use = "a slot holds a place in the queue until it is filled or dropped"]
pub struct Slot<'p> {
    port: &'p Port,
    filled: bool,
}

impl Slot<'_> {
    /// Queues `message` in this place.
    ///
    /// # Errors
    ///
    /// `B_BAD_PORT_ID` when the port was closed or deleted meanwhile.
    pub fn fill(mut self, mut message: Message) -> Result<(), Status> {
        self.filled = true;
        message.info.size = message.data.len();
        let mut state = self.port.lock();
        state.reserved = state.reserved.saturating_sub(1);
        if state.deleted || state.closed {
            return Err(Status::BAD_PORT_ID);
        }
        state.messages.push_back(message);
        state.selectors.notify(EVENT_READ);
        self.port.readable.notify_one();
        Ok(())
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        if self.filled {
            return;
        }
        let mut state = self.port.lock();
        state.reserved = state.reserved.saturating_sub(1);
        state.selectors.notify(EVENT_WRITE);
        self.port.writable.notify_one();
    }
}

/// A port: a bounded queue of messages between teams.
#[derive(Debug)]
pub struct Port {
    state: Mutex<State>,
    readable: Condvar,
    writable: Condvar,
}

impl Port {
    /// A port owned by `team` with room for `capacity` messages, or
    /// `B_BAD_VALUE` for a capacity outside 1..=4096. The name is kept as
    /// the C++ server's `strncpy` keeps it: up to its first NUL, and at most
    /// 31 bytes (`B_OS_NAME_LENGTH` with the NUL).
    ///
    /// # Errors
    ///
    /// The status for a bad capacity.
    pub fn new(team: i32, capacity: i32, name: impl AsRef<[u8]>) -> Result<Self, Status> {
        let capacity = usize::try_from(capacity)
            .ok()
            .filter(|c| (1..=MAX_QUEUE_LENGTH as usize).contains(c))
            .ok_or(Status::BAD_VALUE)?;
        Ok(Self {
            state: Mutex::new(State {
                team,
                name: truncate_name(name.as_ref()),
                capacity,
                total_count: 0,
                messages: VecDeque::new(),
                reserved: 0,
                closed: false,
                deleted: false,
                selectors: Selectors::default(),
            }),
            readable: Condvar::new(),
            writable: Condvar::new(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits on `condition` until `ready` holds, the port is deleted, or the
    /// timeout passes. Returns the state lock.
    ///
    /// # Errors
    ///
    /// `B_INTERRUPTED` when `wait` is interrupted first (`port.cpp`: every
    /// userland port wait is `B_CAN_INTERRUPT`). A wake-up this waiter may
    /// have taken is passed on to the next.
    fn wait<'a>(
        self: &'a Arc<Self>,
        mut state: MutexGuard<'a, State>,
        condition: &Condvar,
        timeout: Timeout,
        wait: Wait<'_>,
        ready: impl Fn(&State) -> bool,
    ) -> Result<MutexGuard<'a, State>, Status> {
        let deadline = timeout.deadline();
        let workers = wait.workers();
        let _watch = wait.watch(Arc::clone(self) as Arc<dyn Wake>);
        loop {
            if ready(&state) || state.deleted {
                return Ok(state);
            }
            if wait.interrupted() {
                condition.notify_one();
                return Err(Status::INTERRUPTED);
            }
            let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
            if left.is_some_and(|left| left.is_zero()) {
                return Ok(state);
            }
            // One wait with the worker slot given back. The lock is released
            // before the slot is taken again: a waiter that held it while
            // waiting for a slot would deadlock with a call that holds a slot
            // and wants the lock. So the state is locked anew and checked
            // again afterwards.
            workers.blocking(move || {
                // The guard is dropped either way, poisoned or not.
                match left {
                    None => drop(condition.wait(state)),
                    Some(left) => drop(condition.wait_timeout(state, left)),
                }
            });
            state = self.lock();
        }
    }

    /// Queues `message` (`write_port_etc`): [`Port::reserve`], then
    /// [`Slot::fill`].
    ///
    /// # Errors
    ///
    /// As for [`Port::reserve`] and [`Slot::fill`].
    pub fn write<'w>(
        self: &Arc<Self>,
        message: Message,
        timeout: Timeout,
        wait: impl Into<Wait<'w>>,
    ) -> Result<(), Status> {
        self.reserve(timeout, wait)?.fill(message)
    }

    /// Takes a place in the queue for a message still to be copied
    /// ([`Slot`]). A full queue waits for room up to `timeout`.
    ///
    /// # Errors
    ///
    /// `B_WOULD_BLOCK` or `B_TIMED_OUT` when the queue stays full;
    /// `B_BAD_PORT_ID` when the port is closed or deleted; `B_INTERRUPTED`.
    pub fn reserve<'w>(
        self: &Arc<Self>,
        timeout: Timeout,
        wait: impl Into<Wait<'w>>,
    ) -> Result<Slot<'_>, Status> {
        let mut state = self.lock();
        if state.deleted || state.closed {
            return Err(Status::BAD_PORT_ID);
        }
        if state.full() {
            if timeout == Timeout::Immediate {
                return Err(Status::WOULD_BLOCK);
            }
            state = self.wait(state, &self.writable, timeout, wait.into(), |s| {
                s.closed || !s.full()
            })?;
        }
        if state.deleted || state.closed {
            return Err(Status::BAD_PORT_ID);
        }
        if state.full() {
            return Err(Status::TIMED_OUT);
        }
        state.reserved = state.reserved.saturating_add(1);
        Ok(Slot {
            port: self,
            filled: false,
        })
    }

    /// Takes the oldest message (`read_port_etc`), waiting up to `timeout`
    /// for one.
    ///
    /// A closed port still hands out its remaining messages; once it is
    /// closed and empty a read fails at once, and `close_port` wakes the
    /// readers waiting on it (the system's `port.cpp:read_port_etc`, which
    /// checks "closed and empty" before it waits and again after every
    /// wake-up, and `close_port`, which notifies `read_condition`).
    ///
    /// # Errors
    ///
    /// `B_WOULD_BLOCK` or `B_TIMED_OUT` when no message comes;
    /// `B_BAD_PORT_ID` when the port is deleted, or closed and empty;
    /// `B_INTERRUPTED`.
    pub fn read<'w>(
        self: &Arc<Self>,
        timeout: Timeout,
        wait: impl Into<Wait<'w>>,
    ) -> Result<Message, Status> {
        let state = self.wait_for_message(timeout, wait.into())?;
        let mut state = state;
        let message = state.messages.pop_front().ok_or(Status::TIMED_OUT)?;
        state.total_count = state.total_count.wrapping_add(1);
        state.selectors.notify(EVENT_WRITE);
        self.writable.notify_one();
        Ok(message)
    }

    /// Describes the oldest message without taking it
    /// (`get_port_message_info_etc`).
    ///
    /// # Errors
    ///
    /// As for [`Port::read`].
    pub fn message_info<'w>(
        self: &Arc<Self>,
        timeout: Timeout,
        wait: impl Into<Wait<'w>>,
    ) -> Result<MessageInfo, Status> {
        let state = self.wait_for_message(timeout, wait.into())?;
        let info = state
            .messages
            .front()
            .map(|m| m.info)
            .ok_or(Status::TIMED_OUT)?;
        // Nothing was taken: let another reader look too.
        self.readable.notify_one();
        Ok(info)
    }

    /// The size of the oldest message (`port_buffer_size_etc`).
    ///
    /// # Errors
    ///
    /// As for [`Port::read`].
    pub fn buffer_size<'w>(
        self: &Arc<Self>,
        timeout: Timeout,
        wait: impl Into<Wait<'w>>,
    ) -> Result<usize, Status> {
        self.message_info(timeout, wait).map(|info| info.size)
    }

    fn wait_for_message(
        self: &Arc<Self>,
        timeout: Timeout,
        wait: Wait<'_>,
    ) -> Result<MutexGuard<'_, State>, Status> {
        // Closed and empty: nothing will ever come
        // (`port.cpp:read_port_etc`, `_get_port_message_info_etc`).
        let gone = |s: &State| s.deleted || (s.closed && s.messages.is_empty());
        let mut state = self.lock();
        if gone(&state) {
            return Err(Status::BAD_PORT_ID);
        }
        if state.messages.is_empty() {
            if timeout == Timeout::Immediate {
                return Err(Status::WOULD_BLOCK);
            }
            state = self.wait(state, &self.readable, timeout, wait, |s| {
                s.closed || !s.messages.is_empty()
            })?;
        }
        if gone(&state) {
            return Err(Status::BAD_PORT_ID);
        }
        if state.messages.is_empty() {
            return Err(Status::TIMED_OUT);
        }
        Ok(state)
    }

    /// Stops further writes (`close_port`); queued messages stay readable.
    /// Every waiting writer, and every reader once the queue is empty, fails
    /// with `B_BAD_PORT_ID`. Closing a closed port succeeds again, as the
    /// system's `port.cpp:close_port` does (it only sets the capacity to 0
    /// and notifies both conditions).
    ///
    /// # Errors
    ///
    /// `B_BAD_PORT_ID` when deleted.
    pub fn close(&self) -> Result<(), Status> {
        let mut state = self.lock();
        if state.deleted {
            return Err(Status::BAD_PORT_ID);
        }
        state.closed = true;
        // `close_port`: the selections learn the port is invalid and go.
        state.selectors.notify_and_clear(EVENT_INVALID);
        self.readable.notify_all();
        self.writable.notify_all();
        Ok(())
    }

    /// Marks the port deleted (`delete_port`) and wakes everyone waiting on
    /// it; they fail with `B_BAD_PORT_ID`. Cannot fail.
    pub fn delete(&self) {
        let mut state = self.lock();
        state.deleted = true;
        state.messages.clear();
        // `uninit_port`.
        state.selectors.notify_and_clear(EVENT_INVALID);
        self.readable.notify_all();
        self.writable.notify_all();
    }

    /// Files entry `index` of `selection` (`port.cpp:select_port`): it
    /// learns at once whether a message is queued and whether there is
    /// room, and later each message written or read, and the port's end.
    ///
    /// # Errors
    ///
    /// `B_BAD_PORT_ID` when the port is closed or deleted.
    pub fn select(&self, selection: &Arc<Selection>, index: usize) -> Result<(), Status> {
        let mut state = self.lock();
        if state.deleted || state.closed {
            return Err(Status::BAD_PORT_ID);
        }
        let now = state.events();
        state.selectors.add(selection, index, now);
        Ok(())
    }

    /// Takes `selection` out (`deselect_port`).
    pub fn deselect(&self, selection: &Arc<Selection>) {
        self.lock().selectors.remove(selection);
    }

    /// Whether the port has been closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.lock().closed
    }

    /// The owning team.
    #[must_use]
    pub fn owner(&self) -> i32 {
        self.lock().team
    }

    /// Gives the port to another team (`set_port_owner`).
    pub fn set_owner(&self, team: i32) {
        self.lock().team = team;
    }

    /// The port's name.
    #[must_use]
    pub fn name(&self) -> Vec<u8> {
        self.lock().name.clone()
    }

    /// The port's state, for `get_port_info`.
    #[must_use]
    pub fn info(&self) -> PortInfo {
        let state = self.lock();
        PortInfo {
            team: state.team,
            name: state.name.clone(),
            // A closed port's capacity is 0 (`port.cpp:close_port` closes
            // it so, and `fill_port_info` reports it); otherwise at most
            // MAX_QUEUE_LENGTH, so it fits.
            capacity: if state.closed {
                0
            } else {
                i32::try_from(state.capacity).unwrap_or(MAX_QUEUE_LENGTH)
            },
            queue_count: i32::try_from(state.messages.len()).unwrap_or(i32::MAX),
            total_count: state.total_count,
        }
    }
}

/// The longest name an object keeps, in bytes: `B_OS_NAME_LENGTH` less the
/// NUL.
pub const MAX_NAME: usize = haiku_abi::B_OS_NAME_LENGTH.unsigned_abs() as usize - 1;

/// A name as the C++ server keeps it (`strncpy` into a
/// `char[B_OS_NAME_LENGTH]`): up to the first NUL, cut to [`MAX_NAME`]
/// bytes. Bytes, not characters: a guest name need not be UTF-8, and the cut
/// may split a character, as it does on the system itself.
pub(crate) fn truncate_name(name: &[u8]) -> Vec<u8> {
    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    name[..end.min(MAX_NAME)].to_vec()
}
