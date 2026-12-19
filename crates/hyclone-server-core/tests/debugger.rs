//! The debugger calls over a real socket (R2f), with a debugged team that
//! is another process: this test binary run again as the debuggee (its own
//! `main`, no test harness, so its main thread, whose id is the team's, is
//! the one the server sends the install request to). The debuggee answers
//! the request as the loader does (`loader_debugger.cpp`): a write lock
//! semaphore and a nub port, the nub port given to the debugger,
//! `register_nub`, and the nub port as the answer. Then it "stops": its
//! main thread waits on the nub port for the debugger's command, and is
//! killed there.
//!
//! The server has one worker slot: the debugger's `install_team_debugger`
//! must give its slot back while it waits, or the debuggee's answer could
//! never be served.

use std::{
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use haiku_abi::{B_BAD_PORT_ID, B_BAD_TEAM_ID, B_NOT_ALLOWED};
use hyclone_proto::{REPLY_SIZE, Request, ServercallId as Call, decode_reply};
use hyclone_server_core::{RuntimeDir, SHM, Server, request_signal};

/// The environment variable that makes this binary the debuggee, naming
/// the server's socket.
const DEBUGGEE: &str = "HYCLONE_TEST_DEBUGGEE";

fn pid() -> i64 {
    i64::from(std::process::id())
}

fn tid() -> i64 {
    // SAFETY: gettid has no preconditions and cannot fail.
    i64::from(unsafe { libc::gettid() })
}

fn address<T: ?Sized>(value: &T) -> i64 {
    i64::try_from(std::ptr::from_ref(value).cast::<u8>().expose_provenance()).unwrap()
}

fn address_mut<T: ?Sized>(value: &mut T) -> i64 {
    i64::try_from(std::ptr::from_mut(value).cast::<u8>().expose_provenance()).unwrap()
}

fn length(bytes: &[u8]) -> i64 {
    i64::try_from(bytes.len()).unwrap()
}

struct Client(UnixStream);

impl Client {
    fn open(path: &Path) -> Self {
        Self(UnixStream::connect(path).unwrap())
    }

    fn connect(path: &Path) -> Self {
        let mut client = Self::open(path);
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

    fn create_port(&mut self, name: &[u8]) -> i64 {
        self.call(Call::CreatePort, &[16, address(name), length(name)])
    }
}

/// The debuggee: blocks the request signal, connects, says it is ready,
/// answers one install request, then waits on its nub port until killed.
fn debuggee(socket: &Path) {
    let signal = request_signal();
    // SAFETY: a set built with the libc calls and blocked on this (the
    // main, and only) thread, so the signal stays pending for sigtimedwait
    // instead of killing the process.
    let set = unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&raw mut set);
        libc::sigaddset(&raw mut set, signal);
        assert_eq!(
            libc::pthread_sigmask(libc::SIG_BLOCK, &raw const set, std::ptr::null_mut()),
            0
        );
        set
    };
    assert_eq!(pid(), tid(), "the debuggee runs on its main thread");
    let mut main = Client::connect(socket);
    println!("ready");
    let wait = libc::timespec {
        tv_sec: 20,
        tv_nsec: 0,
    };
    // SAFETY: a valid set and timeout; no siginfo wanted.
    let got = unsafe { libc::sigtimedwait(&raw const set, std::ptr::null_mut(), &raw const wait) };
    assert_eq!(got, signal, "no install request came");

    // The loader's answer, on a connection of its own.
    let mut request = Client::open(socket);
    assert_eq!(request.call(Call::RequestAck, &[pid(), tid()]), 12);
    let mut args = [0u8; 12];
    assert_eq!(
        request.call(Call::RequestRead, &[address_mut(&mut args)]),
        0
    );
    let id = u32::from_ne_bytes(args[..4].try_into().unwrap());
    let debugger = i32::from_ne_bytes(args[4..8].try_into().unwrap());
    assert_eq!(id, 1, "REQUEST_ID_install_team_debugger");
    let name = b"team debugger port write";
    let write_lock = request.call(Call::CreateSem, &[1, address(name), length(name)]);
    let nub = request.create_port(b"team debug");
    assert_eq!(
        request.call(Call::SetPortOwner, &[nub, i64::from(debugger)]),
        0
    );
    assert_eq!(
        request.call(Call::RegisterNub, &[nub, pid(), write_lock]),
        0
    );
    assert_eq!(request.call(Call::RequestReply, &[nub]), 0);
    drop(request);
    println!("installed {nub}");

    // Stopped: the main thread waits for the debugger's command.
    let mut message = [0u8; 64];
    let mut code = 0i32;
    main.call(
        Call::ReadPortEtc,
        &[
            nub,
            address_mut(&mut code),
            address_mut(&mut message),
            64,
            0,
            0,
        ],
    );
}

/// A server with one worker slot, on a fresh runtime directory.
struct Harness {
    dir: PathBuf,
    socket: PathBuf,
}

impl Harness {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("hcdbg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let runtime = RuntimeDir::open(&dir.join("run")).unwrap();
        let shm = runtime.path().join(SHM);
        let listener = runtime.listen().unwrap();
        let server = Arc::new(
            Server::new(1)
                .with_shared_memory(runtime.prepare_shm().unwrap(), &shm)
                .with_request_timeout(Duration::from_secs(5)),
        );
        thread::spawn(move || server.serve(&listener));
        let socket = runtime.path().join(hyclone_server_core::SOCKET);
        Self { dir, socket }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The debuggee process, its output read line by line.
struct Debuggee {
    child: Child,
    lines: std::io::Lines<BufReader<std::process::ChildStdout>>,
}

impl Debuggee {
    fn start(socket: &Path) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .env(DEBUGGEE, socket)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut debuggee = Self { child, lines };
        assert_eq!(debuggee.line(), "ready");
        debuggee
    }

    fn pid(&self) -> i64 {
        i64::from(self.child.id())
    }

    fn line(&mut self) -> String {
        self.lines.next().unwrap().unwrap()
    }
}

impl Drop for Debuggee {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Reads a message from `port`, waiting up to 5 s: its code and data.
fn read_port(client: &mut Client, port: i64) -> (i64, Vec<u8>) {
    let mut data = vec![0u8; 2048];
    let mut code = 0i32;
    let size = client.call(
        Call::ReadPortEtc,
        &[
            port,
            address_mut(&mut code),
            address_mut(data.as_mut_slice()),
            2048,
            i64::from(haiku_abi::B_RELATIVE_TIMEOUT),
            5_000_000,
        ],
    );
    assert!(size >= 0, "read_port: {size}");
    data.truncate(usize::try_from(size).unwrap());
    (i64::from(code), data)
}

fn the_debugger_attaches_and_hears_its_team_die_while_stopped() {
    let harness = Harness::new();
    let mut client = Client::connect(&harness.socket);
    let port = client.create_port(b"debugger");
    // Refused: a port of no one, this team itself, a team that never comes.
    assert_eq!(
        client.call(Call::InstallTeamDebugger, &[pid(), 999_999]),
        i64::from(B_BAD_PORT_ID)
    );
    assert_eq!(
        client.call(Call::InstallTeamDebugger, &[pid(), port]),
        i64::from(B_NOT_ALLOWED)
    );
    let started = Instant::now();
    assert_eq!(
        client.call(Call::InstallTeamDebugger, &[i64::from(i32::MAX - 7), port]),
        i64::from(B_BAD_TEAM_ID)
    );
    assert!(started.elapsed() >= Duration::from_millis(900), "the looks");

    let mut debuggee = Debuggee::start(&harness.socket);
    let team = debuggee.pid();
    // A port the debugger does not own is refused.
    let foreign = client.create_port(b"not the debugger's");
    assert_eq!(client.call(Call::SetPortOwner, &[foreign, team]), 0);
    assert_eq!(
        client.call(Call::InstallTeamDebugger, &[team, foreign]),
        i64::from(B_NOT_ALLOWED)
    );

    let nub = client.call(Call::InstallTeamDebugger, &[team, port]);
    assert!(nub >= 0, "install_team_debugger: {nub}");
    assert_eq!(debuggee.line(), format!("installed {nub}"));
    // The team now reports its nub port.
    let mut info = [0u8; size_of::<haiku_abi::haiku_team_info>()];
    assert_eq!(
        client.call(Call::GetTeamInfo, &[team, address_mut(&mut info)]),
        0
    );
    assert_eq!(
        i64::from(i32::from_ne_bytes(info[20..24].try_into().unwrap())),
        nub
    );
    // A second debugger is refused.
    assert_eq!(
        client.call(Call::InstallTeamDebugger, &[team, port]),
        i64::from(B_NOT_ALLOWED)
    );

    // The debuggee is stopped on its nub port; it dies there.
    thread::sleep(Duration::from_millis(100));
    debuggee.child.kill().unwrap();
    debuggee.child.wait().unwrap();
    let (code, data) = read_port(&mut client, port);
    assert_eq!(code, 10, "B_DEBUGGER_MESSAGE_TEAM_DELETED");
    assert_eq!(
        &data[..12],
        &[
            [255u8; 4],
            i32::try_from(team).unwrap().to_ne_bytes(),
            [255; 4]
        ]
        .concat()[..]
    );
    // Its nub port went with it.
    let mut port_info = [0u8; 64];
    assert_eq!(
        client.call(Call::GetPortInfo, &[nub, address_mut(&mut port_info)]),
        i64::from(B_BAD_PORT_ID)
    );
}

fn main() {
    if let Some(socket) = std::env::var_os(DEBUGGEE) {
        debuggee(Path::new(&socket));
        return;
    }
    // The server reads the debuggee's memory: as its ancestor, Yama
    // allows it.
    the_debugger_attaches_and_hears_its_team_die_while_stopped();
    println!("test the_debugger_attaches_and_hears_its_team_die_while_stopped ... ok");
}
