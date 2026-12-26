//! The client's only `unsafe` code: three calls into the C library.

use std::io;

/// The unused arguments of prctl, as the `unsigned long` the kernel reads.
const UNUSED: libc::c_ulong = 0;

/// This thread's id.
pub fn gettid() -> i64 {
    // SAFETY: gettid has no preconditions and cannot fail.
    i64::from(unsafe { libc::gettid() })
}

/// Lets any process of this user trace this one, even under Yama
/// `ptrace_scope=1`: the stand-in for the capabilities upstream installed.
pub fn allow_any_ptracer() -> io::Result<()> {
    // SAFETY: PR_SET_PTRACER reads only its integer arguments.
    let status = unsafe {
        libc::prctl(
            libc::PR_SET_PTRACER,
            libc::PR_SET_PTRACER_ANY,
            UNUSED,
            UNUSED,
            UNUSED,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Names process `pid` as this one's ptracer, as an honest client does for
/// the server.
pub fn allow_ptracer(pid: i64) -> io::Result<()> {
    let pid = libc::c_ulong::try_from(pid)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "negative pid"))?;
    // SAFETY: PR_SET_PTRACER reads only its integer arguments.
    let status = unsafe { libc::prctl(libc::PR_SET_PTRACER, pid, UNUSED, UNUSED, UNUSED) };
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
