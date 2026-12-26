//! Regression tests for peer authentication (fork security fix F2).
//!
//! Upstream hyclone_server registered whatever PID and TID a client claimed
//! in its connect call, and then read and wrote that PID's memory. Installed
//! with file capabilities (CAP_SYS_PTRACE), that let any local user write
//! into a root process. This program talks the wire protocol
//! (`hyclone-proto`), like an attacker would, and checks that the server
//! refuses every identity the kernel does not confirm.
//!
//! Usage: `peer_auth_test <path to the server socket> [--expect-vulnerable]`
//!
//! `--expect-vulnerable` inverts the fake-PID check, so the same program
//! shows the bug against an upstream server (same user only: the victim
//! opens itself to any ptracer, standing in for the capabilities upstream
//! installs).
//!
//! Exit status: 0 when every check matched, 1 otherwise, 2 for a usage
//! error.

#![deny(unsafe_code)]

#[allow(unsafe_code, reason = "the one module with unsafe code")]
mod sys;

use std::{
    env,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{net::UnixStream, process::parent_id},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, ExitCode, Stdio},
    sync::atomic::{AtomicU8, Ordering},
};

use haiku_abi::B_NOT_ALLOWED;
use hyclone_proto::{MAX_ARGS, REPLY_SIZE, Request, ServercallId as Call, decode_reply};

/// The first argument that makes this program the victim process instead
/// of the client. Only the client passes it, to its own executable.
const VICTIM_FLAG: &str = "--victim-process";

const CANARY: u8 = 0x41;
const CANARY_SIZE: usize = 512;

/// The canary buffer, in the victim (the server must not write it) or in
/// the honest client (the server must write it). Another process writes it
/// at the address this one hands out, so it is read with atomic loads.
static BUFFER: [AtomicU8; CANARY_SIZE] = [const { AtomicU8::new(0) }; CANARY_SIZE];

fn fill_buffer() {
    for byte in &BUFFER {
        byte.store(CANARY, Ordering::SeqCst);
    }
}

fn buffer_intact() -> bool {
    BUFFER
        .iter()
        .all(|byte| byte.load(Ordering::SeqCst) == CANARY)
}

/// The buffer's address, as the integer that goes on the wire.
fn buffer_address() -> i64 {
    let address = BUFFER.as_ptr().expose_provenance().cast_signed();
    i64::try_from(address).expect("pointers are 64 bits wide: hyclone-proto asserts it")
}

/// The PASS and FAIL lines, and the count of failures.
#[derive(Debug, Default)]
struct Checks {
    failures: u32,
}

impl Checks {
    fn check(&mut self, condition: bool, what: &str) {
        println!("{}: {what}", if condition { "PASS" } else { "FAIL" });
        if !condition {
            self.failures += 1;
        }
    }
}

/// A reply word, or why there was none.
type Reply = io::Result<i64>;

/// True when `reply` is exactly `B_NOT_ALLOWED`.
fn not_allowed(reply: &Reply) -> bool {
    matches!(reply, Ok(value) if *value == i64::from(B_NOT_ALLOWED))
}

fn show(reply: &Reply) -> String {
    match reply {
        Ok(value) => value.to_string(),
        Err(error) => format!("no reply ({error})"),
    }
}

/// The six argument words of a request: `args`, then zeros.
fn words<const N: usize>(args: [i64; N]) -> [i64; MAX_ARGS] {
    const { assert!(N <= MAX_ARGS, "a request has at most MAX_ARGS arguments") };
    let mut words = [0; MAX_ARGS];
    for (word, arg) in words.iter_mut().zip(args) {
        *word = arg;
    }
    words
}

/// Sends one servercall and returns the server's reply.
fn call<const N: usize>(stream: &mut UnixStream, id: Call, args: [i64; N]) -> Reply {
    stream.write_all(&Request::new(id, words(args)).encode())?;
    let mut reply = [0u8; REPLY_SIZE];
    stream.read_exact(&mut reply)?;
    Ok(decode_reply(reply))
}

/// `connect` claiming process `pid` and thread `tid`. Upstream's layout:
/// pid, tid, uid, gid, euid, egid. The IDs are claims too; the fixed server
/// ignores them.
fn connect_as(stream: &mut UnixStream, pid: i64, tid: i64) -> Reply {
    call(stream, Call::Connect, [pid, tid, 0, 0, 0, 0])
}

/// A process that is not a HyClone client: this program run with
/// [`VICTIM_FLAG`]. It reports the address of a buffer full of canary
/// bytes, waits, then reports whether the buffer is intact.
#[derive(Debug)]
struct Victim {
    child: Child,
    to_victim: ChildStdin,
    from_victim: BufReader<ChildStdout>,
    /// The victim's process id, and the id of its only thread.
    pid: i64,
    address: i64,
}

impl Victim {
    fn start() -> io::Result<Self> {
        let mut child = Command::new(env::current_exe()?)
            .arg(VICTIM_FLAG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let pipes = child.stdin.take().zip(child.stdout.take());
        let Some((to_victim, from_victim)) = pipes else {
            end(child);
            return Err(io::Error::other("the victim's pipes are missing"));
        };
        let mut from_victim = BufReader::new(from_victim);
        let mut line = String::new();
        let address = from_victim
            .read_line(&mut line)
            .and_then(|_| parse_address(&line));
        match address {
            Ok(address) => Ok(Self {
                pid: i64::from(child.id()),
                child,
                to_victim,
                from_victim,
                address,
            }),
            Err(error) => {
                end(child);
                Err(error)
            }
        }
    }

    /// True when the victim's canary is intact. Ends the victim.
    fn finish(self) -> bool {
        let Self {
            child,
            mut to_victim,
            mut from_victim,
            ..
        } = self;
        let mut answer = [0u8];
        let answered = to_victim
            .write_all(b"g")
            .and_then(|()| from_victim.read_exact(&mut answer))
            .is_ok();
        drop(to_victim);
        drop(from_victim);
        // The victim exits after its answer (or at the end of its stdin).
        reap(child);
        answered && answer == *b"I"
    }
}

/// Ends and reaps a victim that failed to start.
fn end(mut child: Child) {
    if let Err(error) = child.kill() {
        println!("  note: ending the victim: {error}");
    }
    reap(child);
}

/// Waits for `child` to exit. Its status does not count: only its answer.
fn reap(mut child: Child) {
    if let Err(error) = child.wait() {
        println!("  note: waiting for the victim: {error}");
    }
}

fn parse_address(line: &str) -> io::Result<i64> {
    let digits = line.trim().trim_start_matches("0x");
    u64::from_str_radix(digits, 16)
        .map(u64::cast_signed)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// The victim's side: see [`Victim`].
fn victim() -> ExitCode {
    // Stand-in for CAP_SYS_PTRACE: any process of this user may now reach
    // this one, even under Yama ptrace_scope=1.
    if let Err(error) = sys::allow_any_ptracer() {
        eprintln!("victim: PR_SET_PTRACER: {error}");
        return ExitCode::from(2);
    }
    fill_buffer();
    let mut stdout = io::stdout().lock();
    if writeln!(stdout, "{:#x}", buffer_address())
        .and_then(|()| stdout.flush())
        .is_err()
    {
        return ExitCode::from(2);
    }
    let mut go = [0u8];
    if io::stdin().lock().read_exact(&mut go).is_err() {
        return ExitCode::from(2);
    }
    let answer = if buffer_intact() { b"I" } else { b"C" };
    if stdout
        .write_all(answer)
        .and_then(|()| stdout.flush())
        .is_err()
    {
        return ExitCode::from(2);
    }
    ExitCode::SUCCESS
}

/// The escalation: claim the victim's PID, then ask for thread info to be
/// written to an address inside the victim.
fn fake_pid(socket: &Path, checks: &mut Checks, expect_vulnerable: bool) {
    let victim = match Victim::start() {
        Ok(victim) => victim,
        Err(error) => {
            println!("  {error}");
            checks.check(false, "start the victim process");
            return;
        }
    };
    let mut stream = match UnixStream::connect(socket) {
        Ok(stream) => stream,
        Err(error) => {
            println!("  {error}");
            checks.check(false, "connect to the server socket");
            victim.finish();
            return;
        }
    };

    let connect_result = connect_as(&mut stream, victim.pid, victim.pid);
    let info_result = call(
        &mut stream,
        Call::GetThreadInfo,
        [victim.pid, victim.address],
    );
    drop(stream);
    let pid = victim.pid;
    let intact = victim.finish();

    println!(
        "  connect as victim {pid}: {}; get_thread_info: {}",
        show(&connect_result),
        show(&info_result)
    );

    if expect_vulnerable {
        checks.check(
            matches!(connect_result, Ok(0)) && !intact,
            "upstream: connect with a fake PID is accepted and the victim's memory is overwritten",
        );
    } else {
        checks.check(
            not_allowed(&connect_result),
            "connect with another process's PID is refused",
        );
        checks.check(intact, "the victim's memory is unchanged");
    }
}

/// A real PID with a TID that belongs to another process.
fn fake_tid(socket: &Path, checks: &mut Checks) {
    let victim = match Victim::start() {
        Ok(victim) => victim,
        Err(error) => {
            println!("  {error}");
            checks.check(false, "start the victim process");
            return;
        }
    };
    let result = UnixStream::connect(socket)
        .and_then(|mut stream| connect_as(&mut stream, i64::from(std::process::id()), victim.pid));
    victim.finish();
    checks.check(
        not_allowed(&result),
        "connect with this PID but another process's TID is refused",
    );
}

/// `request_ack` also names a PID and TID; it must get the same check.
fn fake_request_ack(socket: &Path, checks: &mut Checks) {
    let victim = match Victim::start() {
        Ok(victim) => victim,
        Err(error) => {
            println!("  {error}");
            checks.check(false, "start the victim process");
            return;
        }
    };
    let result = UnixStream::connect(socket)
        .and_then(|mut stream| call(&mut stream, Call::RequestAck, [victim.pid, victim.pid]));
    victim.finish();
    checks.check(
        not_allowed(&result),
        "request_ack with another process's PID is refused",
    );
}

/// The honest path still works without capabilities: connect as ourselves,
/// name the server as our ptracer, and let it write into our own memory.
fn honest_client(socket: &Path, checks: &mut Checks) {
    let mut stream = match UnixStream::connect(socket) {
        Ok(stream) => stream,
        Err(error) => {
            println!("  {error}");
            checks.check(false, "connect to the server socket");
            return;
        }
    };
    let tid = sys::gettid();
    let connect_result = connect_as(&mut stream, i64::from(std::process::id()), tid);
    checks.check(
        matches!(connect_result, Ok(0)),
        "connect with our own PID and TID is accepted",
    );

    let server_pid = call(&mut stream, Call::GetServerPid, []);
    let server_pid = server_pid.ok().filter(|&pid| pid > 0);
    checks.check(server_pid.is_some(), "get_server_pid returns a PID");
    if let Some(pid) = server_pid
        && let Err(error) = sys::allow_ptracer(pid)
    {
        // The next check fails if the server needed it.
        println!("  PR_SET_PTRACER {pid}: {error}");
    }

    fill_buffer();
    let info_result = call(&mut stream, Call::GetThreadInfo, [tid, buffer_address()]);
    let written = !buffer_intact();
    checks.check(
        matches!(info_result, Ok(0)) && written,
        "get_thread_info writes into our own memory without capabilities",
    );

    // fork() names a child PID: a process that is not our child is refused.
    // A child exists meanwhile, so that "has some child" is not enough.
    match Victim::start() {
        Ok(victim) => {
            // The victim is our child, so use our parent instead: not a child.
            let fork_result = call(&mut stream, Call::Fork, [i64::from(parent_id())]);
            checks.check(
                not_allowed(&fork_result),
                "fork naming a process that is not our child is refused",
            );
            victim.finish();
        }
        Err(error) => {
            println!("  {error}");
            checks.check(false, "start the victim process");
        }
    }

    // Only the checks above count; the disconnect just ends the team.
    if let Err(error) = call(&mut stream, Call::Disconnect, []) {
        println!("  note: disconnect: {error}");
    }
}

/// A connection the server is closing must not take a newer connection
/// with it. A server that names connections by their socket gets a closed
/// socket's number back from the kernel at the next accept, so this
/// alternates a closed connection with an honest one many times and checks
/// every honest call.
fn reconnect_after_close(socket: &Path, checks: &mut Checks) {
    const ROUNDS: u32 = 2000;
    let pid = i64::from(std::process::id());
    let tid = sys::gettid();
    let mut broken = 0u32;
    let mut unanswered_disconnects = 0u32;
    for _ in 0..ROUNDS {
        // Opened and closed at once. Whether it connected does not count:
        // the honest connection below is what is checked.
        drop(UnixStream::connect(socket));

        let Ok(mut stream) = UnixStream::connect(socket) else {
            broken += 1;
            continue;
        };
        let connected = matches!(connect_as(&mut stream, pid, tid), Ok(0));
        let answered =
            connected && matches!(call(&mut stream, Call::GetServerPid, []), Ok(pid) if pid > 0);
        if !answered {
            broken += 1;
        }
        // Only the calls above count; the disconnect just ends the team.
        // Its failures are counted, to print one line, not one per round.
        if call(&mut stream, Call::Disconnect, []).is_err() {
            unanswered_disconnects += 1;
        }
    }
    if unanswered_disconnects != 0 {
        println!("  note: {unanswered_disconnects} disconnects got no reply");
    }
    if broken != 0 {
        println!("  {broken} of {ROUNDS} honest connections were broken by a closed one");
    }
    checks.check(
        broken == 0,
        "closing a connection leaves the next connection on its socket number alone",
    );
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    if args.get(1).map(String::as_str) == Some(VICTIM_FLAG) {
        return victim();
    }
    let Some(socket) = args.get(1).map(PathBuf::from) else {
        eprintln!(
            "usage: {} <socket path> [--expect-vulnerable]",
            args.first().map_or("peer_auth_test", String::as_str)
        );
        return ExitCode::from(2);
    };
    let expect_vulnerable = args.get(2).map(String::as_str) == Some("--expect-vulnerable");

    let mut checks = Checks::default();
    fake_pid(&socket, &mut checks, expect_vulnerable);
    if !expect_vulnerable {
        fake_tid(&socket, &mut checks);
        fake_request_ack(&socket, &mut checks);
        honest_client(&socket, &mut checks);
        reconnect_after_close(&socket, &mut checks);
    }

    let failures = checks.failures;
    println!(
        "{} ({failures} failed)",
        if failures == 0 {
            "ALL PASSED"
        } else {
            "FAILURES"
        }
    );
    if failures == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
