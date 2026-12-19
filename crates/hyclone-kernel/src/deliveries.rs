//! The queue of notifications waiting to be written into the messaging
//! areas (R2f). Whoever has something to announce (a team created, a
//! thread renamed, an entry removed) pushes a message and its targets here
//! and goes on; one delivery thread per messaging service takes them out
//! and writes them into the areas, waiting for the registrar's benaphore
//! when it must. So a registrar that is slow, stopped or gone never stalls
//! a servercall.
//!
//! The queue is bounded, per target and in total: a target (a port and
//! token) with [`PER_TARGET`] messages waiting gets no more until some are
//! delivered, and the queue holds at most [`MAX_MESSAGES`] messages and
//! [`MAX_BYTES`] bytes. Whatever does not fit is dropped and counted, as a
//! slow listener on the system loses notifications. Pushing never waits.

use std::{
    collections::{HashMap, VecDeque},
    sync::PoisonError,
};

use crate::sync::{Condvar, Mutex, MutexGuard};

/// The most messages one target may have waiting.
pub const PER_TARGET: usize = 256;
/// The most messages waiting in all.
pub const MAX_MESSAGES: usize = 4096;
/// The most message bytes waiting in all.
pub const MAX_BYTES: usize = 1 << 20;

/// A target: a port and the token the registrar passes on.
pub type Target = (i32, i32);

/// One message for its targets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    /// The flat message.
    pub message: Vec<u8>,
    /// Who gets it.
    pub targets: Vec<Target>,
}

#[derive(Debug, Default)]
struct State {
    queue: VecDeque<Delivery>,
    /// Messages waiting, by target.
    waiting: HashMap<Target, usize>,
    bytes: usize,
    dropped: u64,
    closed: bool,
}

/// The queue (see the module's documentation).
#[derive(Debug)]
pub struct Deliveries {
    state: Mutex<State>,
    ready: Condvar,
}

impl Default for Deliveries {
    fn default() -> Self {
        Self::new()
    }
}

impl Deliveries {
    /// An empty, open queue.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State::default()),
            ready: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues `message` for those of `targets` that have room, and returns
    /// how many it was queued for (0: dropped). Never waits.
    pub fn push(&self, message: Vec<u8>, targets: &[Target]) -> usize {
        let mut state = self.lock();
        let room = !state.closed
            && state.queue.len() < MAX_MESSAGES
            && state
                .bytes
                .checked_add(message.len())
                .is_some_and(|bytes| bytes <= MAX_BYTES);
        let mut accepted = Vec::new();
        if room {
            for target in targets {
                if accepted.contains(target) {
                    continue;
                }
                if state.waiting.get(target).copied().unwrap_or(0) < PER_TARGET {
                    accepted.push(*target);
                }
            }
        }
        if accepted.is_empty() {
            state.dropped = state.dropped.saturating_add(1);
            return 0;
        }
        for target in &accepted {
            *state.waiting.entry(*target).or_default() += 1;
        }
        state.bytes += message.len();
        let count = accepted.len();
        state.queue.push_back(Delivery {
            message,
            targets: accepted,
        });
        self.ready.notify_one();
        count
    }

    /// Takes the oldest message, waiting for one; `None` once the queue is
    /// closed (what was still queued is dropped).
    pub fn pop(&self) -> Option<Delivery> {
        let mut state = self.lock();
        loop {
            if state.closed {
                return None;
            }
            if let Some(delivery) = state.queue.pop_front() {
                state.bytes = state.bytes.saturating_sub(delivery.message.len());
                for target in &delivery.targets {
                    if let Some(count) = state.waiting.get_mut(target) {
                        *count = count.saturating_sub(1);
                        if *count == 0 {
                            state.waiting.remove(target);
                        }
                    }
                }
                return Some(delivery);
            }
            state = self
                .ready
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Closes the queue: pushes are dropped from now on, and the delivery
    /// thread's [`Deliveries::pop`] returns `None`.
    pub fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        state.queue.clear();
        state.waiting.clear();
        state.bytes = 0;
        self.ready.notify_all();
    }

    /// Whether the queue was closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.lock().closed
    }

    /// How many messages were dropped for want of room (or after the
    /// close).
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.lock().dropped
    }

    /// How many messages are waiting.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().queue.len()
    }

    /// Whether no message is waiting.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use std::{sync::Arc, thread};

    use super::{Deliveries, MAX_BYTES, MAX_MESSAGES, PER_TARGET};

    #[test]
    fn a_slow_target_loses_messages_and_others_still_get_theirs() {
        let queue = Deliveries::new();
        for _ in 0..PER_TARGET {
            assert_eq!(queue.push(vec![1], &[(5, 0)]), 1);
        }
        // The slow target is full; the message still goes to the other.
        assert_eq!(queue.push(vec![2], &[(5, 0), (6, 0)]), 1);
        assert_eq!(queue.push(vec![3], &[(5, 0)]), 0);
        assert_eq!(queue.dropped(), 1);
        // A target named twice counts once.
        assert_eq!(queue.push(vec![4], &[(7, 1), (7, 1)]), 1);
        // Delivering one makes room for one more.
        assert_eq!(queue.pop().unwrap().targets, [(5, 0)]);
        assert_eq!(queue.push(vec![5], &[(5, 0)]), 1);
    }

    #[test]
    fn the_totals_bound_the_queue() {
        let queue = Deliveries::new();
        for port in 0..MAX_MESSAGES {
            let port = i32::try_from(port).unwrap();
            assert_eq!(queue.push(Vec::new(), &[(port, 0)]), 1);
        }
        assert_eq!(queue.push(Vec::new(), &[(-1, 0)]), 0);
        let queue = Deliveries::new();
        assert_eq!(queue.push(vec![0; MAX_BYTES], &[(1, 0)]), 1);
        assert_eq!(queue.push(vec![0], &[(2, 0)]), 0);
    }

    #[test]
    fn closing_wakes_the_delivery_thread_and_drops_the_rest() {
        let queue = Arc::new(Deliveries::new());
        let popper = {
            let queue = Arc::clone(&queue);
            thread::spawn(move || {
                let mut got = Vec::new();
                while let Some(delivery) = queue.pop() {
                    got.push(delivery.message);
                }
                got
            })
        };
        queue.push(vec![1], &[(1, 1)]);
        while !queue.is_empty() {
            thread::yield_now();
        }
        queue.close();
        assert_eq!(popper.join().unwrap(), [vec![1]]);
        assert_eq!(queue.push(vec![2], &[(1, 1)]), 0);
        assert!(queue.is_closed());
    }
}
