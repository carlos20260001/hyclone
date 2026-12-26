//! The area servercalls (R2b, ARCHITECTURE.md §19): request sequences,
//! from this test process as the guest, whose transcripts must equal their
//! golden files in `tests/fixtures/transcripts/` (see `harness/mod.rs`);
//! each sequence's notes cite the kernel.
//!
//! Most areas are records of made-up addresses (the servers never touch
//! them); the shared ones are real files in the server's `shm/`. Area ids
//! and shared-file names are named by order of appearance; a shared path is
//! written `<shm>/` and the name of the area it is named after.

mod harness;

use std::{
    fs::File,
    io::Write,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt, io::AsRawFd},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use haiku_abi::{
    B_CLONEABLE_AREA, B_FULL_LOCK, B_LAZY_LOCK, B_READ_AREA, B_WRITE_AREA, REGION_PRIVATE_MAP,
    haiku_area_info,
};
use harness::{Client, Context, Note, Transcript, address, address_mut, pid, tid, word, zeroed};
use hyclone_proto::ServercallId as Call;

const RW: u32 = (B_READ_AREA | B_WRITE_AREA).cast_unsigned();
const SHAREABLE: u32 = RW | B_CLONEABLE_AREA.cast_unsigned();

/// The steps of [`records`] checked against the kernel sources whose
/// result is not obvious, or where the C++ server answered otherwise. A
/// note marked "WRONG" holds the kernel's result in the golden file where
/// the Rust server answers otherwise: a known bug, failing until fixed.
/// `register_area`, `unregister_area`, `set_memory_protection` and
/// `unmap_memory` record what the guest did to its host mappings; they have
/// no kernel call of their own.
const RECORDS_NOTES: &[Note] = &[
    Note {
        step: "set_memory_protection: around the area",
        kernel: "WRONG: vm.cpp:_user_set_memory_protection's first pass finds no area at\n\
                 0x2f0000, below the area, and returns B_NO_MEMORY before changing\n\
                 anything. The Rust server: B_OK. (The whole-area and one-page steps are\n\
                 covered by one area and pass that check.)",
    },
    Note {
        step: "get_area_info: protected around",
        kernel: "WRONG: unchanged by the refused call, as \"whole protected\" left it.\n\
                 WRONG: the caller is root (euid 0), so vm.cpp:_user_get_area_info and\n\
                 _user_get_next_area_info keep the kernel bits vm.cpp:fix_protection adds\n\
                 (B_KERNEL_READ_AREA, B_KERNEL_WRITE_AREA): 0x10 with read, 0x20 with\n\
                 write. The Rust server reports the user bits only.",
    },
    Note {
        step: "get_area_info",
        kernel: "WRONG: the caller is root (euid 0), so vm.cpp:_user_get_area_info and\n\
                 _user_get_next_area_info keep the kernel bits vm.cpp:fix_protection adds\n\
                 (B_KERNEL_READ_AREA, B_KERNEL_WRITE_AREA): 0x10 with read, 0x20 with\n\
                 write. The Rust server reports the user bits only.",
    },
    Note {
        step: "get_area_info: resized, protected",
        kernel: "WRONG: the caller is root (euid 0), so vm.cpp:_user_get_area_info and\n\
                 _user_get_next_area_info keep the kernel bits vm.cpp:fix_protection adds\n\
                 (B_KERNEL_READ_AREA, B_KERNEL_WRITE_AREA): 0x10 with read, 0x20 with\n\
                 write. The Rust server reports the user bits only.",
    },
    Note {
        step: "get_area_info: locked",
        kernel: "WRONG: the caller is root (euid 0), so vm.cpp:_user_get_area_info and\n\
                 _user_get_next_area_info keep the kernel bits vm.cpp:fix_protection adds\n\
                 (B_KERNEL_READ_AREA, B_KERNEL_WRITE_AREA): 0x10 with read, 0x20 with\n\
                 write. The Rust server reports the user bits only.",
    },
    Note {
        step: "get_area_info: whole protected",
        kernel: "WRONG: the caller is root (euid 0), so vm.cpp:_user_get_area_info and\n\
                 _user_get_next_area_info keep the kernel bits vm.cpp:fix_protection adds\n\
                 (B_KERNEL_READ_AREA, B_KERNEL_WRITE_AREA): 0x10 with read, 0x20 with\n\
                 write. The Rust server reports the user bits only.",
    },
    Note {
        step: "get_next_area_info: no extended",
        kernel: "WRONG: the caller is root (euid 0), so vm.cpp:_user_get_area_info and\n\
                 _user_get_next_area_info keep the kernel bits vm.cpp:fix_protection adds\n\
                 (B_KERNEL_READ_AREA, B_KERNEL_WRITE_AREA): 0x10 with read, 0x20 with\n\
                 write. The Rust server reports the user bits only.",
    },
    Note {
        step: "get_area_info: unknown id",
        kernel: "vm.cpp:_get_area_info: AddressSpaceReadLocker::SetFromArea answers\n\
                 B_BAD_VALUE for an unknown area.",
    },
    Note {
        step: "register_area: end past the address space",
        kernel: "No kernel call; such an area cannot exist, the address space ending at\n\
                 USER_TOP (arch/x86/arch_kernel.h). C++ server: recorded it as given.",
    },
    Note {
        step: "area_for: end",
        kernel: "vm.cpp:vm_area_for: no area at the address is B_ERROR.",
    },
    Note {
        step: "resize_area: end past the address space",
        kernel: "vm.cpp:vm_resize_area: a size that is no page multiple is B_BAD_VALUE.\n\
                 C++ server: B_OK.",
    },
    Note {
        step: "get_next_area_info: team 0",
        kernel: "vm.cpp:_get_next_area_info: team 0 is B_CURRENT_TEAM.\n\
                 WRONG: the cookie is the area's base + 1 (vm.cpp:_get_next_area_info);\n\
                 the Rust server writes the base.\n\
                 WRONG: vm.cpp:_get_next_area_info ends the walk with B_ENTRY_NOT_FOUND;\n\
                 the Rust server ends it with B_BAD_VALUE.\n\
                 WRONG: the caller is root (euid 0), so vm.cpp:_user_get_area_info and\n\
                 _user_get_next_area_info keep the kernel bits vm.cpp:fix_protection adds\n\
                 (B_KERNEL_READ_AREA, B_KERNEL_WRITE_AREA): 0x10 with read, 0x20 with\n\
                 write. The Rust server reports the user bits only.",
    },
    Note {
        step: "get_next_area_info: self",
        kernel: "WRONG: the cookie is the area's base + 1 (vm.cpp:_get_next_area_info);\n\
                 the Rust server writes the base.\n\
                 WRONG: vm.cpp:_get_next_area_info ends the walk with B_ENTRY_NOT_FOUND;\n\
                 the Rust server ends it with B_BAD_VALUE.\n\
                 WRONG: the caller is root (euid 0), so vm.cpp:_user_get_area_info and\n\
                 _user_get_next_area_info keep the kernel bits vm.cpp:fix_protection adds\n\
                 (B_KERNEL_READ_AREA, B_KERNEL_WRITE_AREA): 0x10 with read, 0x20 with\n\
                 write. The Rust server reports the user bits only.",
    },
    Note {
        step: "get_next_area_info: unknown team",
        kernel: "WRONG: vm.cpp:_get_next_area_info: AddressSpaceReadLocker of an unknown\n\
                 team fails, B_BAD_TEAM_ID; the Rust server: B_BAD_VALUE.",
    },
    Note {
        step: "get_next_area_info: after the middle",
        kernel: "WRONG: vm.cpp:_user_set_memory_protection keeps the area whole and gives\n\
                 the changed pages their own protection: allocate_area_page_protections\n\
                 (vm.cpp:579-598) copies the area's R/W/X bits into each page's slot and\n\
                 clears them, and the kernel bits, from the area; nothing sets them back\n\
                 while page_protections exists (vm.cpp:~6813), and fill_area_info copies\n\
                 area->protection (vm.cpp:5239): the one area shows protection 0x0. The\n\
                 Rust server splits it in three (the C++ server in two, dropping one\n\
                 piece).\n\
                 WRONG: the cookie is the area's base + 1 (vm.cpp:_get_next_area_info);\n\
                 the Rust server writes the base.\n\
                 WRONG: vm.cpp:_get_next_area_info ends the walk with B_ENTRY_NOT_FOUND;\n\
                 the Rust server ends it with B_BAD_VALUE.\n\
                 WRONG: the caller is root (euid 0), so vm.cpp:_user_get_area_info and\n\
                 _user_get_next_area_info keep the kernel bits vm.cpp:fix_protection adds\n\
                 (B_KERNEL_READ_AREA, B_KERNEL_WRITE_AREA): 0x10 with read, 0x20 with\n\
                 write. The Rust server reports the user bits only.",
    },
    Note {
        step: "get_next_area_info: after the head",
        kernel: "WRONG: vm.cpp:_user_set_memory_protection keeps the area whole and gives\n\
                 the changed pages their own protection: allocate_area_page_protections\n\
                 (vm.cpp:579-598) copies the area's R/W/X bits into each page's slot and\n\
                 clears them, and the kernel bits, from the area; nothing sets them back\n\
                 while page_protections exists (vm.cpp:~6813), and fill_area_info copies\n\
                 area->protection (vm.cpp:5239): the one area shows protection 0x0. The\n\
                 Rust server splits it in three (the C++ server in two, dropping one\n\
                 piece).\n\
                 WRONG: the cookie is the area's base + 1 (vm.cpp:_get_next_area_info);\n\
                 the Rust server writes the base.\n\
                 WRONG: vm.cpp:_get_next_area_info ends the walk with B_ENTRY_NOT_FOUND;\n\
                 the Rust server ends it with B_BAD_VALUE.\n\
                 WRONG: the caller is root (euid 0), so vm.cpp:_user_get_area_info and\n\
                 _user_get_next_area_info keep the kernel bits vm.cpp:fix_protection adds\n\
                 (B_KERNEL_READ_AREA, B_KERNEL_WRITE_AREA): 0x10 with read, 0x20 with\n\
                 write. The Rust server reports the user bits only.",
    },
    Note {
        step: "get_next_area_info: after the tail",
        kernel: "WRONG: vm.cpp:_user_set_memory_protection keeps the area whole and gives\n\
                 the changed pages their own protection: allocate_area_page_protections\n\
                 (vm.cpp:579-598) copies the area's R/W/X bits into each page's slot and\n\
                 clears them, and the kernel bits, from the area; nothing sets them back\n\
                 while page_protections exists (vm.cpp:~6813), and fill_area_info copies\n\
                 area->protection (vm.cpp:5239): the one area shows protection 0x0. The\n\
                 Rust server splits it in three (the C++ server in two, dropping one\n\
                 piece).\n\
                 WRONG: the cookie is the area's base + 1 (vm.cpp:_get_next_area_info);\n\
                 the Rust server writes the base.\n\
                 WRONG: vm.cpp:_get_next_area_info ends the walk with B_ENTRY_NOT_FOUND;\n\
                 the Rust server ends it with B_BAD_VALUE.\n\
                 WRONG: the caller is root (euid 0), so vm.cpp:_user_get_area_info and\n\
                 _user_get_next_area_info keep the kernel bits vm.cpp:fix_protection adds\n\
                 (B_KERNEL_READ_AREA, B_KERNEL_WRITE_AREA): 0x10 with read, 0x20 with\n\
                 write. The Rust server reports the user bits only.",
    },
    Note {
        step: "get_next_area_info: after unmapping",
        kernel: "vm.cpp:_user_unmap_memory cuts the area (cut_area): the pieces are areas.\n\
                 WRONG: the cookie is the area's base + 1 (vm.cpp:_get_next_area_info);\n\
                 the Rust server writes the base.\n\
                 WRONG: vm.cpp:_get_next_area_info ends the walk with B_ENTRY_NOT_FOUND;\n\
                 the Rust server ends it with B_BAD_VALUE.\n\
                 WRONG: the caller is root (euid 0), so vm.cpp:_user_get_area_info and\n\
                 _user_get_next_area_info keep the kernel bits vm.cpp:fix_protection adds\n\
                 (B_KERNEL_READ_AREA, B_KERNEL_WRITE_AREA): 0x10 with read, 0x20 with\n\
                 write. The Rust server reports the user bits only.",
    },
    Note {
        step: "get_next_area_info: after unmapping the tail",
        kernel: "WRONG: the cookie is the area's base + 1 (vm.cpp:_get_next_area_info);\n\
                 the Rust server writes the base.\n\
                 WRONG: vm.cpp:_get_next_area_info ends the walk with B_ENTRY_NOT_FOUND;\n\
                 the Rust server ends it with B_BAD_VALUE.\n\
                 WRONG: the caller is root (euid 0), so vm.cpp:_user_get_area_info and\n\
                 _user_get_next_area_info keep the kernel bits vm.cpp:fix_protection adds\n\
                 (B_KERNEL_READ_AREA, B_KERNEL_WRITE_AREA): 0x10 with read, 0x20 with\n\
                 write. The Rust server reports the user bits only.",
    },
    Note {
        step: "get_next_area_info: after everything",
        kernel: "WRONG: vm.cpp:_get_next_area_info ends the walk with B_ENTRY_NOT_FOUND;\n\
                 the Rust server ends it with B_BAD_VALUE.",
    },
];

/// The steps of [`shared_files`] checked against the kernel sources, as
/// [`RECORDS_NOTES`]. Sharing an area as a host file has no kernel call;
/// only `transfer_area` does.
const SHARED_NOTES: &[Note] = &[
    Note {
        step: "share_area: a pipe",
        kernel: "No kernel call: only a regular file backs an area here (antipattern\n\
                 pass 29). C++ server: B_OK, reopening the pipe through /proc.",
    },
    Note {
        step: "transfer_area: bad address",
        kernel: "vm.cpp:_user_transfer_area: an address it cannot read is B_BAD_ADDRESS\n\
                 before the area or the target is looked at. C++ server: B_BAD_VALUE.",
    },
];

/// The steps of [`leaving_and_forking`] checked against the kernel
/// sources, as [`RECORDS_NOTES`]. The C++ server's result after a team
/// left depended on timing, so this golden comes from the Rust server only.
const LEAVING_NOTES: &[Note] = &[
    Note {
        step: "get_area_info: the team left",
        kernel: "team.cpp:team_delete_team puts the address space, and vm.cpp:\n\
                 vm_delete_areas deletes its areas: the id is unknown, B_BAD_VALUE.",
    },
    Note {
        step: "get_next_area_info: the team left",
        kernel: "This connection is a new team without areas.\n\
                 WRONG: vm.cpp:_get_next_area_info ends the walk with B_ENTRY_NOT_FOUND;\n\
                 the Rust server ends it with B_BAD_VALUE.",
    },
    Note {
        step: "get_next_area_info: the child",
        kernel: "team.cpp:fork_team copies each area with vm.cpp:vm_copy_area: new ids.\n\
                 WRONG: the cookie is the area's base + 1 (vm.cpp:_get_next_area_info);\n\
                 the Rust server writes the base.\n\
                 WRONG: vm.cpp:_get_next_area_info ends the walk with B_ENTRY_NOT_FOUND;\n\
                 the Rust server ends it with B_BAD_VALUE.\n\
                 WRONG: the caller is root (euid 0), so vm.cpp:_user_get_area_info and\n\
                 _user_get_next_area_info keep the kernel bits vm.cpp:fix_protection adds\n\
                 (B_KERNEL_READ_AREA, B_KERNEL_WRITE_AREA): 0x10 with read, 0x20 with\n\
                 write. The Rust server reports the user bits only.\n\
                 The public copy also has B_SHARED_AREA (0x2000): its source is a shared\n\
                 file mapping (vm.cpp:_vm_map_file adds it for REGION_NO_PRIVATE_MAP), and\n\
                 vm.cpp:vm_copy_area keeps the source's protection.",
    },
    Note {
        step: "get_shared_area_path: plain copy",
        kernel: "vm.cpp:vm_clone_area: another team's area without B_CLONEABLE_AREA is\n\
                 B_NOT_ALLOWED. C++ server: B_BAD_VALUE, as it is not shared.",
    },
];

/// An area description as a guest sends it.
fn info(name: &[u8], at: usize, size: usize, protection: u32) -> haiku_area_info {
    let mut info: haiku_area_info = zeroed();
    harness::put(&mut info.name, name);
    info.size = size;
    info.protection = protection;
    info.address = std::ptr::without_provenance_mut(at);
    info
}

fn register(g: &mut Client, info: &haiku_area_info, mapping: u32) -> i64 {
    g.call(Call::RegisterArea, &[address(info), i64::from(mapping)])
}

/// One area as the transcript shows it. An area the sequence did not
/// create (a piece of a split, a forked child's copy) is not named: the
/// servers make different numbers of them.
fn describe(t: &Transcript, info: &haiku_area_info) -> String {
    format!(
        "{} {} team {} at {:#x} size {:#x} lock {} protection {:#x}",
        t.name("area", i64::from(info.area)),
        harness::text(&info.name),
        t.name("team", i64::from(info.team)),
        info.address.addr(),
        info.size,
        info.lock,
        info.protection
    )
}

/// `get_area_info` of `area`, recorded.
fn area_info(t: &mut Transcript, g: &mut Client, label: &'static str, area: i64) {
    let mut out: haiku_area_info = zeroed();
    let s = g.call(Call::GetAreaInfo, &[area, address_mut(&mut out)]);
    let text = if s == 0 { describe(t, &out) } else { word(s) };
    t.note(label, text);
}

/// `team`'s areas through `get_next_area_info`, recorded.
fn walk(t: &mut Transcript, g: &mut Client, label: &'static str, team: i64) {
    let mut cookie = 0u64;
    let mut walked = Vec::new();
    for _ in 0..16 {
        let mut out: haiku_area_info = zeroed();
        let mut mapping = 99u32;
        let s = g.call(
            Call::GetNextAreaInfo,
            &[
                team,
                address_mut(&mut cookie),
                address_mut(&mut out),
                address_mut(&mut mapping),
            ],
        );
        if s != 0 {
            walked.push(format!("end {}", word(s)));
            break;
        }
        let base = u64::try_from(out.address.addr()).unwrap();
        let same = if cookie == base {
            "cookie at it"
        } else if cookie == base + 1 {
            "cookie at it + 1"
        } else {
            "cookie elsewhere"
        };
        walked.push(format!("{} mapping {mapping} {same}", describe(t, &out)));
    }
    t.note(label, walked.join("; "));
}

/// A path the server wrote, with its shared-memory directory and the area
/// its file is named after made names.
fn shown_path(t: &mut Transcript, context: &Context, path: &[u8]) -> String {
    let end = path.iter().position(|&b| b == 0).unwrap_or(path.len());
    let path = &path[..end];
    let shm = context.shm.as_os_str().as_bytes();
    match path
        .strip_prefix(shm)
        .and_then(|rest| rest.strip_prefix(b"/"))
    {
        Some(name) => match std::str::from_utf8(name).ok().and_then(|n| n.parse().ok()) {
            Some(id) => format!("<shm>/{}", t.seen("area", id)),
            None => format!("<shm>/{}", String::from_utf8_lossy(name)),
        },
        None => format!("{:?}", String::from_utf8_lossy(path)),
    }
}

/// The files in the shared-memory directory, named.
fn shm_files(t: &mut Transcript, context: &Context, label: &'static str) {
    let mut names: Vec<String> = std::fs::read_dir(&context.shm)
        .map(|entries| {
            entries
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    let names: Vec<String> = names
        .iter()
        .map(|name| match name.parse() {
            Ok(id) => t.seen("area", id),
            Err(_) => name.clone(),
        })
        .collect();
    t.note(label, format!("[{}]", names.join(", ")));
}

/// `share_area` with a new file: the status and the path written.
fn share_new(t: &mut Transcript, context: &Context, g: &mut Client, area: i64) -> String {
    let mut path = [0xffu8; 512];
    let s = g.call(Call::ShareArea, &[area, -1, 0, address_mut(&mut path), 512]);
    if s == 0 {
        shown_path(t, context, &path)
    } else {
        word(s)
    }
}

/// `get_shared_area_path` into a 512-byte buffer: the status and path.
fn shared_path(t: &mut Transcript, context: &Context, g: &mut Client, area: i64) -> String {
    let mut path = [0u8; 512];
    let s = g.call(
        Call::GetSharedAreaPath,
        &[area, address_mut(&mut path), 512],
    );
    if s == 0 {
        shown_path(t, context, &path)
    } else {
        word(s)
    }
}

/// Registration, description, the walk, splits, locks and unmapping.
#[expect(
    clippy::too_many_lines,
    reason = "one linear script reads best as one function"
)]
fn records(context: &Context) -> Transcript {
    let mut t = Transcript::new();
    let mut g = Client::connect(&context.socket);

    let s = g.call(Call::RegisterArea, &[8, 0]);
    t.status("register_area: bad address", s);
    let heap = register(&mut g, &info(b"heap", 0x10_0000, 0x4000, RW), 0);
    t.created("register_area", "area", heap);
    area_info(&mut t, &mut g, "get_area_info", heap);
    let s = g.call(Call::GetAreaInfo, &[heap, 8]);
    t.status("get_area_info: bad address", s);
    area_info(&mut t, &mut g, "get_area_info: unknown id", 999_999);
    area_info(&mut t, &mut g, "get_area_info: -1", -1);
    // Not named: a server that takes it must not shift the names after.
    let wrapping = register(&mut g, &info(b"wrap", usize::MAX - 1, 4, RW), 0);
    t.note(
        "register_area: end past the address space",
        if wrapping >= 0 {
            "an area".to_owned()
        } else {
            word(wrapping)
        },
    );
    if wrapping >= 0 {
        g.call(Call::UnregisterArea, &[wrapping]);
    }

    for (label, at) in [
        ("area_for: start", 0x10_0000),
        ("area_for: last byte", 0x10_3fff),
        ("area_for: end", 0x10_4000),
        ("area_for: nothing there", 0x7000),
    ] {
        let s = g.call(Call::AreaFor, &[at]);
        t.found(label, "area", s);
    }

    let s = g.call(Call::ResizeArea, &[heap, 0x8000]);
    t.status("resize_area", s);
    let s = g.call(Call::SetAreaProtection, &[heap, 1]);
    t.status("set_area_protection", s);
    area_info(&mut t, &mut g, "get_area_info: resized, protected", heap);
    let s = g.call(Call::ResizeArea, &[heap, -1]);
    t.status("resize_area: end past the address space", s);
    g.call(Call::ResizeArea, &[heap, 0x8000]);
    let s = g.call(Call::ResizeArea, &[999_999, 1]);
    t.status("resize_area: unknown id", s);
    let s = g.call(Call::SetAreaProtection, &[999_999, 1]);
    t.status("set_area_protection: unknown id", s);
    let s = g.call(Call::SetMemoryLock, &[0x10_0000, 1, 3]);
    t.status("set_memory_lock: unknown lock", s);
    let s = g.call(Call::SetMemoryLock, &[0x10_1000, 1, i64::from(B_FULL_LOCK)]);
    t.status("set_memory_lock: inside", s);
    let s = g.call(
        Call::SetMemoryLock,
        &[0x20_0000, 0x1000, i64::from(B_LAZY_LOCK)],
    );
    t.status("set_memory_lock: nothing there", s);
    area_info(&mut t, &mut g, "get_area_info: locked", heap);

    // The walk, by address, whatever the order of registration.
    let high = register(&mut g, &info(b"high", 0x9000_0000, 0x1000, RW), 0);
    t.created("register_area: high", "area", high);
    let low = register(
        &mut g,
        &info(b"low", 0x1000_0000, 0x1000, RW),
        REGION_PRIVATE_MAP,
    );
    t.created("register_area: low, private", "area", low);
    walk(&mut t, &mut g, "get_next_area_info: team 0", 0);
    walk(&mut t, &mut g, "get_next_area_info: self", pid());
    walk(
        &mut t,
        &mut g,
        "get_next_area_info: unknown team",
        0x7fff_fff0,
    );
    let mut out: haiku_area_info = zeroed();
    let s = g.call(Call::GetNextAreaInfo, &[0, 8, address_mut(&mut out), 0]);
    t.status("get_next_area_info: bad cookie", s);
    let mut cookie = 0u64;
    let s = g.call(Call::GetNextAreaInfo, &[0, address_mut(&mut cookie), 8, 0]);
    t.status("get_next_area_info: bad info", s);
    let mut cookie = 0u64;
    let s = g.call(
        Call::GetNextAreaInfo,
        &[0, address_mut(&mut cookie), address_mut(&mut out), 0],
    );
    let shown = describe(&t, &out);
    t.note(
        "get_next_area_info: no extended",
        format!("{} {shown}", word(s)),
    );

    // Another connection of the team sees and changes the same records.
    let (found, unregistered) = harness::elsewhere(&context.socket, move |other| {
        (
            other.call(Call::AreaFor, &[0x9000_0000]),
            other.call(Call::UnregisterArea, &[high]),
        )
    });
    t.found("area_for: from another thread", "area", found);
    t.status("unregister_area: from another thread", unregistered);

    let s = g.call(Call::UnregisterArea, &[high]);
    t.status("unregister_area: twice", s);
    area_info(&mut t, &mut g, "get_area_info: unregistered", high);
    let s = g.call(Call::UnregisterArea, &[999_999]);
    t.status("unregister_area: unknown id", s);

    // Protection over the whole area, then over part of one.
    let whole = register(&mut g, &info(b"whole", 0x30_0000, 0x2000, RW), 0);
    t.created("register_area: whole", "area", whole);
    let s = g.call(Call::SetMemoryProtection, &[0x30_0000, 0x2000, 1]);
    t.status("set_memory_protection: whole area", s);
    area_info(&mut t, &mut g, "get_area_info: whole protected", whole);
    let s = g.call(Call::SetMemoryProtection, &[0x2f_0000, 0x10_0000, 5]);
    t.status("set_memory_protection: around the area", s);
    area_info(&mut t, &mut g, "get_area_info: protected around", whole);
    let s = g.call(Call::UnregisterArea, &[whole]);
    t.status("unregister_area: whole", s);

    for (create, label, walk_label, at) in [
        (
            "register_area: split middle",
            "set_memory_protection: middle",
            "get_next_area_info: after the middle",
            0x40_1000,
        ),
        (
            "register_area: split head",
            "set_memory_protection: head",
            "get_next_area_info: after the head",
            0x40_0000,
        ),
        (
            "register_area: split tail",
            "set_memory_protection: tail",
            "get_next_area_info: after the tail",
            0x40_2000,
        ),
    ] {
        let split = register(&mut g, &info(b"split", 0x40_0000, 0x3000, RW), 0);
        t.created(create, "area", split);
        let s = g.call(Call::SetMemoryProtection, &[at, 0x1000, 1]);
        t.status(label, s);
        walk(&mut t, &mut g, walk_label, 0);
        g.call(Call::UnmapMemory, &[0x40_0000, 0x3000]);
    }

    // Unmapping a piece, then the rest.
    let unmap = register(&mut g, &info(b"unmap", 0x50_0000, 0x4000, RW), 0);
    t.created("register_area: unmap", "area", unmap);
    let s = g.call(Call::UnmapMemory, &[0x50_1000, 0x1000]);
    t.status("unmap_memory: middle", s);
    walk(&mut t, &mut g, "get_next_area_info: after unmapping", 0);
    let s = g.call(Call::AreaFor, &[0x50_1000]);
    t.found("area_for: unmapped", "area", s);
    let s = g.call(Call::AreaFor, &[0x50_2000]);
    t.status("area_for: the piece after", i64::from(s != unmap && s >= 0));
    let s = g.call(Call::UnmapMemory, &[0x50_3000, 0x1000]);
    t.status("unmap_memory: tail", s);
    let s = g.call(Call::UnmapMemory, &[0x60_0000, 0x1000]);
    t.status("unmap_memory: nothing there", s);
    walk(
        &mut t,
        &mut g,
        "get_next_area_info: after unmapping the tail",
        0,
    );
    let s = g.call(Call::UnmapMemory, &[0, -1]);
    t.status("unmap_memory: everything", s);
    walk(&mut t, &mut g, "get_next_area_info: after everything", 0);
    area_info(&mut t, &mut g, "get_area_info: heap unmapped", heap);
    t
}

/// Shared files: created, found, mapped by path, shared by descriptor, and
/// removed with their last area; `transfer_area`'s checks.
#[expect(
    clippy::too_many_lines,
    reason = "one linear script reads best as one function"
)]
fn shared_files(context: &Context) -> Transcript {
    let mut t = Transcript::new();
    let mut g = Client::connect(&context.socket);

    let shared = register(&mut g, &info(b"shared", 0x2000_0000, 0x2000, SHAREABLE), 0);
    t.created("register_area: shared", "area", shared);
    let s = shared_path(&mut t, context, &mut g, shared);
    t.note("get_shared_area_path: not shared yet", s);
    let s = share_new(&mut t, context, &mut g, shared);
    t.note("share_area: new file", s);
    shm_files(&mut t, context, "shm: after sharing");
    let file = context.shm.join(shared.to_string());
    let size = std::fs::metadata(&file).map_or(0, |m| m.len());
    t.note("shm: the file's size", format!("{size:#x}"));

    let (s, path, small, bad) = harness::elsewhere(&context.socket, move |other| {
        let mut path = [0u8; 512];
        let s = other.call(
            Call::GetSharedAreaPath,
            &[shared, address_mut(&mut path), 512],
        );
        let mut small = [0u8; 8];
        let small = other.call(
            Call::GetSharedAreaPath,
            &[shared, address_mut(&mut small), 8],
        );
        let bad = other.call(Call::GetSharedAreaPath, &[shared, 8, 512]);
        (s, path, small, bad)
    });
    let shown = shown_path(&mut t, context, &path);
    t.note(
        "get_shared_area_path: from another thread",
        format!("{} {shown}", word(s)),
    );
    t.status("get_shared_area_path: small buffer", small);
    t.status("get_shared_area_path: bad address", bad);
    let s = share_new(&mut t, context, &mut g, shared);
    t.note("share_area: again", s);
    let s = shared_path(&mut t, context, &mut g, 999_999);
    t.note("get_shared_area_path: unknown id", s);
    let s = share_new(&mut t, context, &mut g, 999_999);
    t.note("share_area: unknown id", s);

    // A buffer one byte too short for the path, or one the server cannot
    // write: refused, and no file left behind.
    let second = register(&mut g, &info(b"second", 0x2100_0000, 0x1000, SHAREABLE), 0);
    t.created("register_area: second", "area", second);
    let full = context.shm.join(second.to_string());
    let path_length = full.as_os_str().len();
    let mut buffer = vec![0u8; path_length];
    let s = g.call(
        Call::ShareArea,
        &[
            second,
            -1,
            0,
            address_mut(&mut buffer[..]),
            i64::try_from(path_length - 1).unwrap(),
        ],
    );
    t.status("share_area: buffer one byte short", s);
    let s = g.call(Call::ShareArea, &[second, -1, 0, 8, 512]);
    t.status("share_area: bad address", s);
    shm_files(&mut t, context, "shm: after the failed shares");
    let s = g.call(
        Call::ShareArea,
        &[
            second,
            -1,
            0,
            address_mut(&mut buffer[..]),
            i64::try_from(path_length).unwrap(),
        ],
    );
    let shown = shown_path(&mut t, context, &buffer);
    t.note(
        "share_area: buffer the path's length",
        format!("{} {shown}", word(s)),
    );

    // Both mappings of the file see each other's writes.
    let written = File::options()
        .write(true)
        .open(&file)
        .and_then(|mut f| f.write_all(b"through the file"));
    let read = std::fs::read(&file).unwrap_or_default();
    t.note(
        "shm: written and read back",
        format!(
            "{} {}",
            written.is_ok(),
            read.starts_with(b"through the file")
        ),
    );

    // An area mapped from the guest's own file: shared by descriptor.
    let own_path = context.scratch.join("mapped");
    std::fs::write(&own_path, [7u8; 4096]).unwrap();
    let own = File::options()
        .read(true)
        .write(true)
        .open(&own_path)
        .unwrap();
    let fd = i64::from(own.as_raw_fd());
    let mapped = register(&mut g, &info(b"file", 0x6000_0000, 0x1000, RW), 0);
    t.created("register_area: file", "area", mapped);
    let mut path = [0xffu8; 16];
    let s = g.call(
        Call::ShareArea,
        &[mapped, fd, 0, address_mut(&mut path), 16],
    );
    t.note(
        "share_area: descriptor",
        format!("{} buffer {:#x} {:#x}", word(s), path[0], path[1]),
    );
    let s = shared_path(&mut t, context, &mut g, mapped);
    t.note("get_shared_area_path: descriptor", s);
    let other_file = register(&mut g, &info(b"file", 0x7000_0000, 0x1000, RW), 0);
    t.created("register_area: another file", "area", other_file);
    let s = g.call(
        Call::ShareArea,
        &[other_file, 99_999, 0, address_mut(&mut path), 16],
    );
    t.status("share_area: unknown descriptor", s);
    let read_only_path = context.scratch.join("read-only");
    std::fs::write(&read_only_path, [1u8; 4096]).unwrap();
    std::fs::set_permissions(&read_only_path, std::fs::Permissions::from_mode(0o400)).unwrap();
    let read_only = File::open(&read_only_path).unwrap();
    let read_fd = i64::from(read_only.as_raw_fd());
    let s = g.call(
        Call::ShareArea,
        &[other_file, read_fd, 0, address_mut(&mut path), 16],
    );
    t.status("share_area: read-only file, writable area", s);
    let readable = register(
        &mut g,
        &info(b"ro", 0x7100_0000, 0x1000, B_READ_AREA.cast_unsigned()),
        0,
    );
    t.created("register_area: read-only", "area", readable);
    let s = g.call(
        Call::ShareArea,
        &[readable, read_fd, 0, address_mut(&mut path), 16],
    );
    t.status("share_area: read-only file, read-only area", s);
    let s = g.call(
        Call::ShareArea,
        &[readable, read_fd, 0, address_mut(&mut path), 0],
    );
    t.status("share_area: descriptor, no buffer", s);
    // Only regular files: a pipe and a socket.
    let mut fds = [0i32; 2];
    // SAFETY: `fds` has room for the two descriptors.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    let pipe_area = register(
        &mut g,
        &info(b"pipe", 0x7200_0000, 0x1000, B_READ_AREA.cast_unsigned()),
        0,
    );
    t.created("register_area: pipe", "area", pipe_area);
    let s = g.call(
        Call::ShareArea,
        &[pipe_area, i64::from(fds[0]), 0, address_mut(&mut path), 16],
    );
    t.status("share_area: a pipe", s);
    // SAFETY: closing the two descriptors `pipe` made, once.
    unsafe {
        libc::close(fds[0]);
        libc::close(fds[1]);
    }
    let (socket_end, _other_end) = std::os::unix::net::UnixStream::pair().unwrap();
    let socket_area = register(
        &mut g,
        &info(b"socket", 0x7300_0000, 0x1000, B_READ_AREA.cast_unsigned()),
        0,
    );
    t.created("register_area: socket", "area", socket_area);
    let s = g.call(
        Call::ShareArea,
        &[
            socket_area,
            i64::from(socket_end.as_raw_fd()),
            0,
            address_mut(&mut path),
            16,
        ],
    );
    t.status("share_area: a socket", s);

    // A clone shares its area with a descriptor of the source's file, as the
    // guest library does: same file, kept until its last area goes.
    let clone = register(&mut g, &info(b"clone", 0x2200_0000, 0x2000, SHAREABLE), 0);
    t.created("register_area: clone", "area", clone);
    let source = File::options().read(true).write(true).open(&file);
    let source_fd = source.as_ref().map_or(-1, |f| i64::from(f.as_raw_fd()));
    let s = g.call(
        Call::ShareArea,
        &[clone, source_fd, 0, address_mut(&mut path), 16],
    );
    t.status("share_area: the clone", s);
    drop(source);
    let s = shared_path(&mut t, context, &mut g, clone);
    t.note("get_shared_area_path: the clone", s);
    let s = g.call(Call::UnregisterArea, &[shared]);
    t.status("unregister_area: the source", s);
    shm_files(&mut t, context, "shm: the clone holds the file");
    let s = g.call(Call::UnregisterArea, &[clone]);
    t.status("unregister_area: the clone", s);
    shm_files(&mut t, context, "shm: after the clone");

    // transfer_area's checks. A call that passes them is a request to the
    // target thread, which the C++ server signals: this process cannot
    // answer it, so every call here names an unknown thread or fails
    // before (the bad address too: the C++ server does not refuse it).
    let plain = register(&mut g, &info(b"p", 0x3000_0000, 0x1000, RW), 0);
    t.created("register_area: plain", "area", plain);
    let target = 0u64;
    let at = address(&target);
    for (label, area, base, address, thread) in [
        ("transfer_area: unshared", plain, plain, at, tid()),
        ("transfer_area: unknown base", second, 999_999, at, tid()),
        ("transfer_area: unknown area", 999_999, plain, at, tid()),
        ("transfer_area: bad address", second, plain, 8, 0x7fff_fff0),
        (
            "transfer_area: unknown thread",
            second,
            plain,
            at,
            0x7fff_fff0,
        ),
    ] {
        let s = g.call(Call::TransferArea, &[area, address, 0, base, thread]);
        t.status(label, s);
    }

    let s = g.call(Call::UnregisterArea, &[second]);
    t.status("unregister_area: second", s);
    shm_files(&mut t, context, "shm: at the end");
    drop(own);
    t
}

/// A team's areas and files go with its last connection; a forked child
/// gets copies.
fn leaving_and_forking(context: &Context) -> Transcript {
    let mut t = Transcript::new();
    let mut g = Client::connect(&context.socket);
    let gone = register(&mut g, &info(b"gone", 0x2000_0000, 0x1000, SHAREABLE), 0);
    t.created("register_area: gone", "area", gone);
    let s = share_new(&mut t, context, &mut g, gone);
    t.note("share_area: gone", s);
    drop(g);

    // The servers notice the closed connection in their own time.
    let mut next = Client::connect(&context.socket);
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut out: haiku_area_info = zeroed();
    let mut s = 0;
    while Instant::now() < deadline {
        s = next.call(Call::GetAreaInfo, &[gone, address_mut(&mut out)]);
        if s != 0 && std::fs::read_dir(&context.shm).is_ok_and(|mut d| d.next().is_none()) {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    t.status("get_area_info: the team left", s);
    shm_files(&mut t, context, "shm: the team left");
    walk(&mut t, &mut next, "get_next_area_info: the team left", 0);

    // fork: copies of the parent's areas for the child.
    let mut g = next;
    let private = register(
        &mut g,
        &info(b"private", 0x2000_0000, 0x2000, SHAREABLE),
        REGION_PRIVATE_MAP,
    );
    t.created("register_area: private", "area", private);
    let s = share_new(&mut t, context, &mut g, private);
    t.note("share_area: private", s);
    let written = File::options()
        .write(true)
        .open(context.shm.join(private.to_string()))
        .and_then(|mut f| f.write_all(b"parent data"));
    t.note("shm: parent data written", written.is_ok().to_string());
    let public = register(&mut g, &info(b"public", 0x3000_0000, 0x1000, SHAREABLE), 0);
    t.created("register_area: public", "area", public);
    let s = share_new(&mut t, context, &mut g, public);
    t.note("share_area: public", s);
    let plain = register(&mut g, &info(b"plain", 0x5000_0000, 0x1000, RW), 0);
    t.created("register_area: plain", "area", plain);

    let mut child = Command::new("cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let child_pid = i64::from(child.id());
    t.name_as("team", child_pid, "child");
    let s = g.call(Call::Fork, &[child_pid]);
    t.status("fork", s);
    walk(&mut t, &mut g, "get_next_area_info: the child", child_pid);
    let copy = g.call(Call::AreaFor, &[0x2000_0000]);
    t.found("area_for: the parent's own", "area", copy);
    let mut cookie = 0u64;
    let mut copies = Vec::new();
    loop {
        let mut out: haiku_area_info = zeroed();
        let s = g.call(
            Call::GetNextAreaInfo,
            &[
                child_pid,
                address_mut(&mut cookie),
                address_mut(&mut out),
                0,
            ],
        );
        if s != 0 {
            break;
        }
        copies.push(i64::from(out.area));
    }
    for (label, data_label, &copy) in [
        (
            "get_shared_area_path: private copy",
            "shm: private copy's data",
        ),
        (
            "get_shared_area_path: public copy",
            "shm: public copy's data",
        ),
        ("get_shared_area_path: plain copy", "shm: plain copy's data"),
    ]
    .iter()
    .zip(&copies)
    .map(|((a, b), c)| (*a, *b, c))
    {
        let mut path = [0u8; 512];
        let s = g.call(
            Call::GetSharedAreaPath,
            &[copy, address_mut(&mut path), 512],
        );
        let shown = if s == 0 {
            shown_path(&mut t, context, &path)
        } else {
            word(s)
        };
        t.note(label, shown);
        let data = if s == 0 {
            let end = path.iter().position(|&b| b == 0).unwrap_or(0);
            let data = std::fs::read(std::ffi::OsStr::from_bytes(&path[..end])).unwrap_or_default();
            format!(
                "{:#x} bytes, parent data {}",
                data.len(),
                data.starts_with(b"parent data")
            )
        } else {
            "none".to_owned()
        };
        t.note(data_label, data);
    }
    let s = g.call(Call::UnregisterArea, &[private]);
    t.status("unregister_area: the parent's private", s);
    shm_files(&mut t, context, "shm: after the parent's private");
    drop(child.stdin.take());
    let _ = child.wait();
    t
}

#[test]
fn the_area_records_transcript_matches_its_golden() {
    harness::check("area_records", records, RECORDS_NOTES);
}

#[test]
fn the_area_files_transcript_matches_its_golden() {
    harness::check("area_files", shared_files, SHARED_NOTES);
}

#[test]
fn the_areas_leaving_and_forking_transcript_matches_its_golden() {
    harness::check(
        "areas_leaving_and_forking",
        leaving_and_forking,
        LEAVING_NOTES,
    );
}
