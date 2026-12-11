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
