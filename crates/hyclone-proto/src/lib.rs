//! The protocol between HyClone's loader (and monika, through it) and the
//! server: the servercall table and the wire format of one call.
//!
//! A request is seven native-endian 64-bit words: the call's id and six
//! arguments, unused ones zero. The reply is one word: the call's result, a
//! guest status code or a value. Both sides of the protocol share this crate,
//! so they cannot disagree (docs/rust/ARCHITECTURE.md §4.1).

#![no_std]
#![forbid(unsafe_code)]

include!(concat!(env!("OUT_DIR"), "/servercalls.rs"));

/// The number of argument words in every request.
pub const MAX_ARGS: usize = 6;

/// The size of a request on the wire, in bytes.
pub const REQUEST_SIZE: usize = 8 * (1 + MAX_ARGS);

/// The size of a reply on the wire, in bytes.
pub const REPLY_SIZE: usize = 8;

// The C headers must agree with this crate.
const _: () = assert!(haiku_abi::HYCLONE_SERVERCALL_MAX_ARGS as usize == MAX_ARGS);
// The C side sends and receives `intptr_t` words; this crate encodes 64-bit
// ones. They agree only where a pointer is 64 bits, the only hosts HyClone
// supports: a 32-bit build must fail here, not speak a different protocol.
const _: () = assert!(size_of::<usize>() == 8);

/// What the protocol says about one servercall.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServercallInfo {
    /// The wire id.
    pub id: u32,
    /// The name, as in `servercall_defs.h`.
    pub name: &'static str,
    /// The C types of the arguments, as written in `servercall_defs.h`.
    pub arg_types: &'static [&'static str],
}

impl ServercallId {
    /// The table entry for this call.
    #[must_use]
    pub fn info(self) -> &'static ServercallInfo {
        // The enum is generated from the same list as the table, in order.
        &SERVERCALLS[self as usize]
    }
}

/// One request: a call id and its six argument words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Request {
    /// The raw call id. It may name no call: see [`Request::call`].
    pub id: i64,
    /// The argument words.
    pub args: [i64; MAX_ARGS],
}

impl Request {
    /// A request for `call` with `args`.
    #[must_use]
    pub const fn new(call: ServercallId, args: [i64; MAX_ARGS]) -> Self {
        Self {
            id: call as i64,
            args,
        }
    }

    /// The call this request names, or `None` for an unknown id.
    #[must_use]
    pub const fn call(&self) -> Option<ServercallId> {
        ServercallId::from_raw(self.id)
    }

    /// The request's wire bytes.
    #[must_use]
    pub fn encode(&self) -> [u8; REQUEST_SIZE] {
        let mut out = [0u8; REQUEST_SIZE];
        let words = core::iter::once(self.id).chain(self.args);
        let (chunks, _) = out.as_chunks_mut::<8>();
        for (chunk, word) in chunks.iter_mut().zip(words) {
            *chunk = word.to_ne_bytes();
        }
        out
    }

    /// The request in `bytes`.
    #[must_use]
    pub fn decode(bytes: &[u8; REQUEST_SIZE]) -> Self {
        let mut words = [0i64; 1 + MAX_ARGS];
        let (chunks, _) = bytes.as_chunks::<8>();
        for (word, chunk) in words.iter_mut().zip(chunks) {
            *word = i64::from_ne_bytes(*chunk);
        }
        let [id, args @ ..] = words;
        Self { id, args }
    }
}

/// Encodes a reply.
#[must_use]
pub const fn encode_reply(value: i64) -> [u8; REPLY_SIZE] {
    value.to_ne_bytes()
}

/// Decodes a reply.
#[must_use]
pub const fn decode_reply(bytes: [u8; REPLY_SIZE]) -> i64 {
    i64::from_ne_bytes(bytes)
}

/// Stopping a thread from outside (`thread.cpp:thread_suspend_thread`,
/// which sends it `SIGSTOP`; `signal.cpp:handle_signals` then suspends it
/// until `thread_resume_thread`'s `SIGNAL_CONTINUE_THREAD`).
///
/// Linux stops whole processes, never one thread, so the thread stops
/// itself: the server sends it the request signal (`SIGREQUEST`) with a
/// value (`si_value`, `SI_QUEUE`) that [`decode`](stop::decode) reads as
/// an [`Order`](stop::Order), and the loader's handler waits, on that
/// thread, until it has been continued. A plain request comes with no
/// value (`SI_USER`), so the two cannot be confused.
///
/// Each stop carries a generation, from one counter of the server's that
/// only grows; a continue carries the generation of the last stop it
/// ends. The thread keeps the greatest generation it was continued for,
/// and a stop whose generation is not above it is over already. Two
/// signals of the same number are delivered in the order they were sent,
/// but a stop and a continue can be sent by two callers at once; with the
/// generations, the order they arrive in does not matter.
///
/// The thread cannot tell who sent an order: `si_pid` is what the sender
/// wrote (`rt_sigqueueinfo`), so any process of the same host user can
/// forge one. It gains nothing, since such a process can already `SIGSTOP`
/// or `SIGKILL` the whole guest process (HARDENING.md R2d).
pub mod stop {
    /// The tag of a stop, in the top two bits.
    const STOP: u64 = 1 << 62;
    /// The tag of a continue.
    const CONTINUE: u64 = 2 << 62;
    const TAG: u64 = 3 << 62;

    /// The largest generation: the counter would take centuries to get
    /// there at a stop per nanosecond.
    pub const MAX_GENERATION: u64 = !TAG;

    /// What a valued request signal tells the thread.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Order {
        /// Stop until continued for this generation or a later one.
        Stop(u64),
        /// Every stop up to this generation is over.
        Continue(u64),
    }

    /// The value of `order`, `None` for a generation above
    /// [`MAX_GENERATION`] or 0 (no stop has generation 0).
    #[must_use]
    pub const fn encode(order: Order) -> Option<u64> {
        let (tag, generation) = match order {
            Order::Stop(generation) => (STOP, generation),
            Order::Continue(generation) => (CONTINUE, generation),
        };
        if generation == 0 || generation > MAX_GENERATION {
            return None;
        }
        Some(tag | generation)
    }

    /// The order in `value`, `None` if it is none.
    #[must_use]
    pub const fn decode(value: u64) -> Option<Order> {
        let generation = value & !TAG;
        if generation == 0 {
            return None;
        }
        match value & TAG {
            STOP => Some(Order::Stop(generation)),
            CONTINUE => Some(Order::Continue(generation)),
            _ => None,
        }
    }

    /// Whether a stop of `generation` is over for a thread continued up to
    /// `continued`.
    #[must_use]
    pub const fn is_over(generation: u64, continued: u64) -> bool {
        generation <= continued
    }

    /// What one thread knows of its stops, kept by its handler: the
    /// greatest generation it was continued for, and the generation the
    /// wait under way (the outermost handler's) ends at.
    ///
    /// A stop that comes during that wait is recorded for it, and its own
    /// handler returns at once: a repeated suspension has no effect on a
    /// suspended thread (`signal.cpp:handle_signals` suspends it once),
    /// and handler frames never pile up on the thread's stack.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct Stops {
        continued: u64,
        waiting: u64,
    }

    impl Stops {
        /// A thread that was never stopped.
        #[must_use]
        pub const fn new() -> Self {
            Self {
                continued: 0,
                waiting: 0,
            }
        }

        /// A stop of `generation` comes: whether its handler is to wait
        /// (no wait is under way, and it is not over), or to return.
        pub const fn stop(&mut self, generation: u64) -> bool {
            if is_over(generation, self.continued) {
                return false;
            }
            if self.waiting != 0 {
                if generation > self.waiting {
                    self.waiting = generation;
                }
                return false;
            }
            self.waiting = generation;
            true
        }

        /// A continue for `generation` comes.
        pub const fn continued(&mut self, generation: u64) {
            if generation > self.continued {
                self.continued = generation;
            }
        }

        /// Whether the wait under way is over; if so, it ends.
        pub const fn wait_over(&mut self) -> bool {
            if is_over(self.waiting, self.continued) {
                self.waiting = 0;
                return true;
            }
            false
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{MAX_GENERATION, Order, Stops, decode, encode, is_over};

        #[test]
        fn orders_round_trip_and_nothing_else_decodes() {
            for order in [
                Order::Stop(1),
                Order::Continue(1),
                Order::Stop(MAX_GENERATION),
                Order::Continue(12345),
            ] {
                assert_eq!(encode(order).and_then(decode), Some(order));
            }
            assert_eq!(encode(Order::Stop(0)), None);
            assert_eq!(encode(Order::Stop(MAX_GENERATION + 1)), None);
            assert_eq!(decode(0), None);
            assert_eq!(decode(7), None);
            assert_eq!(decode(u64::MAX), None);
            assert_eq!(decode(1 << 62), None);
        }

        /// 10 000 stops while one waits: none waits again; one continue
        /// for the last ends the wait, and the next stop waits anew.
        #[test]
        fn stops_during_a_wait_do_not_wait_again() {
            let mut stops = Stops::new();
            assert!(stops.stop(1));
            for generation in 2..=10_000 {
                assert!(!stops.stop(generation));
            }
            assert!(!stops.wait_over());
            stops.continued(9_999);
            assert!(!stops.wait_over(), "the last stop is not continued yet");
            stops.continued(10_000);
            assert!(stops.wait_over());
            // An old stop that comes late is over; a new one waits.
            assert!(!stops.stop(5));
            assert!(stops.stop(10_001));
            // A continue that comes before its stop.
            stops.continued(10_002);
            assert!(stops.wait_over());
            assert!(!stops.stop(10_002));
        }

        #[test]
        fn a_stop_is_over_once_continued_for_it_or_later() {
            assert!(!is_over(2, 1));
            assert!(is_over(2, 2));
            assert!(is_over(2, 3));
        }
    }
}
