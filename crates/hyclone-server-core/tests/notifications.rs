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
    prefix: PathBuf,
}

impl Harness {
    fn new(workers: usize) -> Self {
        Self::build(workers, false)
    }

    /// The same, over a fresh prefix's standard volumes.
    fn with_vfs(workers: usize) -> Self {
        Self::build(workers, true)
    }

    fn build(workers: usize, vfs: bool) -> Self {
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
        let mut server = Server::new(workers).with_shared_memory(fd, &shm);
        let prefix = dir.join("prefix");
        if vfs {
            use std::os::unix::fs::MetadataExt;
            let me = std::fs::metadata("/proc/self").unwrap();
            let users = hyclone_vfs::UserMap::owner(me.uid(), me.gid());
            server = server.with_vfs(hyclone_vfs::Vfs::standard(&prefix, users).unwrap());
        }
        let server = Arc::new(server);
        thread::spawn(move || server.serve(&listener));
        Self {
            dir,
            path,
            shm,
            prefix,
        }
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
    /// The lock semaphore the service was registered with.
    lock: i64,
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
    /// Runs `read` holding the benaphore of the area in `file`, as the
    /// registrar reads an area (`MessagingArea::Lock` and `Unlock` in
    /// src/servers/registrar/MessagingArea.cpp). The server writes a
    /// command's header before its data, under the benaphore
    /// (`MessagingService::_AllocateCommand` and `SendMessage` in
    /// src/system/kernel/messaging/MessagingService.cpp), so a reader
    /// without it can find a command that is not written yet.
    fn locked<R>(&self, client: &mut Client, file: &std::fs::File, read: impl FnOnce() -> R) -> R {
        use std::{os::fd::AsRawFd, sync::atomic::AtomicI32};
        let page = 4096;
        // SAFETY: a new shared mapping of an open area file; the kernel
        // chooses the address. It is unmapped below.
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                page,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        assert_ne!(base, libc::MAP_FAILED);
        // SAFETY: the lock counter is the area's first word: page-aligned,
        // inside the mapping, which lives until the munmap below, and only
        // ever accessed atomically, by the server and by this reader.
        let counter = unsafe { AtomicI32::from_ptr(base.cast()) };
        if counter.fetch_add(1, Ordering::AcqRel) != 0 {
            // The server holds it: it releases the lock semaphore when it
            // lets go and sees this waiter.
            assert_eq!(client.call(Call::AcquireSem, &[self.lock]), 0);
        }
        let result = read();
        if counter.fetch_add(-1, Ordering::AcqRel) > 1 {
            assert_eq!(client.call(Call::ReleaseSem, &[self.lock]), 0);
        }
        // SAFETY: the mapping made above; `counter` is not used after it.
        assert_eq!(unsafe { libc::munmap(base, page) }, 0);
        result
    }

    /// Every command now in the chain that starts with area `first`.
    fn sent(&self, client: &mut Client, first: i64) -> Vec<Sent> {
        let mut sent = Vec::new();
        let mut area = first;
        for _ in 0..16 {
            let Ok(file) = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(self.shm.join(area.to_string()))
            else {
                break;
            };
            let mut bytes = vec![0u8; 16384];
            self.locked(client, &file, || file.read_exact_at(&mut bytes, 0).unwrap());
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
    fn wait(
        &self,
        client: &mut Client,
        first: i64,
        what: &str,
        done: impl Fn(&[Sent]) -> bool,
    ) -> Vec<Sent> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let sent = self.sent(client, first);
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
    register_with_lock(client).0
}

/// The same; also returns the lock semaphore.
fn register_with_lock(client: &mut Client) -> (i64, i64) {
    let lock = client.create_sem(b"msg lock");
    let counter = client.create_sem(b"msg counter");
    let area = client.call(Call::RegisterMessagingService, &[lock, counter]);
    assert!(area > 0, "register_messaging_service: {area}");
    (area, lock)
}

#[test]
fn system_notifications_reach_the_registrar_once_each() {
    let harness = Harness::new(2);
    let mut client = harness.client();
    let (first, lock) = register_with_lock(&mut client);
    let registrar = Registrar {
        shm: harness.shm.clone(),
        lock,
    };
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
    // A port that does not exist is accepted
    // (system_info.cpp:SystemNotificationService::StartListening refuses
    // only a negative one); nothing reaches it. Then bad objects and flags.
    assert_eq!(
        client.call(Call::StartWatchingSystem, &[-1, 0x01, 999_999, 8]),
        0
    );
    assert_eq!(
        client.call(Call::StartWatchingSystem, &[-1, 0x01, -5, 8]),
        i64::from(B_BAD_VALUE)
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
    let sent = registrar.wait(&mut client, first, "three thread events", |s| s.len() >= 3);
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
    assert_eq!(
        registrar.sent(&mut client, first).len(),
        3,
        "nothing after the stop"
    );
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
    let mut client = harness.client();
    let (first, lock) = register_with_lock(&mut client);
    let registrar = Registrar {
        shm: harness.shm.clone(),
        lock,
    };
    let port = client.create_port(b"watcher");
    assert_eq!(
        client.call(Call::StartWatchingSystem, &[pid(), 0x04, port, 1]),
        0
    );
    elsewhere(&harness.path, |_| ());
    registrar.wait(&mut client, first, "a command", |s| !s.is_empty());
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

/// `B_NODE_MONITOR`.
const NODE_MONITOR: u32 = u32::from_be_bytes(*b"NDMN");
/// `B_WATCH_DIRECTORY`.
const WATCH_DIRECTORY: i64 = 0x0008;
/// `B_WATCH_MOUNT`.
const WATCH_MOUNT: i64 = 0x0010;

/// The device and node of the guest path `path`, remembered as an entry
/// ref (as a guest's `BDirectory` does through its descriptor).
fn node_of(client: &mut Client, path: &[u8]) -> (i64, i64) {
    let mut stat = [0u8; 128];
    let at_fdcwd = i64::from(haiku_abi::HAIKU_AT_FDCWD);
    assert_eq!(
        client.call(
            Call::ReadStat,
            &[
                at_fdcwd,
                address(path),
                length(path),
                0,
                i64::try_from(
                    std::ptr::from_mut(&mut stat)
                        .cast::<u8>()
                        .expose_provenance()
                )
                .unwrap(),
                i64::try_from(size_of::<haiku_abi::haiku_stat>()).unwrap(),
            ],
        ),
        0
    );
    let dev = i64::from(i32::from_ne_bytes(stat[..4].try_into().unwrap()));
    let ino = i64::from_ne_bytes(stat[8..16].try_into().unwrap());
    assert_eq!(
        client.call(
            Call::RegisterFd,
            &[77, at_fdcwd, address(path), length(path), 0]
        ),
        0
    );
    assert_eq!(client.call(Call::RegisterEntryRef, &[dev, ino, 77]), 0);
    (dev, ino)
}

#[test]
fn entries_created_and_removed_on_the_host_are_announced() {
    let harness = Harness::with_vfs(1);
    let mut client = harness.client();
    let (first, lock) = register_with_lock(&mut client);
    let registrar = Registrar {
        shm: harness.shm.clone(),
        lock,
    };
    let port = client.create_port(b"node watcher");
    std::fs::create_dir_all(harness.prefix.join("watched")).unwrap();
    let (dev, dir) = node_of(&mut client, b"/watched");
    assert_eq!(
        client.call(Call::StartWatching, &[dev, dir, WATCH_DIRECTORY, port, 5]),
        0
    );
    // A second listener on the same node shares the host watch.
    assert_eq!(
        client.call(Call::StartWatching, &[dev, dir, WATCH_DIRECTORY, port, 6]),
        0
    );
    std::fs::write(harness.prefix.join("watched/new"), b"x").unwrap();
    let sent = registrar.wait(&mut client, first, "the creation", |s| !s.is_empty());
    let created = &sent[0];
    assert_eq!(created.what, NODE_MONITOR);
    assert_eq!(created.int("opcode"), Some(1));
    assert_eq!(created.int("device"), Some(dev));
    assert_eq!(created.int("directory"), Some(dir));
    assert!(
        created
            .fields
            .contains(&("name".to_owned(), Field::Text(b"new\0".to_vec())))
    );
    let port32 = i32::try_from(port).unwrap();
    assert_eq!(created.targets, [(port32, 5), (port32, 6)]);
    let node = created.int("node").unwrap();
    // The first listener goes: the second still hears the removal, which
    // names the node that was created.
    assert_eq!(client.call(Call::StopWatching, &[dev, dir, port, 5]), 0);
    assert_eq!(
        client.call(Call::StopWatching, &[dev, dir, port, 5]),
        i64::from(B_BAD_VALUE)
    );
    std::fs::remove_file(harness.prefix.join("watched/new")).unwrap();
    let sent = registrar.wait(&mut client, first, "the removal", |s| s.len() >= 2);
    assert_eq!(sent[1].int("opcode"), Some(2));
    assert_eq!(sent[1].int("node"), Some(node));
    assert_eq!(sent[1].targets, [(port32, 6)]);
    // The last listener goes: nothing more is announced.
    assert_eq!(client.call(Call::StopNotifying, &[port, 6]), 0);
    assert_eq!(
        client.call(Call::StopNotifying, &[port, 6]),
        i64::from(B_ENTRY_NOT_FOUND)
    );
    std::fs::write(harness.prefix.join("watched/later"), b"x").unwrap();
    thread::sleep(Duration::from_millis(200));
    assert_eq!(registrar.sent(&mut client, first).len(), 2);
}

#[test]
fn a_watched_symlink_does_not_reach_its_target() {
    let harness = Harness::with_vfs(2);
    let mut client = harness.client();
    let (first, lock) = register_with_lock(&mut client);
    let registrar = Registrar {
        shm: harness.shm.clone(),
        lock,
    };
    let port = client.create_port(b"node watcher");
    let outside = harness.dir.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    // Through /SystemRoot (the host's /), the VFS would follow it out.
    let target = format!("/SystemRoot{}", outside.display());
    std::os::unix::fs::symlink(target, harness.prefix.join("link")).unwrap();
    let (dev, node) = node_of(&mut client, b"/link");
    assert_eq!(
        client.call(Call::StartWatching, &[dev, node, WATCH_DIRECTORY, port, 1]),
        0
    );
    std::fs::write(outside.join("secret"), b"x").unwrap();
    thread::sleep(Duration::from_millis(200));
    assert!(
        registrar.sent(&mut client, first).is_empty(),
        "the host directory was watched"
    );
}

#[test]
fn mounts_are_announced_and_watches_are_bounded_per_team() {
    let harness = Harness::with_vfs(2);
    let mut client = harness.client();
    let (first, lock) = register_with_lock(&mut client);
    let registrar = Registrar {
        shm: harness.shm.clone(),
        lock,
    };
    let port = client.create_port(b"volume watcher");
    assert_eq!(
        client.call(Call::StartWatching, &[-1, -1, WATCH_MOUNT, port, 0]),
        0
    );
    std::fs::create_dir_all(harness.prefix.join("src")).unwrap();
    std::fs::create_dir_all(harness.prefix.join("mnt")).unwrap();
    let pair = |s: &'static [u8]| [address(s), length(s)];
    let (path, device, fs_name) = (pair(b"/mnt"), pair(b""), pair(b"bindfs"));
    let args = b"source /src";
    let mounted = client.call(
        Call::Mount,
        &[
            address(&path),
            address(&device),
            address(&fs_name),
            0,
            address(args),
            length(args),
        ],
    );
    assert!(mounted > 0);
    assert_eq!(client.call(Call::Unmount, &[address(b"/mnt"), 4, 0]), 0);
    let sent = registrar.wait(&mut client, first, "mount and unmount", |s| s.len() >= 2);
    assert_eq!(sent[0].int("opcode"), Some(6));
    assert_eq!(sent[0].int("new device"), Some(mounted));
    assert_eq!(sent[1].int("opcode"), Some(7));
    assert_eq!(sent[1].int("device"), Some(mounted));

    // 4096 listeners per team; the next is refused.
    for token in 1..4096 {
        assert_eq!(
            client.call(Call::StartWatching, &[-1, -1, WATCH_MOUNT, port, token]),
            0
        );
    }
    assert_eq!(
        client.call(Call::StartWatching, &[-1, -1, WATCH_MOUNT, port, 4096]),
        i64::from(haiku_abi::B_NO_MEMORY)
    );
    // Changing an existing listener's flags still works.
    assert_eq!(
        client.call(Call::StartWatching, &[-1, -1, WATCH_MOUNT, port, 7]),
        0
    );
    // Another team is not affected by this one's count.
    let other = elsewhere(&harness.path, move |c| {
        c.call(Call::StopNotifying, &[port, 7])
    });
    assert_eq!(
        other, 0,
        "a thread of the same team stops its team's listener"
    );
}

#[test]
fn debug_output_and_the_default_debugger() {
    let harness = Harness::new(1);
    let mut client = harness.client();
    let line = b"hello from the guest\n\x1b[31m";
    assert_eq!(
        client.call(Call::DebugOutput, &[address(line), length(line)]),
        0
    );
    // A huge length reads only the first bytes: those of a real buffer.
    let big = vec![b'x'; hyclone_server_core::MAX_DEBUG_OUTPUT];
    assert_eq!(
        client.call(Call::DebugOutput, &[address(&big[..]), 1 << 40]),
        0
    );
    assert_eq!(
        client.call(Call::DebugOutput, &[16, 4]),
        i64::from(haiku_abi::B_BAD_ADDRESS)
    );
    assert_eq!(
        client.call(Call::InstallDefaultDebugger, &[999_999]),
        i64::from(B_BAD_PORT_ID)
    );
    let port = client.create_port(b"default debugger");
    assert_eq!(client.call(Call::InstallDefaultDebugger, &[port]), 0);
}
