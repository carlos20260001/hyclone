//! `fork`, `exec` and `spawn` (`loader_fork.cpp`, `loader_exec.cpp`,
//! `loader_spawn.cpp`), and the `test_executable` hook.

use std::{
    ffi::{c_char, c_int},
    os::unix::fs::OpenOptionsExt,
    sync::OnceLock,
};

use haiku_abi::haiku_area_info;
use hyclone_loader_core::{abi::REGION_PRIVATE_MAP, elf, exec};
use hyclone_proto::ServercallId;

use crate::{
    debugger, dirs, hostcalls, locks, requests,
    servercalls::{self, ptr, ptr_mut, size},
    sys::{dl, guest, mem, proc, signals, tls},
    threads,
};

/// The longest argument or environment string taken from the guest.
const MAX_ARG: usize = 128 * 1024;
/// The most arguments plus environment entries taken.
const MAX_ARGS: usize = 1 << 16;

/// The loader's own path, for `exec` and `spawn` of guest programs.
pub fn loader_path() -> Vec<u8> {
    static PATH: OnceLock<Vec<u8>> = OnceLock::new();
    PATH.get_or_init(|| {
        std::fs::canonicalize("/proc/self/exe").map_or_else(
            |_| b"/proc/self/exe".to_vec(),
            |p| p.into_os_string().into_encoded_bytes(),
        )
    })
    .clone()
}

/// A guest path expanded by the server (`vchroot_expandat`, links followed).
fn expand(path: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; 4096];
    servercalls::call(
        ServercallId::VchrootExpandat,
        &[
            haiku_abi::HAIKU_AT_FDCWD.into(),
            ptr(path.as_ptr()),
            size(path.len()),
            1,
            ptr_mut(out.as_mut_ptr()),
            size(out.len()),
        ],
    );
    let len = out.iter().position(|&b| b == 0).unwrap_or(out.len());
    out.truncate(len);
    out
}

fn server_path(call: ServercallId, extra: &[i64]) -> Vec<u8> {
    let mut out = vec![0u8; 4096];
    let mut args = vec![ptr_mut(out.as_mut_ptr()), size(out.len())];
    args.extend_from_slice(extra);
    servercalls::call(call, &args);
    let len = out.iter().position(|&b| b == 0).unwrap_or(out.len());
    out.truncate(len);
    out
}

fn handoff_parts() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let prefix = hostcalls::prefix()
        .map(|v| v.prefix().to_vec())
        .unwrap_or_default();
    let cwd = server_path(ServercallId::Getcwd, &[0]);
    let root = server_path(ServercallId::GetRoot, &[]);
    (prefix, cwd, root)
}

/// The flat arguments of `exec`/`spawn`: `argc` strings, a null, then
/// `envc` strings.
fn flat(flat: *const *const c_char, argc: c_int, envc: c_int) -> Option<exec::Flat> {
    let argc = usize::try_from(argc).ok()?;
    let envc = usize::try_from(envc).ok()?;
    if argc.saturating_add(envc) > MAX_ARGS {
        return None;
    }
    Some(exec::Flat {
        args: guest::strings(flat, argc, MAX_ARG)?,
        env: guest::strings(flat.wrapping_add(argc.saturating_add(1)), envc, MAX_ARG)?,
    })
}

fn os(bytes: &[u8]) -> &std::ffi::OsStr {
    std::os::unix::ffi::OsStrExt::from_bytes(bytes)
}

fn is_guest(host_path: &[u8]) -> bool {
    std::fs::File::open(os(host_path)).is_ok_and(|file| elf::is_guest_executable(&file))
}

/// Hostcall `exec`: replaces the process with `path`. A guest program is
/// started by the loader itself, with the state the new image needs; a
/// host program gets host paths. Returns only on failure, with `-errno`.
pub extern "C" fn exec(
    path: *const c_char,
    flat_args: *const *const c_char,
    _flat_size: usize,
    argc: c_int,
    envc: c_int,
    umask: c_int,
) -> c_int {
    let _b = signals::Blocked::new();
    let Some(path) = guest::cstr(path, hostcalls::MAX_PATH) else {
        return -libc::EFAULT;
    };
    let Some(flat) = flat(flat_args, argc, envc) else {
        return -libc::EFAULT;
    };
    let host_path = expand(&path);
    let mask = signals::guest_mask();
    let errno = if is_guest(&host_path) {
        servercalls::call(ServercallId::Exec, &[1]);
        let (prefix, cwd, root) = handoff_parts();
        let loader = loader_path();
        let argv = exec::exec_argv(
            &loader,
            i64::from(umask),
            &debugger::serialize(),
            &exec::Handoff {
                prefix: &prefix,
                cwd: &cwd,
                root: &root,
            },
            &flat.args,
        );
        // The new image starts with the guest's mask, not the loader's.
        signals::set_mask(&mask);
        proc::execve(&loader, &argv, &flat.env)
    } else {
        let mut argv = flat.args.clone();
        if let Some(first) = argv.first_mut().filter(|a| a.first() == Some(&b'/')) {
            *first = expand(first);
        }
        let hpath = std::env::var_os("HPATH").map(std::ffi::OsString::into_encoded_bytes);
        let env = exec::host_env(&flat.env, hpath.as_deref(), expand);
        signals::set_mask(&mask);
        proc::execve(&host_path, &argv, &env)
    };
    // Still here: blocked again, as the section expects.
    signals::reblock();
    servercalls::call(ServercallId::Exec, &[0]);
    -errno
}

/// Hostcall `spawn` (`load_image`): a new loader process for the guest
/// program; its pid, or `-errno`.
pub extern "C" fn spawn(
    _path: *const c_char,
    flat_args: *const *const c_char,
    _flat_size: usize,
    argc: c_int,
    envc: c_int,
    priority: c_int,
    _flags: c_int,
    error_port: c_int,
    error_token: c_int,
) -> c_int {
    let _b = signals::Blocked::new();
    let Some(flat) = flat(flat_args, argc, envc) else {
        return -libc::EFAULT;
    };
    let (prefix, cwd, root) = handoff_parts();
    let loader = loader_path();
    let argv = exec::spawn_argv(
        &loader,
        error_port.into(),
        error_token.into(),
        &exec::Handoff {
            prefix: &prefix,
            cwd: &cwd,
            root: &root,
        },
        &flat.args,
    );
    match proc::spawn(&loader, &argv, &flat.env, &signals::guest_mask(), priority) {
        Ok(pid) => {
            // The server keeps this team's ids, groups, root and working
            // directory for the child, so it has them even if this team
            // ends before the child connects (team.cpp:load_image_internal).
            // This runs before the guest's code does again. Should it fail,
            // the child still finds this team as its parent while it lives.
            servercalls::call(ServercallId::NameSpawnedChild, &[pid.into()]);
            debugger::team_created(pid);
            pid
        }
        Err(errno) => -errno,
    }
}

/// In the child: shared areas mapped again from their files, since `fork`
/// gave the child private copies (`loader_fork.cpp`).
fn remap_shared_areas() {
    let mut shm = servercalls::runtime_dir();
    shm.extend_from_slice(b"/shm/");
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
    let mut cookie: isize = 0;
    loop {
        let mut info = haiku_area_info {
            area: -1,
            name: [0; 32],
            size: 0,
            lock: 0,
            protection: 0,
            team: 0,
            ram_size: 0,
            copy_count: 0,
            in_count: 0,
            out_count: 0,
            address: std::ptr::null_mut(),
        };
        let mut mapping: u32 = 0;
        let status = servercalls::call(
            ServercallId::GetNextAreaInfo,
            &[
                0,
                ptr_mut(&raw mut cookie),
                ptr_mut(&raw mut info),
                ptr_mut(&raw mut mapping),
            ],
        );
        if status != 0 {
            break;
        }
        let cloneable = info.protection & haiku_abi::B_CLONEABLE_AREA.cast_unsigned() != 0;
        if mapping != REGION_PRIVATE_MAP || !cloneable {
            continue;
        }
        let mut path = shm.clone();
        path.extend_from_slice(info.area.to_string().as_bytes());
        let Ok(file) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(os(&path))
        else {
            continue;
        };
        let mut prot = 0;
        if info.protection & haiku_abi::B_READ_AREA.cast_unsigned() != 0 {
            prot |= libc::PROT_READ;
        }
        if info.protection & haiku_abi::B_WRITE_AREA.cast_unsigned() != 0 {
            prot |= libc::PROT_WRITE;
        }
        if info.protection & haiku_abi::B_EXECUTE_AREA.cast_unsigned() != 0 {
            prot |= libc::PROT_EXEC;
        }
        mem::map_file_over(info.address.addr(), info.size, prot, &file, &maps);
    }
}

/// Takes every subsystem lock this thread does not hold, in id order; a
/// lock created meanwhile starts the round again. Returns those taken.
fn take_subsystem_locks() -> Vec<&'static locks::RawLock> {
    loop {
        let snapshot: Vec<&'static locks::RawLock> = hostcalls::SUBSYSTEMS.lock().clone();
        let mut taken = Vec::with_capacity(snapshot.len());
        for lock in &snapshot {
            if !lock.held_here() {
                lock.lock();
                taken.push(*lock);
            }
        }
        if hostcalls::SUBSYSTEMS.lock().len() == snapshot.len() {
            return taken;
        }
        for lock in taken {
            lock.unlock();
        }
    }
}

/// Hostcall `fork`: every loader lock is taken first (in the documented
/// order) and released in both processes, so the child never inherits one
/// another thread held (docs/rust/LOADER.md §1.3, rule 6).
pub extern "C" fn fork() -> c_int {
    let _b = signals::Blocked::new();
    // monika's subsystem locks (its stand-ins for the kernel's: signals,
    // timers, debug output) first, in id order, then the reserved range
    // lock: the child gets each one's data in a consistent state, as the
    // kernel copies a team's state under its locks (`team.cpp:fork_team`),
    // and its one thread finds them free. Those the forking thread holds
    // stay its own.
    let subsystems = take_subsystem_locks();
    let reserved = !hostcalls::RESERVED_LOCK.held_here();
    if reserved {
        hostcalls::RESERVED_LOCK.lock();
    }
    let pid = {
        let _r = hostcalls::RESERVED.lock();
        let _d = dirs::DIRS.lock();
        let mut mutexes = hostcalls::MUTEXES.lock();
        let mut threads = threads::THREADS.lock();
        let _s = hostcalls::SEMAPHORES.lock();
        let _i = hostcalls::IDMAPS.lock();
        let _g = debugger::STATE.lock();
        let _p = debugger::PROFILES.lock();
        let _seen = debugger::SEEN.lock();
        let subsystems = hostcalls::SUBSYSTEMS.lock();
        let parent = proc::tid();
        let pid = proc::fork();
        if pid == 0 {
            // The other threads are gone: their records and waits with them.
            *threads = None;
            *mutexes = None;
            // This thread has a new id: the locks it holds say so. A guest
            // lock another thread held stays held, as a user mutex held by
            // another thread does in the system's forked child.
            let child = proc::tid();
            hostcalls::RESERVED_LOCK.rebind(parent, child);
            for lock in subsystems.iter() {
                lock.rebind(parent, child);
            }
        }
        pid
    };
    if reserved {
        hostcalls::RESERVED_LOCK.unlock();
    }
    for lock in subsystems {
        lock.unlock();
    }
    if pid < 0 {
        return pid;
    }
    if pid == 0 {
        debugger::reset();
        // libroot's getpid() reads the thread id slot.
        tls::set_thread_id(proc::tid());
        servercalls::child_after_fork();
        requests::after_fork();
        remap_shared_areas();
    } else {
        debugger::team_created(pid);
    }
    pid
}

/// `B_NOT_AN_EXECUTABLE`.
const B_NOT_AN_EXECUTABLE: i32 = haiku_abi::B_NOT_AN_EXECUTABLE;

/// runtime_loader's `test_executable`, hooked so host programs can be
/// exec'd: anything the original takes for a script stays one; whatever
/// else it rejects (host ELF, PE files) the host runs.
pub extern "C" fn test_executable(name: *const c_char, invoker: *mut c_char) -> i32 {
    guest::write(invoker, 0);
    let status = dl::original_test_executable(name, invoker).unwrap_or(haiku_abi::B_OK);
    if status == B_NOT_AN_EXECUTABLE {
        status
    } else {
        haiku_abi::B_OK
    }
}
