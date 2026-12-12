//! The port and semaphore servercalls against the C++ and the Rust server
//! (R2a's differential harness): the same request sequence, from this test
//! process as the guest, must give the same transcript from both, except
//! the steps listed in [`EXPECTED_DIFFERENCES`] (ARCHITECTURE.md §18).
//!
//! The C++ server is named by `HYCLONE_CXX_SERVER` (a built
//! `hyclone_server`); without it the test only checks that the Rust server
//! runs the sequence, and says the comparison was skipped.
//!
//! Ids differ by design (the C++ server counts from 0 and reuses freed
//! ids), so the transcript names them by order of appearance; this
//! process's pid is written `self`.

use std::{
    collections::HashMap,
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use haiku_abi::{
    B_ABSOLUTE_TIMEOUT, B_DO_NOT_RESCHEDULE, B_RELATIVE_TIMEOUT, B_TIMEOUT, haiku_port_info,
    haiku_port_message_info,
};
use hyclone_proto::{REPLY_SIZE, Request, ServercallId as Call, decode_reply};

/// Steps whose results differ on purpose, each one of ARCHITECTURE.md §18.
const EXPECTED_DIFFERENCES: &[&str] = &[
    // A message above 256 KiB is refused before its (bad) buffer is read.
    "write_port: 256 KiB + 1 at a bad address",
    // A release count of 0 is B_BAD_VALUE, as on the system.
    "release_sem_etc: count 0",
    // A count above INT32_MAX is B_BAD_VALUE; C++ makes it negative.
    "acquire_sem_etc: count 2^31",
    "get_sem_count: after the 2^31 acquire",
    // The team walk reports the last port of consecutive ids.
    "get_next_port_info: walk",
    // Deleting one of two same-named ports leaves the other findable.
    "find_port: twin after deleting the first",
    // A negative relative timeout: B_TIMED_OUT at once, as on ports; the
    // C++ server's semaphore never answers it.
    "acquire_sem_etc: negative relative",
];

/// A server process on its own runtime directory.
struct Running {
    child: Child,
    dir: PathBuf,
}

impl Running {
    fn start(binary: &Path, tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("hcdiff-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("prefix")).unwrap();
        std::fs::create_dir_all(dir.join("run")).unwrap();
        std::fs::set_permissions(dir.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
        let child = Command::new(binary)
            .arg("--foreground")
            .env("HPREFIX", dir.join("prefix"))
            .env("HYCLONE_RUNTIME_DIR", dir.join("run/hyclone"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // The server reads and writes this process's memory, which Yama
        // allows only to an ancestor, or to the tracer a process names: as
        // the loader does for guests (loader_servercalls.cpp), name it.
        let server = libc::c_ulong::from(child.id());
        // SAFETY: PR_SET_PTRACER takes a pid by value; no memory is passed.
        let named = unsafe { libc::prctl(libc::PR_SET_PTRACER, server, 0, 0, 0) };
        assert!(
            named == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EINVAL),
            "PR_SET_PTRACER failed"
        );
        let running = Self { child, dir };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !running.socket().exists() {
            assert!(
                Instant::now() < deadline,
                "{tag}: no socket at {}",
                running.socket().display()
            );
            thread::sleep(Duration::from_millis(20));
        }
        running
    }

    fn socket(&self) -> PathBuf {
        self.dir.join("run/hyclone/server.sock")
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn pid() -> i64 {
    i64::from(std::process::id())
}

fn tid() -> i64 {
    // SAFETY: gettid has no preconditions and cannot fail.
    i64::from(unsafe { libc::gettid() })
}

fn system_time() -> i64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid, writable timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut now) };
    now.tv_sec * 1_000_000 + now.tv_nsec / 1000
}

/// An address the server reads. Exposed: the server reaches the memory.
fn address<T: ?Sized>(value: &T) -> i64 {
    i64::try_from(std::ptr::from_ref(value).cast::<u8>().expose_provenance()).unwrap()
}

/// An address the server writes.
fn address_mut<T: ?Sized>(value: &mut T) -> i64 {
    i64::try_from(std::ptr::from_mut(value).cast::<u8>().expose_provenance()).unwrap()
}

fn length(bytes: &[u8]) -> i64 {
    i64::try_from(bytes.len()).unwrap()
}

/// What a step records when the server sends no reply in [`REPLY_WAIT`].
const NO_REPLY: i64 = i64::MIN;

/// How long a step waits for its reply. Every step of the sequence is
/// meant to answer at once (the blocking ones are woken by another
/// connection well within it).
const REPLY_WAIT: Duration = Duration::from_secs(5);

struct Client {
    stream: UnixStream,
    socket: PathBuf,
}

impl Client {
    fn open(socket: &Path) -> UnixStream {
        let stream = UnixStream::connect(socket).unwrap();
        stream.set_read_timeout(Some(REPLY_WAIT)).unwrap();
        stream
    }

    fn connect(socket: &Path) -> Self {
        let mut client = Self {
            stream: Self::open(socket),
            socket: socket.to_owned(),
        };
        assert_eq!(client.call(Call::Connect, &[pid(), tid()]), 0, "connect");
        client
    }

    /// The reply word, or [`NO_REPLY`]. After no reply, the connection is
    /// replaced by a new one (the old call may never end).
    fn call(&mut self, call: Call, args: &[i64]) -> i64 {
        let mut words = [0i64; 6];
        words[..args.len()].copy_from_slice(args);
        self.stream
            .write_all(&Request::new(call, words).encode())
            .unwrap();
        let mut reply = [0u8; REPLY_SIZE];
        if self.stream.read_exact(&mut reply).is_ok() {
            return decode_reply(reply);
        }
        self.stream = Self::open(&self.socket);
        let mut reconnect = [0u8; REPLY_SIZE];
        let mut words = [0i64; 6];
        words[0] = pid();
        words[1] = tid();
        self.stream
            .write_all(&Request::new(Call::Connect, words).encode())
            .unwrap();
        self.stream.read_exact(&mut reconnect).unwrap();
        assert_eq!(decode_reply(reconnect), 0, "reconnect");
        NO_REPLY
    }
}

/// A reply word as the transcript shows it.
fn word(value: i64) -> String {
    if value == NO_REPLY {
        format!("no reply in {} s", REPLY_WAIT.as_secs())
    } else {
        format!("{value:#x}")
    }
}

/// The record of one run: each step's label and result. Objects are named
/// by creation (`sem0`, `port1`, …), not by id value: the C++ server
/// reuses a freed id at once, the Rust server does not.
struct Transcript {
    steps: Vec<(&'static str, String)>,
    /// The name of the latest object created with each (is port, id).
    created: HashMap<(bool, i64), String>,
    /// Objects created so far.
    creates: usize,
}

impl Transcript {
    fn new() -> Self {
        Self {
            steps: Vec::new(),
            created: HashMap::new(),
            creates: 0,
        }
    }

    /// The name of the port with id `id`; an error code (negative) is
    /// kept as it is.
    fn id(&self, id: i64) -> String {
        if id < 0 {
            return format!("error {}", word(id));
        }
        self.created
            .get(&(true, id))
            .cloned()
            .unwrap_or_else(|| "an unknown port".to_owned())
    }

    fn team(team: i64) -> String {
        if team == pid() {
            "self".to_owned()
        } else {
            team.to_string()
        }
    }

    fn status(&mut self, label: &'static str, status: i64) {
        eprintln!("step {label}");
        self.steps.push((label, word(status)));
    }

    /// Records a create: a new name, or the error.
    fn created(&mut self, label: &'static str, id: i64, port: bool) -> i64 {
        let name = if id < 0 {
            format!("error {}", word(id))
        } else {
            let name = format!("{}{}", if port { "port" } else { "sem" }, self.creates);
            self.creates += 1;
            self.created.insert((port, id), name.clone());
            name
        };
        eprintln!("step {label}");
        self.steps.push((label, name));
        id
    }

    /// Records a lookup that returns a port id.
    fn found(&mut self, label: &'static str, id: i64) {
        let name = self.id(id);
        eprintln!("step {label}");
        self.steps.push((label, name));
    }

    fn note(&mut self, label: &'static str, text: String) {
        eprintln!("step {label}");
        self.steps.push((label, text));
    }
}

fn port_info(t: &mut Transcript, info: &haiku_port_info) -> String {
    let name: Vec<u8> = info
        .name
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c.cast_unsigned())
        .collect();
    format!(
        "port {} team {} name {:?} capacity {} queued {} read {}",
        t.id(i64::from(info.port)),
        Transcript::team(i64::from(info.team)),
        String::from_utf8_lossy(&name),
        info.capacity,
        info.queue_count,
        info.total_count
    )
}

/// The request sequence. Every step's result goes into the transcript.
#[expect(
    clippy::too_many_lines,
    reason = "one linear script reads best as one function"
)]
fn run(socket: &Path) -> Transcript {
    let mut t = Transcript::new();
    let mut g = Client::connect(socket);
    let relative = i64::from(B_RELATIVE_TIMEOUT);
    let absolute = i64::from(B_ABSOLUTE_TIMEOUT);
    let timeout = i64::from(B_TIMEOUT);

    // --- Semaphores
    let name = b"counter";
    let sem = g.call(Call::CreateSem, &[2, address(name), length(name)]);
    t.created("create_sem", sem, false);
    let mut count = -99i32;
    let s = g.call(Call::GetSemCount, &[sem, address_mut(&mut count)]);
    t.note("get_sem_count", format!("{} count {count}", word(s)));
    let s = g.call(Call::AcquireSemEtc, &[sem, 3, relative, 0]);
    t.status("acquire_sem_etc: 3 of 2, no wait", s);
    let s = g.call(Call::AcquireSemEtc, &[sem, 3, relative, 2000]);
    t.status("acquire_sem_etc: 3 of 2, 2 ms", s);
    let s = g.call(Call::AcquireSemEtc, &[sem, 3, absolute, 1]);
    t.status("acquire_sem_etc: absolute in the past", s);
    let s = g.call(
        Call::AcquireSemEtc,
        &[sem, 3, absolute, system_time() + 2000],
    );
    t.status("acquire_sem_etc: absolute 2 ms ahead", s);
    let s = g.call(Call::AcquireSemEtc, &[sem, 1, relative | absolute, 0]);
    t.status("acquire_sem_etc: both flags", s);
    let s = g.call(Call::AcquireSemEtc, &[sem, 1, 1, 0]);
    t.status("acquire_sem_etc: B_CAN_INTERRUPT", s);
    let s = g.call(Call::AcquireSemEtc, &[sem, 0, 0, 0]);
    t.status("acquire_sem_etc: count 0", s);
    let s = g.call(Call::AcquireSemEtc, &[sem + 1000, 1, 0, 0]);
    t.status("acquire_sem_etc: unknown id", s);
    let s = g.call(Call::AcquireSem, &[sem]);
    t.status("acquire_sem", s);
    let s = g.call(Call::AcquireSemEtc, &[sem, 1, relative, 0]);
    t.status("acquire_sem_etc: 1 of 1, no wait", s);
    let s = g.call(
        Call::ReleaseSemEtc,
        &[sem, 4, i64::from(B_DO_NOT_RESCHEDULE)],
    );
    t.status("release_sem_etc: 4", s);
    let s = g.call(Call::ReleaseSemEtc, &[sem, 1, 8]);
    t.status("release_sem_etc: B_RELEASE_ALL", s);
    let s = g.call(Call::ReleaseSemEtc, &[sem, 0, 0]);
    t.status("release_sem_etc: count 0", s);
    let s = g.call(Call::ReleaseSem, &[sem]);
    t.status("release_sem", s);
    let s = g.call(Call::GetSemCount, &[sem, address_mut(&mut count)]);
    t.note(
        "get_sem_count: after releases",
        format!("{} count {count}", word(s)),
    );
    let s = g.call(Call::AcquireSemEtc, &[sem, 1 << 31, relative, 0]);
    t.status("acquire_sem_etc: count 2^31", s);
    let s = g.call(Call::GetSemCount, &[sem, address_mut(&mut count)]);
    t.note(
        "get_sem_count: after the 2^31 acquire",
        format!("{} count {count}", word(s)),
    );
    let s = g.call(Call::GetSemCount, &[sem, 8]);
    t.status("get_sem_count: bad address", s);
    let s = g.call(Call::DeleteSem, &[sem]);
    t.status("delete_sem", s);
    let s = g.call(Call::AcquireSem, &[sem]);
    t.status("acquire_sem: deleted", s);
    let s = g.call(Call::ReleaseSem, &[sem]);
    t.status("release_sem: deleted", s);
    let s = g.call(Call::DeleteSem, &[sem]);
    t.status("delete_sem: twice", s);
    let s = g.call(Call::CreateSem, &[-1, 0, 0]);
    t.status("create_sem: negative count", s);
    let s = g.call(Call::CreateSem, &[1, 8, 4]);
    t.status("create_sem: bad name address", s);
    let unnamed = g.call(Call::CreateSem, &[1, 0, 0]);
    t.created("create_sem: no name", unnamed, false);
    let s = g.call(Call::DeleteSem, &[unnamed]);
    t.status("delete_sem: no name", s);

    // A waiter on another connection wakes on release, then on delete.
    let sem = g.call(Call::CreateSem, &[0, address(b"gate"), 4]);
    t.created("create_sem: gate", sem, false);
    let path = socket.to_owned();
    let waiter = thread::spawn(move || {
        let mut other = Client::connect(&path);
        let first = other.call(Call::AcquireSem, &[sem]);
        let second = other.call(Call::AcquireSem, &[sem]);
        (first, second)
    });
    thread::sleep(Duration::from_millis(50));
    g.call(Call::ReleaseSem, &[sem]);
    thread::sleep(Duration::from_millis(50));
    g.call(Call::DeleteSem, &[sem]);
    let (first, second) = waiter.join().unwrap();
    t.note(
        "acquire_sem: blocked, released, deleted",
        format!("{} {}", word(first), word(second)),
    );

    // --- Ports
    let s = g.call(Call::CreatePort, &[0, address(b"p"), 1]);
    t.status("create_port: capacity 0", s);
    let s = g.call(Call::CreatePort, &[4097, address(b"p"), 1]);
    t.status("create_port: capacity 4097", s);
    let s = g.call(Call::CreatePort, &[1, 8, 4]);
    t.status("create_port: bad name address", s);
    let name = b"mailbox";
    let port = g.call(Call::CreatePort, &[2, address(name), length(name)]);
    t.created("create_port", port, true);
    let found = g.call(Call::FindPort, &[address(name), length(name)]);
    t.found("find_port", found);
    let s = g.call(Call::FindPort, &[address(b"mail"), 4]);
    t.status("find_port: a prefix", s);
    let s = g.call(Call::FindPort, &[address(b"mailbox\0"), 8]);
    t.status("find_port: with the NUL", s);
    let long = [b'x'; 40];
    let s = g.call(Call::FindPort, &[address(&long), 40]);
    t.status("find_port: 40 bytes", s);

    let write = |g: &mut Client, code: i64, data: &[u8], flags: i64, wait: i64| {
        g.call(
            Call::WritePortEtc,
            &[port, code, address(data), length(data), flags, wait],
        )
    };
    let s = write(&mut g, 7, b"hello", 0, 0);
    t.status("write_port", s);
    let s = write(&mut g, 8, b"", 0, 0);
    t.status("write_port: empty", s);
    let s = write(&mut g, 9, b"x", timeout, 0);
    t.status("write_port: full, no wait", s);
    let s = write(&mut g, 9, b"x", timeout, 1000);
    t.status("write_port: full, 1 ms", s);
    let s = g.call(Call::WritePortEtc, &[port, 9, 8, 4, timeout, 0]);
    t.status("write_port: full, bad buffer", s);
    let s = g.call(Call::PortCount, &[port]);
    t.status("port_count", s);
    let s = g.call(Call::PortBufferSizeEtc, &[port, 0, 0]);
    t.status("port_buffer_size_etc", s);

    // SAFETY: plain C structures; all zeroes is a valid value.
    let mut info: haiku_port_info = unsafe { std::mem::zeroed() };
    let s = g.call(Call::GetPortInfo, &[port, address_mut(&mut info)]);
    let text = port_info(&mut t, &info);
    t.note("get_port_info", format!("{} {text}", word(s)));
    let s = g.call(Call::GetPortInfo, &[port, 8]);
    t.status("get_port_info: bad address", s);

    // SAFETY: as above.
    let mut message: haiku_port_message_info = unsafe { std::mem::zeroed() };
    let size = i64::try_from(size_of::<haiku_port_message_info>()).unwrap();
    let s = g.call(
        Call::GetPortMessageInfoEtc,
        &[port, address_mut(&mut message), size - 1, 0, 0],
    );
    t.status("get_port_message_info_etc: short size", s);
    let s = g.call(
        Call::GetPortMessageInfoEtc,
        &[port, address_mut(&mut message), size, 0, 0],
    );
    t.note(
        "get_port_message_info_etc",
        format!(
            "{} size {} sender {} group {} team {}",
            word(s),
            message.size,
            message.sender,
            message.sender_group,
            Transcript::team(i64::from(message.sender_team))
        ),
    );

    let mut code = 0i32;
    let mut buffer = [0u8; 3];
    let read = |g: &mut Client, flags: i64, buffer: &mut [u8; 3], code: &mut i32| {
        g.call(
            Call::ReadPortEtc,
            &[port, address_mut(code), address_mut(buffer), 3, flags, 0],
        )
    };
    let s = read(&mut g, 0, &mut buffer, &mut code);
    t.note(
        "read_port: short buffer",
        format!("{} code {code} {buffer:?}", word(s)),
    );
    let s = read(&mut g, 0, &mut buffer, &mut code);
    t.note(
        "read_port: empty message",
        format!("{} code {code}", word(s)),
    );
    let s = read(&mut g, timeout, &mut buffer, &mut code);
    t.status("read_port: nothing queued, no wait", s);
    let s = g.call(Call::PortBufferSizeEtc, &[port, timeout, 1000]);
    t.status("port_buffer_size_etc: nothing queued, 1 ms", s);

    let s = write(&mut g, 1, b"last", 0, 0);
    t.status("write_port: before close", s);
    let s = g.call(Call::ClosePort, &[port]);
    t.status("close_port", s);
    let s = g.call(Call::ClosePort, &[port]);
    t.status("close_port: twice", s);
    let s = write(&mut g, 1, b"more", 0, 0);
    t.status("write_port: closed", s);
    let s = g.call(Call::PortCount, &[port]);
    t.status("port_count: closed", s);
    let s = read(&mut g, 0, &mut buffer, &mut code);
    t.note(
        "read_port: closed, queued",
        format!("{} code {code}", word(s)),
    );

    let s = g.call(Call::SetPortOwner, &[port, pid()]);
    t.status("set_port_owner: self", s);
    let s = g.call(Call::SetPortOwner, &[port, pid() + 1_000_000]);
    t.status("set_port_owner: no such team", s);
    let s = g.call(Call::DeletePort, &[port]);
    t.status("delete_port", s);
    let s = g.call(Call::PortCount, &[port]);
    t.status("port_count: deleted", s);
    let s = g.call(Call::DeletePort, &[port]);
    t.status("delete_port: twice", s);
    let s = g.call(Call::FindPort, &[address(name), length(name)]);
    t.status("find_port: deleted", s);
    let s = g.call(Call::SetPortOwner, &[port, pid()]);
    t.status("set_port_owner: deleted", s);

    let s = g.call(Call::WritePortEtc, &[port, 1, 8, 256 * 1024 + 1, 0, 0]);
    t.status("write_port: deleted, oversized", s);
    let big = g.call(Call::CreatePort, &[1, address(b"big"), 3]);
    t.created("create_port: big", big, true);
    let s = g.call(Call::WritePortEtc, &[big, 1, 8, 256 * 1024 + 1, 0, 0]);
    t.status("write_port: 256 KiB + 1 at a bad address", s);
    g.call(Call::DeletePort, &[big]);

    // A reader on another connection wakes on write, then on delete.
    let port = g.call(Call::CreatePort, &[1, address(b"wake"), 4]);
    t.created("create_port: wake", port, true);
    let path = socket.to_owned();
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
    g.call(Call::WritePortEtc, &[port, 42, address(b"hi"), 2, 0, 0]);
    thread::sleep(Duration::from_millis(50));
    g.call(Call::DeletePort, &[port]);
    let (first, code, second) = reader.join().unwrap();
    t.note(
        "read_port: blocked, written, deleted",
        format!("{} code {code} {}", word(first), word(second)),
    );

    // The team walk over consecutive ports.
    let a = g.call(Call::CreatePort, &[1, address(b"walk"), 4]);
    let b = g.call(Call::CreatePort, &[1, address(b"walk"), 4]);
    t.created("create_port: walk a", a, true);
    t.created("create_port: walk b", b, true);
    let mut cookie = 0i32;
    let mut walked = Vec::new();
    for _ in 0..8 {
        // SAFETY: as above.
        let mut info: haiku_port_info = unsafe { std::mem::zeroed() };
        let s = g.call(
            Call::GetNextPortInfo,
            &[pid(), address_mut(&mut cookie), address_mut(&mut info)],
        );
        if s != 0 {
            walked.push(format!("end {} cookie {cookie}", word(s)));
            break;
        }
        walked.push(t.id(i64::from(info.port)));
    }
    t.note("get_next_port_info: walk", walked.join(", "));
    let s = g.call(
        Call::GetNextPortInfo,
        &[pid() + 1_000_000, address_mut(&mut cookie), 0],
    );
    t.status("get_next_port_info: no such team", s);
    cookie = -1;
    let s = g.call(
        Call::GetNextPortInfo,
        &[pid(), address_mut(&mut cookie), address_mut(&mut info)],
    );
    t.status("get_next_port_info: negative cookie", s);

    // Same-named ports: the first is found; then the twin.
    let s = g.call(Call::FindPort, &[address(b"walk"), 4]);
    t.found("find_port: twins", s);
    g.call(Call::DeletePort, &[a]);
    let s = g.call(Call::FindPort, &[address(b"walk"), 4]);
    t.found("find_port: twin after deleting the first", s);

    // Last, on a connection of its own: the C++ server never answers this
    // one, and the harness's reconnect after it ends the C++ team.
    let path = socket.to_owned();
    let negative = thread::spawn(move || {
        let mut other = Client::connect(&path);
        let sem = other.call(Call::CreateSem, &[0, 0, 0]);
        other.call(Call::AcquireSemEtc, &[sem, 1, relative, -5])
    })
    .join()
    .unwrap();
    t.status("acquire_sem_etc: negative relative", negative);
    t
}

/// Runs the sequence on `binary` and returns the transcript.
fn transcript_of(binary: &Path, tag: &str) -> Vec<(&'static str, String)> {
    let server = Running::start(binary, tag);
    run(&server.socket()).steps
}

#[test]
fn both_servers_answer_ports_and_semaphores_alike() {
    let rust = transcript_of(Path::new(env!("CARGO_BIN_EXE_hyclone_server")), "rust");
    let Some(cxx) = std::env::var_os("HYCLONE_CXX_SERVER") else {
        eprintln!("HYCLONE_CXX_SERVER is not set: the comparison with the C++ server is skipped");
        return;
    };
    let cxx = transcript_of(Path::new(&cxx), "cxx");

    let mut unexpected = Vec::new();
    for ((label, ours), (cxx_label, theirs)) in rust.iter().zip(&cxx) {
        assert_eq!(label, cxx_label, "the sequences diverged");
        let expected = EXPECTED_DIFFERENCES.contains(label);
        if ours == theirs {
            println!("same      {label}: {ours}");
        } else if expected {
            println!("expected  {label}: rust {ours} | c++ {theirs}");
        } else {
            println!("DIFFERENT {label}: rust {ours} | c++ {theirs}");
            unexpected.push(*label);
        }
    }
    assert_eq!(rust.len(), cxx.len());
    assert!(
        unexpected.is_empty(),
        "unexpected differences: {unexpected:?}"
    );
}
