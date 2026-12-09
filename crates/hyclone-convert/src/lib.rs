//! Value conversions between the guest ABI and Linux.
//!
//! A port of `monika/linux/errno_conversion.cpp` and `fcntl_conversion.cpp`,
//! with the same results for every input: `tests/parity.rs` compares both
//! against the output of the C++ functions (`tests/fixtures/convert.txt`).
//! Two quirks of the C++ code are kept on purpose, for that parity, and marked
//! where they happen; fixing them is a change to both implementations.
//!
//! The Linux values are written here, not taken from `libc`, so the crate
//! stays usable without the standard library and without a C library; a test
//! checks every one of them against `libc` on the build machine.

#![no_std]
#![forbid(unsafe_code)]

pub mod linux;

use haiku_abi as guest;

/// Declares a value wrapper: any `i32` is valid, but a guest value and a
/// Linux value are different types, so one cannot be passed for the other
/// without a conversion below.
macro_rules! value_type {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[repr(transparent)]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub struct $name(pub i32);
    };
}

value_type!(
    /// An `errno` value as Linux defines it.
    LinuxErrno
);
value_type!(
    /// An error as the guest sees it (the system's `status_t`/POSIX errno).
    GuestErrno
);
value_type!(
    /// `open` flags as the guest passes them.
    GuestOpenFlags
);
value_type!(
    /// `open` flags as Linux takes them.
    LinuxOpenFlags
);
value_type!(
    /// An `lseek` `whence` as the guest passes it.
    GuestWhence
);
value_type!(
    /// An `lseek` `whence` as Linux takes it.
    LinuxWhence
);

/// Linux errno values and the guest error each one becomes, in the order of the
/// C++ `switch`.
const ERRNO: &[(i32, i32)] = &[
    (linux::E2BIG, guest::HAIKU_POSIX_E2BIG),
    (linux::EACCES, guest::HAIKU_POSIX_EACCES),
    (linux::EADDRINUSE, guest::HAIKU_POSIX_EADDRINUSE),
    (linux::EADDRNOTAVAIL, guest::HAIKU_POSIX_EADDRNOTAVAIL),
    (linux::EAFNOSUPPORT, guest::HAIKU_POSIX_EAFNOSUPPORT),
    (linux::EAGAIN, guest::HAIKU_POSIX_EAGAIN),
    (linux::EALREADY, guest::HAIKU_POSIX_EALREADY),
    (linux::EBADF, guest::HAIKU_POSIX_EBADF),
    (linux::EBADMSG, guest::HAIKU_POSIX_EBADMSG),
    (linux::EBUSY, guest::HAIKU_POSIX_EBUSY),
    (linux::ECANCELED, guest::HAIKU_POSIX_ECANCELED),
    (linux::ECHILD, guest::HAIKU_POSIX_ECHILD),
    (linux::ECONNABORTED, guest::HAIKU_POSIX_ECONNABORTED),
    (linux::ECONNREFUSED, guest::HAIKU_POSIX_ECONNREFUSED),
    (linux::ECONNRESET, guest::HAIKU_POSIX_ECONNRESET),
    (linux::EDEADLK, guest::HAIKU_POSIX_EDEADLK),
    (linux::EDESTADDRREQ, guest::HAIKU_POSIX_EDESTADDRREQ),
    (linux::EDOM, guest::HAIKU_POSIX_EDOM),
    (linux::EDQUOT, guest::HAIKU_POSIX_EDQUOT),
    (linux::EEXIST, guest::HAIKU_POSIX_EEXIST),
    (linux::EFAULT, guest::HAIKU_POSIX_EFAULT),
    (linux::EFBIG, guest::HAIKU_POSIX_EFBIG),
    (linux::EHOSTUNREACH, guest::HAIKU_POSIX_EHOSTUNREACH),
    (linux::EIDRM, guest::HAIKU_POSIX_EIDRM),
    (linux::EILSEQ, guest::HAIKU_POSIX_EILSEQ),
    (linux::EINPROGRESS, guest::HAIKU_POSIX_EINPROGRESS),
    (linux::EINTR, guest::HAIKU_POSIX_EINTR),
    (linux::EINVAL, guest::HAIKU_POSIX_EINVAL),
    (linux::EIO, guest::HAIKU_POSIX_EIO),
    (linux::EISCONN, guest::HAIKU_POSIX_EISCONN),
    (linux::EISDIR, guest::HAIKU_POSIX_EISDIR),
    (linux::ELOOP, guest::HAIKU_POSIX_ELOOP),
    (linux::EMFILE, guest::HAIKU_POSIX_EMFILE),
    (linux::EMLINK, guest::HAIKU_POSIX_EMLINK),
    (linux::EMSGSIZE, guest::HAIKU_POSIX_EMSGSIZE),
    (linux::ENAMETOOLONG, guest::HAIKU_POSIX_ENAMETOOLONG),
    (linux::ENFILE, guest::HAIKU_POSIX_ENFILE),
    (linux::ENOBUFS, guest::HAIKU_POSIX_ENOBUFS),
    (linux::ENODEV, guest::HAIKU_POSIX_ENODEV),
    (linux::ENOENT, guest::HAIKU_POSIX_ENOENT),
    (linux::ENOEXEC, guest::HAIKU_POSIX_ENOEXEC),
    (linux::ENOLCK, guest::HAIKU_POSIX_ENOLCK),
    (linux::ENOMEM, guest::HAIKU_POSIX_ENOMEM),
    (linux::ENOSPC, guest::HAIKU_POSIX_ENOSPC),
    (linux::ENOSYS, guest::HAIKU_POSIX_ENOSYS),
    (linux::ENOTCONN, guest::HAIKU_POSIX_ENOTCONN),
    (linux::ENOTDIR, guest::HAIKU_POSIX_ENOTDIR),
    (linux::ENOTEMPTY, guest::HAIKU_POSIX_ENOTEMPTY),
    (linux::ENOTSOCK, guest::HAIKU_POSIX_ENOTSOCK),
    // On Linux, ENOTSUP and EOPNOTSUPP are the same value, so this entry also
    // decides EOPNOTSUPP, as in the C++ code.
    (linux::ENOTSUP, guest::HAIKU_POSIX_ENOTSUP),
    (linux::ENXIO, guest::HAIKU_POSIX_ENXIO),
    (linux::EPERM, guest::HAIKU_POSIX_EPERM),
    (linux::EPIPE, guest::HAIKU_POSIX_EPIPE),
    (linux::EPROTO, guest::HAIKU_POSIX_EPROTO),
    (linux::EPROTONOSUPPORT, guest::HAIKU_POSIX_EPROTONOSUPPORT),
    (linux::EPROTOTYPE, guest::HAIKU_POSIX_EPROTOTYPE),
    (linux::ERANGE, guest::HAIKU_POSIX_ERANGE),
    (linux::EROFS, guest::HAIKU_POSIX_EROFS),
    (linux::ESPIPE, guest::HAIKU_POSIX_ESPIPE),
    (linux::ESRCH, guest::HAIKU_POSIX_ESRCH),
    (linux::ESTALE, guest::HAIKU_POSIX_ESTALE),
    (linux::ETIMEDOUT, guest::HAIKU_POSIX_ETIMEDOUT),
    (linux::ETXTBSY, guest::HAIKU_POSIX_ETXTBSY),
    (linux::EXDEV, guest::HAIKU_POSIX_EXDEV),
    // Unreachable on Linux (EAGAIN above has the same value), kept from the
    // C++ fallback.
    (linux::EWOULDBLOCK, guest::HAIKU_POSIX_EWOULDBLOCK),
];

/// The guest error for a Linux errno value (`LinuxToB`). 0 stays 0; an errno
/// with no guest equivalent becomes `B_BAD_VALUE`.
#[must_use]
pub fn errno_linux_to_guest(errno: LinuxErrno) -> GuestErrno {
    if errno.0 == 0 {
        return GuestErrno(0);
    }
    GuestErrno(
        ERRNO
            .iter()
            .find(|(linux, _)| *linux == errno.0)
            .map_or(guest::B_BAD_VALUE, |(_, guest)| *guest),
    )
}

/// The guest value for `O_NOCACHE` *as the C++ code compiles it*. `haiku_fcntl.h`
/// defines `HAIKU_O_NOCACHE` as `O_DIRECT`, and `fcntl_conversion.cpp` includes
/// `<fcntl.h>` first, so the name means the host's `O_DIRECT` (`0x4000` on
/// x86_64), not the guest's (`HAIKU_O_DIRECT`, `0x100000`). Kept for parity:
/// guest bit `0x4000` becomes `O_DIRECT`, and `O_DIRECT` from Linux also sets
/// guest bit `0x4000`.
const GUEST_O_NOCACHE_AS_COMPILED: i32 = linux::O_DIRECT;

/// Each open flag other than the access mode, as (guest, Linux), in the order
/// of `fcntl_values.h`.
const OPEN_FLAGS: &[(i32, i32)] = &[
    (guest::HAIKU_O_EXCL, linux::O_EXCL),
    (guest::HAIKU_O_CREAT, linux::O_CREAT),
    (guest::HAIKU_O_TRUNC, linux::O_TRUNC),
    (guest::HAIKU_O_NOCTTY, linux::O_NOCTTY),
    (guest::HAIKU_O_CLOEXEC, linux::O_CLOEXEC),
    (guest::HAIKU_O_NONBLOCK, linux::O_NONBLOCK),
    (guest::HAIKU_O_APPEND, linux::O_APPEND),
    (guest::HAIKU_O_SYNC, linux::O_SYNC),
    (guest::HAIKU_O_RSYNC, linux::O_RSYNC),
    (guest::HAIKU_O_DSYNC, linux::O_DSYNC),
    (guest::HAIKU_O_NOFOLLOW, linux::O_NOFOLLOW),
    (guest::HAIKU_O_DIRECT, linux::O_DIRECT),
    (GUEST_O_NOCACHE_AS_COMPILED, linux::O_DIRECT),
    (guest::HAIKU_O_DIRECTORY, linux::O_DIRECTORY),
];

/// The access modes (read only, write only, read and write), as (guest, Linux).
const ACCESS_MODES: &[(i32, i32)] = &[
    (guest::HAIKU_O_RDONLY, linux::O_RDONLY),
    (guest::HAIKU_O_WRONLY, linux::O_WRONLY),
    (guest::HAIKU_O_RDWR, linux::O_RDWR),
];

/// Guest open flags to Linux (`OFlagsBToLinux`). Unknown bits and an invalid
/// access mode are dropped. `O_NOTRAVERSE` has no Linux equivalent.
#[must_use]
pub fn open_flags_guest_to_linux(flags: GuestOpenFlags) -> LinuxOpenFlags {
    let flags = flags.0;
    let mode = flags & guest::HAIKU_O_ACCMODE;
    let mut out = ACCESS_MODES
        .iter()
        .find(|(g, _)| *g == mode)
        .map_or(0, |(_, l)| *l);
    for (guest_flag, linux_flag) in OPEN_FLAGS {
        if flags & guest_flag != 0 {
            out |= linux_flag;
        }
    }
    LinuxOpenFlags(out)
}

/// Linux open flags to the guest's (`OFlagsLinuxToB`). As in the C++ code, a
/// flag is set when *any* of its Linux bits is set; Linux `O_SYNC` contains the
/// `O_DSYNC` bit, so `O_DSYNC` alone also sets the guest's `O_SYNC` and
/// `O_RSYNC`.
#[must_use]
pub fn open_flags_linux_to_guest(flags: LinuxOpenFlags) -> GuestOpenFlags {
    let flags = flags.0;
    let mode = flags & linux::O_ACCMODE;
    let mut out = ACCESS_MODES
        .iter()
        .find(|(_, l)| *l == mode)
        .map_or(0, |(g, _)| *g);
    for (guest_flag, linux_flag) in OPEN_FLAGS {
        if flags & linux_flag != 0 {
            out |= guest_flag;
        }
    }
    GuestOpenFlags(out)
}

/// The `whence` values of `lseek`, as (guest, Linux).
const SEEK: &[(i32, i32)] = &[
    (0, linux::SEEK_SET),
    (1, linux::SEEK_CUR),
    (2, linux::SEEK_END),
];

/// A guest `whence` to Linux (`SeekTypeBToLinux`), or `None` if unknown
/// (the C++ function returns -1).
#[must_use]
pub fn seek_guest_to_linux(whence: GuestWhence) -> Option<LinuxWhence> {
    SEEK.iter()
        .find(|(g, _)| *g == whence.0)
        .map(|(_, l)| LinuxWhence(*l))
}

/// A Linux `whence` to the guest's (`SeekTypeLinuxToB`), or `None` if
/// unknown (the C++ function returns -1).
#[must_use]
pub fn seek_linux_to_guest(whence: LinuxWhence) -> Option<GuestWhence> {
    SEEK.iter()
        .find(|(_, l)| *l == whence.0)
        .map(|(g, _)| GuestWhence(*g))
}
