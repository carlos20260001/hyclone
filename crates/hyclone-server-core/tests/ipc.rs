//! Ports and semaphores over a real socket (R2a): this test process is the
//! guest, authenticated by the kernel like any client, and the server reads
//! and writes its memory.

use std::{
    io::{Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use haiku_abi::{
    B_ABSOLUTE_TIMEOUT, B_BAD_ADDRESS, B_BAD_PORT_ID, B_BAD_SEM_ID, B_BAD_TEAM_ID, B_BAD_VALUE,
    B_NAME_NOT_FOUND, B_RELATIVE_TIMEOUT, B_TIMED_OUT, B_TIMEOUT, B_WOULD_BLOCK, haiku_port_info,
    haiku_port_message_info,
};
use hyclone_proto::{REPLY_SIZE, Request, ServercallId as Call, decode_reply};
use hyclone_server_core::{MAX_MESSAGE_SIZE, Server};

/// A server on a fresh socket, served on its own thread.
struct Harness {
    dir: PathBuf,
    path: PathBuf,
}

impl Harness {
    fn new() -> Self {
        Self::with_workers(4)
    }

    /// A server that runs at most `workers` calls at once.
    fn with_workers(workers: usize) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hcipc-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s");
        let listener = UnixListener::bind(&path).unwrap();
        let server = Arc::new(Server::new(workers));
        thread::spawn(move || server.serve(&listener));
        Self { dir, path }
    }

    fn client(&self) -> Client {
        Client::connect(&self.path)
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// One guest thread's connection.
struct Client(UnixStream);

fn pid() -> i64 {
    i64::from(std::process::id())
}

fn tid() -> i64 {
    // SAFETY: gettid has no preconditions and cannot fail.
    i64::from(unsafe { libc::gettid() })
}

/// Now on the monotonic clock, in microseconds (the guest's system_time).
fn system_time() -> i64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid, writable timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut now) };
    now.tv_sec * 1_000_000 + now.tv_nsec / 1000
}

/// A local address the server only reads, as the guest passes pointers.
/// Exposed: the server reaches the memory through it.
fn address<T: ?Sized>(value: &T) -> i64 {
    i64::try_from(std::ptr::from_ref(value).cast::<u8>().expose_provenance()).unwrap()
}

/// A local address the server writes.
fn address_mut<T: ?Sized>(value: &mut T) -> i64 {
    i64::try_from(std::ptr::from_mut(value).cast::<u8>().expose_provenance()).unwrap()
}

fn length(bytes: &[u8]) -> i64 {
    i64::try_from(bytes.len()).unwrap()
}

impl Client {
    fn connect(path: &Path) -> Self {
        let mut client = Self(UnixStream::connect(path).unwrap());
        assert_eq!(client.call(Call::Connect, &[pid(), tid()]), 0);
        client
    }

    fn call(&mut self, call: Call, args: &[i64]) -> i64 {
        let mut words = [0i64; 6];
        words[..args.len()].copy_from_slice(args);
        self.0
            .write_all(&Request::new(call, words).encode())
            .unwrap();
        let mut reply = [0u8; REPLY_SIZE];
        self.0.read_exact(&mut reply).unwrap();
        decode_reply(reply)
    }

    fn create_sem(&mut self, count: i64, name: &[u8]) -> i64 {
        self.call(Call::CreateSem, &[count, address(name), length(name)])
    }

    fn create_port(&mut self, capacity: i64, name: &[u8]) -> i64 {
        self.call(Call::CreatePort, &[capacity, address(name), length(name)])
    }

    fn find_port(&mut self, name: &[u8]) -> i64 {
        self.call(Call::FindPort, &[address(name), length(name)])
    }

    fn sem_count(&mut self, sem: i64) -> i64 {
        let mut count = -99i32;
        assert_eq!(
            self.call(Call::GetSemCount, &[sem, address_mut(&mut count)]),
            0
        );
        i64::from(count)
    }

    fn write_port(&mut self, port: i64, code: i64, data: &[u8], flags: u32, timeout: i64) -> i64 {
        self.call(
            Call::WritePortEtc,
            &[
                port,
                code,
                address(data),
                length(data),
                i64::from(flags),
                timeout,
            ],
        )
    }
}

fn err(code: i32) -> i64 {
    i64::from(code)
}

#[test]
fn a_semaphore_counts_and_is_deleted_by_its_owner() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let sem = guest.create_sem(2, b"counter");
    assert!(sem > 0, "create_sem: {sem}");
    assert_eq!(guest.call(Call::GetSystemSemCount, &[]), 1);
    assert_eq!(guest.sem_count(sem), 2);

    // Three units are not there: no wait, B_WOULD_BLOCK; a past absolute
    // moment, B_TIMED_OUT.
    let relative = i64::from(B_RELATIVE_TIMEOUT);
    let absolute = i64::from(B_ABSOLUTE_TIMEOUT);
    assert_eq!(
        guest.call(Call::AcquireSemEtc, &[sem, 3, relative, 0]),
        err(B_WOULD_BLOCK)
    );
    assert_eq!(
        guest.call(Call::AcquireSemEtc, &[sem, 3, absolute, 1]),
        err(B_TIMED_OUT)
    );
    // A negative relative timeout does not wait either
    // (`sem.cpp:switch_sem_etc`).
    assert_eq!(
        guest.call(Call::AcquireSemEtc, &[sem, 3, relative, -5]),
        err(B_WOULD_BLOCK)
    );
    // Both flags at once, or a zero count: refused. B_CAN_INTERRUPT is
    // accepted, as the system's `_user_acquire_sem_etc` sets it anyway.
    assert_eq!(
        guest.call(Call::AcquireSemEtc, &[sem, 1, relative | absolute, 0]),
        err(B_BAD_VALUE)
    );
    assert_eq!(
        guest.call(Call::AcquireSemEtc, &[sem, 0, 0, 0]),
        err(B_BAD_VALUE)
    );
    assert_eq!(guest.call(Call::AcquireSemEtc, &[sem, 1, 1, 0]), 0);
    assert_eq!(guest.sem_count(sem), 1);
    assert_eq!(guest.call(Call::ReleaseSem, &[sem]), 0);

    assert_eq!(guest.call(Call::AcquireSem, &[sem]), 0);
    assert_eq!(guest.sem_count(sem), 1);
    assert_eq!(guest.call(Call::ReleaseSemEtc, &[sem, 4, 2]), 0);
    assert_eq!(guest.sem_count(sem), 5);
    // B_RELEASE_ALL with nobody waiting releases nothing; so does
    // B_RELEASE_IF_WAITING_ONLY (`sem.cpp:release_sem_etc`).
    assert_eq!(guest.call(Call::ReleaseSemEtc, &[sem, 1, 8]), 0);
    assert_eq!(guest.call(Call::ReleaseSemEtc, &[sem, 1, 16]), 0);
    assert_eq!(guest.sem_count(sem), 5);
    assert_eq!(guest.call(Call::ReleaseSem, &[sem]), 0);
    assert_eq!(guest.sem_count(sem), 6);

    assert_eq!(guest.call(Call::DeleteSem, &[sem]), 0);
    assert_eq!(guest.call(Call::AcquireSem, &[sem]), err(B_BAD_SEM_ID));
    assert_eq!(guest.call(Call::DeleteSem, &[sem]), err(B_BAD_SEM_ID));
    assert_eq!(guest.call(Call::GetSystemSemCount, &[]), 0);
    assert_eq!(guest.create_sem(-1, b""), err(B_BAD_VALUE));
}

#[test]
fn a_bad_name_address_is_b_bad_address() {
    let harness = Harness::new();
    let mut guest = harness.client();
    assert_eq!(
        guest.call(Call::CreateSem, &[1, 8, 4]),
        err(haiku_abi::B_BAD_ADDRESS)
    );
    // A NULL name of length 0 is fine (monika sends that for no name).
    assert!(guest.call(Call::CreateSem, &[1, 0, 0]) > 0);
}

#[test]
fn an_absolute_timeout_waits_until_its_moment() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let sem = guest.create_sem(0, b"later");
    let start = Instant::now();
    let at = system_time() + 100_000;
    assert_eq!(
        guest.call(
            Call::AcquireSemEtc,
            &[sem, 1, i64::from(B_ABSOLUTE_TIMEOUT), at]
        ),
        err(B_TIMED_OUT)
    );
    assert!(start.elapsed() >= Duration::from_millis(90));
}

/// The system's `sem_acquire_test1`, over the socket: with one unit, a
/// waiter for 2 holds up a later waiter for 1, and `get_sem_count` reports
/// minus what they wait for (`sem.cpp:switch_sem_etc`, `get_sem_count`).
#[test]
fn semaphore_waiters_queue_in_order() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let sem = guest.create_sem(1, b"fifo");
    let waiter = |count: i64| {
        let path = harness.path.clone();
        thread::spawn(move || Client::connect(&path).call(Call::AcquireSemEtc, &[sem, count, 0, 0]))
    };
    let first = waiter(2);
    thread::sleep(Duration::from_millis(50));
    let second = waiter(1);
    thread::sleep(Duration::from_millis(50));
    let third = waiter(2);
    thread::sleep(Duration::from_millis(50));
    assert_eq!(guest.sem_count(sem), -4);
    assert!(!second.is_finished(), "a later waiter went first");
    assert_eq!(guest.call(Call::ReleaseSemEtc, &[sem, 1, 0]), 0);
    assert_eq!(first.join().unwrap(), 0);
    assert_eq!(guest.sem_count(sem), -3);
    // B_RELEASE_ALL serves everyone left.
    assert_eq!(guest.call(Call::ReleaseSemEtc, &[sem, 0, 8]), 0);
    assert_eq!(second.join().unwrap(), 0);
    assert_eq!(third.join().unwrap(), 0);
    assert_eq!(guest.sem_count(sem), 0);
}

/// Units left over by a release wake nobody until the next release, and a
/// newcomer does not take them ahead of the queue (`sem.cpp:release_sem_etc`
/// hands out only that call's units; `switch_sem_etc` takes units only
/// while the count, which the queued waiters have lowered, stays >= 0).
#[test]
fn leftover_units_wait_for_the_next_release() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let sem = guest.create_sem(1, b"left");
    let waiter = |count: i64| {
        let path = harness.path.clone();
        thread::spawn(move || Client::connect(&path).call(Call::AcquireSemEtc, &[sem, count, 0, 0]))
    };
    let first = waiter(2);
    thread::sleep(Duration::from_millis(50));
    let second = waiter(1);
    thread::sleep(Duration::from_millis(50));
    assert_eq!(guest.sem_count(sem), -2);
    // 1 free + 2 released: the waiter for 2 takes the 2 released; the free
    // unit stays, and the waiter for 1 keeps waiting.
    assert_eq!(guest.call(Call::ReleaseSemEtc, &[sem, 2, 0]), 0);
    assert_eq!(first.join().unwrap(), 0);
    thread::sleep(Duration::from_millis(50));
    assert!(!second.is_finished(), "left-over units woke a waiter");
    assert_eq!(guest.sem_count(sem), 0);
    // A newcomer does not take the left-over unit ahead of the queue.
    assert_eq!(
        guest.call(
            Call::AcquireSemEtc,
            &[sem, 1, i64::from(B_RELATIVE_TIMEOUT), 0]
        ),
        err(B_WOULD_BLOCK)
    );
    assert_eq!(guest.call(Call::ReleaseSem, &[sem]), 0);
    assert_eq!(second.join().unwrap(), 0);
    assert_eq!(guest.sem_count(sem), 1);
}

#[test]
fn a_blocked_acquire_wakes_on_release_and_on_delete() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let sem = guest.create_sem(0, b"gate");

    let path = harness.path.clone();
    let waiter = thread::spawn(move || {
        let mut other = Client::connect(&path);
        let first = other.call(Call::AcquireSem, &[sem]);
        let second = other.call(Call::AcquireSem, &[sem]);
        (first, second)
    });
    thread::sleep(Duration::from_millis(50));
    assert_eq!(guest.call(Call::ReleaseSem, &[sem]), 0);
    thread::sleep(Duration::from_millis(50));
    assert_eq!(guest.call(Call::DeleteSem, &[sem]), 0);
    assert_eq!(waiter.join().unwrap(), (0, err(B_BAD_SEM_ID)));
}

#[test]
fn a_port_carries_messages_and_describes_itself() {
    let harness = Harness::new();
    let mut guest = harness.client();
    assert_eq!(guest.create_port(0, b"p"), err(B_BAD_VALUE));
    assert_eq!(guest.create_port(4097, b"p"), err(B_BAD_VALUE));
    let port = guest.create_port(2, b"mailbox");
    assert!(port > 0, "create_port: {port}");
    assert_eq!(guest.find_port(b"mailbox"), port);
    assert_eq!(guest.find_port(b"mail"), err(B_NAME_NOT_FOUND));
    assert_eq!(guest.find_port(&[b'x'; 40]), err(B_NAME_NOT_FOUND));

    let timeout = B_TIMEOUT;
    assert_eq!(guest.write_port(port, 7, b"hello", 0, 0), 0);
    // An empty message from a real buffer: an empty literal's address is
    // dangling (1), below any user address, which port.cpp:_user_write_port_etc
    // refuses with B_BAD_ADDRESS whatever the size.
    assert_eq!(guest.write_port(port, 8, &b"hello"[..0], 0, 0), 0);
    // write_port from address 1 with size 0: not NULL, so it must be a
    // user address (port.cpp:_user_write_port_etc), and is not.
    assert_eq!(
        guest.call(Call::WritePortEtc, &[port, 8, 1, 0, 0, 0]),
        err(B_BAD_ADDRESS)
    );
    // Full: no wait, then a short one.
    assert_eq!(
        guest.write_port(port, 9, b"x", timeout, 0),
        err(B_WOULD_BLOCK)
    );
    assert_eq!(
        guest.write_port(port, 9, b"x", timeout, 1000),
        err(B_TIMED_OUT)
    );
    assert_eq!(guest.call(Call::PortCount, &[port]), 2);
    assert_eq!(guest.call(Call::PortBufferSizeEtc, &[port, 0, 0]), 5);

    // SAFETY: plain C structures; all zeroes is a valid value.
    let mut info: haiku_port_info = unsafe { std::mem::zeroed() };
    assert_eq!(
        guest.call(Call::GetPortInfo, &[port, address_mut(&mut info)]),
        0
    );
    assert_eq!(i64::from(info.port), port);
    assert_eq!(i64::from(info.team), pid());
    assert_eq!(info.capacity, 2);
    assert_eq!(info.queue_count, 2);
    assert_eq!(info.total_count, 0);
    assert_eq!(&info.name[..8], b"mailbox\0".map(|b| b.cast_signed()));

    // SAFETY: as above.
    let mut message: haiku_port_message_info = unsafe { std::mem::zeroed() };
    let size = i64::try_from(size_of::<haiku_port_message_info>()).unwrap();
    assert_eq!(
        guest.call(
            Call::GetPortMessageInfoEtc,
            &[port, address_mut(&mut message), size - 1, 0, 0]
        ),
        err(B_BAD_VALUE)
    );
    assert_eq!(
        guest.call(
            Call::GetPortMessageInfoEtc,
            &[port, address_mut(&mut message), size, 0, 0]
        ),
        0
    );
    assert_eq!(message.size, 5);
    assert_eq!(i64::from(message.sender_team), pid());

    // A short buffer gets the start of the message.
    let mut code = 0i32;
    let mut buffer = [0u8; 3];
    assert_eq!(
        guest.call(
            Call::ReadPortEtc,
            &[
                port,
                address_mut(&mut code),
                address_mut(&mut buffer),
                3,
                0,
                0
            ]
        ),
        3
    );
    assert_eq!((code, &buffer), (7, b"hel"));
    assert_eq!(
        guest.call(
            Call::ReadPortEtc,
            &[
                port,
                address_mut(&mut code),
                address_mut(&mut buffer),
                3,
                0,
                0
            ]
        ),
        0
    );
    assert_eq!(code, 8);
    assert_eq!(
        guest.call(
            Call::ReadPortEtc,
            &[
                port,
                address_mut(&mut code),
                address_mut(&mut buffer),
                3,
                i64::from(timeout),
                0
            ]
        ),
        err(B_WOULD_BLOCK)
    );

    // Closed: no more writes, but what is queued can still be read.
    assert_eq!(guest.write_port(port, 1, b"last", 0, 0), 0);
    assert_eq!(guest.call(Call::ClosePort, &[port]), 0);
    // Again: the system's `port.cpp:close_port` succeeds.
    assert_eq!(guest.call(Call::ClosePort, &[port]), 0);
    assert_eq!(guest.write_port(port, 1, b"more", 0, 0), err(B_BAD_PORT_ID));
    assert_eq!(guest.call(Call::PortCount, &[port]), 1);
    assert_eq!(guest.call(Call::PortBufferSizeEtc, &[port, 0, 0]), 4);
    let mut code = 0i32;
    let mut buffer = [0u8; 8];
    let mut read = |guest: &mut Client| {
        guest.call(
            Call::ReadPortEtc,
            &[
                port,
                address_mut(&mut code),
                address_mut(&mut buffer),
                8,
                0,
                0,
            ],
        )
    };
    assert_eq!(read(&mut guest), 4);
    // Closed and empty: no wait (`port.cpp:read_port_etc`,
    // `_get_port_message_info_etc`).
    assert_eq!(read(&mut guest), err(B_BAD_PORT_ID));
    assert_eq!(
        guest.call(Call::PortBufferSizeEtc, &[port, 0, 0]),
        err(B_BAD_PORT_ID)
    );

    assert_eq!(guest.call(Call::DeletePort, &[port]), 0);
    assert_eq!(guest.call(Call::PortCount, &[port]), err(B_BAD_PORT_ID));
    assert_eq!(guest.find_port(b"mailbox"), err(B_NAME_NOT_FOUND));
}

/// `close_port` wakes a thread blocked in `read_port` and one blocked in
/// `port_buffer_size` with `B_BAD_PORT_ID` (`port.cpp:close_port`; the
/// system's `port_wakeup_test_6` and `_8`).
#[test]
fn closing_a_port_wakes_its_blocked_readers() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let port = guest.create_port(1, b"close");
    let reader = {
        let path = harness.path.clone();
        thread::spawn(move || {
            let mut other = Client::connect(&path);
            let mut code = 0i32;
            let mut buffer = [0u8; 8];
            other.call(
                Call::ReadPortEtc,
                &[
                    port,
                    address_mut(&mut code),
                    address_mut(&mut buffer),
                    8,
                    0,
                    0,
                ],
            )
        })
    };
    let looker = {
        let path = harness.path.clone();
        thread::spawn(move || Client::connect(&path).call(Call::PortBufferSizeEtc, &[port, 0, 0]))
    };
    thread::sleep(Duration::from_millis(50));
    assert_eq!(guest.call(Call::ClosePort, &[port]), 0);
    assert_eq!(reader.join().unwrap(), err(B_BAD_PORT_ID));
    assert_eq!(looker.join().unwrap(), err(B_BAD_PORT_ID));
}

/// A relative timeout below 0 does not wait: `B_WOULD_BLOCK`, as the
/// system's `port.cpp:read_port_etc` and `writev_port_etc` answer.
#[test]
fn a_negative_port_timeout_would_block() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let port = guest.create_port(1, b"neg");
    assert_eq!(
        guest.call(Call::PortBufferSizeEtc, &[port, i64::from(B_TIMEOUT), -5]),
        err(B_WOULD_BLOCK)
    );
    // Empty messages from a real buffer (an empty literal's address is
    // dangling, below any user address: port.cpp:_user_write_port_etc).
    let empty = &b"x"[..0];
    assert_eq!(guest.write_port(port, 1, empty, 0, 0), 0);
    assert_eq!(
        guest.write_port(port, 1, empty, B_TIMEOUT, -5),
        err(B_WOULD_BLOCK)
    );
}

#[test]
fn an_oversized_message_is_refused_before_it_is_read() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let port = guest.create_port(1, b"big");
    let too_big = i64::try_from(MAX_MESSAGE_SIZE + 1).unwrap();
    // A real buffer far smaller than the size: the size is refused before
    // anything is allocated or read (port.cpp:writev_port_etc checks
    // PORT_MAX_MESSAGE_SIZE before it copies).
    let small = [0u8; 16];
    assert_eq!(
        guest.call(
            Call::WritePortEtc,
            &[port, 1, address(&small), too_big, 0, 0]
        ),
        err(B_BAD_VALUE)
    );
    assert_eq!(
        guest.call(Call::WritePortEtc, &[port, 1, address(&small), -1, 0, 0]),
        err(B_BAD_VALUE)
    );
    // Address 8 is below any user address: port.cpp:_user_write_port_etc answers
    // B_BAD_ADDRESS before writev_port_etc looks at the size.
    assert_eq!(
        guest.call(Call::WritePortEtc, &[port, 1, 8, too_big, 0, 0]),
        err(B_BAD_ADDRESS)
    );
}

#[test]
fn a_blocked_reader_wakes_on_write_and_on_delete() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let port = guest.create_port(1, b"wake");
    let path = harness.path.clone();
    let reader = thread::spawn(move || {
        let mut other = Client::connect(&path);
        let mut code = 0i32;
        let mut buffer = [0u8; 8];
        let first = other.call(
            Call::ReadPortEtc,
            &[
                port,
                address_mut(&mut code),
                address_mut(&mut buffer),
                8,
                0,
                0,
            ],
        );
        let second = other.call(
            Call::ReadPortEtc,
            &[
                port,
                address_mut(&mut code),
                address_mut(&mut buffer),
                8,
                0,
                0,
            ],
        );
        (first, code, second)
    });
    thread::sleep(Duration::from_millis(50));
    assert_eq!(guest.write_port(port, 42, b"hi", 0, 0), 0);
    thread::sleep(Duration::from_millis(50));
    assert_eq!(guest.call(Call::DeletePort, &[port]), 0);
    assert_eq!(reader.join().unwrap(), (2, 42, err(B_BAD_PORT_ID)));
}

/// The highest address the system's kernel takes from userland
/// (`USER_TOP`, arch/x86/arch_kernel.h), which a host's main-thread stack
/// can lie above.
const SYSTEM_USER_TOP: usize = 0x7fff_ffdf_ffff;

/// Set in the child that [`a_port_message_can_come_from_the_main_stack`]
/// runs without address randomisation.
const STACK_CHILD: &str = "HYCLONE_IPC_STACK_CHILD";

/// Set to 1 where `setarch -R` cannot run, to accept
/// [`a_port_message_can_come_from_the_main_stack`] without its child.
const NO_PERSONALITY: &str = "HYCLONE_NO_PERSONALITY";

/// The end of this process's main-thread stack (`[stack]` in
/// /proc/self/maps).
fn main_stack_end() -> usize {
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    let line = maps.lines().find(|line| line.ends_with("[stack]")).unwrap();
    let range = line.split(' ').next().unwrap();
    let (_, end) = range.split_once('-').unwrap();
    usize::from_str_radix(end, 16).unwrap()
}

/// Writes a message from the last bytes of the main thread's stack (the
/// environment strings, readable): the guest's memory is laid out by
/// Linux, so its user addresses go up to TASK_SIZE, past the system's
/// USER_TOP. Returns the stack's end.
fn write_from_the_main_stack() -> usize {
    let harness = Harness::new();
    let mut guest = harness.client();
    let port = guest.create_port(1, b"stack");
    let end = main_stack_end();
    let buffer = i64::try_from(end - 8).unwrap();
    assert_eq!(
        guest.call(Call::WritePortEtc, &[port, 1, buffer, 8, 0, 0]),
        0,
        "a buffer at {:#x}",
        end - 8
    );
    end
}

/// A buffer on the main thread's stack is accepted, here and in a child
/// without address randomisation (`setarch -R`), whose stack ends at
/// TASK_SIZE, above the system's USER_TOP.
///
/// Where `setarch -R` cannot run (podman's default seccomp profile refuses
/// `personality(ADDR_NO_RANDOMIZE)`), the test fails: the case it is for
/// did not run. `tools/run-checks.sh stack` runs it with a profile that
/// allows the call. Setting [`NO_PERSONALITY`] to 1 accepts the shorter
/// test, this process's own stack only; nothing sets it for the gates or
/// CI.
#[test]
fn a_port_message_can_come_from_the_main_stack() {
    let end = write_from_the_main_stack();
    if std::env::var_os(STACK_CHILD).is_some() {
        assert!(end > SYSTEM_USER_TOP, "stack end {end:#x}, randomised?");
        return;
    }
    let setarch = std::process::Command::new("setarch")
        .args(["-R", "true"])
        .status();
    if !setarch.is_ok_and(|status| status.success()) {
        assert!(
            std::env::var_os(NO_PERSONALITY).is_some_and(|value| value == "1"),
            "setarch -R cannot run here (is personality(ADDR_NO_RANDOMIZE) refused \
             by a seccomp profile?), so a stack above the system's USER_TOP was not \
             tried. Run tools/run-checks.sh stack, or set {NO_PERSONALITY}=1 to try \
             this process's own stack only."
        );
        return;
    }
    let child = std::process::Command::new("setarch")
        .arg("-R")
        .arg(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_port_message_can_come_from_the_main_stack",
            "--test-threads=1",
        ])
        .env(STACK_CHILD, "1")
        .status()
        .unwrap();
    assert!(child.success(), "the child without randomisation: {child}");
}

#[test]
fn next_port_info_walks_every_port_of_a_team() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let ports = [
        guest.create_port(1, b"one"),
        guest.create_port(1, b"two"),
        guest.create_port(1, b"three"),
    ];
    let mut cookie = 0i32;
    let mut seen = Vec::new();
    loop {
        // SAFETY: a plain C structure; all zeroes is a valid value.
        let mut info: haiku_port_info = unsafe { std::mem::zeroed() };
        let status = guest.call(
            Call::GetNextPortInfo,
            &[pid(), address_mut(&mut cookie), address_mut(&mut info)],
        );
        if status != 0 {
            // port.cpp:_get_next_port_info: past the last port is
            // B_BAD_PORT_ID, and the cookie, an index, is left at 3.
            assert_eq!(status, err(B_BAD_PORT_ID));
            assert_eq!(cookie, 3);
            break;
        }
        seen.push(i64::from(info.port));
    }
    // All three, the last included.
    assert_eq!(seen, ports);
    assert_eq!(
        guest.call(
            Call::GetNextPortInfo,
            &[
                pid() + 1_000_000,
                address_mut(&mut cookie),
                address_mut(&mut cookie)
            ]
        ),
        err(B_BAD_TEAM_ID)
    );
}

#[test]
fn set_port_owner_needs_a_live_team() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let port = guest.create_port(1, b"owned");
    assert_eq!(guest.call(Call::SetPortOwner, &[port, pid()]), 0);
    assert_eq!(
        guest.call(Call::SetPortOwner, &[port, pid() + 1_000_000]),
        err(B_BAD_TEAM_ID)
    );
    assert_eq!(
        guest.call(Call::SetPortOwner, &[port + 99, pid()]),
        err(B_BAD_PORT_ID)
    );
}

#[test]
fn a_team_that_leaves_takes_its_objects_with_it() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let sem = guest.create_sem(0, b"held");
    let port = guest.create_port(1, b"left");
    assert!(sem > 0 && port > 0);

    // A second connection of the same team blocks on the semaphore.
    let path = harness.path.clone();
    let waiter = thread::spawn(move || {
        let mut other = Client::connect(&path);
        let result = other.call(Call::AcquireSem, &[sem]);
        // This thread is now the team's last: disconnecting it ends the team.
        other.call(Call::Disconnect, &[]);
        result
    });
    thread::sleep(Duration::from_millis(50));
    // The first thread leaves; the team lives on in the waiter.
    assert_eq!(guest.call(Call::Disconnect, &[]), 0);
    drop(guest);
    let mut probe = harness.client();
    assert_eq!(probe.find_port(b"left"), port);
    // The probe joined the team: release the waiter, then let both leave.
    assert_eq!(probe.call(Call::ReleaseSem, &[sem]), 0);
    assert_eq!(waiter.join().unwrap(), 0);
    assert_eq!(probe.call(Call::Disconnect, &[]), 0);
    drop(probe);

    // A new team (the same process, connecting again) finds nothing.
    let mut fresh = harness.client();
    assert_eq!(fresh.find_port(b"left"), err(B_NAME_NOT_FOUND));
    assert_eq!(fresh.call(Call::AcquireSem, &[sem]), err(B_BAD_SEM_ID));
    assert_eq!(fresh.call(Call::GetSystemSemCount, &[]), 0);
}

/// With one worker slot, a call blocked on a semaphore or a port must give
/// the slot back, or the call that would wake it never runs (antipattern
/// pass 15; docs/rust/HARDENING.md, R2a D items).
#[test]
fn one_worker_slot_does_not_wedge() {
    let harness = Harness::with_workers(1);
    let mut guest = harness.client();
    let sem = guest.create_sem(0, b"one-slot");
    let port = guest.create_port(1, b"one-slot");

    let path = harness.path.clone();
    let blocked = thread::spawn(move || {
        let mut other = Client::connect(&path);
        let acquired = other.call(Call::AcquireSem, &[sem]);
        let mut code = 0i32;
        let mut buffer = [0u8; 4];
        let read = other.call(
            Call::ReadPortEtc,
            &[
                port,
                address_mut(&mut code),
                address_mut(&mut buffer),
                4,
                0,
                0,
            ],
        );
        (acquired, read, code)
    });
    thread::sleep(Duration::from_millis(50));
    // Each of these needs the one slot while the other thread waits.
    assert_eq!(guest.call(Call::ReleaseSem, &[sem]), 0);
    thread::sleep(Duration::from_millis(50));
    assert_eq!(guest.write_port(port, 5, b"ping", 0, 0), 0);

    let (done_tx, done_rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let _ = done_tx.send(blocked.join().unwrap());
    });
    let result = done_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the blocked calls never finished: the server is wedged");
    assert_eq!(result, (0, 4, 5));
}

/// The same thread connecting again (a new image after `exec`, before the
/// old socket's end is seen): the old connection's end must not end the
/// team, nor delete what it owns.
#[test]
fn a_thread_that_reconnects_keeps_its_team() {
    let harness = Harness::new();
    let mut old = harness.client();
    let port = old.create_port(1, b"kept");
    let mut new = harness.client();
    assert_eq!(old.call(Call::Disconnect, &[]), 0);
    drop(old);
    assert_eq!(new.find_port(b"kept"), port);
    assert!(new.create_sem(1, b"still a team") > 0);
}
