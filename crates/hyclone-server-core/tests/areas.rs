//! Areas and shared memory over a real socket (R2b): this test process is
//! the guest, authenticated by the kernel like any client, and the server
//! reads and writes its memory. The server never touches the ranges
//! registered, so most areas here are records of made-up addresses; the
//! shared ones are real files the test maps.

use std::{
    ffi::OsStr,
    fs::File,
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::PermissionsExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use haiku_abi::{
    B_BAD_ADDRESS, B_BAD_VALUE, B_BUFFER_OVERFLOW, B_CLONEABLE_AREA, B_ENTRY_NOT_FOUND,
    B_FULL_LOCK, B_NAME_TOO_LONG, B_NO_MEMORY, B_NOT_ALLOWED, B_READ_AREA, B_WRITE_AREA,
    REGION_PRIVATE_MAP, haiku_area_info,
};
use hyclone_proto::{REPLY_SIZE, Request, ServercallId as Call, decode_reply};
use hyclone_server_core::{RuntimeDir, SHM, Server};

const RW: u32 = (B_READ_AREA | B_WRITE_AREA).cast_unsigned();
const SHAREABLE: u32 = RW | B_CLONEABLE_AREA.cast_unsigned();

/// A server on a fresh socket and runtime directory, served on its own
/// thread.
struct Harness {
    dir: PathBuf,
    path: PathBuf,
    shm: PathBuf,
}

impl Harness {
    fn new() -> Self {
        Self::build(true)
    }

    /// With no shared-memory directory.
    fn without_shm() -> Self {
        Self::build(false)
    }

    fn build(with_shm: bool) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hcarea-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let runtime = RuntimeDir::open(&dir.join("run")).unwrap();
        let shm = runtime.path().join(SHM);
        let listener = runtime.listen().unwrap();
        let mut server = Server::new(4);
        if with_shm {
            server = server.with_shared_memory(runtime.prepare_shm().unwrap(), &shm);
        }
        let server = Arc::new(server);
        thread::spawn(move || server.serve(&listener));
        let path = runtime.path().join(hyclone_server_core::SOCKET);
        Self { dir, path, shm }
    }

    fn client(&self) -> Client {
        Client::connect(&self.path)
    }

    /// The names in the shared-memory directory.
    fn shm_files(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.shm)
            .map(|entries| {
                entries
                    .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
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

fn err(code: i32) -> i64 {
    i64::from(code)
}

fn word(value: usize) -> i64 {
    i64::try_from(value).unwrap()
}

/// An area description as a guest sends it.
fn info(name: &[u8], at: usize, size: usize, protection: u32) -> haiku_area_info {
    // SAFETY: integers and a raw pointer: all zeros is a valid value.
    let mut info: haiku_area_info = unsafe { std::mem::zeroed() };
    for (to, from) in info.name.iter_mut().zip(name) {
        *to = i8::from_ne_bytes([*from]);
    }
    info.size = size;
    info.protection = protection;
    info.address = std::ptr::without_provenance_mut(at);
    info
}

fn empty_info() -> haiku_area_info {
    info(b"", 0, 0, 0)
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

    fn register(&mut self, info: &haiku_area_info, mapping: u32) -> i64 {
        self.call(Call::RegisterArea, &[address(info), i64::from(mapping)])
    }

    fn area_info(&mut self, area: i64) -> Result<haiku_area_info, i64> {
        let mut out = empty_info();
        match self.call(Call::GetAreaInfo, &[area, address_mut(&mut out)]) {
            0 => Ok(out),
            status => Err(status),
        }
    }

    /// Shares `area` in a new file; its path.
    fn share_new(&mut self, area: i64) -> Result<PathBuf, i64> {
        let mut path = [0xffu8; 512];
        let status = self.call(Call::ShareArea, &[area, -1, 0, address_mut(&mut path), 512]);
        if status != 0 {
            return Err(status);
        }
        Ok(c_path(&path))
    }

    fn shared_path(&mut self, area: i64) -> Result<PathBuf, i64> {
        let mut path = [0u8; 512];
        match self.call(
            Call::GetSharedAreaPath,
            &[area, address_mut(&mut path), 512],
        ) {
            0 => Ok(c_path(&path)),
            status => Err(status),
        }
    }

    /// `team`'s areas through `get_next_area_info`: (id, address, mapping).
    /// The walk ends with `B_ENTRY_NOT_FOUND`, and the cookie holds the
    /// last area's base + 1 (`vm/vm.cpp:_get_next_area_info`; this helper
    /// expected `B_BAD_VALUE` and the base before, as the C++ server).
    fn walk(&mut self, team: i64) -> Vec<(i32, usize, u32)> {
        let mut cookie = 0u64;
        let mut found = Vec::new();
        loop {
            let mut out = empty_info();
            let mut mapping = 99u32;
            let status = self.call(
                Call::GetNextAreaInfo,
                &[
                    team,
                    address_mut(&mut cookie),
                    address_mut(&mut out),
                    address_mut(&mut mapping),
                ],
            );
            if status != 0 {
                assert_eq!(status, err(B_ENTRY_NOT_FOUND));
                return found;
            }
            assert_eq!(cookie, u64::try_from(out.address.addr()).unwrap() + 1);
            found.push((out.area, out.address.addr(), mapping));
        }
    }
}

fn c_path(buffer: &[u8]) -> PathBuf {
    let end = buffer.iter().position(|&b| b == 0).unwrap();
    PathBuf::from(OsStr::from_bytes(&buffer[..end]))
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting: {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

/// A shared, read-write mapping of `file`'s first `length` bytes.
struct Mapping {
    base: *mut u8,
    length: usize,
}

impl Mapping {
    fn new(file: &File, length: usize) -> Self {
        // SAFETY: a new shared mapping of an open file; the kernel chooses
        // the address. It is unmapped on drop.
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        assert_ne!(base, libc::MAP_FAILED);
        Self {
            base: base.cast(),
            length,
        }
    }

    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: the mapping is `length` bytes, readable and writable,
        // and lives as long as `self`.
        unsafe { std::slice::from_raw_parts_mut(self.base, self.length) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: the mapping made in `new`, unmapped once.
        unsafe { libc::munmap(self.base.cast(), self.length) };
    }
}

fn open_rw(path: &Path) -> File {
    File::options().read(true).write(true).open(path).unwrap()
}

#[test]
fn an_area_is_registered_described_and_unregistered() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let area = guest.register(&info(b"heap", 0x10_0000, 0x4000, RW), 0);
    assert!(area > 0, "register_area: {area}");

    let got = guest.area_info(area).unwrap();
    assert_eq!(i64::from(got.area), area);
    assert_eq!(i64::from(got.team), pid());
    // The kernel's access too (vm/vm.cpp:fix_protection), which a caller
    // running as root sees (_user_get_area_info); this test expected the
    // user's bits only before.
    assert_eq!((got.size, got.protection), (0x4000, RW | 0x30));
    assert_eq!(got.address.addr(), 0x10_0000);
    assert_eq!(
        got.name[..5]
            .iter()
            .map(|&c| c.to_ne_bytes()[0])
            .collect::<Vec<_>>(),
        b"heap\0"
    );

    assert_eq!(guest.call(Call::AreaFor, &[0x10_0000]), area);
    assert_eq!(guest.call(Call::AreaFor, &[0x10_3fff]), area);
    assert_eq!(guest.call(Call::AreaFor, &[0x10_4000]), -1);

    assert_eq!(guest.call(Call::ResizeArea, &[area, 0x8000]), 0);
    assert_eq!(guest.call(Call::SetAreaProtection, &[area, 1]), 0);
    let got = guest.area_info(area).unwrap();
    assert_eq!((got.size, got.protection), (0x8000, 0x11));
    // A size whose end does not fit, and lock types the system lacks.
    assert_eq!(guest.call(Call::ResizeArea, &[area, -1]), err(B_BAD_VALUE));
    assert_eq!(
        guest.call(Call::SetMemoryLock, &[0x10_0000, 1, 3]),
        err(B_BAD_VALUE)
    );
    assert_eq!(
        guest.call(Call::SetMemoryLock, &[0x10_0000, 1, i64::from(B_FULL_LOCK)]),
        0
    );
    assert_eq!(
        guest.area_info(area).unwrap().lock,
        B_FULL_LOCK.cast_unsigned()
    );

    assert_eq!(guest.call(Call::UnregisterArea, &[area]), 0);
    assert_eq!(guest.area_info(area).unwrap_err(), err(B_BAD_VALUE));
    assert_eq!(guest.call(Call::UnregisterArea, &[area]), err(B_BAD_VALUE));
    assert_eq!(guest.call(Call::ResizeArea, &[area, 1]), err(B_BAD_VALUE));
    assert_eq!(
        guest.call(Call::SetAreaProtection, &[area, 1]),
        err(B_BAD_VALUE)
    );
    assert_eq!(guest.call(Call::AreaFor, &[0x10_0000]), -1);
}

#[test]
fn bad_descriptions_are_refused() {
    let harness = Harness::new();
    let mut guest = harness.client();
    assert_eq!(guest.call(Call::RegisterArea, &[8, 0]), err(B_BAD_ADDRESS));
    assert_eq!(
        guest.register(&info(b"x", usize::MAX - 1, 4, RW), 0),
        err(B_BAD_VALUE)
    );
    assert_eq!(
        guest.call(Call::GetAreaInfo, &[12345, address_mut(&mut empty_info())]),
        err(B_BAD_VALUE)
    );
    let area = guest.register(&info(b"x", 0x1000, 0x1000, RW), 0);
    assert_eq!(
        guest.call(Call::GetAreaInfo, &[area, 8]),
        err(B_BAD_ADDRESS)
    );
}

#[test]
fn next_area_info_walks_a_team_by_address() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let high = guest.register(&info(b"high", 0x9000_0000, 0x1000, RW), 0);
    let low = guest.register(&info(b"low", 0x1000_0000, 0x1000, RW), REGION_PRIVATE_MAP);
    let middle = guest.register(&info(b"mid", 0x5000_0000, 0x1000, RW), 0);
    let expected = [
        (low, 0x1000_0000, REGION_PRIVATE_MAP),
        (middle, 0x5000_0000, 0),
        (high, 0x9000_0000, 0),
    ]
    .map(|(id, at, mapping)| (i32::try_from(id).unwrap(), at, mapping));
    assert_eq!(guest.walk(0), expected);
    assert_eq!(guest.walk(pid()), expected);
    // A cookie it cannot read; a team the server does not know
    // (vm/vm.cpp:_get_next_area_info: B_BAD_TEAM_ID; this test expected an
    // empty walk before, ended by B_BAD_VALUE).
    let mut out = empty_info();
    assert_eq!(
        guest.call(Call::GetNextAreaInfo, &[0, 8, address_mut(&mut out), 0]),
        err(B_BAD_ADDRESS)
    );
    let mut cookie = 0u64;
    assert_eq!(
        guest.call(
            Call::GetNextAreaInfo,
            &[
                0x7fff_fff0,
                address_mut(&mut cookie),
                address_mut(&mut out),
                0
            ]
        ),
        err(haiku_abi::B_BAD_TEAM_ID)
    );
    // Cookies the guest made up: -1 ends the walk before the team is
    // looked at; one past every area ends it too, and the cookie stays as
    // it was (the kernel does not copy it back).
    for (team, start) in [
        (0x7fff_fff0, u64::MAX),
        (0, u64::MAX),
        (0, 0x9000_0001),
        (0, u64::MAX - 1),
        (0, 1 << 63),
    ] {
        let mut cookie = start;
        assert_eq!(
            guest.call(
                Call::GetNextAreaInfo,
                &[team, address_mut(&mut cookie), address_mut(&mut out), 0]
            ),
            err(B_ENTRY_NOT_FOUND),
            "{team:#x} {start:#x}"
        );
        assert_eq!(cookie, start);
    }
    // The cookie of the last area is its base + 1; from its base, it is
    // found again.
    let mut cookie = 0x9000_0000u64;
    assert_eq!(
        guest.call(
            Call::GetNextAreaInfo,
            &[0, address_mut(&mut cookie), address_mut(&mut out), 0]
        ),
        0
    );
    assert_eq!((i64::from(out.area), cookie), (high, 0x9000_0001));
}

/// An area at the very end of the address space: its cookie would wrap,
/// so it is -1, which ends the walk.
#[test]
fn a_walk_past_the_last_address_ends() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let last = guest.register(&info(b"last", usize::MAX, 0, RW), 0);
    assert!(last > 0, "register_area: {last}");
    let mut out = empty_info();
    let mut cookie = 0u64;
    assert_eq!(
        guest.call(
            Call::GetNextAreaInfo,
            &[0, address_mut(&mut cookie), address_mut(&mut out), 0]
        ),
        0
    );
    assert_eq!((i64::from(out.area), cookie), (last, u64::MAX));
    assert_eq!(
        guest.call(
            Call::GetNextAreaInfo,
            &[0, address_mut(&mut cookie), address_mut(&mut out), 0]
        ),
        err(B_ENTRY_NOT_FOUND)
    );
}

/// vm/vm.cpp:_user_set_memory_protection keeps an area whole when part of
/// it changes: its pages get their own protections, and the area loses its
/// access bits (allocate_area_page_protections). This test expected three
/// areas before, as the C++ server split them.
#[test]
fn protecting_part_of_an_area_keeps_it_and_unmapping_cuts_it() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let area = guest.register(&info(b"split", 0x40_0000, 0x3000, RW), 0);
    assert_eq!(
        guest.call(Call::SetMemoryProtection, &[0x40_1000, 0x1000, 1]),
        0
    );
    let pieces: Vec<(usize, u32)> = guest
        .walk(0)
        .iter()
        .map(|&(id, at, _)| (at, guest.area_info(i64::from(id)).unwrap().protection))
        .collect();
    assert_eq!(pieces, [(0x40_0000, 0)]);
    assert_eq!(guest.call(Call::AreaFor, &[0x40_2000]), area);
    // A range reaching past the area, or one that is not page-aligned, or
    // one that wraps, or bits besides read, write and execute: refused,
    // nothing changed.
    let no_memory = err(haiku_abi::B_NO_MEMORY);
    for (args, status) in [
        ([0x40_2000, 0x2000, 1], no_memory),
        ([0x3f_f000, 0x2000, 1], no_memory),
        ([0x40_0800, 0x1000, 1], err(B_BAD_VALUE)),
        ([0x40_0000, -0x40_0000, 1], no_memory),
        // Outside the host's user space (below vm.mmap_min_addr, which is
        // at least 0x1000 here, or reaching TASK_SIZE).
        ([0, 0x1000, 1], no_memory),
        ([0x7fff_ffff_e000, 0x2000, 1], no_memory),
        ([0x40_0000, 0x1000, 8], err(B_BAD_VALUE)),
    ] {
        assert_eq!(
            guest.call(Call::SetMemoryProtection, &args),
            status,
            "{args:x?}"
        );
    }
    // A length within a page of the largest is 0 once rounded to pages
    // (PAGE_ALIGN): nothing to change.
    assert_eq!(
        guest.call(Call::SetMemoryProtection, &[0x40_0000, -1, 1]),
        0
    );
    assert_eq!(guest.walk(0).len(), 1);
    // set_area_protection drops the page protections and refuses bits it
    // does not take (vm/vm.cpp:_user_set_area_protection).
    assert_eq!(
        guest.call(Call::SetAreaProtection, &[area, 0x13]),
        err(B_BAD_VALUE)
    );
    assert_eq!(guest.area_info(area).unwrap().protection, 0);
    assert_eq!(guest.call(Call::SetAreaProtection, &[area, 3]), 0);
    assert_eq!(guest.area_info(area).unwrap().protection, 0x33);

    // The last page unmapped: the area is cut; then everything goes.
    assert_eq!(guest.call(Call::UnmapMemory, &[0x40_2000, 0x1000]), 0);
    assert_eq!(guest.walk(0).len(), 1);
    assert_eq!(guest.call(Call::AreaFor, &[0x40_2000]), -1);
    assert_eq!(guest.call(Call::UnmapMemory, &[0, -1]), 0);
    assert!(guest.walk(0).is_empty());
}

#[test]
fn a_shared_area_is_a_file_guests_can_map() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let area = guest.register(&info(b"shared", 0x2000_0000, 0x2000, SHAREABLE), 0);
    let path = guest.share_new(area).unwrap();
    assert_eq!(path, harness.shm.join(area.to_string()));
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 0x2000);

    // Another thread asks for the path, as clone_area does; both map the
    // file and see each other's writes.
    let mut other = harness.client();
    assert_eq!(other.shared_path(area).unwrap(), path);
    let mut mine = Mapping::new(&open_rw(&path), 0x2000);
    let mut theirs = Mapping::new(&open_rw(&other.shared_path(area).unwrap()), 0x2000);
    mine.bytes()[0x1234] = 0x5a;
    assert_eq!(theirs.bytes()[0x1234], 0x5a);

    // Sharing it again finds its file there (O_EXCL), as in the C++ server.
    assert_eq!(guest.share_new(area).unwrap_err(), err(B_NO_MEMORY));
    // Too small a buffer for the path.
    let mut small = [0u8; 8];
    assert_eq!(
        other.call(Call::GetSharedAreaPath, &[area, address_mut(&mut small), 8]),
        err(B_BUFFER_OVERFLOW)
    );
    assert_eq!(
        other.call(Call::GetSharedAreaPath, &[area, 8, 512]),
        err(B_BAD_ADDRESS)
    );

    // The last area of the file gone: so is the file.
    drop((mine, theirs));
    assert_eq!(guest.call(Call::UnregisterArea, &[area]), 0);
    assert!(harness.shm_files().is_empty());
}

#[test]
fn sharing_fails_cleanly() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let area = guest.register(&info(b"s", 0x3000_0000, 0x1000, SHAREABLE), 0);
    assert_eq!(guest.shared_path(area).unwrap_err(), err(B_BAD_VALUE));
    assert_eq!(guest.shared_path(999_999).unwrap_err(), err(B_BAD_VALUE));
    assert_eq!(guest.share_new(999_999).unwrap_err(), err(B_BAD_VALUE));

    // A path one byte too long for the buffer, or a buffer the server
    // cannot write: refused, and no file left behind.
    let full = harness.shm.join(area.to_string());
    let length = full.as_os_str().len();
    let mut buffer = vec![0u8; length];
    assert_eq!(
        guest.call(
            Call::ShareArea,
            &[area, -1, 0, address_mut(&mut buffer[..]), word(length - 1)]
        ),
        err(B_NAME_TOO_LONG)
    );
    assert_eq!(
        guest.call(Call::ShareArea, &[area, -1, 0, 8, 512]),
        err(B_BAD_ADDRESS)
    );
    assert!(harness.shm_files().is_empty());
    // Exactly the path's length fits, without the NUL.
    assert_eq!(
        guest.call(
            Call::ShareArea,
            &[area, -1, 0, address_mut(&mut buffer[..]), word(length)]
        ),
        0
    );
    assert_eq!(buffer, full.as_os_str().as_bytes());

    // Without a shared-memory directory nothing can be shared.
    let bare = Harness::without_shm();
    let mut guest = bare.client();
    let area = guest.register(&info(b"s", 0x3000_0000, 0x1000, SHAREABLE), 0);
    assert_eq!(guest.share_new(area).unwrap_err(), err(B_NO_MEMORY));
}

#[test]
fn a_descriptor_shares_an_area() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let file_path = harness.dir.join("mapped");
    std::fs::write(&file_path, [7u8; 4096]).unwrap();
    let file = open_rw(&file_path);
    let fd = i64::from(file.as_raw_fd());

    let area = guest.register(&info(b"file", 0x6000_0000, 0x1000, RW), 0);
    let mut path = [0xffu8; 16];
    assert_eq!(
        guest.call(Call::ShareArea, &[area, fd, 0, address_mut(&mut path), 16]),
        0
    );
    // One NUL: there is no path to map.
    assert_eq!(path[0], 0);
    assert_eq!(path[1], 0xff);
    assert_eq!(guest.shared_path(area).unwrap_err(), err(B_ENTRY_NOT_FOUND));

    // A descriptor this process does not have.
    let other = guest.register(&info(b"file", 0x7000_0000, 0x1000, RW), 0);
    assert_eq!(
        guest.call(
            Call::ShareArea,
            &[other, 99_999, 0, address_mut(&mut path), 16]
        ),
        err(B_ENTRY_NOT_FOUND)
    );
    // A file it may only read: not for a writable area; for a read-only
    // one, yes.
    let read_only_path = harness.dir.join("read-only");
    std::fs::write(&read_only_path, [1u8; 4096]).unwrap();
    std::fs::set_permissions(&read_only_path, std::fs::Permissions::from_mode(0o400)).unwrap();
    let read_only = File::open(&read_only_path).unwrap();
    let read_fd = i64::from(read_only.as_raw_fd());
    assert_eq!(
        guest.call(
            Call::ShareArea,
            &[other, read_fd, 0, address_mut(&mut path), 16]
        ),
        err(B_ENTRY_NOT_FOUND)
    );
    let readable = guest.register(
        &info(b"ro", 0x7100_0000, 0x1000, B_READ_AREA.cast_unsigned()),
        0,
    );
    assert_eq!(
        guest.call(
            Call::ShareArea,
            &[readable, read_fd, 0, address_mut(&mut path), 16]
        ),
        0
    );

    // Only a regular file backs an area: not a socket (here the guest's own
    // connection to the server, which held would never see the guest go),
    // nor a pipe.
    let socket = i64::from(guest.0.as_raw_fd());
    let (pipe, _writer) = std::io::pipe().unwrap();
    for fd in [socket, i64::from(pipe.as_raw_fd())] {
        let spare = guest.register(&info(b"sock", 0x7200_0000, 0x1000, RW), 0);
        assert_eq!(
            guest.call(Call::ShareArea, &[spare, fd, 0, address_mut(&mut path), 16]),
            err(B_ENTRY_NOT_FOUND)
        );
        assert_eq!(guest.call(Call::UnregisterArea, &[spare]), 0);
    }
}

#[test]
fn a_clone_keeps_the_file_until_its_last_area_goes() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let source = guest.register(&info(b"src", 0x2000_0000, 0x1000, SHAREABLE), 0);
    let path = guest.share_new(source).unwrap();
    // A clone maps the file and shares its area with that descriptor, as
    // the guest library does.
    let file = open_rw(&path);
    let clone = guest.register(&info(b"clone", 0x2100_0000, 0x1000, SHAREABLE), 0);
    let mut buffer = [0u8; 8];
    assert_eq!(
        guest.call(
            Call::ShareArea,
            &[
                clone,
                i64::from(file.as_raw_fd()),
                0,
                address_mut(&mut buffer),
                8
            ]
        ),
        0
    );
    drop(file);
    // The clone's file is the source's: same path.
    assert_eq!(guest.shared_path(clone).unwrap(), path);
    assert_eq!(guest.call(Call::UnregisterArea, &[source]), 0);
    assert!(path.exists());
    assert_eq!(guest.call(Call::UnregisterArea, &[clone]), 0);
    assert!(!path.exists());
}

#[test]
fn a_team_that_leaves_takes_its_areas_and_files() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let area = guest.register(&info(b"gone", 0x2000_0000, 0x1000, SHAREABLE), 0);
    guest.share_new(area).unwrap();
    let file_path = harness.dir.join("held");
    std::fs::write(&file_path, [0u8; 4096]).unwrap();
    let file = open_rw(&file_path);
    let held = guest.register(&info(b"held", 0x3000_0000, 0x1000, RW), 0);
    let mut buffer = [0u8; 8];
    assert_eq!(
        guest.call(
            Call::ShareArea,
            &[
                held,
                i64::from(file.as_raw_fd()),
                0,
                address_mut(&mut buffer),
                8
            ]
        ),
        0
    );
    assert_eq!(harness.shm_files().len(), 1);

    // The team's last connection closes.
    drop(guest);
    wait_for("the team's files to go", || harness.shm_files().is_empty());
    let mut next = harness.client();
    assert_eq!(next.area_info(area).unwrap_err(), err(B_BAD_VALUE));
    assert_eq!(next.area_info(held).unwrap_err(), err(B_BAD_VALUE));
    assert!(next.walk(0).is_empty());
}

/// The transfer itself, a request to the target thread, is tested in
/// `tests/requests.rs`, whose process answers the request signal (here it
/// would end the test process).
#[test]
fn transfer_area_checks_its_arguments() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let shared = guest.register(&info(b"t", 0x2000_0000, 0x1000, SHAREABLE), 0);
    guest.share_new(shared).unwrap();
    let plain = guest.register(&info(b"p", 0x3000_0000, 0x1000, RW), 0);
    let target = 0u64;
    let at = address(&target);
    let transfer = |guest: &mut Client, area, base, address, thread| {
        guest.call(Call::TransferArea, &[area, address, 0, base, thread])
    };
    assert_eq!(
        transfer(&mut guest, plain, plain, at, tid()),
        err(B_BAD_VALUE)
    );
    assert_eq!(
        transfer(&mut guest, shared, 999_999, at, tid()),
        err(B_BAD_VALUE)
    );
    assert_eq!(
        transfer(&mut guest, shared, plain, 8, tid()),
        err(B_BAD_ADDRESS)
    );
    assert_eq!(
        transfer(&mut guest, shared, plain, at, 0x7fff_fff0),
        err(B_BAD_VALUE)
    );
}

/// A forked child that waits for one byte, then exits. Between fork and
/// exit it only uses async-signal-safe calls.
struct Child {
    pid: i32,
    to_child: i32,
}

impl Child {
    fn fork() -> Self {
        let mut fds = [0i32; 2];
        // SAFETY: `fds` has room for the two descriptors.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let [down_read, down_write] = fds;
        // SAFETY: the child only calls read and _exit (async-signal-safe).
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            let mut go = 0u8;
            // SAFETY: a valid descriptor and a one-byte buffer.
            unsafe {
                libc::read(down_read, (&raw mut go).cast(), 1);
                libc::_exit(0);
            }
        }
        // SAFETY: closing the child's end in the parent.
        unsafe { libc::close(down_read) };
        Self {
            pid,
            to_child: down_write,
        }
    }

    /// Lets the child exit; reaps it.
    fn finish(self) {
        let go = 1u8;
        let mut status = 0;
        // SAFETY: a valid descriptor and buffer; waitpid on our own child.
        unsafe {
            libc::write(self.to_child, (&raw const go).cast(), 1);
            libc::waitpid(self.pid, &raw mut status, 0);
            libc::close(self.to_child);
        }
    }
}

#[test]
fn a_forked_child_gets_copies_of_the_areas() {
    let harness = Harness::new();
    let mut guest = harness.client();
    let shared = guest.register(
        &info(b"private", 0x2000_0000, 0x2000, SHAREABLE),
        REGION_PRIVATE_MAP,
    );
    let path = guest.share_new(shared).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .write_all(b"parent data")
        .unwrap();
    guest.register(&info(b"plain", 0x5000_0000, 0x1000, RW), 0);

    let child = Child::fork();
    assert_eq!(guest.call(Call::Fork, &[i64::from(child.pid)]), 0);
    let areas = guest.walk(i64::from(child.pid));
    assert_eq!(areas.len(), 2);
    let (copy, at, _) = areas[0];
    assert_eq!(at, 0x2000_0000);
    let copy = i64::from(copy);
    assert_ne!(copy, shared);
    assert_eq!(
        i64::from(guest.area_info(copy).unwrap().team),
        i64::from(child.pid)
    );
    // Its own file, with the parent's data at fork time.
    let copy_path = guest.shared_path(copy).unwrap();
    assert_ne!(copy_path, path);
    let data = std::fs::read(&copy_path).unwrap();
    assert_eq!(data.len(), 0x2000);
    assert!(data.starts_with(b"parent data"));
    // The unshared one stays unshared; being another team's and not
    // cloneable, it is refused before that (vm/vm.cpp:vm_clone_area).
    assert_eq!(
        guest.shared_path(i64::from(areas[1].0)).unwrap_err(),
        err(B_NOT_ALLOWED)
    );

    // The parent's area going leaves the child's copy alone. (A dead
    // child's team is removed by the registry's amortized sweep, which
    // takes its areas like any team's: the kernel's unit tests check the
    // copy's file goes with it.)
    assert_eq!(guest.call(Call::UnregisterArea, &[shared]), 0);
    assert!(!path.exists());
    assert!(copy_path.exists());
    child.finish();
}
