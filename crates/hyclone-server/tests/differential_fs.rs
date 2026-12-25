//! The file-system servercalls (R2e, ARCHITECTURE.md §22b): request
//! sequences, from this test process as the guest, over the server's own
//! fresh prefix, whose transcripts must equal their golden files in
//! `tests/fixtures/transcripts/` (see `harness/mod.rs`); each sequence's
//! notes cite the kernel.
//!
//! Devices are named by order of appearance (`dev0`, …) and nodes the same
//! way (`node0`, …); host paths are shown below `<prefix>`.

mod harness;

use std::{fs, ops::Range, path::Path};

use haiku_abi::{HAIKU_AT_FDCWD, haiku_fs_info, haiku_stat};
use harness::{
    Client, Context, Note, Transcript, address, address_mut, length, size_word, text, zeroed,
};
use hyclone_proto::ServercallId as Call;

/// The name of node `ino` (hashed inodes may be negative, which the
/// transcript would show as an error code).
fn node_name(t: &mut Transcript, ino: i64) -> String {
    t.seen("node", ino & i64::MAX)
}

/// `S_IFMT`.
const TYPE_MASK: u32 = 0o170_000;

/// The test package, from the package reader's fixtures.
fn package() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../hpkg/tests/fixtures/tipster-1.1.1-1-x86_64.hpkg")
}

/// A `std::pair<const char*, size_t>`, as `mount` reads its strings.
#[repr(C)]
struct Pair {
    pointer: u64,
    length: u64,
}

fn pair(bytes: &[u8]) -> Pair {
    Pair {
        pointer: u64::try_from(address(bytes)).unwrap(),
        length: u64::try_from(bytes.len()).unwrap(),
    }
}

/// A stat as the transcript shows it: type, permissions, size for files,
/// and the device and node named.
fn stat(t: &mut Transcript, g: &mut Client, label: &'static str, path: &[u8], follow: bool) {
    let mut st: haiku_stat = zeroed();
    let status = g.call(
        Call::ReadStat,
        &[
            i64::from(HAIKU_AT_FDCWD),
            address(path),
            length(path),
            i64::from(follow),
            address_mut(&mut st),
            size_word::<haiku_stat>(),
        ],
    );
    if status != 0 {
        t.status(label, status);
        return;
    }
    let dev = t.seen("dev", i64::from(st.st_dev));
    let node = node_name(t, st.st_ino);
    let size = if st.st_mode & TYPE_MASK == 0o100_000 {
        format!(" {} bytes", st.st_size)
    } else {
        String::new()
    };
    t.note(label, format!("{:o}{size} {dev} {node}", st.st_mode));
}

/// Registers `path` as descriptor `fd`.
fn open(t: &mut Transcript, g: &mut Client, label: &'static str, fd: i64, path: &[u8]) {
    let status = g.call(
        Call::RegisterFd,
        &[
            fd,
            i64::from(HAIKU_AT_FDCWD),
            address(path),
            length(path),
            1,
        ],
    );
    t.status(label, status);
}

/// `ioctl` on `fd` with `buffer` (written back by the server).
fn ioctl(g: &mut Client, fd: i64, op: i64, buffer: &mut [u8]) -> i64 {
    g.call(Call::Ioctl, &[fd, op, address_mut(buffer), length(buffer)])
}

fn word<const N: usize>(buffer: &[u8], at: usize) -> [u8; N] {
    buffer[at..at + N].try_into().unwrap()
}

/// `PACKAGE_FS_OPERATION_GET_VOLUME_INFO` on `fd`.
fn volume_info(t: &mut Transcript, g: &mut Client, label: &'static str, fd: i64) {
    let mut buffer = [0u8; 40];
    let status = ioctl(g, fd, 10_000, &mut buffer);
    if status != 0 {
        t.status(label, status);
        return;
    }
    let kind = u32::from_ne_bytes(word(&buffer, 0));
    let root_dev = i32::from_ne_bytes(word(&buffer, 4));
    let root = t.seen("dev", i64::from(root_dev));
    let root_node = node_name(t, i64::from_ne_bytes(word(&buffer, 8)));
    let count = u32::from_ne_bytes(word(&buffer, 16));
    let dev = t.seen("dev", i64::from(i32::from_ne_bytes(word(&buffer, 24))));
    let node = node_name(t, i64::from_ne_bytes(word(&buffer, 32)));
    t.note(
        label,
        format!("type {kind}, scope {root} {root_node}, {count} directory: {dev} {node}"),
    );
}

/// `PACKAGE_FS_OPERATION_GET_PACKAGE_INFOS` on `fd` with a buffer of
/// `size` bytes.
fn package_infos(t: &mut Transcript, g: &mut Client, label: &'static str, fd: i64, size: usize) {
    let mut buffer = vec![0u8; size];
    let status = ioctl(g, fd, 10_001, &mut buffer);
    if status != 0 {
        t.status(label, status);
        return;
    }
    let needed = u32::from_ne_bytes(word(&buffer, 0));
    let count = u32::from_ne_bytes(word(&buffer, 4));
    let mut text = format!("{count} packages, {needed} bytes needed");
    let base = u64::try_from(address(&buffer[..])).unwrap();
    for index in 0..usize::try_from(count).unwrap() {
        let info = 8 + 32 * index;
        if info + 32 > size {
            break;
        }
        let node = node_name(t, i64::from_ne_bytes(word(&buffer, info + 8)));
        let directory = node_name(t, i64::from_ne_bytes(word(&buffer, info + 16)));
        let pointer = u64::from_ne_bytes(word(&buffer, info + 24));
        let name = usize::try_from(pointer.wrapping_sub(base))
            .ok()
            .and_then(|at| buffer.get(at..))
            .map(|rest| {
                let end = rest.iter().position(|&b| b == 0).unwrap_or(0);
                String::from_utf8_lossy(&rest[..end]).into_owned()
            })
            .unwrap_or_else(|| "(no name)".to_owned());
        text.push_str(&format!("; {name} {node} in {directory}"));
    }
    t.note(label, text);
}

/// `PACKAGE_FS_OPERATION_CHANGE_ACTIVATION` on `fd`, one item per (type,
/// name).
fn change(g: &mut Client, fd: i64, items: &[(u32, &[u8])], name_outside: bool) -> i64 {
    let names_at = 8 + 40 * items.len();
    let size = names_at + items.iter().map(|(_, n)| n.len() + 1).sum::<usize>();
    let mut buffer = vec![0u8; size];
    let base = u64::try_from(address(&buffer[..])).unwrap();
    buffer[..4].copy_from_slice(&u32::try_from(items.len()).unwrap().to_ne_bytes());
    let mut at = names_at;
    for (index, (kind, name)) in items.iter().enumerate() {
        let item = 8 + 40 * index;
        buffer[item..item + 4].copy_from_slice(&kind.to_ne_bytes());
        let pointer = if name_outside {
            base.wrapping_add(u64::try_from(size).unwrap())
        } else {
            base + u64::try_from(at).unwrap()
        };
        buffer[item + 32..item + 40].copy_from_slice(&pointer.to_ne_bytes());
        buffer[at..at + name.len()].copy_from_slice(name);
        at += name.len() + 1;
    }
    ioctl(g, fd, 10_002, &mut buffer)
}

/// `mount` of `fs` at `path` with `args`.
fn mount(g: &mut Client, path: &[u8], fs: &[u8], args: &[u8]) -> i64 {
    let (path, device, fs) = (pair(path), pair(b""), pair(fs));
    g.call(
        Call::Mount,
        &[
            address(&path),
            address(&device),
            address(&fs),
            0,
            address(args),
            length(args),
        ],
    )
}

fn unmount(g: &mut Client, path: &[u8]) -> i64 {
    g.call(Call::Unmount, &[address(path), length(path), 0])
}

/// A volume's information as the transcript shows it.
fn fs_info(t: &mut Transcript, g: &mut Client, label: &'static str, dev: i64) {
    let mut info: haiku_fs_info = zeroed();
    let status = g.call(Call::ReadFsInfo, &[dev, address_mut(&mut info)]);
    if status != 0 {
        t.status(label, status);
        return;
    }
    let name = t.seen("dev", dev);
    t.note(
        label,
        format!(
            "{name}: {} {} flags {:#x}",
            text(&info.fsh_name),
            text(&info.volume_name),
            info.flags
        ),
    );
}

/// The standard volumes, stats and translations, and the package ioctls
/// on `/boot/system` with no package.
fn volumes(context: &Context) -> Transcript {
    let mut t = Transcript::new();
    let g = &mut Client::connect(&context.socket);
    let root = b"/";
    t.status(
        "setcwd: /",
        g.call(
            Call::Setcwd,
            &[i64::from(HAIKU_AT_FDCWD), address(root), 1, 0],
        ),
    );

    let mut cookie = 0i32;
    for label in [
        "next_device: 1st",
        "next_device: 2nd",
        "next_device: 3rd",
        "next_device: 4th",
        "next_device: 5th",
        "next_device: 6th",
        "next_device: after the last",
    ] {
        let dev = g.call(Call::NextDevice, &[address_mut(&mut cookie)]);
        if dev < 0 {
            t.status(label, dev);
            break;
        }
        fs_info(&mut t, g, label, dev);
    }

    stat(&mut t, g, "read_stat: /", b"/", true);
    stat(&mut t, g, "read_stat: /boot", b"/boot", true);
    stat(&mut t, g, "read_stat: /boot/system", b"/boot/system", true);
    stat(
        &mut t,
        g,
        "read_stat: /boot/system/packages",
        b"/boot/system/packages",
        true,
    );
    stat(
        &mut t,
        g,
        "read_stat: /system, not followed",
        b"/system",
        false,
    );
    stat(&mut t, g, "read_stat: /system, followed", b"/system", true);
    stat(
        &mut t,
        g,
        "read_stat: the hidden state directory",
        b"/boot/system/.hpkgvfsPackages",
        true,
    );
    stat(
        &mut t,
        g,
        "read_stat: missing",
        b"/boot/system/nothing",
        true,
    );

    let mut buffer = [0u8; 4096];
    let path = b"/boot/system/bin";
    let status = g.call(
        Call::VchrootExpandat,
        &[
            i64::from(HAIKU_AT_FDCWD),
            address(path),
            length(path),
            1,
            address_mut(&mut buffer),
            length(&buffer),
        ],
    );
    let shown = String::from_utf8_lossy(&buffer[..buffer.iter().position(|&b| b == 0).unwrap()])
        .replace(&context.scratch.display().to_string(), "<prefix>");
    t.note(
        "vchroot_expandat: a missing directory",
        format!("{} {shown}", harness::word(status)),
    );

    open(&mut t, g, "register_fd: /boot/system", 100, b"/boot/system");
    open(&mut t, g, "register_fd: /boot", 101, b"/boot");
    volume_info(&mut t, g, "GET_VOLUME_INFO: /boot/system", 100);
    volume_info(&mut t, g, "GET_VOLUME_INFO: /boot, not packagefs", 101);
    volume_info(
        &mut t,
        g,
        "GET_VOLUME_INFO: an unregistered descriptor",
        999,
    );
    let mut short = [0u8; 39];
    t.status(
        "GET_VOLUME_INFO: 39 bytes",
        ioctl(g, 100, 10_000, &mut short),
    );
    package_infos(&mut t, g, "GET_PACKAGE_INFOS: no package", 100, 64);
    package_infos(&mut t, g, "GET_PACKAGE_INFOS: 39 bytes", 100, 39);
    t.status("CHANGE_ACTIVATION: nothing", change(g, 100, &[], false));
    t.status(
        "CHANGE_ACTIVATION: a package that is not there",
        change(g, 100, &[(0, b"missing.hpkg"), (1, b"other.hpkg")], false),
    );
    t.status(
        "CHANGE_ACTIVATION: a name outside the request",
        change(g, 100, &[(0, b"x.hpkg")], true),
    );
    let mut any = [0u8; 64];
    t.status(
        "ioctl: an unknown operation",
        ioctl(g, 100, 12_345, &mut any),
    );
    t
}

/// A `ramfs` (as `launch_daemon` mounts `/var/shared_memory`) and a
/// packagefs volume a guest mounts, with one package.
fn mounts(context: &Context) -> Transcript {
    let mut t = Transcript::new();
    let g = &mut Client::connect(&context.socket);
    t.status(
        "setcwd: /",
        g.call(
            Call::Setcwd,
            &[i64::from(HAIKU_AT_FDCWD), address(b"/"), 1, 0],
        ),
    );

    fs::create_dir_all(context.scratch.join("boot/system/var/shared_memory")).unwrap();
    let dev = mount(g, b"/var/shared_memory", b"ramfs", b"");
    let name = t.created("mount: ramfs on /var/shared_memory", "dev", dev);
    let _ = name;
    if dev >= 0 {
        fs_info(&mut t, g, "read_fs_info: the ramfs", dev);
    }
    stat(
        &mut t,
        g,
        "read_stat: the ramfs root",
        b"/var/shared_memory",
        true,
    );
    t.status("unmount: the ramfs", unmount(g, b"/var/shared_memory"));
    t.status("unmount: twice", unmount(g, b"/var/shared_memory"));

    // Its directory is named `system`: the C++ server ends on a packagefs
    // mounted on any other name (its `Merge` throws, §22b).
    let host = context.scratch.join("boot/home/extra/system");
    fs::create_dir_all(host.join("packages")).unwrap();
    fs::copy(package(), host.join("packages/tipster-1.1.1-1-x86_64.hpkg")).unwrap();
    t.status(
        "mount: packagefs with a bad type",
        mount(
            g,
            b"/boot/home/extra/system",
            b"packagefs",
            b"type nonsense",
        ),
    );
    let dev = mount(g, b"/boot/home/extra/system", b"packagefs", b"type custom");
    t.created("mount: packagefs, custom", "dev", dev);
    if dev >= 0 {
        fs_info(&mut t, g, "read_fs_info: the packagefs", dev);
    }
    stat(
        &mut t,
        g,
        "read_stat: an extracted application",
        b"/boot/home/extra/system/apps/Tipster",
        true,
    );
    stat(
        &mut t,
        g,
        "read_stat: an extracted text",
        b"/boot/home/extra/system/data/Tipster/tips-en.txt",
        true,
    );
    stat(
        &mut t,
        g,
        "read_stat: its link to itself",
        b"/boot/home/extra/system/package-links/tipster-1.1.1-1/.self",
        false,
    );
    open(
        &mut t,
        g,
        "register_fd: the volume",
        100,
        b"/boot/home/extra/system",
    );
    volume_info(&mut t, g, "GET_VOLUME_INFO: custom", 100);
    package_infos(&mut t, g, "GET_PACKAGE_INFOS: one package", 100, 256);
    package_infos(
        &mut t,
        g,
        "GET_PACKAGE_INFOS: no room for the name",
        100,
        40,
    );
    t.status(
        "CHANGE_ACTIVATION: deactivate",
        change(g, 100, &[(1, b"tipster-1.1.1-1-x86_64.hpkg")], false),
    );
    stat(
        &mut t,
        g,
        "read_stat: after deactivation",
        b"/boot/home/extra/system/apps/Tipster",
        true,
    );
    t.status(
        "CHANGE_ACTIVATION: activate",
        change(g, 100, &[(0, b"tipster-1.1.1-1-x86_64.hpkg")], false),
    );
    stat(
        &mut t,
        g,
        "read_stat: after activation",
        b"/boot/home/extra/system/apps/Tipster",
        true,
    );
    t.status(
        "unmount: the packagefs",
        unmount(g, b"/boot/home/extra/system"),
    );
    t.note(
        "host: the extracted files after unmounting",
        format!(
            "apps {}, state {}, packages {}",
            host.join("apps").exists(),
            host.join(".hpkgvfsPackages").exists(),
            host.join("packages/tipster-1.1.1-1-x86_64.hpkg").exists()
        ),
    );
    t
}

/// A flat message's fields as `name=value` (int32, int64 and strings;
/// the cwd node named), its padding left out.
fn decode(t: &mut Transcript, message: &[u8]) -> (String, Vec<(Range<usize>, String)>) {
    let mut fields = Vec::new();
    // The bytes of values the host decides, and the names shown for them.
    let mut host = Vec::new();
    let mut at = 28;
    while at + 20 <= message.len() {
        let kind = &message[at..at + 4];
        let field_size = usize::try_from(i32::from_ne_bytes(word(message, at + 12))).unwrap();
        let header_size = usize::try_from(i16::from_ne_bytes(word(message, at + 16))).unwrap();
        let name_end = at + 18 + message[at + 18..].iter().position(|&b| b == 0).unwrap();
        let name = String::from_utf8_lossy(&message[at + 18..name_end]).into_owned();
        let data = at + header_size;
        let value = match kind {
            k if k == u32::from_be_bytes(*b"LONG").to_ne_bytes() => {
                let value = i32::from_ne_bytes(word(message, data));
                // The team's id, its host process group and session: named
                // after this process's, which they must be.
                let named = match name.as_str() {
                    "id" => Some(t.name("team", i64::from(value))),
                    // SAFETY: getpgid and getsid of this process have no
                    // preconditions.
                    "process group" if value == unsafe { libc::getpgid(0) } => {
                        Some("self's".to_owned())
                    }
                    // SAFETY: as above.
                    "session" if value == unsafe { libc::getsid(0) } => Some("self's".to_owned()),
                    _ => None,
                };
                match named {
                    Some(named) => {
                        host.push((data..data + 4, format!("<{name}: {named}>")));
                        named
                    }
                    None => value.to_string(),
                }
            }
            k if k == u32::from_be_bytes(*b"LLNG").to_ne_bytes() => {
                let node = node_name(t, i64::from_ne_bytes(word(message, data)));
                host.push((data..data + 8, format!("<{name}: {node}>")));
                node
            }
            _ => {
                let size = usize::try_from(i32::from_ne_bytes(word(message, data))).unwrap();
                format!(
                    "{:?}",
                    String::from_utf8_lossy(&message[data + 4..data + 4 + size])
                )
            }
        };
        fields.push(format!("{name}={value}"));
        at = (at + field_size).next_multiple_of(4);
    }
    (fields.join(", "), host)
}

/// `get_extended_team_info` of the caller.
fn team_info(context: &Context) -> Transcript {
    let mut t = Transcript::new();
    let g = &mut Client::connect(&context.socket);
    t.status(
        "setcwd: /boot/system",
        g.call(
            Call::Setcwd,
            &[i64::from(HAIKU_AT_FDCWD), address(b"/boot/system"), 12, 0],
        ),
    );
    let mut buffer = vec![0u8; 1024];
    for (label, raw, team, flags, size) in [
        (
            "get_extended_team_info: basic",
            "get_extended_team_info: basic, bytes",
            0,
            1,
            1024usize,
        ),
        ("get_extended_team_info: by id", "", harness::pid(), 1, 1024),
        (
            "get_extended_team_info: no flags",
            "get_extended_team_info: no flags, bytes",
            0,
            0,
            1024,
        ),
        ("get_extended_team_info: too small", "", 0, 1, 16),
        ("get_extended_team_info: no such team", "", 1, 1, 1024),
    ] {
        let mut needed = 0u64;
        buffer.fill(0);
        let status = g.call(
            Call::GetExtendedTeamInfo,
            &[
                team,
                flags,
                address_mut(&mut buffer[..]),
                i64::try_from(size).unwrap(),
                address_mut(&mut needed),
            ],
        );
        if status != 0 {
            t.note(
                label,
                format!("{} ({needed} needed)", harness::word(status)),
            );
            continue;
        }
        let used = usize::try_from(needed).unwrap().min(buffer.len());
        let (fields, host) = decode(&mut t, &buffer[..used]);
        t.note(label, format!("{needed} needed: {fields}"));
        if !raw.is_empty() {
            // Every byte, except those of a value the host decides, which
            // are shown by the name `decode` checked them against.
            let mut hex = String::new();
            let mut at = 0;
            for (range, name) in host {
                hex.extend(buffer[at..range.start].iter().map(|b| format!("{b:02x}")));
                hex.push_str(&name);
                at = range.end;
            }
            hex.extend(buffer[at..used].iter().map(|b| format!("{b:02x}")));
            t.note(raw, hex);
        }
    }
    t
}

/// The steps of [`volumes`] checked against the kernel sources whose result
/// is not obvious, or where the C++ server answered otherwise. A note
/// marked "WRONG" holds the kernel's result in the golden file where the
/// Rust server answers otherwise: a known bug, failing until it is fixed.
const VOLUMES_NOTES: &[Note] = &[Note {
    step: "next_device: after the last",
    kernel: "fs/vfs.cpp:fs_next_device: past the last mount, B_BAD_VALUE.",
}];

/// The steps of [`mounts`] checked against the kernel sources whose result
/// is not obvious, or where the C++ server answered otherwise. A note
/// marked "WRONG" holds the kernel's result in the golden file where the
/// Rust server answers otherwise: a known bug, failing until it is fixed.
/// The C++ server ended when a packagefs was mounted on a directory not
/// named `system`, so the sequence mounts none there.
const MOUNTS_NOTES: &[Note] = &[
    Note {
        step: "unmount: twice",
        kernel: "WRONG: fs/vfs.cpp:fs_unmount: the path's vnode is no mount's root,\n\
                     B_BAD_VALUE. The Rust server: ENODEV.",
    },
    Note {
        step: "read_stat: after activation",
        kernel: "WRONG: packagefs Volume.cpp:_CreateUnpackingNode gives every node of an\n\
                 activated package a new id (fNextNodeID++), so the file is a new node,\n\
                 node7. The Rust server gives it the old id in some runs (8 of 15) and a\n\
                 new one in the others: nondeterministic.",
    },
];

/// The steps of [`team_info`] checked against the kernel sources whose result
/// is not obvious, or where the C++ server answered otherwise. A note
/// marked "WRONG" holds the kernel's result in the golden file where the
/// Rust server answers otherwise: a known bug, failing until it is fixed.
const TEAM_INFO_NOTES: &[Note] = &[
    Note {
        step: "get_extended_team_info: basic",
        kernel: "team.cpp:_user_get_extended_team_info: id, name, process group, session,\n\
                 the four ids, cwd device and directory, in that order.",
    },
    Note {
        step: "get_extended_team_info: basic, bytes",
        kernel: "The same fields as the KMessage holds them, padding zeroed. C++ server:\n\
                 left the padding after names as its heap held it.",
    },
    Note {
        step: "get_extended_team_info: too small",
        kernel: "_user_get_extended_team_info writes the size needed, then\n\
                 B_BUFFER_OVERFLOW.",
    },
    Note {
        step: "get_extended_team_info: no such team",
        kernel: "_user_get_extended_team_info: Team::Get fails, B_BAD_TEAM_ID, before the\n\
                 size is written.",
    },
];

#[test]
fn the_volumes_transcript_matches_its_golden() {
    harness::check("volumes", volumes, VOLUMES_NOTES);
}

#[test]
fn the_mounts_transcript_matches_its_golden() {
    harness::check("mounts", mounts, MOUNTS_NOTES);
}

#[test]
fn the_team_info_transcript_matches_its_golden() {
    harness::check("team_info", team_info, TEAM_INFO_NOTES);
}
