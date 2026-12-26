//! The user and group id calls and the remaining system calls of R2g over
//! a real socket: this test process is the guest, authenticated by the
//! kernel like any client.

use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

use haiku_abi::{B_BAD_ADDRESS, B_BAD_VALUE, B_ENTRY_NOT_FOUND, B_NOT_ALLOWED};
use hyclone_proto::{REPLY_SIZE, Request, ServercallId as Call, decode_reply};
use hyclone_server_core::{RuntimeDir, Server};
use hyclone_vfs::{HostDb, MIN_HOST_GID, MIN_HOST_UID, UserMap};

struct Harness {
    dir: PathBuf,
    socket: PathBuf,
}

impl Harness {
    /// A server whose host has this user and group (`me`), a user 4000
    /// and a group 4100 besides.
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hcids-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (uid, gid) = me();
        let passwd = format!("me:x:{uid}:{gid}::/h:/s\nother:x:4000:4100::/h:/s\n");
        let group = format!("me:x:{gid}:\nstaff:x:4100:other\n");
        let db = HostDb::parse((uid, gid), passwd.as_bytes(), group.as_bytes(), b"me");
        let runtime = RuntimeDir::open(&dir.join("run")).unwrap();
        let listener = runtime.listen().unwrap();
        let server = Arc::new(Server::new(4).with_users(UserMap::of_host(&db)));
        thread::spawn(move || server.serve(&listener));
        let socket = runtime.path().join(hyclone_server_core::SOCKET);
        Self { dir, socket }
    }

    fn client(&self) -> Client {
        let mut client = Client(UnixStream::connect(&self.socket).unwrap());
        assert_eq!(client.call(Call::Connect, &[pid(), tid()]), 0);
        client
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn me() -> (u32, u32) {
    // SAFETY: getuid and getgid have no preconditions and cannot fail.
    unsafe { (libc::getuid(), libc::getgid()) }
}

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

struct Client(UnixStream);

impl Client {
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
}

#[test]
fn ids_map_both_ways() {
    let harness = Harness::new();
    let mut client = harness.client();
    let (uid, gid) = me();
    assert_eq!(client.call(Call::UidFor, &[i64::from(uid)]), 0);
    assert_eq!(client.call(Call::GidFor, &[i64::from(gid)]), 0);
    assert_eq!(client.call(Call::UidFor, &[4000]), i64::from(MIN_HOST_UID));
    assert_eq!(client.call(Call::GidFor, &[4100]), i64::from(MIN_HOST_GID));
    // An unknown host id passes through.
    assert_eq!(client.call(Call::UidFor, &[123_456]), 123_456);
    assert_eq!(client.call(Call::HostuidFor, &[0]), i64::from(uid));
    assert_eq!(
        client.call(Call::HostuidFor, &[i64::from(MIN_HOST_UID)]),
        4000
    );
    assert_eq!(
        client.call(Call::HostgidFor, &[i64::from(MIN_HOST_GID)]),
        4100
    );
    // An unknown guest id has no host id.
    assert_eq!(client.call(Call::HostuidFor, &[77]), -1);
    assert_eq!(client.call(Call::HostgidFor, &[-1]), -1);
    // The caller runs as the owner: the guest's root.
    for call in [Call::Getuid, Call::Getgid] {
        assert_eq!(client.call(call, &[0]), 0);
        assert_eq!(client.call(call, &[1]), 0);
    }
}

#[test]
fn setreuid_asks_for_the_host_ids_first_then_records() {
    let harness = Harness::new();
    let mut client = harness.client();
    // Both -1: nothing to do.
    assert_eq!(
        client.call(Call::Setreuid, &[-1, -1, 0, 0, 0]),
        i64::from(B_BAD_VALUE)
    );
    // A guest id below the host range is recorded at once.
    let (mut real, mut effective) = (7i64, 7i64);
    assert_eq!(
        client.call(
            Call::Setreuid,
            &[
                -1,
                100,
                0,
                address_mut(&mut real),
                address_mut(&mut effective)
            ]
        ),
        0
    );
    assert_eq!((real, effective), (-1, -1));
    assert_eq!(client.call(Call::Getuid, &[1]), 100);
    assert_eq!(client.call(Call::Getuid, &[0]), 0);
    // Root again, through the saved id 0: with effective id 100 the team
    // is not privileged, and usergroup.cpp:common_setresuid would refuse
    // the change below (EPERM).
    assert_eq!(client.call(Call::Setreuid, &[-1, 0, 0, 0, 0]), 0);
    // Groups the same way, while the team is root (usergroup.cpp:
    // common_setresgid refuses another group to a team that is not, the
    // case of the end of this test); a bad address is refused before
    // anything.
    assert_eq!(
        client.call(Call::Setregid, &[5, 5, 0, 8, 16]),
        i64::from(B_BAD_ADDRESS)
    );
    assert_eq!(client.call(Call::Getgid, &[0]), 0);
    assert_eq!(client.call(Call::Setregid, &[5, 6, 0, 0, 0]), 0);
    assert_eq!(client.call(Call::Getgid, &[0]), 5);
    assert_eq!(client.call(Call::Getgid, &[1]), 6);
    // One in the host range: its host id comes back and nothing changes.
    let host_range = i64::from(MIN_HOST_UID);
    assert_eq!(
        client.call(
            Call::Setreuid,
            &[
                host_range,
                -1,
                1,
                address_mut(&mut real),
                address_mut(&mut effective)
            ]
        ),
        0
    );
    assert_eq!((real, effective), (4000, 4000));
    assert_eq!(client.call(Call::Getuid, &[0]), 0);
    // Called again without the addresses: recorded (set_all: both).
    assert_eq!(client.call(Call::Setreuid, &[host_range, -1, 1, 0, 0]), 0);
    assert_eq!(client.call(Call::Getuid, &[0]), host_range);
    assert_eq!(client.call(Call::Getuid, &[1]), host_range);
}

#[test]
fn groups_are_recorded_and_bounded() {
    let harness = Harness::new();
    let mut client = harness.client();
    assert_eq!(client.call(Call::Getgroups, &[0, 0]), 0);
    let groups: [u32; 3] = [3, MIN_HOST_GID, 9];
    // The host's groups for those in the host range.
    let mut host = [0i64; 3];
    assert_eq!(
        client.call(
            Call::Setgroups,
            &[3, address(&groups), address_mut(&mut host)]
        ),
        1
    );
    assert_eq!(host[0], 4100);
    // Recorded.
    assert_eq!(client.call(Call::Setgroups, &[3, address(&groups), 0]), 0);
    assert_eq!(client.call(Call::Getgroups, &[0, 0]), 3);
    let mut out = [0u32; 3];
    assert_eq!(client.call(Call::Getgroups, &[3, address_mut(&mut out)]), 3);
    assert_eq!(out, groups);
    // Too little room.
    assert_eq!(
        client.call(Call::Getgroups, &[2, address_mut(&mut out)]),
        i64::from(B_BAD_VALUE)
    );
    // Already held: the host's need not change.
    assert_eq!(
        client.call(
            Call::Setgroups,
            &[3, address(&groups), address_mut(&mut host)]
        ),
        0
    );
    // A hostile count is refused before anything is read or allocated.
    assert_eq!(
        client.call(Call::Setgroups, &[i64::MAX, address(&groups), 0]),
        i64::from(B_BAD_VALUE)
    );
    assert_eq!(
        client.call(Call::Setgroups, &[2, 8, 0]),
        i64::from(B_BAD_ADDRESS)
    );
    assert_eq!(client.call(Call::Getgroups, &[0, 0]), 3);
}

#[test]
fn safemode_options_scheduler_and_shutdown() {
    let harness = Harness::new();
    let mut client = harness.client();
    // The test's own environment has PATH; the server reads its own.
    let name = b"PATH";
    let mut buffer = [0u8; 8];
    let mut size: u64 = 8;
    assert_eq!(
        client.call(
            Call::GetSafemodeOption,
            &[
                address(name),
                4,
                address_mut(&mut buffer),
                address_mut(&mut size)
            ]
        ),
        0
    );
    let path = std::env::var("PATH").unwrap();
    assert_eq!(size, u64::try_from(path.len() + 1).unwrap());
    assert_eq!(&buffer[..], &path.as_bytes()[..8]);
    let missing = b"NO_SUCH_SAFEMODE_OPTION_HERE";
    assert_eq!(
        client.call(
            Call::GetSafemodeOption,
            &[
                address(missing),
                i64::try_from(missing.len()).unwrap(),
                address_mut(&mut buffer),
                address_mut(&mut size)
            ]
        ),
        i64::from(B_ENTRY_NOT_FOUND)
    );
    assert_eq!(
        client.call(Call::GetSafemodeOption, &[address(name), 1 << 40, 0, 0]),
        i64::from(B_BAD_VALUE)
    );
    // The scheduler mode is kept; others are refused.
    assert_eq!(client.call(Call::GetSchedulerMode, &[]), 0);
    assert_eq!(client.call(Call::SetSchedulerMode, &[1]), 0);
    assert_eq!(client.call(Call::GetSchedulerMode, &[]), 1);
    assert_eq!(
        client.call(Call::SetSchedulerMode, &[2]),
        i64::from(B_BAD_VALUE)
    );
    // This server was not allowed to end on `shutdown`.
    assert_eq!(client.call(Call::Shutdown, &[0]), i64::from(B_NOT_ALLOWED));
    assert_eq!(client.call(Call::GetSchedulerMode, &[]), 1);
}

/// usergroup.cpp:common_setresuid and common_setresgid: a team whose
/// effective id is not root may only switch among its real, effective and
/// saved ids (else EPERM); root may set any (setuid semantics, with
/// `setAllIfPrivileged`, set all three).
#[test]
fn a_team_that_dropped_root_cannot_take_it_back() {
    let harness = Harness::new();
    let mut client = harness.client();
    // EPERM is B_NOT_ALLOWED.
    let eperm = i64::from(B_NOT_ALLOWED);
    // Root: the effective id alone, then back through the saved id 0.
    assert_eq!(client.call(Call::Setreuid, &[-1, 1000, 0, 0, 0]), 0);
    assert_eq!(client.call(Call::Getuid, &[1]), 1000);
    assert_eq!(client.call(Call::Setreuid, &[-1, 0, 0, 0, 0]), 0);
    assert_eq!(client.call(Call::Getuid, &[1]), 0);
    // Root drops all of them (setuid(1000)).
    assert_eq!(client.call(Call::Setreuid, &[1000, -1, 1, 0, 0]), 0);
    assert_eq!(client.call(Call::Getuid, &[0]), 1000);
    assert_eq!(client.call(Call::Getuid, &[1]), 1000);
    // No way back to 0: setreuid, seteuid, setuid.
    for args in [[0, 0, 0], [-1, 0, 0], [0, -1, 1], [0, -1, 0], [1001, -1, 0]] {
        assert_eq!(
            client.call(Call::Setreuid, &[args[0], args[1], args[2], 0, 0]),
            eperm,
            "setreuid {args:?}"
        );
        assert_eq!(client.call(Call::Getuid, &[0]), 1000);
        assert_eq!(client.call(Call::Getuid, &[1]), 1000);
    }
    // Its own id again is allowed.
    assert_eq!(client.call(Call::Setreuid, &[1000, 1000, 0, 0, 0]), 0);
    // Groups the same way once the team is not root: root sets them first.
    assert_eq!(client.call(Call::Setreuid, &[1000, -1, 1, 0, 0]), 0);
    assert_eq!(
        client.call(Call::Setregid, &[0, 0, 0, 0, 0]),
        0,
        "the guest's group 0 is its own"
    );
    assert_eq!(client.call(Call::Setregid, &[-1, 5, 0, 0, 0]), eperm);
    assert_eq!(client.call(Call::Getgid, &[1]), 0);
}

/// Root may switch among any ids, and a team keeps its saved id when it
/// sets only the effective one.
#[test]
fn root_switches_ids_freely() {
    let harness = Harness::new();
    let mut client = harness.client();
    assert_eq!(client.call(Call::Setreuid, &[5, 7, 0, 0, 0]), 0);
    assert_eq!(client.call(Call::Getuid, &[0]), 5);
    assert_eq!(client.call(Call::Getuid, &[1]), 7);
    // Not root now: 5 (real) and 5 (saved, set with the real id) are its.
    assert_eq!(client.call(Call::Setreuid, &[-1, 5, 0, 0, 0]), 0);
    assert_eq!(client.call(Call::Getuid, &[1]), 5);
    assert_eq!(
        client.call(Call::Setreuid, &[-1, 0, 0, 0, 0]),
        i64::from(B_NOT_ALLOWED)
    );
    assert_eq!(
        client.call(Call::Setregid, &[3, 4, 0, 0, 0]),
        i64::from(B_NOT_ALLOWED)
    );
}

/// usergroup.cpp:_user_setgroups: a team whose effective user is not
/// root is refused (EPERM, B_NOT_ALLOWED) before anything, and keeps its
/// groups.
#[test]
fn a_team_that_is_not_root_cannot_set_its_groups() {
    let harness = Harness::new();
    let mut client = harness.client();
    let groups: [u32; 1] = [7];
    assert_eq!(client.call(Call::Setgroups, &[1, address(&groups), 0]), 0);
    assert_eq!(client.call(Call::Getgroups, &[0, 0]), 1);
    assert_eq!(client.call(Call::Setreuid, &[1000, -1, 1, 0, 0]), 0);
    let root: [u32; 1] = [0];
    let mut host = [0i64; 1];
    for host_list in [0, address_mut(&mut host)] {
        assert_eq!(
            client.call(Call::Setgroups, &[1, address(&root), host_list]),
            i64::from(B_NOT_ALLOWED)
        );
    }
    let mut now = [0u32; 1];
    assert_eq!(client.call(Call::Getgroups, &[1, address_mut(&mut now)]), 1);
    assert_eq!(now, [7]);
}
