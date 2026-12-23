//! A guest that dies in a blocked servercall, without telling the server
//! (`SIGKILL`): removing its team ends the call as killed (ARCHITECTURE.md
//! §25), so the server's thread, its connection and what the wait holds
//! (copies of the guest's descriptors) go. The guest is a forked child of
//! this test process that uses system calls only.

use std::{
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use hyclone_proto::{REPLY_SIZE, REQUEST_SIZE, Request, ServercallId as Call};
use hyclone_server_core::{RuntimeDir, Server};

struct Harness {
    dir: std::path::PathBuf,
    path: std::path::PathBuf,
    server: Arc<Server>,
}

impl Harness {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hcdead-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let runtime = RuntimeDir::open(&dir.join("run")).unwrap();
        let listener = runtime.listen().unwrap();
        let server = Arc::new(Server::new(1));
        {
            let server = Arc::clone(&server);
            thread::spawn(move || server.serve(&listener));
        }
        let path = runtime.path().join(hyclone_server_core::SOCKET);
        Self { dir, path, server }
    }

    fn address(&self) -> libc::sockaddr_un {
        // SAFETY: a zeroed sockaddr_un is valid.
        let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        addr.sun_family = libc::AF_UNIX.try_into().unwrap();
        for (to, from) in addr
            .sun_path
            .iter_mut()
            .zip(self.path.as_os_str().as_bytes())
        {
            *to = i8::from_ne_bytes([*from]);
        }
        addr
    }

    fn wait_for_connections(&self, count: usize) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.server.active_connections() != count {
            if Instant::now() > deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(20));
        }
        true
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// In the child: one request on `fd` and its reply, system calls only.
fn child_call(fd: i32, request: &[u8; REQUEST_SIZE]) -> bool {
    // SAFETY: writes from a live buffer of REQUEST_SIZE bytes.
    let sent = unsafe { libc::write(fd, request.as_ptr().cast(), REQUEST_SIZE) };
    let mut reply = [0u8; REPLY_SIZE];
    // SAFETY: reads into a live buffer of REPLY_SIZE bytes.
    let got = unsafe { libc::read(fd, reply.as_mut_ptr().cast(), REPLY_SIZE) };
    usize::try_from(sent) == Ok(REQUEST_SIZE) && usize::try_from(got) == Ok(REPLY_SIZE)
}

/// Forks a guest that connects and then makes the blocking call `build`
/// gives (built before the fork); returns its pid. The child keeps every
/// descriptor this process has.
fn fork_guest(harness: &Harness, build: impl Fn() -> [u8; REQUEST_SIZE]) -> libc::pid_t {
    let addr = harness.address();
    let call = build();
    // SAFETY: the child calls only async-signal-safe functions (socket,
    // connect, getpid, write, read, pause, _exit) on memory prepared
    // before the fork.
    let child = unsafe { libc::fork() };
    assert!(child >= 0);
    if child == 0 {
        // SAFETY: as above.
        unsafe {
            let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
            let length = u32::try_from(size_of::<libc::sockaddr_un>()).unwrap_or(0);
            if libc::connect(fd, (&raw const addr).cast(), length) != 0 {
                libc::_exit(2);
            }
            let me = i64::from(libc::getpid());
            let connect = Request::new(Call::Connect, [me, me, 0, 0, 0, 0]).encode();
            if !child_call(fd, &connect) {
                libc::_exit(3);
            }
            child_call(fd, &call);
            libc::_exit(0);
        }
    }
    child
}

fn kill(child: libc::pid_t) {
    // SAFETY: signals and reaps our own child.
    unsafe {
        libc::kill(child, libc::SIGKILL);
        libc::waitpid(child, std::ptr::null_mut(), 0);
    }
}

/// The child keeps a pipe's write end and waits on it (and on another
/// descriptor) with no timeout. Once it is killed, the server's copies go:
/// the reader sees the end of the pipe, and the connection is gone.
#[test]
fn a_dead_guests_wait_for_objects_lets_its_descriptors_go() {
    let harness = Harness::new();
    let (reader, writer) = std::os::unix::net::UnixStream::pair().unwrap();
    let (other, _other_peer) = std::os::unix::net::UnixStream::pair().unwrap();
    // object_wait_info: (fd, B_OBJECT_TYPE_FD 0, B_EVENT_PRIORITY_READ),
    // which neither ever shows.
    let mut infos = [0u8; 16];
    for (at, fd) in [(0, other.as_raw_fd()), (8, writer.as_raw_fd())] {
        infos[at..at + 4].copy_from_slice(&fd.to_ne_bytes());
        infos[at + 4..at + 6].copy_from_slice(&0u16.to_ne_bytes());
        infos[at + 6..at + 8].copy_from_slice(&0x0008u16.to_ne_bytes());
    }
    let address = i64::try_from(infos.as_ptr().expose_provenance()).unwrap();
    let child = fork_guest(&harness, || {
        Request::new(Call::WaitForObjects, [address, 2, 0, 0, 0, 0]).encode()
    });
    drop(writer);
    assert!(harness.wait_for_connections(1), "the child did not connect");
    thread::sleep(Duration::from_millis(300));
    kill(child);
    // The end of the pipe: only the server's copy could hold it open.
    let mut poll = libc::pollfd {
        fd: reader.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one live pollfd.
    let ready = unsafe { libc::poll(&raw mut poll, 1, 5000) };
    assert_eq!(ready, 1, "the pipe stayed open after its writer died");
    let mut byte = [0u8; 1];
    assert_eq!(std::io::Read::read(&mut &reader, &mut byte).unwrap(), 0);
    assert!(
        harness.wait_for_connections(0),
        "the dead guest's connection is still served"
    );
}

/// The same for a semaphore wait: a dead guest's `acquire_sem` on another
/// team's semaphore ends, and its server thread goes.
#[test]
fn a_dead_guests_acquire_ends() {
    let harness = Harness::new();
    let mut owner = std::os::unix::net::UnixStream::connect(&harness.path).unwrap();
    let call = |stream: &mut std::os::unix::net::UnixStream, call, args: [i64; 6]| {
        use std::io::{Read, Write};
        stream
            .write_all(&Request::new(call, args).encode())
            .unwrap();
        let mut reply = [0u8; REPLY_SIZE];
        stream.read_exact(&mut reply).unwrap();
        hyclone_proto::decode_reply(reply)
    };
    let me = i64::from(std::process::id());
    // SAFETY: gettid has no preconditions.
    let tid = i64::from(unsafe { libc::gettid() });
    assert_eq!(call(&mut owner, Call::Connect, [me, tid, 0, 0, 0, 0]), 0);
    let sem = call(&mut owner, Call::CreateSem, [0, 0, 0, 0, 0, 0]);
    assert!(sem > 0);
    let child = fork_guest(&harness, || {
        Request::new(Call::AcquireSem, [sem, 0, 0, 0, 0, 0]).encode()
    });
    assert!(harness.wait_for_connections(2), "the child did not connect");
    thread::sleep(Duration::from_millis(300));
    kill(child);
    assert!(
        harness.wait_for_connections(1),
        "the dead guest's acquire is still waiting"
    );
    let mut count = 7i32;
    let at = i64::try_from((&raw mut count).expose_provenance()).unwrap();
    assert_eq!(
        call(&mut owner, Call::GetSemCount, [sem, at, 0, 0, 0, 0]),
        0
    );
    assert_eq!(count, 0);
}
