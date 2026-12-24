//! The loader's side of the server protocol (`loader_servercalls.cpp`,
//! `loader_requests.cpp`; ARCHITECTURE.md §21, §25).
//!
//! - A call is one request and one reply on the thread's connection.
//!   Both sides number a connection's calls; an interruption names its call
//!   (`interrupt_call`), sent on a connection of its own.
//! - When the reply's read is interrupted by a handler without
//!   `SA_RESTART`, the server is told and the reply read on ([`call`]).
//! - A request from the server (`SIGREQUEST`) is acknowledged on a new
//!   connection for the target thread, read, handled, and answered
//!   ([`LoaderRequest`]).

use hyclone_proto::{REPLY_SIZE, Request, ServercallId};

/// The status a servercall returns when the server cannot be reached:
/// `HAIKU_POSIX_ENOSYS`, as the C++ loader.
pub const NO_SERVER: i64 = haiku_abi::HAIKU_POSIX_ENOSYS as i64;

/// How a part of a reply was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Received {
    /// The bytes asked for came in (some of them, `n`).
    Bytes(usize),
    /// A signal handler without `SA_RESTART` interrupted the read.
    Interrupted,
    /// The connection failed or closed.
    Failed,
}

/// A connection to the server.
pub trait Transport {
    /// Writes all of `bytes`, retrying after interruptions.
    fn send(&mut self, bytes: &[u8]) -> bool;
    /// One read into `buf`.
    fn receive(&mut self, buf: &mut [u8]) -> Received;
    /// Tells the server that call `call` of this connection was
    /// interrupted (a kill when `kill`), on a connection of its own.
    fn interrupt(&mut self, call: u64, kill: bool);
}

/// A connection's call count: the number of the call in progress, which an
/// interruption names.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Calls(pub u64);

/// Makes one call: sends `request` (counted), then reads the reply,
/// telling the server each time a handler interrupts the read. `None` when
/// the connection failed.
pub fn call<T: Transport>(transport: &mut T, calls: &mut Calls, request: &Request) -> Option<i64> {
    calls.0 = calls.0.saturating_add(1);
    if !transport.send(&request.encode()) {
        return None;
    }
    let mut reply = [0u8; REPLY_SIZE];
    let mut got = 0usize;
    while got < REPLY_SIZE {
        match transport.receive(reply.get_mut(got..)?) {
            Received::Bytes(0) | Received::Failed => return None,
            Received::Bytes(n) => got = got.checked_add(n)?,
            Received::Interrupted => transport.interrupt(calls.0, false),
        }
    }
    Some(hyclone_proto::decode_reply(reply))
}

/// Whether a caught signal ends the server's wait in `call`: the calls the
/// kernel makes wait with `B_CAN_INTERRUPT` (`sem.cpp:_user_acquire_sem`,
/// `_user_acquire_sem_etc`; `port.cpp:_user_port_buffer_size_etc`,
/// `_user_read_port_etc`, `_user_write_port_etc`,
/// `_user_get_port_message_info_etc`; `thread.cpp:_user_block_thread`;
/// `wait_for_objects.cpp:_user_wait_for_objects`), which the server makes
/// interruptible too. In every other call a signal does not end the wait
/// (`thread.h:thread_is_interrupted`: `send_data` and `receive_data` wait
/// with `B_KILL_CAN_INTERRUPT`, `thread.cpp:_user_send_data`,
/// `_user_receive_data`; the rest wait for nothing or for the server
/// alone), and its handler runs once the call returns
/// (`signal.cpp:handle_signals`).
pub fn signals_interrupt(call: ServercallId) -> bool {
    use ServercallId as C;
    matches!(
        call,
        C::AcquireSem
            | C::AcquireSemEtc
            | C::PortBufferSizeEtc
            | C::ReadPortEtc
            | C::WritePortEtc
            | C::GetPortMessageInfoEtc
            | C::BlockThread
            | C::WaitForObjects
    )
}

/// A request for `call` with up to six arguments, the rest zero.
pub fn request(call: ServercallId, args: &[i64]) -> Request {
    let mut words = [0i64; hyclone_proto::MAX_ARGS];
    for (word, arg) in words.iter_mut().zip(args) {
        *word = *arg;
    }
    Request::new(call, words)
}

/// `interrupt_call(pid, tid, call, flags)` for call `call` of the thread's
/// connection at `level` (0: the primary one; else the secondary
/// connection of that level): bit 0 of the flags is the kill, bits 8 to 15
/// the level.
pub fn interrupt_request(pid: i32, tid: i32, call: u64, kill: bool, level: u8) -> Request {
    request(
        ServercallId::InterruptCall,
        &[
            pid.into(),
            tid.into(),
            i64::try_from(call).unwrap_or(i64::MAX),
            i64::from(kill) | (i64::from(level) << 8),
        ],
    )
}

/// The largest request the loader takes from the server. The server's
/// requests are 24 bytes at most; a larger one is refused before anything
/// is read.
pub const MAX_LOADER_REQUEST: usize = 64;

/// `REQUEST_ID_transfer_area`.
pub const REQUEST_TRANSFER_AREA: i32 = 0;
/// `REQUEST_ID_install_team_debugger`.
pub const REQUEST_INSTALL_TEAM_DEBUGGER: i32 = 1;

/// A request from the server (`requests.h`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoaderRequest {
    /// `TransferAreaRequestArgs`: map the transferred area `transferred`,
    /// a copy of `base`, at `address` as `address_spec` says.
    TransferArea {
        /// The new area's id.
        transferred: i32,
        /// The area it copies.
        base: i32,
        /// How `address` is meant.
        address_spec: u32,
        /// The address asked for.
        address: usize,
    },
    /// `InstallTeamDebuggerRequestArgs`.
    InstallTeamDebugger {
        /// The debugger's team.
        team: i32,
        /// The debugger's port.
        port: i32,
    },
}

fn i32_at(bytes: &[u8], at: usize) -> Option<i32> {
    Some(i32::from_ne_bytes(
        bytes.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

impl LoaderRequest {
    /// Parses a request's bytes; `None` for an unknown or short one.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        match i32_at(bytes, 0)? {
            REQUEST_TRANSFER_AREA => Some(Self::TransferArea {
                transferred: i32_at(bytes, 4)?,
                base: i32_at(bytes, 8)?,
                address_spec: u32::from_ne_bytes(bytes.get(12..16)?.try_into().ok()?),
                address: usize::from_ne_bytes(bytes.get(16..24)?.try_into().ok()?),
            }),
            REQUEST_INSTALL_TEAM_DEBUGGER => Some(Self::InstallTeamDebugger {
                team: i32_at(bytes, 4)?,
                port: i32_at(bytes, 8)?,
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, reason = "test code")]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    #[derive(Default)]
    struct Script {
        sent: Vec<Vec<u8>>,
        reads: VecDeque<Result<Vec<u8>, Received>>,
        interrupts: Vec<(u64, bool)>,
    }

    impl Transport for Script {
        fn send(&mut self, bytes: &[u8]) -> bool {
            self.sent.push(bytes.to_vec());
            true
        }
        fn receive(&mut self, buf: &mut [u8]) -> Received {
            match self.reads.pop_front() {
                Some(Ok(bytes)) => {
                    buf[..bytes.len()].copy_from_slice(&bytes);
                    Received::Bytes(bytes.len())
                }
                Some(Err(r)) => r,
                None => Received::Failed,
            }
        }
        fn interrupt(&mut self, call: u64, kill: bool) {
            self.interrupts.push((call, kill));
        }
    }

    #[test]
    fn an_interrupted_read_tells_the_server_and_reads_on() {
        let mut t = Script::default();
        let reply = 7i64.to_ne_bytes();
        t.reads.push_back(Ok(reply[..3].to_vec()));
        t.reads.push_back(Err(Received::Interrupted));
        t.reads.push_back(Ok(reply[3..].to_vec()));
        let mut calls = Calls(4);
        let r = call(
            &mut t,
            &mut calls,
            &request(ServercallId::GetServerPid, &[]),
        );
        assert_eq!(r, Some(7));
        assert_eq!(calls, Calls(5));
        assert_eq!(t.interrupts, vec![(5, false)]);
        assert_eq!(t.sent.len(), 1);
    }

    #[test]
    fn only_the_kernels_interruptible_calls_let_handlers_run() {
        let calls: Vec<ServercallId> = (0..hyclone_proto::SERVERCALLS.len())
            .filter_map(|id| ServercallId::from_raw(i64::try_from(id).ok()?))
            .collect();
        assert_eq!(calls.len(), hyclone_proto::SERVERCALLS.len());
        let interruptible: Vec<&str> = calls
            .iter()
            .copied()
            .filter(|&call| signals_interrupt(call))
            .map(|call| call.info().name)
            .collect();
        assert_eq!(
            interruptible,
            [
                "port_buffer_size_etc",
                "read_port_etc",
                "write_port_etc",
                "get_port_message_info_etc",
                "acquire_sem",
                "acquire_sem_etc",
                "block_thread",
                "wait_for_objects",
            ]
        );
        // Every call whose timeout a restart keeps waits interruptibly.
        for &call in &calls {
            if crate::timeout::timeout_arguments(call).is_some() {
                assert!(signals_interrupt(call), "{}", call.info().name);
            }
        }
    }

    #[test]
    fn an_interruption_names_its_connection() {
        let r = interrupt_request(5, 6, 7, true, 2);
        assert_eq!(r.args[..4], [5, 6, 7, 0x201]);
        assert_eq!(interrupt_request(5, 6, 7, false, 0).args[3], 0);
    }

    #[test]
    fn a_closed_connection_fails_the_call() {
        let mut t = Script::default();
        t.reads.push_back(Ok(vec![1, 2]));
        assert_eq!(
            call(
                &mut t,
                &mut Calls(0),
                &request(ServercallId::GetServerPid, &[])
            ),
            None
        );
    }

    #[test]
    fn requests_parse() {
        let mut b = vec![0u8; 24];
        b[4..8].copy_from_slice(&3i32.to_ne_bytes());
        b[8..12].copy_from_slice(&4i32.to_ne_bytes());
        b[12..16].copy_from_slice(&1u32.to_ne_bytes());
        b[16..24].copy_from_slice(&0x1000usize.to_ne_bytes());
        assert_eq!(
            LoaderRequest::parse(&b),
            Some(LoaderRequest::TransferArea {
                transferred: 3,
                base: 4,
                address_spec: 1,
                address: 0x1000
            })
        );
        b[0..4].copy_from_slice(&1i32.to_ne_bytes());
        assert_eq!(
            LoaderRequest::parse(&b[..12]),
            Some(LoaderRequest::InstallTeamDebugger { team: 3, port: 4 })
        );
        b[0..4].copy_from_slice(&9i32.to_ne_bytes());
        assert_eq!(LoaderRequest::parse(&b), None);
        assert_eq!(LoaderRequest::parse(&b[..2]), None);
    }
}
