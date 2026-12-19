//! Messaging, notifications, node monitoring and the debugger calls over a
//! real socket (R2f): this test process is the guest and, for the
//! messaging tests, the registrar, reading the commands the server writes
//! into the messaging area's file as the registrar reads its clone.

use std::{
    io::{Read, Write},
    os::unix::{
        fs::FileExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use haiku_abi::{B_BAD_PORT_ID, B_BAD_SEM_ID, B_BAD_VALUE, B_ENTRY_NOT_FOUND};
use hyclone_proto::{REPLY_SIZE, Request, ServercallId as Call, decode_reply};
use hyclone_server_core::Server;

/// A server with a shared-memory directory, on a fresh socket.
struct Harness {
    dir: PathBuf,
    path: PathBuf,
    shm: PathBuf,
}

impl Harness {
    fn new(workers: usize) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hcnote-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let shm = dir.join("shm");
        std::fs::create_dir_all(&shm).unwrap();
        let path = dir.join("s");
        let listener = UnixListener::bind(&path).unwrap();
        let fd = std::os::fd::OwnedFd::from(std::fs::File::open(&shm).unwrap());
        let server = Arc::new(Server::new(workers).with_shared_memory(fd, &shm));
        thread::spawn(move || server.serve(&listener));
        Self { dir, path, shm }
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

fn pid() -> i64 {
    i64::from(std::process::id())
}

fn tid() -> i64 {
    // SAFETY: gettid has no preconditions and cannot fail.
    i64::from(unsafe { libc::gettid() })
}

/// An address the server reads. Exposed: the server reaches the memory.
fn address<T: ?Sized>(value: &T) -> i64 {
    i64::try_from(std::ptr::from_ref(value).cast::<u8>().expose_provenance()).unwrap()
}

fn length(bytes: &[u8]) -> i64 {
    i64::try_from(bytes.len()).unwrap()
}

struct Client(UnixStream);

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

    fn create_sem(&mut self, name: &[u8]) -> i64 {
        self.call(Call::CreateSem, &[0, address(name), length(name)])
    }

    fn create_port(&mut self, name: &[u8]) -> i64 {
        self.call(Call::CreatePort, &[16, address(name), length(name)])
    }
}

/// Runs `body` on a new thread with its own connection, which closes when
/// it returns.
fn elsewhere<R: Send + 'static>(
    path: &Path,
    body: impl FnOnce(&mut Client) -> R + Send + 'static,
) -> R {
    let path = path.to_owned();
    thread::spawn(move || body(&mut Client::connect(&path)))
        .join()
        .unwrap()
}

/// The registrar's view of the messaging areas: it reads commands out of
/// the area files (without taking them, which the tests do not need).
struct Registrar {
    shm: PathBuf,
}

/// One field of a flat message: its name and, for an `int32` or `int64`,
/// its value; for a string, its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Field {
    Int(i64),
    Text(Vec<u8>),
}

/// A message the server sent: its code, its fields, and its targets.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Sent {
    what: u32,
    fields: Vec<(String, Field)>,
    targets: Vec<(i32, i32)>,
}

impl Sent {
    fn int(&self, name: &str) -> Option<i64> {
        self.fields.iter().find_map(|(n, f)| match f {
            Field::Int(v) if n == name => Some(*v),
            _ => None,
        })
    }
}

fn word(bytes: &[u8], at: usize) -> i32 {
    i32::from_ne_bytes(bytes[at..at + 4].try_into().unwrap())
}

/// The fields of the flat message `bytes` (the `KMessage` layout).
fn parse_message(bytes: &[u8]) -> (u32, Vec<(String, Field)>) {
    let what = word(bytes, 8).cast_unsigned();
    let size = usize::try_from(word(bytes, 4)).unwrap();
    let mut fields = Vec::new();
    let mut at = 28;
    while at + 20 <= size {
        let kind = &bytes[at..at + 4];
        let field_size = usize::try_from(word(bytes, at + 12)).unwrap();
        let header = usize::from(u16::from_ne_bytes([bytes[at + 16], bytes[at + 17]]));
        let name_end = bytes[at + 18..].iter().position(|&b| b == 0).unwrap();
        let name = String::from_utf8_lossy(&bytes[at + 18..at + 18 + name_end]).into_owned();
        let value = &bytes[at + header..at + field_size];
        let field = match u32::from_ne_bytes(kind.try_into().unwrap()).to_be_bytes() {
            [b'L', b'O', b'N', b'G'] => Field::Int(i64::from(word(value, 0))),
            [b'L', b'L', b'N', b'G'] => {
                Field::Int(i64::from_ne_bytes(value[..8].try_into().unwrap()))
            }
            _ => {
                let length = usize::try_from(word(value, 0)).unwrap();
                Field::Text(value[4..4 + length].to_vec())
            }
        };
        fields.push((name, field));
        at = (at + field_size).next_multiple_of(4);
    }
    (what, fields)
}

impl Registrar {
    /// Every command now in the chain that starts with area `first`.
    fn sent(&self, first: i64) -> Vec<Sent> {
        let mut sent = Vec::new();
        let mut area = first;
        for _ in 0..16 {
            let Ok(file) = std::fs::File::open(self.shm.join(area.to_string())) else {
                break;
            };
            let mut bytes = vec![0u8; 16384];
            file.read_exact_at(&mut bytes, 0).unwrap();
            let count = word(&bytes, 16);
            let mut at = usize::try_from(word(&bytes, 20)).unwrap_or(0);
            for _ in 0..count {
                let size = usize::try_from(word(&bytes, at + 8)).unwrap();
                let data = &bytes[at + 12..at + size];
                let message_size = usize::try_from(word(data, 0)).unwrap();
                let target_count = usize::try_from(word(data, 4)).unwrap();
                let targets = (0..target_count)
                    .map(|i| (word(data, 8 + i * 8), word(data, 12 + i * 8)))
                    .collect();
                let message = &data[8 + target_count * 8..8 + target_count * 8 + message_size];
                let (what, fields) = parse_message(message);
                sent.push(Sent {
                    what,
                    fields,
                    targets,
                });
                at = usize::try_from(word(&bytes, at)).unwrap();
            }
            let next = word(&bytes, 12);
            if next < 0 {
                break;
            }
            area = i64::from(next);
        }
        sent
    }

    /// Waits until `done` holds for what was sent, and returns it.
    fn wait(&self, first: i64, what: &str, done: impl Fn(&[Sent]) -> bool) -> Vec<Sent> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let sent = self.sent(first);
            if done(&sent) {
                return sent;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}: {sent:?}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}

/// `B_SYSTEM_OBJECT_UPDATE`.
const SYSTEM_OBJECT_UPDATE: u32 = u32::from_be_bytes(*b"SOUP");

/// Registers this process as the messaging service; returns the first
/// area.
fn register(client: &mut Client) -> i64 {
    let lock = client.create_sem(b"msg lock");
    let counter = client.create_sem(b"msg counter");
    let area = client.call(Call::RegisterMessagingService, &[lock, counter]);
    assert!(area > 0, "register_messaging_service: {area}");
    area
}

#[test]
fn system_notifications_reach_the_registrar_once_each() {
    let harness = Harness::new(2);
    let registrar = Registrar {
        shm: harness.shm.clone(),
    };
    let mut client = harness.client();
    let first = register(&mut client);
    let port = client.create_port(b"watcher");
    // Watch every thread of this team, and every team's creation.
    assert_eq!(
        client.call(Call::StartWatchingSystem, &[pid(), 0x1c, port, 7]),
        0
    );
    assert_eq!(
        client.call(Call::StartWatchingSystem, &[-1, 0x01, port, 8]),
        0
    );
    // Bad arguments: the port first, then the object and the flags.
    assert_eq!(
        client.call(Call::StartWatchingSystem, &[-1, 0x01, 999_999, 8]),
        i64::from(B_BAD_PORT_ID)
    );
    assert_eq!(
        client.call(Call::StartWatchingSystem, &[-2, 0x01, port, 8]),
        i64::from(B_BAD_VALUE)
    );
    assert_eq!(
        client.call(Call::StartWatchingSystem, &[-1, 0x40, port, 8]),
        i64::from(B_BAD_VALUE)
    );

    let name = b"renamed";
    let thread = elsewhere(&harness.path, move |c| {
        let me = tid();
        assert_eq!(
            c.call(Call::RenameThread, &[me, address(name), length(name)]),
            0
        );
        me
    });
    let sent = registrar.wait(first, "three thread events", |s| s.len() >= 3);
    let events: Vec<(i64, i64)> = sent
        .iter()
        .map(|s| {
            assert_eq!(s.what, SYSTEM_OBJECT_UPDATE);
            assert_eq!(s.targets, [(i32::try_from(port).unwrap(), 7)]);
            (s.int("opcode").unwrap(), s.int("thread").unwrap())
        })
        .collect();
    // Created, renamed, deleted: each once, naming the thread itself.
    assert_eq!(events, [(3, thread), (5, thread), (4, thread)]);

    // Stopping: the listener's own team only, and an unknown one.
    assert_eq!(
        client.call(Call::StopWatchingSystem, &[pid(), 0x1c, port, 99]),
        i64::from(B_ENTRY_NOT_FOUND)
    );
    assert_eq!(
        client.call(Call::StopWatchingSystem, &[pid(), 0x1c, port, 7]),
        0
    );
    elsewhere(&harness.path, |_| ());
    thread::sleep(Duration::from_millis(100));
    assert_eq!(registrar.sent(first).len(), 3, "nothing after the stop");
}

#[test]
fn registration_is_checked_and_goes_with_the_team() {
    let harness = Harness::new(2);
    let mut client = harness.client();
    let lock = client.create_sem(b"lock");
    assert_eq!(
        client.call(Call::RegisterMessagingService, &[lock, 999_999]),
        i64::from(B_BAD_SEM_ID)
    );
    let first = register(&mut client);
    let lock2 = client.create_sem(b"lock2");
    assert_eq!(
        client.call(Call::RegisterMessagingService, &[lock, lock2]),
        i64::from(B_BAD_VALUE)
    );
    assert!(harness.shm.join(first.to_string()).exists());
    assert_eq!(client.call(Call::UnregisterMessagingService, &[]), 0);
    assert_eq!(
        client.call(Call::UnregisterMessagingService, &[]),
        i64::from(B_BAD_VALUE)
    );
    assert!(!harness.shm.join(first.to_string()).exists());
    // Registered again, then the team goes: the areas go with it.
    let first = register(&mut client);
    drop(client);
    let deadline = Instant::now() + Duration::from_secs(5);
    while harness.shm.join(first.to_string()).exists() {
        assert!(Instant::now() < deadline, "the area outlived its team");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_hostile_registrar_cannot_break_the_server() {
    let harness = Harness::new(1);
    let registrar = Registrar {
        shm: harness.shm.clone(),
    };
    let mut client = harness.client();
    let first = register(&mut client);
    let port = client.create_port(b"watcher");
    assert_eq!(
        client.call(Call::StartWatchingSystem, &[pid(), 0x04, port, 1]),
        0
    );
    elsewhere(&harness.path, |_| ());
    registrar.wait(first, "a command", |s| !s.is_empty());
    // Garbage in the header: offsets past the area, a huge count.
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(harness.shm.join(first.to_string()))
        .unwrap();
    for (at, value) in [(16, i32::MAX), (20, -8), (24, 1 << 20)] {
        file.write_all_at(&i32::to_ne_bytes(value), at).unwrap();
    }
    // Many more events: the server goes on answering, the pool fills.
    for _ in 0..50 {
        elsewhere(&harness.path, |_| ());
    }
    assert!(client.call(Call::GetServerPid, &[]) > 0);
    // The garbage area was passed over: the next area got the events.
    let next = std::fs::read(harness.shm.join(first.to_string())).unwrap();
    assert!(word(&next, 12) > 0, "a next area was linked");
}
