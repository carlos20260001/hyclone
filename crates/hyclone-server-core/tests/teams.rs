//! Images, teams and threads over a real socket (R2c): this test process is
//! the guest, authenticated by the kernel like any client, and each
//! connection is one of its threads.

use std::{
    io::{Read, Write},
    mem::offset_of,
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use haiku_abi::{
    B_BAD_ADDRESS, B_BAD_TEAM_ID, B_BAD_THREAD_ID, B_BAD_VALUE, B_ENTRY_NOT_FOUND,
    B_NAME_NOT_FOUND, B_NO_MEMORY, B_NOT_ALLOWED, B_RELATIVE_TIMEOUT, B_TIMED_OUT,
    HAIKU_POSIX_ESRCH, haiku_extended_image_info, haiku_image_info, haiku_image_type_B_APP_IMAGE,
    haiku_image_type_B_LIBRARY_IMAGE, haiku_team_info, haiku_thread_info,
    haiku_thread_state_B_THREAD_SUSPENDED,
};
use hyclone_proto::{REPLY_SIZE, Request, ServercallId as Call, decode_reply};
use hyclone_server_core::{MAX_DATA_SIZE, Server};

mod stops;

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
            "hcteams-{}-{}",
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

    /// A connection on a new thread that stays until the sender is
    /// dropped; returns its thread id.
    fn parked(&self) -> (i64, mpsc::Sender<()>) {
        let (stop, stopped) = mpsc::channel::<()>();
        let (tid, _) = self.thread(move |_| {
            let _ = stopped.recv();
        });
        (tid, stop)
    }

    /// A connection on a new thread of this process (so a new guest
    /// thread), which runs `body` and returns its result. Its thread id is
    /// sent first, before `body` runs.
    fn thread<R: Send + 'static>(
        &self,
        body: impl FnOnce(&mut Client) -> R + Send + 'static,
    ) -> (i64, JoinHandle<R>) {
        let path = self.path.clone();
        let (tx, rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            let mut client = Client::connect(&path);
            tx.send(tid()).unwrap();
            body(&mut client)
        });
        (rx.recv().unwrap(), handle)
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

/// A local address the server only reads.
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

fn err(code: i32) -> i64 {
    i64::from(code)
}

/// `T` with every byte zero.
fn zeroed<T>() -> T {
    // SAFETY: only used for the C info structures here, whose fields are
    // integers, arrays of them, raw pointers and optional function
    // pointers: all valid as zero bytes.
    unsafe { std::mem::MaybeUninit::<T>::zeroed().assume_init() }
}

/// `body` finishes within ten seconds, or the server is wedged.
fn finishes<R: Send + 'static>(handle: JoinHandle<R>, what: &str) -> R {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(handle.join().unwrap());
    });
    rx.recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| panic!("{what} never finished: the server is wedged"))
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

    fn register_image(&mut self, kind: u32, name: &[u8]) -> i64 {
        let mut info: haiku_extended_image_info = zeroed();
        info.basic_info.type_ = kind;
        info.basic_info.text_size = 4096;
        put(&mut info.basic_info.name, name);
        let size = i64::try_from(size_of::<haiku_extended_image_info>()).unwrap();
        self.call(Call::RegisterImage, &[address(&info), size])
    }

    fn next_image(&mut self, team: i64, cookie: &mut i32) -> (i64, haiku_image_info) {
        let mut info: haiku_image_info = zeroed();
        let size = i64::try_from(size_of::<haiku_image_info>()).unwrap();
        let status = self.call(
            Call::GetNextImageInfo,
            &[team, address_mut(cookie), address_mut(&mut info), size],
        );
        (status, info)
    }

    fn team_info(&mut self, team: i64) -> (i64, haiku_team_info) {
        let mut info: haiku_team_info = zeroed();
        let status = self.call(Call::GetTeamInfo, &[team, address_mut(&mut info)]);
        (status, info)
    }

    fn thread_info(&mut self, thread: i64) -> haiku_thread_info {
        let mut info: haiku_thread_info = zeroed();
        assert_eq!(
            self.call(Call::GetThreadInfo, &[thread, address_mut(&mut info)]),
            0
        );
        info
    }

    fn send_data(&mut self, thread: i64, code: i64, data: &[u8]) -> i64 {
        self.call(Call::SendData, &[thread, code, address(data), length(data)])
    }

    /// `receive_data` into a buffer of `capacity`: (code, sender, data).
    fn receive_data(&mut self, capacity: usize) -> (i64, i32, Vec<u8>) {
        let mut sender = 0i32;
        let mut buffer = vec![0u8; capacity];
        let code = self.call(
            Call::ReceiveData,
            &[
                address_mut(&mut sender),
                address_mut(buffer.as_mut_slice()),
                i64::try_from(capacity).unwrap(),
            ],
        );
        (code, sender, buffer)
    }
}

/// Copies `src` into the C characters `dst`.
fn put(dst: &mut [i8], src: &[u8]) {
    for (to, from) in dst.iter_mut().zip(src) {
        *to = i8::from_ne_bytes([*from]);
    }
}

fn name_of(bytes: &[i8]) -> Vec<u8> {
    bytes
        .iter()
        .map(|&b| b.to_ne_bytes()[0])
        .take_while(|&b| b != 0)
        .collect()
}

#[test]
fn images_register_describe_walk_and_unregister() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let app = guest.register_image(haiku_image_type_B_APP_IMAGE, b"/bin/app");
    let lib = guest.register_image(haiku_image_type_B_LIBRARY_IMAGE, b"/lib/libroot.so");
    assert!(app > 0 && lib > app, "{app} {lib}");

    // The wrong size, or a bad address: refused.
    assert_eq!(guest.call(Call::RegisterImage, &[0, 8]), err(B_BAD_VALUE));
    let size = i64::try_from(size_of::<haiku_extended_image_info>()).unwrap();
    assert_eq!(
        guest.call(Call::RegisterImage, &[8, size]),
        err(B_BAD_ADDRESS)
    );

    let mut info: haiku_image_info = zeroed();
    let basic = i64::try_from(size_of::<haiku_image_info>()).unwrap();
    assert_eq!(
        guest.call(Call::GetImageInfo, &[lib, address_mut(&mut info), basic]),
        0
    );
    assert_eq!(i64::from(info.id), lib);
    assert_eq!(info.type_, haiku_image_type_B_LIBRARY_IMAGE);
    assert_eq!(info.text_size, 4096);
    assert_eq!(name_of(&info.name), b"/lib/libroot.so");
    // image.cpp:_user_get_image_info refuses only a size above image_info;
    // a shorter one is accepted, and only that many bytes are written.
    assert_eq!(
        guest.call(
            Call::GetImageInfo,
            &[lib, address_mut(&mut info), basic - 1]
        ),
        0
    );
    let mut short = [0xa5u8; size_of::<haiku_image_info>()];
    assert_eq!(
        guest.call(
            Call::GetImageInfo,
            &[lib, address_mut(&mut short), basic - 8]
        ),
        0
    );
    assert_eq!(&short[..4], &i32::try_from(lib).unwrap().to_ne_bytes());
    assert_eq!(short[short.len() - 8..], [0xa5; 8]);
    assert_eq!(
        guest.call(
            Call::GetImageInfo,
            &[lib, address_mut(&mut info), basic + 1]
        ),
        err(B_BAD_VALUE)
    );
    // image.cpp:_get_image_info: an unknown id is B_ENTRY_NOT_FOUND.
    assert_eq!(
        guest.call(Call::GetImageInfo, &[999, address_mut(&mut info), basic]),
        err(B_ENTRY_NOT_FOUND)
    );

    // The walk (image.cpp:_get_next_image_info): team 0 is the caller; the
    // cookie is the index of the next image, moved on by one for each, and
    // left as it was when the walk ends with B_ENTRY_NOT_FOUND.
    let mut cookie = 0i32;
    let (status, first) = guest.next_image(0, &mut cookie);
    assert_eq!((status, i64::from(first.id)), (0, app));
    assert_eq!(cookie, 1);
    let (status, second) = guest.next_image(pid(), &mut cookie);
    assert_eq!((status, i64::from(second.id)), (0, lib));
    assert_eq!(cookie, 2);
    assert_eq!(guest.next_image(0, &mut cookie).0, err(B_ENTRY_NOT_FOUND));
    assert_eq!(cookie, 2);
    // An unknown team: Team::Get fails, B_BAD_TEAM_ID.
    let mut cookie = 0i32;
    assert_eq!(guest.next_image(1, &mut cookie).0, err(B_BAD_TEAM_ID));

    assert_eq!(guest.call(Call::UnregisterImage, &[app]), 0);
    // image.cpp:unregister_image: an id the team does not have is
    // B_ENTRY_NOT_FOUND.
    assert_eq!(
        guest.call(Call::UnregisterImage, &[app]),
        err(B_ENTRY_NOT_FOUND)
    );
    let mut cookie = 0i32;
    assert_eq!(i64::from(guest.next_image(0, &mut cookie).1.id), lib);
    assert_eq!(guest.call(Call::ImageRelocated, &[app]), err(B_BAD_VALUE));
}

/// A short buffer and a guard pattern after it: an image call given the
/// short size may write the buffer, and must leave the guard alone.
const GUARDED: usize = size_of::<haiku_image_info>() + 64;

#[test]
fn a_short_size_writes_only_that_many_bytes() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let lib = guest.register_image(haiku_image_type_B_LIBRARY_IMAGE, b"/lib/libroot.so");
    // image.cpp:_user_get_image_info and _user_get_next_image_info copy
    // `size` bytes (user_memcpy(userInfo, &info, size)), never more.
    let short = offset_of!(haiku_image_info, name) + 4;
    let length = i64::try_from(short).unwrap();
    for walk in [false, true] {
        let mut buffer = [0xa5u8; GUARDED];
        let at = address_mut(&mut buffer);
        let status = if walk {
            let mut cookie = 0i32;
            guest.call(
                Call::GetNextImageInfo,
                &[0, address_mut(&mut cookie), at, length],
            )
        } else {
            guest.call(Call::GetImageInfo, &[lib, at, length])
        };
        assert_eq!(status, 0, "walk {walk}");
        assert_eq!(&buffer[short - 4..short], b"/lib", "walk {walk}");
        assert!(
            buffer[short..].iter().all(|&b| b == 0xa5),
            "walk {walk}: bytes past the size were written"
        );
        // An unknown id writes no further either.
        let mut buffer = [0xa5u8; GUARDED];
        let at = address_mut(&mut buffer);
        assert_eq!(
            guest.call(Call::GetImageInfo, &[999, at, length]),
            err(B_ENTRY_NOT_FOUND)
        );
        assert!(buffer[short..].iter().all(|&b| b == 0xa5));
    }
}

#[test]
fn a_huge_or_negative_cookie_ends_the_walk() {
    let harness = Harness::new();
    let mut guest = harness.client();
    guest.register_image(haiku_image_type_B_APP_IMAGE, b"/bin/app");
    // image.cpp:_get_next_image_info: no image at the cookie's index is
    // B_ENTRY_NOT_FOUND, and the cookie is left as it was.
    for start in [i32::MAX, i32::MIN, -1, 1, 500] {
        let mut cookie = start;
        assert_eq!(
            guest.next_image(0, &mut cookie).0,
            err(B_ENTRY_NOT_FOUND),
            "cookie {start}"
        );
        assert_eq!(cookie, start);
    }
}

#[test]
fn a_relocated_app_image_tells_the_waiting_parent() {
    let harness = Harness::new();
    let mut child = harness.client();
    let app = child.register_image(haiku_image_type_B_APP_IMAGE, b"/bin/app");
    let lib = child.register_image(haiku_image_type_B_LIBRARY_IMAGE, b"/lib/x.so");

    // A library relocated says nothing; the app image does.
    assert_eq!(child.call(Call::ImageRelocated, &[lib]), 0);
    let (_, parent) = harness.thread(|parent| parent.call(Call::WaitForAppLoad, &[pid()]));
    thread::sleep(Duration::from_millis(50));
    assert_eq!(child.call(Call::ImageRelocated, &[app]), 0);
    assert_eq!(finishes(parent, "wait_for_app_load"), 0);

    // A failure is passed on; a notification is collected only once.
    assert_eq!(child.call(Call::NotifyLoadingApp, &[err(B_NO_MEMORY)]), 0);
    assert_eq!(child.call(Call::WaitForAppLoad, &[pid()]), err(B_NO_MEMORY));
    let start = Instant::now();
    assert_eq!(
        child.call(Call::WaitForAppLoad, &[pid()]),
        err(HAIKU_POSIX_ESRCH)
    );
    assert!(start.elapsed() >= Duration::from_secs(2));
}

#[test]
fn team_info_is_registered_by_the_team_and_walked() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let mut info: haiku_team_info = zeroed();
    info.team = i32::try_from(pid()).unwrap();
    info.argc = 2;
    put(&mut info.args, b"app -x");
    info.debugger_nub_thread = -1;
    info.debugger_nub_port = -1;
    info.uid = 0;
    assert_eq!(guest.call(Call::RegisterTeamInfo, &[address(&info)]), 0);
    // Another team's information: not the caller's to give.
    let mut other = info;
    other.team += 1;
    assert_eq!(
        guest.call(Call::RegisterTeamInfo, &[address(&other)]),
        err(B_NOT_ALLOWED)
    );
    assert_eq!(guest.call(Call::RegisterTeamInfo, &[8]), err(B_BAD_ADDRESS));

    let (_, _second) = harness.parked();
    guest.register_image(haiku_image_type_B_APP_IMAGE, b"/bin/app");
    let (status, mine) = guest.team_info(0);
    assert_eq!(status, 0);
    assert_eq!(i64::from(mine.team), pid());
    assert_eq!(mine.argc, 2);
    assert_eq!(name_of(&mine.args), b"app -x");
    // The server's own counts: two connected threads, one image.
    assert_eq!((mine.thread_count, mine.image_count), (2, 1));
    // The R1 fields (team.cpp:fill_team_info): the program's file name,
    // the Linux parent (what getppid reports to a guest), its group and
    // session, and a start time.
    assert_eq!(name_of(&mine.name), b"app");
    assert_eq!(
        u32::try_from(mine.parent).unwrap(),
        std::os::unix::process::parent_id()
    );
    assert!(mine.group_id > 0 && mine.session_id > 0);
    assert!(mine.start_time > 0);
    let by_id = guest.team_info(pid()).1;
    assert_eq!((by_id.team, by_id.argc), (mine.team, mine.argc));
    assert_eq!(
        (by_id.name, by_id.parent, by_id.start_time),
        (mine.name, mine.parent, mine.start_time)
    );

    // The system team is the server's process (here, this one), named and
    // parented as the kernel team (team.cpp:team_init).
    let (status, system) = guest.team_info(1);
    assert_eq!((status, i64::from(system.team)), (0, pid()));
    assert!(system.thread_count > 0 && system.argc > 0);
    assert_eq!(name_of(&system.name), b"kernel_team");
    assert_eq!(system.parent, -1);
    assert_eq!(guest.team_info(i64::from(i32::MAX)).0, err(B_BAD_TEAM_ID));

    // The walk (team.cpp:_get_next_team_info): the teams by id, the
    // system team (this process) among them, the cookie the id + 1; at
    // the end B_BAD_TEAM_ID with the cookie unchanged. Here this process
    // is both the system team and the only guest team.
    let mut cookie = 0i32;
    let mut walked: haiku_team_info = zeroed();
    let mut next = |guest: &mut Client, cookie: &mut i32| {
        let status = guest.call(
            Call::GetNextTeamInfo,
            &[address_mut(cookie), address_mut(&mut walked)],
        );
        (status, i64::from(walked.team))
    };
    assert_eq!(next(&mut guest, &mut cookie), (0, pid()));
    assert_eq!(i64::from(cookie), pid() + 1);
    let end = cookie;
    assert_eq!(next(&mut guest, &mut cookie).0, err(B_BAD_TEAM_ID));
    assert_eq!(cookie, end);
    assert_eq!(next(&mut guest, &mut cookie).0, err(B_BAD_TEAM_ID));
    assert_eq!(cookie, end);
}

/// A team reports its effective ids (team.cpp:fill_team_info: `info->uid =
/// team->effective_uid`, `info->gid = team->effective_gid`), not the ids
/// its loader registered: after `setreuid` and `setregid` to 1000, 1000.
/// team.cpp:574 (`Team::Create`): a team's `start_time` is set once, when
/// the team is made, and `fill_team_info` reports it as it is: every call
/// gives the same value, also while every CPU is busy and the server's
/// thread is preempted between its reads.
#[test]
fn a_team_s_start_time_is_set_once() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let (status, first) = guest.team_info(0);
    assert_eq!(status, 0);
    assert!(first.start_time > 0);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let cpus = thread::available_parallelism().map_or(4, std::num::NonZero::get);
    let hogs: Vec<_> = (0..cpus * 2)
        .map(|_| {
            let stop = Arc::clone(&stop);
            thread::spawn(move || {
                let mut spins = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    spins = std::hint::black_box(spins.wrapping_add(1));
                }
            })
        })
        .collect();
    let mut differing = Vec::new();
    for _ in 0..2000 {
        let start = guest.team_info(0).1.start_time;
        if start != first.start_time {
            differing.push(start);
        }
    }
    stop.store(true, Ordering::Relaxed);
    for hog in hogs {
        hog.join().unwrap();
    }
    assert_eq!(
        differing.len(),
        0,
        "first {}, then {:?}",
        first.start_time,
        &differing[..differing.len().min(5)]
    );
}

/// team.cpp:2060 (`exec_team`) and `load_image_internal`:
/// `Team::SetName(path)` names a team after its program's file name (after
/// the last `/`, at most 31 bytes), not after its arguments: neither an
/// argv[0] other than the path (`exec -a`) nor a path longer than
/// `team_info::args` changes it.
#[test]
fn a_team_is_named_after_its_program_file() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let path =
        b"/boot/home/a/directory/whose/name/is/long/enough/to/fill/the/args/field/my_program";
    assert!(path.len() > 64);
    guest.register_image(haiku_image_type_B_APP_IMAGE, path);
    let register = |guest: &mut Client, args: &[u8]| {
        let mut info: haiku_team_info = zeroed();
        info.team = i32::try_from(pid()).unwrap();
        info.argc = 1;
        put(&mut info.args, &args[..args.len().min(63)]);
        info.debugger_nub_thread = -1;
        info.debugger_nub_port = -1;
        assert_eq!(guest.call(Call::RegisterTeamInfo, &[address(&info)]), 0);
    };
    register(&mut guest, path);
    assert_eq!(name_of(&guest.team_info(0).1.name), b"my_program");
    register(&mut guest, b"renamed -x");
    assert_eq!(name_of(&guest.team_info(0).1.name), b"my_program");
}

#[test]
fn team_info_reports_the_effective_ids() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let mut info: haiku_team_info = zeroed();
    info.team = i32::try_from(pid()).unwrap();
    info.debugger_nub_thread = -1;
    info.debugger_nub_port = -1;
    info.uid = 0;
    info.gid = 0;
    assert_eq!(guest.call(Call::RegisterTeamInfo, &[address(&info)]), 0);
    // Recorded only: no host addresses, so no host ids are asked for.
    // The group first: once the effective user is 1000 the team is not
    // privileged, and usergroup.cpp:common_setresgid refuses it another
    // group (EPERM).
    assert_eq!(guest.call(Call::Setregid, &[-1, 1001, 0, 0, 0]), 0);
    assert_eq!(guest.call(Call::Setreuid, &[-1, 1000, 0, 0, 0]), 0);
    let (status, seen) = guest.team_info(0);
    assert_eq!((status, seen.uid, seen.gid), (0, 1000, 1001));
}

/// Walk cookies come from the guest: any value is a place to start from
/// (team.cpp:_get_next_team_info takes a cookie below 1 as 1; thread.cpp:
/// _get_next_thread_info falls back on the next greater id), the largest
/// ends the walk with the cookie unchanged, and no value overflows.
#[test]
fn walks_take_any_cookie() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let me = tid();
    let mut team: haiku_team_info = zeroed();
    let mut thread: haiku_thread_info = zeroed();
    for start in [i32::MIN, -1, 0, 1] {
        let mut cookie = start;
        let status = guest.call(
            Call::GetNextTeamInfo,
            &[address_mut(&mut cookie), address_mut(&mut team)],
        );
        assert_eq!(
            (status, i64::from(team.team)),
            (0, pid()),
            "team cookie {start}"
        );
        assert_eq!(i64::from(cookie), pid() + 1);
        let mut cookie = start;
        let status = guest.call(
            Call::GetNextThreadInfo,
            &[0, address_mut(&mut cookie), address_mut(&mut thread)],
        );
        assert_eq!(
            (status, i64::from(thread.thread)),
            (0, me),
            "thread cookie {start}"
        );
        assert_eq!(i64::from(cookie), me);
    }
    for start in [i32::MAX, i32::MAX - 1] {
        let mut cookie = start;
        assert_eq!(
            guest.call(
                Call::GetNextTeamInfo,
                &[address_mut(&mut cookie), address_mut(&mut team)],
            ),
            err(B_BAD_TEAM_ID)
        );
        assert_eq!(cookie, start);
        assert_eq!(
            guest.call(
                Call::GetNextThreadInfo,
                &[0, address_mut(&mut cookie), address_mut(&mut thread)],
            ),
            err(B_BAD_VALUE)
        );
        assert_eq!(cookie, start);
    }
    // A negative team is B_BAD_VALUE (`teamID < 0`).
    let mut cookie = 0;
    assert_eq!(
        guest.call(
            Call::GetNextThreadInfo,
            &[-5, address_mut(&mut cookie), address_mut(&mut thread)],
        ),
        err(B_BAD_VALUE)
    );
}

#[test]
fn threads_register_rename_walk_and_change_priority() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let me = tid();
    let mut info: haiku_thread_info = zeroed();
    info.thread = i32::try_from(me).unwrap();
    info.team = i32::try_from(pid()).unwrap();
    put(&mut info.name, b"worker");
    info.priority = 15;
    info.sem = 77;
    info.stack_base = std::ptr::without_provenance_mut(0x10_0000);
    info.stack_end = std::ptr::without_provenance_mut(0x20_0000);
    assert_eq!(guest.call(Call::RegisterThreadInfo, &[address(&info)]), 0);
    let mut wrong = info;
    wrong.thread += 1;
    assert_eq!(
        guest.call(Call::RegisterThreadInfo, &[address(&wrong)]),
        err(B_NOT_ALLOWED)
    );
    let seen = guest.thread_info(me);
    assert_eq!(name_of(&seen.name), b"worker");
    assert_eq!(seen.sem, 77);
    // The registered stack, not /proc's main-thread guess.
    assert_eq!(
        (seen.stack_base.addr(), seen.stack_end.addr()),
        (0x10_0000, 0x20_0000)
    );

    // Renamed by another thread; the name is cut to 31 bytes.
    let (_, renamed) = harness.thread(|client| {
        let long = [b'n'; 40];
        client.call(
            Call::RenameThread,
            &[i64::from(i32::MAX), address(&long), length(&long)],
        )
    });
    assert_eq!(renamed.join().unwrap(), err(B_BAD_THREAD_ID));
    let name = b"renamed thread";
    assert_eq!(
        guest.call(Call::RenameThread, &[me, address(name), length(name)]),
        0
    );
    assert_eq!(name_of(&guest.thread_info(me).name), name);
    assert_eq!(
        guest.call(Call::RenameThread, &[me, 8, 4]),
        err(B_BAD_ADDRESS)
    );
    let long = [b'x'; 64];
    assert_eq!(
        guest.call(Call::RenameThread, &[me, address(&long), length(&long)]),
        0
    );
    assert_eq!(
        guest
            .thread_info(me)
            .name
            .iter()
            .filter(|&&c| c != 0)
            .count(),
        31
    );

    // The walk over the team's threads.
    let (second, _parked) = harness.parked();
    let mut cookie = 0i32;
    let mut walked: haiku_thread_info = zeroed();
    let mut seen = Vec::new();
    while guest.call(
        Call::GetNextThreadInfo,
        &[0, address_mut(&mut cookie), address_mut(&mut walked)],
    ) == 0
    {
        seen.push(i64::from(walked.thread));
        assert_eq!(i64::from(cookie), i64::from(walked.thread));
    }
    // thread.cpp:_get_next_thread_info returns B_BAD_VALUE before it
    // writes the cookie: it stays the last thread's id.
    assert_eq!(seen.last().copied(), Some(i64::from(cookie)));
    assert!(seen.contains(&me) && seen.contains(&second));
    // An unknown team: Team::GetAndLock fails, B_BAD_VALUE.
    assert_eq!(
        guest.call(
            Call::GetNextThreadInfo,
            &[
                i64::from(i32::MAX),
                address_mut(&mut cookie),
                address_mut(&mut walked)
            ]
        ),
        err(B_BAD_VALUE)
    );

    // Priorities (thread.cpp:thread_set_thread_priority): clamped to
    // 1..=120, B_BAD_THREAD_ID for an unknown thread, and the old priority
    // returned (scheduler.cpp:scheduler_set_thread_priority), the first
    // time what get_thread_info reported.
    let before = i64::from(guest.thread_info(me).priority);
    assert_eq!(guest.call(Call::SetThreadPriority, &[me, 121]), before);
    assert_eq!(guest.call(Call::SetThreadPriority, &[me, -1]), 120);
    assert_eq!(
        guest.call(Call::SetThreadPriority, &[i64::from(i32::MAX), 10]),
        err(B_BAD_THREAD_ID)
    );
    assert_eq!(guest.call(Call::SetThreadPriority, &[me, 15]), 1);
    assert_eq!(guest.call(Call::SetThreadPriority, &[me, 110]), 15);
    assert_eq!(guest.call(Call::SetThreadPriority, &[me, 10]), 110);
    // thread.cpp:fill_thread_info reports the priority set.
    assert_eq!(guest.thread_info(me).priority, 10);
}

/// The scheduling of the calling thread, as Linux reports it.
fn linux_policy() -> i32 {
    // SAFETY: sched_getscheduler of the calling thread takes no memory.
    unsafe { libc::sched_getscheduler(0) }
}

/// A real-time priority gives the thread no real-time scheduling beyond
/// what the user may have: with no `RLIMIT_RTPRIO`, `SCHED_OTHER`, even
/// for the highest priority, while the priority asked for is recorded as
/// the kernel would record it.
#[test]
fn real_time_priorities_stay_within_the_users_limits() {
    // Allow no real-time priority to this process from now on (lowering a
    // soft limit needs no privilege).
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit and setrlimit with a local.
    unsafe {
        assert_eq!(libc::getrlimit(libc::RLIMIT_RTPRIO, &raw mut limit), 0);
        limit.rlim_cur = 0;
        assert_eq!(libc::setrlimit(libc::RLIMIT_RTPRIO, &raw const limit), 0);
    }
    let harness = Harness::new();
    let (_, checked) = harness.thread(|client| {
        let me = tid();
        let mut seen = Vec::new();
        for priority in [110, 120, 21] {
            client.call(Call::SetThreadPriority, &[me, priority]);
            seen.push((priority, linux_policy(), client.thread_info(me).priority));
        }
        seen
    });
    assert_eq!(
        finishes(checked, "set_thread_priority"),
        [
            (110, libc::SCHED_OTHER, 110),
            (120, libc::SCHED_OTHER, 120),
            (21, libc::SCHED_OTHER, 21)
        ]
    );
}

#[test]
fn a_suspended_thread_waits_for_resume() {
    let harness = Harness::with_workers(1);
    let mut guest = harness.client();

    // Suspending itself; resumed by another thread, which needs the slot.
    let (sleeper, waited) = harness.thread(|client| {
        let me = tid();
        assert_eq!(client.call(Call::SuspendThread, &[me]), 0);
        client.call(Call::WaitForResume, &[])
    });
    thread::sleep(Duration::from_millis(100));
    assert!(!waited.is_finished());
    assert_eq!(
        guest.thread_info(sleeper).state,
        haiku_thread_state_B_THREAD_SUSPENDED
    );
    assert_eq!(guest.call(Call::ResumeThread, &[sleeper]), 0);
    assert_eq!(finishes(waited, "wait_for_resume"), 0);
    assert_eq!(
        guest.call(Call::ResumeThread, &[i64::from(i32::MAX)]),
        err(B_BAD_THREAD_ID)
    );

    // A thread registered suspended (a newly spawned one) waits too.
    let (spawned, waited) = harness.thread(|client| {
        let mut info: haiku_thread_info = zeroed();
        info.thread = i32::try_from(tid()).unwrap();
        info.team = i32::try_from(pid()).unwrap();
        info.state = haiku_thread_state_B_THREAD_SUSPENDED;
        assert_eq!(client.call(Call::RegisterThreadInfo, &[address(&info)]), 0);
        client.call(Call::WaitForResume, &[])
    });
    thread::sleep(Duration::from_millis(100));
    assert!(!waited.is_finished());
    assert_eq!(guest.call(Call::ResumeThread, &[spawned]), 0);
    assert_eq!(finishes(waited, "a spawned thread's wait_for_resume"), 0);
}

/// `suspend_thread` of another thread stops it (thread.cpp:
/// thread_suspend_thread sends it SIGSTOP): it runs no more until
/// `resume_thread`, here while spinning in its own code, outside any call.
#[test]
fn another_thread_is_stopped_until_resumed() {
    use std::sync::atomic::{AtomicBool, AtomicU64};
    static SPINS: AtomicU64 = AtomicU64::new(0);
    static QUIT: AtomicBool = AtomicBool::new(false);
    stops::install();
    let harness = Harness::new();
    let mut guest = harness.client();
    let (worker, spun) = harness.thread(|_| {
        while !QUIT.load(Ordering::Acquire) {
            SPINS.fetch_add(1, Ordering::AcqRel);
            std::hint::spin_loop();
        }
    });
    stops::report_for(worker);
    assert_eq!(guest.call(Call::SuspendThread, &[worker]), 0);
    // The event: the worker's handler has taken the stop.
    assert_eq!(stops::next_report(), b'S');
    let spins = SPINS.load(Ordering::Acquire);
    assert_eq!(
        guest.thread_info(worker).state,
        haiku_thread_state_B_THREAD_SUSPENDED
    );
    // Suspending it again has no effect (signal.cpp:handle_signals
    // suspends a thread once): no second stop.
    assert_eq!(guest.call(Call::SuspendThread, &[worker]), 0);
    assert!(
        !stops::report_waiting(),
        "the worker went on before resume_thread, or was stopped twice"
    );
    assert_eq!(SPINS.load(Ordering::Acquire), spins);
    assert_eq!(guest.call(Call::ResumeThread, &[worker]), 0);
    assert_eq!(stops::next_report(), b'C');
    QUIT.store(true, Ordering::Release);
    finishes(spun, "the resumed worker");
    assert!(SPINS.load(Ordering::Acquire) >= spins);
    // thread_send_signal: an id at or below 0 is B_BAD_VALUE.
    assert_eq!(guest.call(Call::SuspendThread, &[0]), err(B_BAD_VALUE));
    assert_eq!(guest.call(Call::ResumeThread, &[-1]), err(B_BAD_VALUE));
}

/// A repeated `suspend_thread` has no effect on a thread that is
/// suspended already (thread.cpp:thread_suspend_thread; signal.cpp:
/// handle_signals suspends it once): 10 000 of them, then one
/// `resume_thread`, and the thread goes on.
#[test]
fn repeated_suspensions_are_one() {
    use std::sync::atomic::{AtomicBool, AtomicU64};
    static SPINS: AtomicU64 = AtomicU64::new(0);
    static QUIT: AtomicBool = AtomicBool::new(false);
    stops::install();
    let harness = Harness::new();
    let mut guest = harness.client();
    let (worker, spun) = harness.thread(|_| {
        while !QUIT.load(Ordering::Acquire) {
            SPINS.fetch_add(1, Ordering::AcqRel);
            std::hint::spin_loop();
        }
    });
    for _ in 0..10_000 {
        assert_eq!(guest.call(Call::SuspendThread, &[worker]), 0);
    }
    assert_eq!(guest.call(Call::ResumeThread, &[worker]), 0);
    // It runs again: it sees the word to stop and ends.
    let before = SPINS.load(Ordering::Acquire);
    QUIT.store(true, Ordering::Release);
    finishes(spun, "the resumed worker");
    assert!(SPINS.load(Ordering::Acquire) >= before);
}

#[test]
fn data_goes_from_thread_to_thread_one_message_at_a_time() {
    let harness = Harness::with_workers(1);
    let mut guest = harness.client();
    let me = tid();

    // The receiver waits; the sender needs the one slot.
    let (receiver, received) = harness.thread(|client| {
        let first = client.receive_data(16);
        let second = client.receive_data(2);
        (first, second)
    });
    thread::sleep(Duration::from_millis(50));
    assert_eq!(guest.send_data(receiver, 7, b"hello"), 0);
    // The second waits for the first to be read, then truncates.
    assert_eq!(guest.send_data(receiver, -9, b"world"), 0);
    let ((code, sender, data), (code2, sender2, data2)) = finishes(received, "receive_data");
    assert_eq!((code, i64::from(sender)), (7, me));
    assert_eq!(&data[..5], b"hello");
    assert_eq!((code2, i64::from(sender2)), (-9, me));
    assert_eq!(data2, b"wo");

    // Errors: no such thread, a buffer over the limit (refused before it is
    // read), a bad buffer.
    assert_eq!(
        guest.send_data(i64::from(i32::MAX), 1, b"x"),
        err(B_BAD_THREAD_ID)
    );
    // thread.cpp:send_data_etc refuses the size before it copies; a
    // buffer below USER_BASE is B_BAD_ADDRESS first (_user_send_data).
    let size = i64::try_from(MAX_DATA_SIZE + 1).unwrap();
    let small = [0u8; 4];
    assert_eq!(
        guest.call(Call::SendData, &[me, 1, address(&small), size]),
        err(B_NO_MEMORY)
    );
    assert_eq!(
        guest.call(Call::SendData, &[me, 1, 8, size]),
        err(B_BAD_ADDRESS)
    );
    assert_eq!(
        guest.call(Call::SendData, &[me, 1, 8, 4]),
        err(B_BAD_ADDRESS)
    );
    // The address is checked before the size, even for an empty message
    // (thread.cpp:_user_send_data).
    assert_eq!(
        guest.call(Call::SendData, &[me, 1, 1, 0]),
        err(B_BAD_ADDRESS)
    );
    // A message to oneself, then read.
    // From a real buffer: a pointer to an empty literal is dangling (0x1),
    // which thread.cpp:_user_send_data refuses as no user address.
    let empty = [0u8; 1];
    assert_eq!(guest.send_data(me, 3, &empty[..0]), 0);
    assert_eq!(guest.receive_data(4).0, 3);
}

/// The guest's `user_thread`, as libroot lays it out.
#[repr(C)]
struct UserThread {
    pthread: u64,
    flags: u32,
    wait_status: i32,
    defer_signals: i32,
    pending_signals: u64,
}

impl UserThread {
    fn status(&self) -> i32 {
        // SAFETY: a valid, aligned i32; read volatile because the server
        // writes it from outside this program.
        unsafe { std::ptr::read_volatile(&raw const self.wait_status) }
    }
}

#[test]
fn block_and_unblock_go_through_the_wait_status_word() {
    let harness = Harness::with_workers(1);
    let mut guest = harness.client();
    let me = tid();
    let relative = i64::from(B_RELATIVE_TIMEOUT);

    // Without a registered user_thread, the word cannot be reached.
    assert_eq!(
        guest.call(Call::BlockThread, &[relative, 1000]),
        err(B_BAD_ADDRESS)
    );
    assert_eq!(
        guest.call(Call::UnblockThread, &[me, 0]),
        err(B_BAD_ADDRESS)
    );

    let mut user = Box::new(UserThread {
        pthread: 0,
        flags: 0,
        wait_status: 1,
        defer_signals: 0,
        pending_signals: 0,
    });
    assert_eq!(
        guest.call(Call::RegisterUserThread, &[address_mut(&mut *user)]),
        0
    );
    // Not unblocked yet: waits, times out, and the word says so.
    assert_eq!(
        guest.call(Call::BlockThread, &[relative, 20_000]),
        err(B_TIMED_OUT)
    );
    assert_eq!(user.status(), B_TIMED_OUT);
    // Unblocked already (word 0 or less): returns it at once.
    assert_eq!(guest.call(Call::UnblockThread, &[me, -5]), 0);
    assert_eq!(user.status(), -5);
    assert_eq!(guest.call(Call::BlockThread, &[0, 0]), -5);

    // A thread blocked with no timeout is woken by another, which needs the
    // one slot.
    let (blocked, result) = harness.thread(|client| {
        let mut user = Box::new(UserThread {
            pthread: 0,
            flags: 0,
            wait_status: 1,
            defer_signals: 0,
            pending_signals: 0,
        });
        assert_eq!(
            client.call(Call::RegisterUserThread, &[address_mut(&mut *user)]),
            0
        );
        let status = client.call(Call::BlockThread, &[0, 0]);
        (status, user.status())
    });
    thread::sleep(Duration::from_millis(100));
    assert!(!result.is_finished());
    assert_eq!(guest.call(Call::UnblockThread, &[blocked, -3]), 0);
    assert_eq!(finishes(result, "block_thread"), (-3, -3));
    assert_eq!(
        guest.call(Call::UnblockThread, &[i64::from(i32::MAX), 0]),
        err(B_BAD_THREAD_ID)
    );
}

#[test]
fn wait_for_app_load_gives_its_slot_back() {
    let harness = Harness::with_workers(1);
    let mut child = harness.client();
    let (_, parent) = harness.thread(|parent| parent.call(Call::WaitForAppLoad, &[pid()]));
    thread::sleep(Duration::from_millis(50));
    assert_eq!(child.call(Call::NotifyLoadingApp, &[err(B_BAD_VALUE)]), 0);
    assert_eq!(finishes(parent, "wait_for_app_load"), err(B_BAD_VALUE));
}

/// `exec`: a thread of the new image connects while the old image is still
/// connected; it waits (giving its slot back) until the old image ends,
/// then finds the team without what the old image owned.
#[test]
fn a_new_image_waits_for_the_old_one_and_inherits_a_clean_team() {
    let harness = Harness::with_workers(1);
    let mut old = harness.client();
    let mut info: haiku_team_info = zeroed();
    info.team = i32::try_from(pid()).unwrap();
    info.argc = 4;
    assert_eq!(old.call(Call::RegisterTeamInfo, &[address(&info)]), 0);
    old.register_image(haiku_image_type_B_APP_IMAGE, b"/bin/old");
    let name = b"old image";
    assert!(old.call(Call::CreatePort, &[1, address(name), length(name)]) > 0);

    // exec(false) after a failed attempt: a connect does not wait.
    assert_eq!(old.call(Call::Exec, &[1]), 0);
    assert_eq!(old.call(Call::Exec, &[0]), 0);
    let (_, quick) = harness.thread(|client| client.call(Call::GetServerPid, &[]));
    finishes(quick, "a connect outside exec");
    // Let the server see that connection end, so the old image is the
    // team's last thread.
    thread::sleep(Duration::from_millis(100));

    assert_eq!(old.call(Call::Exec, &[1]), 0);
    let path = harness.path.clone();
    let new = thread::spawn(move || {
        let mut new = Client::connect(&path);
        let mut cookie = 0i32;
        let images = new.next_image(0, &mut cookie).0;
        let port = new.call(Call::FindPort, &[address(name), length(name)]);
        let argc = new.team_info(0).1.argc;
        (images, port, argc)
    });
    thread::sleep(Duration::from_millis(100));
    assert!(!new.is_finished(), "connect went on during exec");
    // The old image ends (its disconnect needs the one slot).
    assert_eq!(old.call(Call::Disconnect, &[]), 0);
    drop(old);
    let (images, port, argc) = finishes(new, "the new image's connect");
    // team.cpp:exec_team drops the old images, and
    // image.cpp:_get_next_image_info ends the walk with B_ENTRY_NOT_FOUND.
    assert_eq!(images, err(B_ENTRY_NOT_FOUND));
    assert_eq!(port, err(B_NAME_NOT_FOUND));
    assert_eq!(argc, 4);
}

#[test]
fn a_team_that_leaves_takes_its_images_with_it() {
    let harness = Harness::new();
    let mut guest = harness.client();
    guest.register_image(haiku_image_type_B_APP_IMAGE, b"/bin/gone");
    assert_eq!(guest.call(Call::Disconnect, &[]), 0);
    drop(guest);
    let mut fresh = harness.client();
    let mut cookie = 0i32;
    // No images left: image.cpp:_get_next_image_info ends the walk with
    // B_ENTRY_NOT_FOUND.
    assert_eq!(fresh.next_image(0, &mut cookie).0, err(B_ENTRY_NOT_FOUND));
    assert!(fresh.team_info(0).1.argc > 0);
}

/// The lowest address of this process's main-thread stack mapping
/// (`[stack]` in `/proc/self/maps`): below the main thread's stack pointer,
/// so nothing uses it while the main thread waits for the tests.
fn main_stack_bottom() -> usize {
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    let line = maps
        .lines()
        .find(|line| line.ends_with("[stack]"))
        .expect("a [stack] mapping");
    usize::from_str_radix(line.split('-').next().unwrap(), 16).unwrap()
}

/// A private page mapped at the first free one of `candidates`.
fn page_at(candidates: &[usize]) -> Option<usize> {
    candidates.iter().copied().find(|&at| {
        // SAFETY: mmap of a new anonymous page where nothing is mapped
        // (MAP_FIXED_NOREPLACE fails rather than replace a mapping).
        let got = unsafe {
            libc::mmap(
                std::ptr::without_provenance_mut(at),
                4096,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE,
                -1,
                0,
            )
        };
        got.addr() == at
    })
}

/// The system's `USER_TOP` on x86_64 (`arch/x86/arch_kernel.h`).
const SYSTEMS_USER_TOP: usize = 0x7fff_ffdf_ffff;

/// Run by [`buffers_anywhere_in_the_hosts_user_space_are_guest_buffers`]
/// in a child process, so that the buffers on the main thread's stack are
/// its own, laid out as Linux lays out a guest's.
#[test]
#[ignore = "a helper the test below runs in a child process"]
fn high_buffers_helper() {
    if std::env::var_os("HYCLONE_HIGH_BUFFERS").is_none() {
        return;
    }
    let harness = Harness::new();
    let mut guest = harness.client();
    let me = tid();
    let high = page_at(&[0x7fff_ffe0_0000, 0x7fff_fff0_0000, 0x7fff_ffef_0000]);
    let mut buffers = vec![("main-thread stack", main_stack_bottom() + 256)];
    buffers.extend(high.map(|at| ("a page above the system's USER_TOP", at)));
    for (what, at) in buffers {
        eprintln!("{what}: {at:#x} (USER_TOP {SYSTEMS_USER_TOP:#x})");
        let word = i64::try_from(at).unwrap();
        let cookie = std::ptr::with_exposed_provenance_mut::<i32>(at);
        let mut team: haiku_team_info = zeroed();
        let mut thread: haiku_thread_info = zeroed();
        // SAFETY: `at` is mapped, writable, and used by nothing else.
        unsafe { cookie.write_volatile(0) };
        let walked = guest.call(Call::GetNextTeamInfo, &[word, address_mut(&mut team)]);
        // SAFETY: as above.
        unsafe { cookie.write_volatile(0) };
        let threads = guest.call(
            Call::GetNextThreadInfo,
            &[0, word, address_mut(&mut thread)],
        );
        let sent = guest.call(Call::SendData, &[me, 9, word, 4]);
        // Only a message that was sent is waited for.
        let received = if sent == 0 {
            guest.receive_data(4).0
        } else {
            sent
        };
        assert_eq!(
            (walked, threads, sent, received),
            (0, 0, 0, 9),
            "buffers on {what} at {at:#x}"
        );
    }
}

/// Guest memory is host memory, laid out by Linux: a buffer anywhere in
/// the host's user space is a guest buffer, though above the system's own
/// `USER_TOP` (the main thread's stack, always with address-space
/// randomization off and now and then with it on). Run in a child,
/// without randomization where `setarch -R` works.
#[test]
fn buffers_anywhere_in_the_hosts_user_space_are_guest_buffers() {
    let exe = std::env::current_exe().unwrap();
    let args = ["--exact", "high_buffers_helper", "--ignored", "--nocapture"];
    let fixed = std::process::Command::new("setarch")
        .args(["-R", "true"])
        .status()
        .is_ok_and(|status| status.success());
    let mut command = if fixed {
        let mut command = std::process::Command::new("setarch");
        command.arg("-R").arg(&exe);
        command
    } else {
        std::process::Command::new(&exe)
    };
    let output = command
        .args(args)
        .env("HYCLONE_HIGH_BUFFERS", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "setarch -R: {fixed}\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
