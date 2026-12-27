//! What the server's transcript tests share (ARCHITECTURE.md §18–§20): a
//! server process on its own runtime directory, a guest connection that
//! survives a call the server never answers, the transcript a request
//! sequence records, and its comparison with a golden transcript.
//!
//! The golden transcripts (`tests/fixtures/transcripts/*.txt`) were first
//! recorded from the Rust server, compared once with the C++ server it
//! replaced, and reviewed step by step against the kernel sources, which
//! decide what is right: each step where the two servers differed, or
//! whose result is not obvious, carries a [`Note`] citing the kernel file
//! and function. A run compares strictly: every step's label and result,
//! and the notes. Setting `HYCLONE_UPDATE_GOLDEN=1` ([`UPDATE`]) rewrites
//! the files from the run instead, for a deliberate change; its diff is
//! then reviewed against the kernel like the first recording.
//!
//! Ids are numbered by the server, so the transcript names them by order
//! of appearance; this process's pid is written `self`, the server's
//! `server`.

#![allow(
    dead_code,
    reason = "each differential test binary uses part of the shared harness"
)]

use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Mutex, PoisonError},
    thread,
    time::Duration,
};

use hyclone_proto::{REPLY_SIZE, Request, ServercallId as Call, decode_reply};

/// A server process on its own runtime directory.
pub struct Running {
    child: Child,
    dir: PathBuf,
}

impl Running {
    pub fn start(binary: &Path, tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("hcdiff-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("prefix")).unwrap();
        std::fs::create_dir_all(dir.join("run")).unwrap();
        std::fs::set_permissions(dir.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut child = Command::new(binary)
            .arg("--foreground")
            .env("HPREFIX", dir.join("prefix"))
            .env("HYCLONE_RUNTIME_DIR", dir.join("run/hyclone"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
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
        // The server logs "listening in" once its socket listens: wait for
        // that line (or the end of its log, if it fails first), then keep
        // draining the log so the server never blocks on it.
        let mut log = BufReader::new(child.stderr.take().unwrap());
        let mut seen = String::new();
        loop {
            let mut line = String::new();
            let read = log.read_line(&mut line).unwrap();
            assert!(
                read > 0,
                "{tag}: the server ended before listening:\n{seen}"
            );
            seen.push_str(&line);
            if line.contains(" listening in ") {
                break;
            }
        }
        thread::spawn(move || std::io::copy(&mut log, &mut std::io::sink()));
        let running = Self { child, dir };
        assert!(
            running.socket().exists(),
            "{tag}: no socket after listening"
        );
        running
    }

    pub fn socket(&self) -> PathBuf {
        self.dir.join("run/hyclone/server.sock")
    }

    /// What a request sequence needs to know about this server.
    pub fn context(&self) -> Context {
        Context {
            socket: self.socket(),
            shm: self.dir.join("run/hyclone/shm"),
            scratch: self.dir.join("prefix"),
            server: i64::from(self.child.id()),
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The server a sequence runs against.
#[derive(Debug, Clone)]
pub struct Context {
    /// Its socket.
    pub socket: PathBuf,
    /// Its shared-memory directory.
    pub shm: PathBuf,
    /// A directory of this test's own, for files it makes.
    pub scratch: PathBuf,
    /// Its pid.
    pub server: i64,
}

pub fn pid() -> i64 {
    i64::from(std::process::id())
}

pub fn tid() -> i64 {
    // SAFETY: gettid has no preconditions and cannot fail.
    i64::from(unsafe { libc::gettid() })
}

pub fn system_time() -> i64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid, writable timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut now) };
    now.tv_sec * 1_000_000 + now.tv_nsec / 1000
}

/// An address the server reads. Exposed: the server reaches the memory.
pub fn address<T: ?Sized>(value: &T) -> i64 {
    i64::try_from(std::ptr::from_ref(value).cast::<u8>().expose_provenance()).unwrap()
}

/// An address the server writes.
pub fn address_mut<T: ?Sized>(value: &mut T) -> i64 {
    i64::try_from(std::ptr::from_mut(value).cast::<u8>().expose_provenance()).unwrap()
}

pub fn length(bytes: &[u8]) -> i64 {
    i64::try_from(bytes.len()).unwrap()
}

/// The size of `T` as a call argument.
pub fn size_word<T>() -> i64 {
    i64::try_from(size_of::<T>()).unwrap()
}

/// `T` with every byte zero.
pub fn zeroed<T>() -> T {
    // SAFETY: only used for the C info structures, whose fields are
    // integers, arrays of them, raw pointers and optional function
    // pointers: all valid as zero bytes.
    unsafe { std::mem::MaybeUninit::<T>::zeroed().assume_init() }
}

/// Copies `src` into the C characters `dst`.
pub fn put(dst: &mut [i8], src: &[u8]) {
    for (to, from) in dst.iter_mut().zip(src) {
        *to = i8::from_ne_bytes([*from]);
    }
}

/// The C string in `chars`, up to its NUL.
pub fn text(chars: &[i8]) -> String {
    let bytes: Vec<u8> = chars
        .iter()
        .map(|&c| c.to_ne_bytes()[0])
        .take_while(|&c| c != 0)
        .collect();
    format!("{:?}", String::from_utf8_lossy(&bytes))
}

/// What a step records when the server sends no reply in [`REPLY_WAIT`].
pub const NO_REPLY: i64 = i64::MIN;

/// How long a step waits for its reply. Every step of a sequence is meant
/// to answer within it (the blocking ones are woken by another connection
/// well within it, `wait_for_app_load` gives up after 3 s).
pub const REPLY_WAIT: Duration = Duration::from_secs(5);

/// One guest thread's connection.
#[derive(Debug)]
pub struct Client {
    stream: UnixStream,
    socket: PathBuf,
}

impl Client {
    fn open(socket: &Path) -> UnixStream {
        let stream = UnixStream::connect(socket).unwrap();
        stream.set_read_timeout(Some(REPLY_WAIT)).unwrap();
        stream
    }

    pub fn connect(socket: &Path) -> Self {
        let mut client = Self {
            stream: Self::open(socket),
            socket: socket.to_owned(),
        };
        assert_eq!(client.call(Call::Connect, &[pid(), tid()]), 0, "connect");
        client
    }

    /// The reply word, or [`NO_REPLY`]. After no reply, the connection is
    /// replaced by a new one (the old call may never end).
    pub fn call(&mut self, call: Call, args: &[i64]) -> i64 {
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

/// Runs `body` on a new thread of this process, so a new guest thread with
/// its own connection, and returns its result. The connection closes (the
/// thread leaves the team) when `body` returns.
pub fn elsewhere<R: Send + 'static>(
    socket: &Path,
    body: impl FnOnce(&mut Client) -> R + Send + 'static,
) -> R {
    let socket = socket.to_owned();
    thread::spawn(move || body(&mut Client::connect(&socket)))
        .join()
        .unwrap()
}

/// A reply word as the transcript shows it.
pub fn word(value: i64) -> String {
    if value == NO_REPLY {
        format!("no reply in {} s", REPLY_WAIT.as_secs())
    } else {
        format!("{value:#x}")
    }
}

/// The record of one run: each step's label and result. Ids are named by
/// order of appearance (`area0`, `image1`, …), not by value.
#[derive(Debug, Default)]
pub struct Transcript {
    pub steps: Vec<(&'static str, String)>,
    /// The name of each id seen, by kind.
    names: HashMap<(&'static str, i64), String>,
    /// Names given so far, by kind.
    counts: HashMap<&'static str, usize>,
}

impl Transcript {
    pub fn new() -> Self {
        let mut t = Self::default();
        t.name_as("team", pid(), "self");
        t
    }

    fn fresh(&mut self, kind: &'static str) -> String {
        let count = self.counts.entry(kind).or_default();
        let name = format!("{kind}{count}");
        *count += 1;
        name
    }

    /// Gives `id` of `kind` the next name (replacing an older holder of the
    /// id: a server may reuse a freed id at once). An error code (negative)
    /// is kept as it is.
    pub fn new_name(&mut self, kind: &'static str, id: i64) -> String {
        if id < 0 {
            return format!("error {}", word(id));
        }
        let name = self.fresh(kind);
        self.names.insert((kind, id), name.clone());
        name
    }

    /// Names `id` of `kind` explicitly.
    pub fn name_as(&mut self, kind: &'static str, id: i64, name: &str) {
        self.names.insert((kind, id), name.to_owned());
    }

    /// Forgets `id` of `kind` (it was freed).
    pub fn forget(&mut self, kind: &'static str, id: i64) {
        self.names.remove(&(kind, id));
    }

    /// The name of `id` of `kind`; an error code (negative) is kept as it is.
    pub fn name(&self, kind: &'static str, id: i64) -> String {
        if id < 0 {
            return format!("error {}", word(id));
        }
        self.names
            .get(&(kind, id))
            .cloned()
            .unwrap_or_else(|| format!("an unknown {kind}"))
    }

    /// The name of `id` of `kind`, given one if it is new.
    pub fn seen(&mut self, kind: &'static str, id: i64) -> String {
        if id >= 0 && !self.names.contains_key(&(kind, id)) {
            return self.new_name(kind, id);
        }
        self.name(kind, id)
    }

    pub fn status(&mut self, label: &'static str, status: i64) {
        self.note(label, word(status));
    }

    /// Records a create: a new name, or the error. Returns `id`.
    pub fn created(&mut self, label: &'static str, kind: &'static str, id: i64) -> i64 {
        let name = self.new_name(kind, id);
        self.note(label, name);
        id
    }

    /// Records a lookup that returns an id of `kind`.
    pub fn found(&mut self, label: &'static str, kind: &'static str, id: i64) {
        let name = self.name(kind, id);
        self.note(label, name);
    }

    pub fn note(&mut self, label: &'static str, text: String) {
        eprintln!("step {label}: {text}");
        self.steps.push((label, text));
    }
}

/// The servers run one at a time: `PR_SET_PTRACER` names one tracer per
/// process, so two servers at once could not both reach this process.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Set to `1`, the golden transcripts are rewritten from this run instead
/// of compared with it.
pub const UPDATE: &str = "HYCLONE_UPDATE_GOLDEN";

/// What a step of a golden transcript is checked against, when its result
/// is not obvious: the kernel source (file and function) that decides it,
/// and what the C++ server answered instead, if it differed.
pub struct Note {
    /// The step's label.
    pub step: &'static str,
    /// The citation, one or more lines.
    pub kernel: &'static str,
}

/// Where the golden transcript `name` lives.
pub fn golden_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/transcripts")
        .join(format!("{name}.txt"))
}

/// The golden file's text for `steps`: a header, then each step as
/// `label => result`, each note as `#` lines above its step.
fn render(name: &str, steps: &[(&'static str, String)], notes: &[Note]) -> String {
    let mut out = format!(
        "# The Rust server's transcript of the sequence `{name}`, reviewed\n\
         # against the kernel sources (hyclone-deps/airos/src/system/kernel).\n\
         # Each step is `label => result`; ids are named by order of\n\
         # appearance. The notes come from the test's source. Rewrite with\n\
         # {UPDATE}=1 (crates/hyclone-server/tests/harness/mod.rs), then\n\
         # review the diff against the kernel before committing it.\n"
    );
    let mut noted = Vec::new();
    for (label, result) in steps {
        if !noted.contains(label) {
            noted.push(*label);
            for note in notes.iter().filter(|note| note.step == *label) {
                out.push_str("#\n");
                for line in note.kernel.lines() {
                    out.push_str("# ");
                    out.push_str(line.trim());
                    out.push('\n');
                }
            }
        }
        out.push_str(&format!("{label} => {}\n", result.escape_debug()));
    }
    out
}

/// Runs `sequence` on the Rust server and compares its transcript with the
/// golden transcript `name` (under `tests/fixtures/transcripts/`): every
/// step, its label, its result and the notes, exactly. With
/// [`UPDATE`]` =1` the golden file is rewritten instead.
pub fn check(name: &str, sequence: fn(&Context) -> Transcript, notes: &[Note]) {
    let steps = {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        let server = Running::start(Path::new(env!("CARGO_BIN_EXE_hyclone_server")), name);
        sequence(&server.context()).steps
    };
    for (label, _) in &steps {
        assert!(
            !label.contains(" => "),
            "a label holds the separator: {label}"
        );
    }
    for note in notes {
        assert!(
            steps.iter().any(|(step, _)| *step == note.step),
            "a note names no step: {}",
            note.step
        );
    }
    let ours = render(name, &steps, notes);
    let path = golden_path(name);
    if std::env::var_os(UPDATE).is_some_and(|v| v == "1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &ours).unwrap();
        println!("{UPDATE}=1: rewrote {}", path.display());
        return;
    }
    let golden = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "no golden transcript at {} ({e}); record one with {UPDATE}=1",
            path.display()
        )
    });
    if golden == ours {
        println!("{} steps as in {}", steps.len(), path.display());
        return;
    }
    // Every difference, and only the differences, by step.
    let entries = |text: &str| -> Vec<String> {
        text.lines()
            .filter(|line| !line.starts_with('#'))
            .map(str::to_owned)
            .collect()
    };
    let (want, got) = (entries(&golden), entries(&ours));
    let mut report = Vec::new();
    for at in 0..want.len().max(got.len()) {
        let (w, g) = (want.get(at), got.get(at));
        if w != g {
            report.push(format!(
                "step {at}:\n  golden {}\n  now    {}",
                w.map_or("(none)", String::as_str),
                g.map_or("(none)", String::as_str)
            ));
        }
    }
    let comments = |text: &str| -> Vec<String> {
        text.lines()
            .filter(|line| line.starts_with('#'))
            .map(str::to_owned)
            .collect()
    };
    if comments(&golden) != comments(&ours) {
        report.push("the notes differ from the test's source".to_owned());
    }
    if report.is_empty() {
        report.push("a note stands above another step than in the test's source".to_owned());
    }
    panic!(
        "the transcript differs from {} in {} place(s):\n{}",
        path.display(),
        report.len(),
        report.join("\n")
    );
}
