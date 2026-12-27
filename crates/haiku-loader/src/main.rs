//! `haiku_loader` in Rust (docs/rust/LOADER.md): starts a guest program in
//! this process. It maps the commpage with the hostcall and servercall
//! tables, connects to the server, opens runtime_loader, registers the
//! team, and enters runtime_loader with the program's arguments.
//!
//! `#![no_main]` with a C `main`: the standard library's start-up would
//! ignore `SIGPIPE` for every guest and install fault handlers and an
//! alternate stack (LOADER.md §1). Every `unsafe` block is in [`sys`].

#![no_main]
#![deny(unsafe_code)]

mod debugger;
mod dirs;
mod hostcalls;
mod locks;
mod process;
mod profiler;
mod requests;
mod servercalls;
#[allow(unsafe_code, reason = "the one module with unsafe code (LOADER.md §4)")]
mod sys;
mod threads;

use std::{
    ffi::{c_char, c_int},
    io::Write,
    sync::OnceLock,
};

use haiku_abi::{
    B_FULL_LOCK, B_READ_AREA, B_WRITE_AREA, COMMPAGE_ENTRY_MAGIC, COMMPAGE_ENTRY_REAL_TIME_DATA,
    COMMPAGE_ENTRY_VERSION, COMMPAGE_SIZE, COMMPAGE_TABLE_ENTRIES, COMMPAGE_VERSION,
    EXTENDED_COMMPAGE_HOSTCALLS_OFFSET, EXTENDED_COMMPAGE_SIZE, haiku_extended_image_info,
    haiku_image_info, haiku_team_info, hostcalls as HostcallTable,
};
use hyclone_loader_core::{
    abi::{B_LIBRARY_IMAGE, B_SYSTEM_IMAGE, ProgramArgs},
    args, elf, options, procfs,
    vchroot::Vchroot,
};
use hyclone_proto::ServercallId;

use crate::{
    servercalls::{ptr, size},
    sys::{dl, guest, mem, proc},
};

/// `COMMPAGE_SIGNATURE` ('COMM').
const COMMPAGE_SIGNATURE: u64 = 0x434F_4D4D;

static RUNTIME: OnceLock<dl::Runtime> = OnceLock::new();

/// The opened runtime_loader (set before any guest code runs).
pub fn runtime() -> Option<&'static dl::Runtime> {
    RUNTIME.get()
}

fn usize_of(v: i32) -> usize {
    usize::try_from(v).unwrap_or(0)
}

/// Registers an image with the server.
fn register_image(
    name: &[u8],
    kind: i32,
    text: usize,
    text_size: usize,
    data: usize,
    data_size: usize,
) -> i64 {
    let mut basic = haiku_image_info {
        id: 0,
        type_: kind.cast_unsigned(),
        sequence: 0,
        init_order: 0,
        init_routine: None,
        term_routine: None,
        device: 0,
        node: 0,
        name: [0; 1024],
        text: std::ptr::with_exposed_provenance_mut(text),
        data: std::ptr::with_exposed_provenance_mut(data),
        text_size: i32::try_from(text_size).unwrap_or(i32::MAX),
        data_size: i32::try_from(data_size).unwrap_or(i32::MAX),
        api_version: 0,
        abi: 0,
    };
    hostcalls::set_name(&mut basic.name, name);
    let info = haiku_extended_image_info {
        basic_info: basic,
        text_delta: 0,
        symbol_table: std::ptr::null_mut(),
        symbol_hash: std::ptr::null_mut(),
        string_table: std::ptr::null_mut(),
    };
    servercalls::call(
        ServercallId::RegisterImage,
        &[
            ptr(&raw const info),
            size(size_of::<haiku_extended_image_info>()),
        ],
    )
}

// The hostcall and servercall tables fit the extended page.
const _: () = assert!(
    size_of::<HostcallTable>() + 8 * hyclone_proto::ServercallId::COUNT
        <= EXTENDED_COMMPAGE_SIZE as usize
);

/// The commpage and the extended page after it (`loader_commpage.cpp`).
fn make_commpage() -> Option<mem::Mapping> {
    let total = usize_of(COMMPAGE_SIZE).checked_add(usize_of(EXTENDED_COMMPAGE_SIZE))?;
    let page = mem::Mapping::anonymous(total, libc::PROT_READ | libc::PROT_WRITE, false)?;
    let entry = |i: i32| usize_of(i).saturating_mul(8);
    let real_time_data = usize_of(COMMPAGE_TABLE_ENTRIES).saturating_mul(8);
    let hostcalls_at = usize_of(EXTENDED_COMMPAGE_HOSTCALLS_OFFSET);
    let servercalls_at = hostcalls_at.saturating_add(size_of::<HostcallTable>());
    // The real-time data's conversion factor and offset stay 0 (stubbed),
    // as the fresh mapping has them.
    let ok = page.put(entry(COMMPAGE_ENTRY_MAGIC), COMMPAGE_SIGNATURE)
        && page.put(
            entry(COMMPAGE_ENTRY_VERSION),
            u64::from(COMMPAGE_VERSION.cast_unsigned()),
        )
        && page.put(
            entry(COMMPAGE_ENTRY_REAL_TIME_DATA),
            u64::try_from(real_time_data).unwrap_or(0),
        )
        && page.put(hostcalls_at, hostcalls::table())
        && page.put(servercalls_at, servercalls::table())
        && page.protect(0, usize_of(COMMPAGE_SIZE), libc::PROT_READ);
    ok.then_some(page)
}

fn os(bytes: &[u8]) -> &std::ffi::OsStr {
    std::os::unix::ffi::OsStrExt::from_bytes(bytes)
}

fn bytes_of(p: std::path::PathBuf) -> Vec<u8> {
    p.into_os_string().into_encoded_bytes()
}

/// Opens runtime_loader next to this binary and registers its image.
fn load_runtime(vchroot: &Vchroot) -> Result<&'static dl::Runtime, String> {
    let exe = std::fs::canonicalize("/proc/self/exe").map_err(|e| e.to_string())?;
    let path = exe.with_file_name("runtime_loader");
    let runtime = dl::Runtime::open(path.as_os_str().as_encoded_bytes())?;
    let real = std::fs::canonicalize(os(&runtime.path))
        .map(bytes_of)
        .unwrap_or_else(|_| runtime.path.clone());
    let file = std::fs::File::open(&path).map_err(|e| e.to_string())?;
    let segments = elf::load_segments(&file).ok_or("runtime_loader is not an ELF image")?;
    let (text, data) = elf::image_layout(&segments).ok_or("runtime_loader's segments")?;
    let (data_offset, data_size) = data.unwrap_or((0, 0));
    let base = runtime.base;
    let status = register_image(
        &vchroot.unexpand(&real),
        B_LIBRARY_IMAGE,
        base,
        usize::try_from(text).unwrap_or(0),
        if data.is_some() {
            base.saturating_add(usize::try_from(data_offset).unwrap_or(0))
        } else {
            0
        },
        usize::try_from(data_size).unwrap_or(0),
    );
    if status < 0 {
        return Err(format!("failed to register runtime_loader image: {status}"));
    }
    Ok(RUNTIME.get_or_init(|| runtime))
}

fn fd_path(pid: i32, fd: &str) -> Vec<u8> {
    format!("/proc/{pid}/fd/{fd}").into_bytes()
}

/// Registers the descriptors the process started with
/// (`loader_register_existing_fds`), except the loader's own.
fn register_existing_fds(vchroot: &Vchroot) {
    let pid = proc::pid();
    let register = |fd: i32, path: &[u8]| {
        let mut buf = vec![0u8; 4096];
        hyclone_loader_core::cbuf::fill(&mut buf, &vchroot.unexpand(path));
        servercalls::call(
            ServercallId::RegisterFd,
            &[
                fd.into(),
                haiku_abi::HAIKU_AT_FDCWD.into(),
                ptr(buf.as_ptr()),
                size(buf.len()),
                0,
            ],
        );
    };
    for fd in 0..=2 {
        register(fd, &fd_path(pid, &fd.to_string()));
    }
    let Ok(entries) = std::fs::read_dir("/proc/self/fd") else {
        return;
    };
    let mut fds: Vec<i32> = entries
        .flatten()
        .filter_map(|e| e.file_name().to_str().and_then(|n| n.parse().ok()))
        .filter(|&fd| fd > 2 && !servercalls::is_protected_fd(fd))
        .collect();
    fds.sort_unstable();
    for fd in fds {
        let link = std::fs::read_link(format!("/proc/self/fd/{fd}")).map(bytes_of);
        let path = match link {
            // The directory stream of the listing itself is gone by now.
            Ok(target) if target.ends_with(b"/fd") => continue,
            Ok(target) if std::fs::metadata(os(&target)).is_ok() => target,
            _ => fd_path(pid, &fd.to_string()),
        };
        register(fd, &path);
    }
}

/// `loader_register_process`.
fn register_process(program: &[Vec<u8>]) {
    let mut team = haiku_team_info {
        team: proc::pid(),
        thread_count: 0,
        image_count: 0,
        area_count: 0,
        debugger_nub_thread: -1,
        debugger_nub_port: -1,
        argc: i32::try_from(program.len()).unwrap_or(i32::MAX),
        args: [0; 64],
        uid: 0,
        gid: 0,
        // The server fills the R1 fields itself.
        real_uid: 0,
        real_gid: 0,
        group_id: 0,
        session_id: 0,
        parent: 0,
        name: [0; 32],
        start_time: 0,
    };
    let joined = args::team_args(program, team.args.len());
    hostcalls::set_name(&mut team.args, &joined);
    let (uid, gid, _, _) = proc::ids();
    team.uid =
        servercalls::status(servercalls::call(ServercallId::UidFor, &[uid.into()])).cast_unsigned();
    team.gid =
        servercalls::status(servercalls::call(ServercallId::GidFor, &[gid.into()])).cast_unsigned();
    servercalls::call(ServercallId::RegisterTeamInfo, &[ptr(&raw const team)]);
}

/// `loader_register_builtin_areas`: the commpage, the main stack,
/// runtime_loader's segments and the argument block.
fn register_builtin_areas(program_name: &[u8], commpage: usize, block: (usize, usize)) {
    let rw = (B_READ_AREA | B_WRITE_AREA).cast_unsigned();
    threads::register_area(
        b"commpage",
        commpage,
        usize_of(COMMPAGE_SIZE),
        rw,
        B_FULL_LOCK.cast_unsigned(),
    );
    if let Some((base, len, _)) = sys::thread::own_stack() {
        let name = [
            args::basename(program_name),
            format!("_{}_stack", proc::pid()).as_bytes(),
        ]
        .concat();
        threads::register_area(
            &name,
            base,
            len,
            rw | haiku_abi::B_STACK_AREA.cast_unsigned(),
            0,
        );
    }
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
    for (i, (start, end, writable)) in procfs::runtime_loader_regions(&maps)
        .into_iter()
        .enumerate()
    {
        let protection = B_READ_AREA.cast_unsigned()
            | if writable {
                B_WRITE_AREA
            } else {
                haiku_abi::B_EXECUTE_AREA
            }
            .cast_unsigned();
        let name = format!(
            "runtime_loader_seg{i}{}",
            if writable { "rw" } else { "ro" }
        );
        threads::register_area(
            name.as_bytes(),
            start,
            end.saturating_sub(start),
            protection,
            0,
        );
    }
    threads::register_area(b"program args", block.0, block.1, rw, 0);
}

/// `loader_register_groups`.
fn register_groups() {
    let Some(groups) = proc::groups() else {
        return;
    };
    let guest: Vec<i32> = groups
        .iter()
        .map(|&g| servercalls::status(servercalls::call(ServercallId::GidFor, &[g.into()])))
        .collect();
    servercalls::call(
        ServercallId::Setgroups,
        &[size(guest.len()), ptr(guest.as_ptr()), 0],
    );
}

fn fail(message: &str) -> c_int {
    let _ = writeln!(std::io::stdout(), "{message}");
    1
}

fn env_bytes(name: &str) -> Option<Vec<u8>> {
    std::env::var_os(name).map(std::ffi::OsString::into_encoded_bytes)
}

/// The program, from the C entry point (`sys::entry`).
pub fn run(argc: c_int, argv: *const *const c_char, envp: *const *const c_char) -> c_int {
    let argv = guest::strings(argv, usize_of(argc), usize::MAX).unwrap_or_default();
    let program = argv
        .first()
        .cloned()
        .unwrap_or_else(|| b"haiku_loader".to_vec());
    if argv.len() <= 1 {
        return fail(&format!(
            "Usage: {} {}",
            String::from_utf8_lossy(&program),
            options::USAGE
        ));
    }
    let options = match options::parse(argv.get(1..).unwrap_or_default()) {
        Ok(o) => o,
        Err(message) => return fail(&message),
    };
    let env = guest::string_list(envp, 1 << 16, usize::MAX);

    let prefix = match options.prefix.clone().or_else(|| env_bytes("HPREFIX")) {
        Some(p) => p,
        None => match env_bytes("HOME").or_else(|| env_bytes("USERPROFILE")) {
            Some(mut home) => {
                home.extend_from_slice(b"/.hprefix");
                home
            }
            None => {
                eprintln!("Failed to determine the HyClone prefix.");
                eprintln!(
                    "Ensure that the HPREFIX environment variable is set, or pass the --prefix flag."
                );
                return 1;
            }
        },
    };
    let Ok(vchroot) = Vchroot::open(&prefix) else {
        return fail("Failed to initialize vchroot");
    };
    hostcalls::set_prefix(vchroot);
    let Some(vchroot) = hostcalls::prefix() else {
        return 1;
    };
    if !guest::copies_work() {
        eprintln!(
            "haiku_loader: process_vm_readv on this process is refused (a seccomp profile?); the loader needs it to read guest memory"
        );
        return 1;
    }
    servercalls::init_protected(i64::from(sys::sock::floor()));
    threads::init();

    let Some(commpage) = make_commpage() else {
        return fail("Failed to map the commpage");
    };
    if !servercalls::init() {
        return fail("Failed to connect to HyClone server");
    }
    register_image(
        b"commpage",
        B_SYSTEM_IMAGE,
        commpage.address(),
        usize_of(COMMPAGE_SIZE),
        commpage.address().saturating_add(usize_of(COMMPAGE_SIZE)),
        usize_of(EXTENDED_COMMPAGE_SIZE),
    );
    let runtime = match load_runtime(vchroot) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("loader_load_runtime: {e}");
            return fail("Failed to load Haiku runtime_loader");
        }
    };
    if !threads::init_kill() {
        return fail("Failed to initialize kill_thread");
    }
    if !profiler::init() {
        return fail("Failed to initialize the profiler");
    }
    if !requests::init() {
        return fail("Failed to initialize requests");
    }
    // Host programs can be exec'd too.
    runtime.hook_test_executable(process::test_executable);

    // The program's arguments and environment.
    let path = args::guest_path(
        env_bytes("PATH").as_deref(),
        env_bytes("HPATH").as_deref(),
        options.expand_path,
        |p| vchroot.unexpand(p),
    );
    let guest_env = args::guest_env(&env, &path);
    let Some(block_size) = args::block_size(&options.program, &guest_env) else {
        return fail("Arguments too large");
    };
    let Some(block) =
        mem::Mapping::anonymous(block_size, libc::PROT_READ | libc::PROT_WRITE, false)
    else {
        return fail("Failed to map the arguments");
    };
    let Some(built) = args::build(block.address(), &options.program, &guest_env) else {
        return fail("Arguments too large");
    };
    block.fill(0, &built.bytes);
    let first = options.program.first().cloned().unwrap_or_default();
    let mut program_args = ProgramArgs {
        program_name: [0; 32],
        program_path: [0; 1024],
        error_port: i32::try_from(options.error_port).unwrap_or(-1),
        error_token: u32::try_from(options.error_token & 0xffff_ffff).unwrap_or(0),
        arg_count: i32::try_from(built.arg_count).unwrap_or(0),
        env_count: i32::try_from(built.env_count).unwrap_or(0),
        args: block.ptr().cast(),
        env: block.ptr().wrapping_byte_add(built.env_offset).cast(),
        umask: (options.umask & 0xffff_ffff).try_into().unwrap_or(u32::MAX),
        disable_user_addons: false,
    };
    hostcalls::set_name(&mut program_args.program_name, args::basename(&first));
    hostcalls::set_name(&mut program_args.program_path, &first);

    threads::init_tls(0, std::ptr::null_mut());
    if let Some(root) = &options.root {
        servercalls::call(
            ServercallId::ChangeRoot,
            &[ptr(root.as_ptr()), size(root.len()), 0],
        );
    }
    let cwd = options.cwd.clone().unwrap_or_else(|| {
        let host = std::env::current_dir()
            .map(bytes_of)
            .unwrap_or_else(|_| b"/".to_vec());
        vchroot.unexpand(&host)
    });
    servercalls::call(
        ServercallId::Setcwd,
        &[
            haiku_abi::HAIKU_AT_FDCWD.into(),
            ptr(cwd.as_ptr()),
            size(cwd.len()),
            0,
        ],
    );
    debugger::restore(&options.debugger);
    register_existing_fds(vchroot);
    register_process(&options.program);
    threads::register_thread(b"", None, false);
    register_builtin_areas(&first, commpage.address(), (block.address(), block_size));
    register_groups();

    let status = runtime.run((&raw mut program_args).cast(), commpage.ptr());
    let _ = writeln!(std::io::stdout(), "Runtime loader returned: {status}");
    let _ = std::io::stdout().flush();
    proc::exit(status)
}
