//! Spot checks of values other parts of HyClone rely on. The generated files
//! are checked against the headers by `xtask bindgen --check`; these tests only
//! guard against a wrong regeneration going unnoticed.

use haiku_abi::{
    B_BAD_VALUE, B_NOT_ALLOWED, B_NOT_SUPPORTED, B_OK, COMMPAGE_SIZE,
    EXTENDED_COMMPAGE_HOSTCALLS_OFFSET, HAIKU_O_ACCMODE, HAIKU_POSIX_EOPNOTSUPP,
    HYCLONE_SERVERCALL_MAX_ARGS, hostcalls,
};

#[test]
fn status_codes() {
    assert_eq!(B_OK, 0);
    assert_eq!(B_BAD_VALUE, i32::MIN + 5);
    // The value phase 1's peer checks return for a refused connection.
    assert_eq!(B_NOT_ALLOWED, -2_147_483_633);
    assert_eq!(B_NOT_SUPPORTED, HAIKU_POSIX_EOPNOTSUPP);
}

#[test]
fn commpage_layout() {
    assert_eq!(EXTENDED_COMMPAGE_HOSTCALLS_OFFSET, COMMPAGE_SIZE);
    assert_eq!(HYCLONE_SERVERCALL_MAX_ARGS, 6);
    // 74 function pointers today (the two signal handler hostcalls since
    // the R3 fix round); a change here is a protocol change.
    assert_eq!(core::mem::size_of::<hostcalls>(), 592);
}

#[test]
fn open_flags() {
    assert_eq!(HAIKU_O_ACCMODE, 3);
}
