//! Guest ABI structures the loader exchanges with runtime_loader and
//! monika that `haiku-abi` does not bind yet. Layouts are checked against
//! the C headers' (`shared_headers/`, x86_64) at compile time; the values
//! were printed by a C++ program compiled against them.

use core::ffi::{c_char, c_void};

/// `thread_creation_attributes` (`thread_defs.h`, the system's field order).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ThreadCreationAttributes {
    /// The entry point.
    pub entry: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> i32>,
    /// The name, or null.
    pub name: *const c_char,
    /// The entry's first argument.
    pub args1: *mut c_void,
    /// The entry's second argument.
    pub args2: *mut c_void,
    /// The stack, or null for the loader to allocate one.
    pub stack_address: *mut c_void,
    /// The stack's size.
    pub stack_size: usize,
    /// The guard's size, below the stack.
    pub guard_size: usize,
    /// The guest's `pthread_t`.
    pub pthread: *mut c_void,
    /// The priority.
    pub priority: i32,
    /// `THREAD_CREATION_FLAG_*`.
    pub flags: u32,
}

const _: () = {
    assert!(size_of::<ThreadCreationAttributes>() == 72);
    assert!(core::mem::offset_of!(ThreadCreationAttributes, stack_address) == 32);
    assert!(core::mem::offset_of!(ThreadCreationAttributes, pthread) == 56);
    assert!(core::mem::offset_of!(ThreadCreationAttributes, priority) == 64);
    assert!(core::mem::offset_of!(ThreadCreationAttributes, flags) == 68);
};

/// `user_space_program_args` (`BeDefs.h`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ProgramArgs {
    /// The program's name (its path's last component).
    pub program_name: [c_char; 32],
    /// The program's path.
    pub program_path: [c_char; 1024],
    /// Where `load_image`'s errors go, -1 for none.
    pub error_port: i32,
    /// The token for those errors.
    pub error_token: u32,
    /// The number of arguments.
    pub arg_count: i32,
    /// The number of environment entries.
    pub env_count: i32,
    /// The arguments.
    pub args: *mut *mut c_char,
    /// The environment.
    pub env: *mut *mut c_char,
    /// The umask, `(mode_t)-1` when not set.
    pub umask: u32,
    /// Whether user add-ons are disabled.
    pub disable_user_addons: bool,
}

const _: () = {
    assert!(size_of::<ProgramArgs>() == 1096);
    assert!(core::mem::offset_of!(ProgramArgs, error_port) == 1056);
    assert!(core::mem::offset_of!(ProgramArgs, args) == 1072);
    assert!(core::mem::offset_of!(ProgramArgs, umask) == 1088);
    assert!(core::mem::offset_of!(ProgramArgs, disable_user_addons) == 1092);
};

/// `haiku_dirent` without its name: the name starts at
/// [`DIRENT_NAME_OFFSET`].
pub const DIRENT_NAME_OFFSET: usize = 26;

/// A `haiku_dirent` record's bytes: parent device and inode, the record
/// length, the name with its terminator (`d_dev`, `d_ino` are filled by
/// the server's `transform_dirent`).
pub fn dirent(parent_dev: i32, parent_ino: i64, name: &[u8]) -> Vec<u8> {
    let size = DIRENT_NAME_OFFSET
        .saturating_add(name.len())
        .saturating_add(1)
        .max(32);
    let mut out = vec![0u8; size];
    let mut put = |at: usize, bytes: &[u8]| {
        if let Some(slot) = out.get_mut(at..at.saturating_add(bytes.len())) {
            slot.copy_from_slice(bytes);
        }
    };
    put(4, &parent_dev.to_ne_bytes());
    put(16, &parent_ino.to_ne_bytes());
    let reclen = u16::try_from(
        DIRENT_NAME_OFFSET
            .saturating_add(name.len())
            .saturating_add(1),
    )
    .unwrap_or(u16::MAX);
    put(24, &reclen.to_ne_bytes());
    put(DIRENT_NAME_OFFSET, name);
    out
}

/// The record size the C++ loader used for a dirent with `name`:
/// `sizeof(haiku_dirent) + strlen(name) + 1`.
pub fn dirent_size(name: &[u8]) -> usize {
    32usize.saturating_add(name.len()).saturating_add(1)
}

/// The offset of `test_executable` in runtime_loader's `rld_export`.
pub const RLD_TEST_EXECUTABLE: usize = 8 * 8;

/// `TLS_MAX_KEYS`.
pub const TLS_MAX_KEYS: usize = 64;
/// `TLS_BASE_ADDRESS_SLOT`.
pub const TLS_BASE_ADDRESS_SLOT: usize = 0;
/// `TLS_THREAD_ID_SLOT`.
pub const TLS_THREAD_ID_SLOT: usize = 1;
/// `TLS_USER_THREAD_SLOT`.
pub const TLS_USER_THREAD_SLOT: usize = 4;
/// `TLS_DYNAMIC_THREAD_VECTOR`.
pub const TLS_DYNAMIC_THREAD_VECTOR: usize = 5;
/// `TLS_FIRST_FREE_SLOT`.
pub const TLS_FIRST_FREE_SLOT: i32 = 8;

/// `USER_STACK_SIZE`.
pub const USER_STACK_SIZE: usize = 64 * 4096;
/// `USER_STACK_GUARD_SIZE`.
pub const USER_STACK_GUARD_SIZE: usize = 4 * 4096;

/// `B_THREAD_RUNNING`.
pub const B_THREAD_RUNNING: i32 = 1;
/// `B_THREAD_SUSPENDED`.
pub const B_THREAD_SUSPENDED: i32 = 5;
/// `REGION_PRIVATE_MAP`.
pub const REGION_PRIVATE_MAP: u32 = 1;
/// `B_LIBRARY_IMAGE` (runtime_loader, `elf.cpp:elf_load_user_image`).
pub const B_LIBRARY_IMAGE: i32 = 2;
/// `B_SYSTEM_IMAGE`.
pub const B_SYSTEM_IMAGE: i32 = 4;
