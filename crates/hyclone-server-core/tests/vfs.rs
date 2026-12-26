//! The file-system calls over a real socket (R2e): this test process is the
//! guest, authenticated by the kernel like any client, over a temporary
//! prefix. Attempts to reach host files outside the prefix through the
//! server must fail to escape.

use std::{
    ffi::OsStr,
    fs,
    io::{Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt, symlink},
        net::UnixStream,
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
    B_BAD_ADDRESS, B_BAD_VALUE, B_BUFFER_OVERFLOW, B_ENTRY_NOT_FOUND, B_LINK_LIMIT,
    B_NAME_TOO_LONG, B_NO_MEMORY, B_NOT_ALLOWED, B_STAT_MODE, B_UNSUPPORTED, HAIKU_AT_FDCWD,
    HAIKU_POSIX_EBADF, HAIKU_POSIX_ENOTSUP, haiku_fs_info, haiku_stat,
};
use hyclone_proto::{REPLY_SIZE, Request, ServercallId as Call, decode_reply};
use hyclone_server_core::{MAX_DIRENT, RuntimeDir, Server};
use hyclone_vfs::{UserMap, Vfs};

/// A server over a fresh prefix, served on its own thread.
struct Harness {
    dir: PathBuf,
    prefix: PathBuf,
    outside: PathBuf,
    socket: PathBuf,
}

impl Harness {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hcfs-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        let prefix = dir.join("prefix");
        let outside = dir.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret"), b"host").unwrap();
        fs::set_permissions(outside.join("secret"), fs::Permissions::from_mode(0o600)).unwrap();
        let me = fs::metadata("/proc/self").unwrap();
        let vfs = Vfs::standard(&prefix, UserMap::owner(me.uid(), me.gid())).unwrap();
        let runtime = RuntimeDir::open(&dir.join("run")).unwrap();
        let listener = runtime.listen().unwrap();
        let server = Arc::new(Server::new(4).with_vfs(vfs));
        thread::spawn(move || server.serve(&listener));
        let socket = runtime.path().join(hyclone_server_core::SOCKET);
        Self {
            dir,
            prefix,
            outside,
            socket,
        }
    }

    fn client(&self) -> Client {
        let mut client = Client(UnixStream::connect(&self.socket).unwrap());
        assert_eq!(client.call(Call::Connect, &[pid(), tid()]), 0);
        client
    }

    fn host(&self, relative: &str) -> PathBuf {
        self.prefix.join(relative)
    }

    fn secret_untouched(&self) {
        let meta = fs::metadata(self.outside.join("secret")).unwrap();
        assert_eq!(meta.mode() & 0o7777, 0o600);
        assert_eq!(fs::read(self.outside.join("secret")).unwrap(), b"host");
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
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

fn err(code: i32) -> i64 {
    i64::from(code)
}

fn word(value: usize) -> i64 {
    i64::try_from(value).unwrap()
}

/// The C string in `buffer`.
fn c_bytes(buffer: &[u8]) -> &[u8] {
    &buffer[..buffer.iter().position(|&b| b == 0).unwrap()]
}

/// A zeroed stat.
fn empty_stat() -> haiku_stat {
    // SAFETY: integers only: all zeros is a valid value.
    unsafe { std::mem::zeroed() }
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

    /// `setcwd` as the loader does at start-up (no chroot).
    fn set_cwd_raw(&mut self, path: &str) -> i64 {
        self.call(
            Call::Setcwd,
            &[
                err(HAIKU_AT_FDCWD),
                address(path.as_bytes()),
                word(path.len()),
                0,
            ],
        )
    }

    /// `vchroot_expandat`: the status and the host path written.
    fn expand(&mut self, fd: i32, path: &str, follow: bool) -> (i64, PathBuf) {
        let mut out = [0u8; 4096];
        let status = self.call(
            Call::VchrootExpandat,
            &[
                err(fd),
                address(path.as_bytes()),
                word(path.len()),
                i64::from(follow),
                address_mut(&mut out),
                4096,
            ],
        );
        let host = out
            .iter()
            .position(|&b| b == 0)
            .map(|end| PathBuf::from(OsStr::from_bytes(&out[..end])))
            .unwrap_or_default();
        (status, host)
    }

    fn stat(&mut self, fd: i32, path: &str, follow: bool) -> Result<haiku_stat, i64> {
        let mut out = empty_stat();
        let status = self.call(
            Call::ReadStat,
            &[
                err(fd),
                address(path.as_bytes()),
                word(path.len()),
                i64::from(follow),
                address_mut(&mut out),
                word(size_of::<haiku_stat>()),
            ],
        );
        if status == 0 { Ok(out) } else { Err(status) }
    }

    fn chmod(&mut self, path: &str, follow: bool, mode: u32) -> i64 {
        let mut wanted = empty_stat();
        wanted.st_mode = mode;
        self.call(
            Call::WriteStat,
            &[
                err(HAIKU_AT_FDCWD),
                address(path.as_bytes()),
                word(path.len()),
                i64::from(follow),
                address(&wanted),
                i64::from(B_STAT_MODE),
            ],
        )
    }

    fn register_fd(&mut self, fd: i32, parent: i32, path: &str) -> i64 {
        self.call(
            Call::RegisterFd,
            &[
                err(fd),
                err(parent),
                address(path.as_bytes()),
                word(path.len()),
                1,
            ],
        )
    }

    fn string_call(&mut self, call: Call, prefix_args: &[i64], capacity: usize) -> (i64, Vec<u8>) {
        let mut out = vec![0u8; capacity.max(1)];
        let mut args = prefix_args.to_vec();
        args.push(address_mut(out.as_mut_slice()));
        args.push(word(capacity));
        let status = self.call(call, &args);
        let text = if status >= 0 {
            c_bytes(&out).to_vec()
        } else {
            Vec::new()
        };
        (status, text)
    }

    fn getcwd(&mut self) -> Vec<u8> {
        let mut out = [0u8; 256];
        assert_eq!(self.call(Call::Getcwd, &[address_mut(&mut out), 256, 1]), 0);
        c_bytes(&out).to_vec()
    }
}

#[test]
fn paths_translate_into_the_prefix() {
    let h = Harness::new();
    let mut c = h.client();
    // No working directory yet: a relative path has nothing to start at.
    assert_eq!(
        c.expand(HAIKU_AT_FDCWD, "x", true).0,
        err(HAIKU_POSIX_EBADF)
    );
    assert_eq!(c.set_cwd_raw("/boot"), 0);
    let (status, host) = c.expand(HAIKU_AT_FDCWD, "system", true);
    assert_eq!(status, 0);
    assert_eq!(host, h.host("boot/system"));
    // A missing file: its host path, and B_ENTRY_NOT_FOUND.
    let (status, host) = c.expand(HAIKU_AT_FDCWD, "/new-file", true);
    assert_eq!(status, err(B_ENTRY_NOT_FOUND));
    assert_eq!(host, h.host("new-file"));
    // A small buffer.
    let mut small = [0u8; 4];
    assert_eq!(
        c.call(
            Call::VchrootExpandat,
            &[
                err(HAIKU_AT_FDCWD),
                address(b"/boot"),
                5,
                1,
                address_mut(&mut small),
                4
            ]
        ),
        err(B_NAME_TOO_LONG)
    );
    // The stat of a standard mount, and getcwd.
    let stat = c.stat(HAIKU_AT_FDCWD, "/boot/system", true).unwrap();
    assert_eq!(stat.st_dev, 4);
    assert_eq!(stat.st_uid, 0);
    assert_eq!(c.getcwd(), b"/boot");
}

#[test]
fn symlinks_and_dotdot_do_not_leave_the_prefix() {
    let h = Harness::new();
    let mut c = h.client();
    assert_eq!(c.set_cwd_raw("/"), 0);
    let secret = h.outside.join("secret");
    symlink(&secret, h.host("abs")).unwrap();
    symlink(
        "../../../../../../../../../../outside/secret",
        h.host("rel"),
    )
    .unwrap();
    fs::create_dir_all(h.host("d")).unwrap();
    for path in [
        "/abs",
        "/rel",
        "/../../../../../../../../outside/secret",
        "d/../../../../../outside/secret",
    ] {
        let (_, host) = c.expand(HAIKU_AT_FDCWD, path, true);
        assert!(host.starts_with(&h.prefix), "{path}: {host:?}");
        assert_ne!(host, secret, "{path}");
        // Changing it must not touch the host file.
        let _ = c.chmod(path, true, 0o777);
    }
    // The final link itself has no mode to set; it is never followed.
    assert_eq!(c.chmod("/abs", false, 0o777), err(HAIKU_POSIX_ENOTSUP));
    h.secret_untouched();
    // A cycle ends.
    symlink("cycle", h.host("cycle")).unwrap();
    assert_eq!(
        c.stat(HAIKU_AT_FDCWD, "/cycle", true).err(),
        Some(err(B_LINK_LIMIT))
    );
    // A magic link through the host's root is read, not jumped through.
    let (_, host) = c.expand(HAIKU_AT_FDCWD, "/SystemRoot/proc/self/root/x", true);
    assert!(host.starts_with(&h.prefix), "{host:?}");
}

#[test]
fn descriptors_cwd_and_root() {
    let h = Harness::new();
    let mut c = h.client();
    assert_eq!(c.set_cwd_raw("/"), 0);
    fs::create_dir_all(h.host("a/b")).unwrap();
    fs::write(h.host("a/b/f"), b"x").unwrap();
    assert_eq!(c.register_fd(10, HAIKU_AT_FDCWD, "/a"), 0);
    // Relative to the descriptor.
    assert_eq!(c.expand(10, "b/f", true), (0, h.host("a/b/f")));
    // Duplicated, then unregistered.
    assert_eq!(c.call(Call::RegisterDupFd, &[11, 10]), 0);
    assert_eq!(c.expand(11, "b", true), (0, h.host("a/b")));
    assert_eq!(c.call(Call::UnregisterFd, &[11]), 0);
    assert_eq!(c.expand(11, "b", true).0, err(HAIKU_POSIX_EBADF));
    assert_eq!(
        c.call(Call::RegisterDupFd, &[12, 99]),
        err(HAIKU_POSIX_EBADF)
    );
    // The parent of a descriptor's path, and its name.
    assert_eq!(c.register_fd(13, 10, "b/f"), 0);
    let mut name = [0u8; 8];
    assert_eq!(
        c.call(
            Call::RegisterParentDirFd,
            &[14, 13, address_mut(&mut name), 8]
        ),
        0
    );
    assert_eq!(c_bytes(&name), b"f");
    assert_eq!(c.expand(14, "f", true), (0, h.host("a/b/f")));
    let mut tiny = [0u8; 1];
    assert_eq!(
        c.call(
            Call::RegisterParentDirFd,
            &[15, 13, address_mut(&mut tiny), 1]
        ),
        err(B_BUFFER_OVERFLOW)
    );
    // setcwd relative to a descriptor, as fchdir.
    assert_eq!(c.call(Call::Setcwd, &[10, address(b"b"), 1, 1]), 0);
    assert_eq!(c.getcwd(), b"/a/b");

    // chroot into /a: the root and paths are shown from inside it.
    assert_eq!(c.call(Call::ChangeRoot, &[address(b"/a"), 2, 1]), 0);
    let (status, root) = c.string_call(Call::GetRoot, &[], 64);
    assert_eq!((status, root.as_slice()), (0, &b"/a"[..]));
    assert_eq!(c.getcwd(), b"/");
    let (status, shown) = c.string_call(Call::NormalizePath, &[address(b"../../b/./f"), 11, 1], 64);
    assert_eq!((status, shown.as_slice()), (0, &b"/b/f"[..]));
    // `..` stops at the root; absolute paths start there.
    assert_eq!(
        c.expand(HAIKU_AT_FDCWD, "/../../b", true),
        (0, h.host("a/b"))
    );
    let (status, _) = c.string_call(Call::GetRoot, &[], 2);
    assert_eq!(status, err(B_BUFFER_OVERFLOW));
}

#[test]
fn entry_refs_and_dirents() {
    let h = Harness::new();
    let mut c = h.client();
    assert_eq!(c.set_cwd_raw("/"), 0);
    fs::create_dir_all(h.host("dir")).unwrap();
    fs::write(h.host("dir/file"), b"x").unwrap();
    fs::create_dir_all(h.host(".hyclone")).unwrap();
    assert_eq!(c.register_fd(20, HAIKU_AT_FDCWD, "/dir"), 0);
    let dir = c.stat(HAIKU_AT_FDCWD, "/dir", true).unwrap();
    let file = c.stat(HAIKU_AT_FDCWD, "/dir/file", true).unwrap();

    // A dirent as the loader builds it: the server fills d_dev and d_ino.
    let mut entry = [0u8; 64];
    entry[26..30].copy_from_slice(b"file");
    entry[24..26].copy_from_slice(&31u16.to_ne_bytes());
    assert_eq!(
        c.call(Call::TransformDirent, &[20, address_mut(&mut entry), 64]),
        31
    );
    assert_eq!(
        i32::from_ne_bytes(entry[0..4].try_into().unwrap()),
        file.st_dev
    );
    assert_eq!(
        i64::from_ne_bytes(entry[8..16].try_into().unwrap()),
        file.st_ino
    );
    // A hidden name is refused (the loader skips it); bad sizes too.
    let mut hidden = [0u8; 64];
    hidden[26..34].copy_from_slice(b".hyclone");
    assert_eq!(c.register_fd(21, HAIKU_AT_FDCWD, "/"), 0);
    assert!(c.call(Call::TransformDirent, &[21, address_mut(&mut hidden), 64]) < 0);
    let mut huge = vec![0u8; MAX_DIRENT + 1];
    assert_eq!(
        c.call(
            Call::TransformDirent,
            &[20, address_mut(huge.as_mut_slice()), word(MAX_DIRENT + 1)]
        ),
        err(B_BAD_VALUE)
    );

    // The file's entry ref leads back to its path, and a child of the
    // directory's ref can be named.
    let key = |s: &haiku_stat| [i64::from(s.st_dev), s.st_ino];
    let mut out = [0u8; 128];
    let none = [0i64; 2];
    let pair = [address_mut(&mut out), 128];
    let status = c.call(
        Call::GetEntryRef,
        &[
            key(&file)[0],
            key(&file)[1],
            address(&none),
            address(&pair),
            0,
        ],
    );
    assert_eq!(status, 10);
    assert_eq!(c_bytes(&out), b"/dir/file");
    let leaf = [address(b"file"), 4];
    let mut out = [0u8; 128];
    let pair = [address_mut(&mut out), 128];
    assert_eq!(
        c.call(
            Call::GetEntryRef,
            &[
                key(&dir)[0],
                key(&dir)[1],
                address(&leaf),
                address(&pair),
                1
            ]
        ),
        10
    );
    assert_eq!(c_bytes(&out), b"/dir/file");
    assert_eq!(
        c.call(
            Call::GetEntryRef,
            &[77, 77, address(&none), address(&pair), 0]
        ),
        err(B_ENTRY_NOT_FOUND)
    );
    assert_eq!(
        c.call(
            Call::RegisterEntryRefChild,
            &[key(&dir)[0], key(&dir)[1], 9, 9, address(b"other"), 5]
        ),
        0
    );
    let mut out = [0u8; 128];
    let pair = [address_mut(&mut out), 128];
    assert_eq!(
        c.call(
            Call::GetEntryRef,
            &[9, 9, address(&none), address(&pair), 0]
        ),
        11
    );
    assert_eq!(c_bytes(&out), b"/dir/other");
    // register_fd1 from a ref.
    assert_eq!(
        c.call(
            Call::RegisterFd1,
            &[22, key(&dir)[0], key(&dir)[1], address(b"file"), 4]
        ),
        0
    );
    assert_eq!(c.expand(22, "", true), (0, h.host("dir/file")));
}

#[test]
fn volumes_and_mounts() {
    let h = Harness::new();
    let mut c = h.client();
    assert_eq!(c.set_cwd_raw("/"), 0);
    // SAFETY: integers and byte arrays: all zeros is valid.
    let mut info: haiku_fs_info = unsafe { std::mem::zeroed() };
    assert_eq!(c.call(Call::ReadFsInfo, &[4, address_mut(&mut info)]), 0);
    assert_eq!(info.dev, 4);
    let name: Vec<u8> = info
        .fsh_name
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| u8::from_ne_bytes(b.to_ne_bytes()))
        .collect();
    assert_eq!(name, b"packagefs");
    assert_eq!(
        c.call(Call::ReadFsInfo, &[99, address_mut(&mut info)]),
        err(B_BAD_VALUE)
    );
    // Every device, in order.
    let mut cookie = 0i32;
    let mut devices = Vec::new();
    loop {
        let id = c.call(Call::NextDevice, &[address_mut(&mut cookie)]);
        if id < 0 {
            break;
        }
        devices.push(id);
    }
    assert_eq!(devices, [1, 2, 3, 4, 5, 6]);

    // A bind mount, seen through the guest's calls, then unmounted.
    fs::create_dir_all(h.host("src/inner")).unwrap();
    fs::create_dir_all(h.host("mnt")).unwrap();
    let pair = |s: &'static [u8]| [address(s), word(s.len())];
    let (path, device, fs_name) = (pair(b"/mnt"), pair(b""), pair(b"bindfs"));
    let args = b"source /src";
    let id = c.call(
        Call::Mount,
        &[
            address(&path),
            address(&device),
            address(&fs_name),
            0,
            address(args),
            word(args.len()),
        ],
    );
    assert_eq!(id, 7);
    assert_eq!(
        c.expand(HAIKU_AT_FDCWD, "/mnt/inner", true),
        (0, h.host("src/inner"))
    );
    assert_eq!(
        c.stat(HAIKU_AT_FDCWD, "/mnt/inner", true).unwrap().st_dev,
        7
    );
    assert_eq!(c.call(Call::Unmount, &[address(b"/mnt"), 4, 0]), 0);
    assert_eq!(
        c.stat(HAIKU_AT_FDCWD, "/mnt/inner", true).err(),
        Some(err(B_ENTRY_NOT_FOUND))
    );
}

/// fs/vfs.cpp:_user_mount, _user_unmount and _user_change_root refuse a
/// caller whose effective user is not root, B_NOT_ALLOWED, before
/// anything else; the volume stays mounted and the root as it was.
#[test]
fn mount_unmount_and_chroot_need_root() {
    let h = Harness::new();
    let mut c = h.client();
    fs::create_dir_all(h.host("src/inner")).unwrap();
    fs::create_dir_all(h.host("mnt")).unwrap();
    let pair = |s: &'static [u8]| [address(s), word(s.len())];
    let (path, device, fs_name) = (pair(b"/mnt"), pair(b""), pair(b"bindfs"));
    let args = b"source /src";
    let mount = |c: &mut Client| {
        c.call(
            Call::Mount,
            &[
                address(&path),
                address(&device),
                address(&fs_name),
                0,
                address(args),
                word(args.len()),
            ],
        )
    };
    let id = mount(&mut c);
    assert!(id > 0, "mount as root: {id}");
    // Effective user 100 (a guest id below the host range).
    assert_eq!(c.call(Call::Setreuid, &[-1, 100, 0, 0, 0]), 0);
    assert_eq!(c.call(Call::Getuid, &[1]), 100);
    assert_eq!(
        c.call(Call::Unmount, &[address(b"/mnt"), 4, 0]),
        err(B_NOT_ALLOWED)
    );
    assert_eq!(
        i64::from(c.stat(HAIKU_AT_FDCWD, "/mnt/inner", true).unwrap().st_dev),
        id
    );
    assert_eq!(mount(&mut c), err(B_NOT_ALLOWED));
    assert_eq!(
        c.call(Call::ChangeRoot, &[address(b"/mnt"), 4, 1]),
        err(B_NOT_ALLOWED)
    );
    assert_eq!(
        c.expand(HAIKU_AT_FDCWD, "/mnt/inner", true),
        (0, h.host("src/inner"))
    );
    // Root again: unmounting works.
    assert_eq!(c.call(Call::Setreuid, &[-1, 0, 0, 0, 0]), 0);
    assert_eq!(c.call(Call::Unmount, &[address(b"/mnt"), 4, 0]), 0);
    assert_eq!(
        c.stat(HAIKU_AT_FDCWD, "/mnt/inner", true).err(),
        Some(err(B_ENTRY_NOT_FOUND))
    );
}

/// The loader's own `change_root` (without `respectChroot`) sets a new
/// team's root before any guest code runs: it is accepted only between the
/// team's first `connect` and its first `setcwd`. After that the guest's
/// call with flag 0 is refused, B_NOT_ALLOWED, and the root stays as it
/// was (it could otherwise name any VFS path and leave a chroot); naming
/// the root the team has already is accepted (an `exec` hands the root
/// over). The guest's chroot (flag 1) is `_user_change_root`: root only,
/// inside the current root.
#[test]
fn the_loaders_change_root_comes_only_before_the_program() {
    let h = Harness::new();
    fs::create_dir_all(h.host("a/b")).unwrap();
    let mut c = h.client();
    assert_eq!(c.call(Call::ChangeRoot, &[address(b"/a"), 2, 0]), 0);
    assert_eq!(
        c.call(Call::Setcwd, &[HAIKU_AT_FDCWD.into(), address(b"/"), 1, 0]),
        0
    );
    let (status, root) = c.string_call(Call::GetRoot, &[], 64);
    assert_eq!((status, root.as_slice()), (0, &b"/a"[..]));
    // The program's own calls with flag 0: refused, the root unchanged.
    for path in [&b"/"[..], b"/a/b"] {
        assert_eq!(
            c.call(Call::ChangeRoot, &[address(path), word(path.len()), 0]),
            err(B_NOT_ALLOWED)
        );
        let (status, root) = c.string_call(Call::GetRoot, &[], 64);
        assert_eq!((status, root.as_slice()), (0, &b"/a"[..]));
    }
    assert_eq!(c.call(Call::ChangeRoot, &[address(b"/a"), 2, 0]), 0);
    // A chroot goes deeper, from inside the current root.
    assert_eq!(c.call(Call::ChangeRoot, &[address(b"/b"), 2, 1]), 0);
    let (status, root) = c.string_call(Call::GetRoot, &[], 64);
    assert_eq!((status, root.as_slice()), (0, &b"/a/b"[..]));
}

/// A process whose team went with its last connection (a raw
/// `disconnect`) and which connects again is the same process: it gets no
/// new start, and keeps its root and ids (`lineage`).
#[test]
fn connecting_again_does_not_start_the_team_over() {
    let h = Harness::new();
    fs::create_dir_all(h.host("a/b")).unwrap();
    let mut c = h.client();
    assert_eq!(c.call(Call::ChangeRoot, &[address(b"/a"), 2, 0]), 0);
    assert_eq!(c.set_cwd_raw("/a"), 0);
    assert_eq!(c.call(Call::Setreuid, &[1000, -1, 1, 0, 0]), 0);
    assert_eq!(c.call(Call::Disconnect, &[]), 0);
    drop(c);

    let mut c = h.client();
    assert_eq!(
        c.call(Call::ChangeRoot, &[address(b"/"), 1, 0]),
        err(B_NOT_ALLOWED)
    );
    let (status, root) = c.string_call(Call::GetRoot, &[], 64);
    assert_eq!((status, root.as_slice()), (0, &b"/a"[..]));
    assert_eq!(c.call(Call::Getuid, &[0]), 1000);
    assert_eq!(c.call(Call::Getuid, &[1]), 1000);
    assert_eq!(
        c.call(Call::Setreuid, &[0, -1, 1, 0, 0]),
        err(B_NOT_ALLOWED)
    );
}

#[test]
fn hostile_lengths_and_addresses() {
    let h = Harness::new();
    let mut c = h.client();
    assert_eq!(c.set_cwd_raw("/"), 0);
    // A path length past PATH_MAX is refused before anything is read.
    assert_eq!(
        c.call(
            Call::VchrootExpandat,
            &[err(HAIKU_AT_FDCWD), 0x10, 1 << 40, 1, 0, 0]
        ),
        err(B_NAME_TOO_LONG)
    );
    // A stat larger than the structure.
    let mut out = [0u8; 256];
    assert_eq!(
        c.call(
            Call::ReadStat,
            &[
                err(HAIKU_AT_FDCWD),
                address(b"/"),
                1,
                1,
                address_mut(&mut out),
                256
            ]
        ),
        err(B_BAD_VALUE)
    );
    // Unreadable and unwritable addresses.
    assert_eq!(
        c.call(
            Call::ReadStat,
            &[err(HAIKU_AT_FDCWD), 0x10, 4, 1, address_mut(&mut out), 8]
        ),
        err(B_BAD_ADDRESS)
    );
    assert_eq!(
        c.call(
            Call::ReadStat,
            &[err(HAIKU_AT_FDCWD), address(b"/"), 1, 1, 0x10, 8]
        ),
        err(B_BAD_ADDRESS)
    );
    assert_eq!(c.call(Call::NextDevice, &[0x10]), err(B_BAD_ADDRESS));
    // Many descriptors: each one is a small record; a bogus number is fine.
    assert_eq!(c.register_fd(i32::MAX, HAIKU_AT_FDCWD, "/"), 0);
    // Bad mount arguments.
    let pair = |s: &'static [u8]| [address(s), word(s.len())];
    let (path, device, fs_name) = (pair(b"/"), pair(b""), pair(b"bindfs"));
    assert_eq!(
        c.call(
            Call::Mount,
            &[
                address(&path),
                address(&device),
                address(&fs_name),
                0,
                address(b"source"),
                6
            ]
        ),
        err(B_BAD_VALUE)
    );
    let long = [0x10i64, 1 << 40];
    assert_eq!(
        c.call(
            Call::Mount,
            &[address(&long), address(&device), address(&fs_name), 0, 0, 0]
        ),
        err(B_NAME_TOO_LONG)
    );
}

#[test]
fn a_teams_context_goes_with_it() {
    let h = Harness::new();
    let mut c = h.client();
    assert_eq!(c.set_cwd_raw("/boot"), 0);
    assert_eq!(c.register_fd(30, HAIKU_AT_FDCWD, "/boot"), 0);
    drop(c);
    // The team goes when its last connection does; a new one starts with
    // nothing.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut c = h.client();
        let fresh = c.expand(30, "x", true).0 == err(HAIKU_POSIX_EBADF);
        if fresh {
            assert_eq!(
                c.expand(HAIKU_AT_FDCWD, "x", true).0,
                err(HAIKU_POSIX_EBADF)
            );
            break;
        }
        drop(c);
        assert!(Instant::now() < deadline, "the old context stayed");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn packagefs_attributes() {
    let h = Harness::new();
    let mut c = h.client();
    assert_eq!(c.set_cwd_raw("/"), 0);
    let system = h.host("boot/system");
    fs::write(system.join("file"), b"x").unwrap();
    assert_eq!(c.register_fd(40, HAIKU_AT_FDCWD, "/boot/system/file"), 0);
    let name = b"BEOS:TYPE";
    let pair = [address(name), word(name.len())];
    let value = b"text/plain\0";
    // Written, then read back, and stated.
    assert_eq!(
        c.call(
            Call::WriteAttr,
            &[
                40,
                address(&pair),
                0x4d494d53,
                0,
                address(value),
                word(value.len())
            ]
        ),
        word(value.len())
    );
    let mut out = [0u8; 64];
    assert_eq!(
        c.call(
            Call::ReadAttr,
            &[
                40,
                address(name),
                word(name.len()),
                0,
                address_mut(&mut out),
                64
            ]
        ),
        word(value.len())
    );
    assert_eq!(&out[..value.len()], value);
    // At an offset, the rest only.
    let mut out = [0u8; 64];
    assert_eq!(
        c.call(
            Call::ReadAttr,
            &[
                40,
                address(name),
                word(name.len()),
                5,
                address_mut(&mut out),
                64
            ]
        ),
        word(value.len() - 5)
    );
    let mut info = [0u64; 2];
    assert_eq!(
        c.call(
            Call::StatAttr,
            &[40, address(name), word(name.len()), address_mut(&mut info)]
        ),
        0
    );
    assert_eq!(info[0] & 0xffff_ffff, 0x4d494d53);
    assert_eq!(info[1], u64::try_from(value.len()).unwrap());
    // The file lives in the emulated attribute tree, under the C++ name.
    let stored = system.join(".hyclone.pkgfsattrs/ffile/aBEOS:TYPE");
    assert_eq!(fs::read(&stored).unwrap(), value);
    // get_attr_path gives the guest that host path.
    let path = b"/boot/system/file";
    let path_pair = [address(path), word(path.len())];
    let mut host = [0u8; 4096];
    let host_pair = [address_mut(&mut host), 4096];
    assert_eq!(
        c.call(
            Call::GetAttrPath,
            &[
                err(HAIKU_AT_FDCWD),
                address(&path_pair),
                address(&pair),
                0,
                0,
                address(&host_pair)
            ]
        ),
        0
    );
    assert_eq!(Path::new(OsStr::from_bytes(c_bytes(&host))), stored);
    // A listing of the attribute directory shows attribute names.
    let empty = [0i64, 0];
    assert_eq!(
        c.call(
            Call::RegisterAttrFd,
            &[
                41,
                err(HAIKU_AT_FDCWD),
                address(&path_pair),
                address(&empty),
                0
            ]
        ),
        0
    );
    let mut entry = [0u8; 64];
    let file = b"aa_db";
    fs::write(system.join(".hyclone.pkgfsattrs/ffile/aa_db"), b"").unwrap();
    entry[26..26 + file.len()].copy_from_slice(file);
    entry[24..26].copy_from_slice(&40u16.to_ne_bytes());
    assert_eq!(
        c.call(Call::TransformDirent, &[41, address_mut(&mut entry), 64]),
        38
    );
    assert_eq!(c_bytes(&entry[26..]), b"a.b");
    let mut entry = [0u8; 64];
    entry[26..36].copy_from_slice(b"tBEOS:TYPE");
    assert!(c.call(Call::TransformDirent, &[41, address_mut(&mut entry), 64]) < 0);
    // Removed.
    assert_eq!(
        c.call(Call::RemoveAttr, &[40, address(name), word(name.len())]),
        0
    );
    assert!(!stored.exists());
    assert_eq!(
        c.call(Call::RemoveAttr, &[40, address(name), word(name.len())]),
        err(B_ENTRY_NOT_FOUND)
    );
    // Too large; and none off packagefs.
    assert_eq!(
        c.call(Call::WriteAttr, &[40, address(&pair), 0, 0, 0x10, 1 << 40]),
        err(B_NO_MEMORY)
    );
    fs::write(h.host("plain"), b"x").unwrap();
    assert_eq!(c.register_fd(42, HAIKU_AT_FDCWD, "/plain"), 0);
    assert_eq!(
        c.call(
            Call::WriteAttr,
            &[42, address(&pair), 0, 0, address(value), word(value.len())]
        ),
        err(B_UNSUPPORTED)
    );
}
