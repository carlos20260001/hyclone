//! What the server reads from `/proc` about a process. Values read here are
//! only trusted once the process's pidfd is checked alive afterwards.

use std::fs;

/// A process's real and effective user and group ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ids {
    /// Real user id.
    pub uid: u32,
    /// Effective user id.
    pub euid: u32,
    /// Real group id.
    pub gid: u32,
    /// Effective group id.
    pub egid: u32,
}

/// The ids from `/proc/<pid>/status` (`Uid:` and `Gid:` lines).
pub(crate) fn ids(pid: i32) -> Option<Ids> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let pair = |key: &str| -> Option<(u32, u32)> {
        let line = status.lines().find(|l| l.starts_with(key))?;
        let mut fields = line[key.len()..].split_whitespace();
        Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
    };
    let (uid, euid) = pair("Uid:")?;
    let (gid, egid) = pair("Gid:")?;
    Some(Ids {
        uid,
        euid,
        gid,
        egid,
    })
}

/// The parent process id: field 4 of `/proc/<pid>/stat`. The command name in
/// field 2 may contain spaces and parentheses, so parsing starts after the
/// last `)`.
pub(crate) fn parent(pid: i32) -> Option<i32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &stat[stat.rfind(')')? + 1..];
    let mut fields = rest.split_whitespace();
    let _state = fields.next()?;
    fields.next()?.parse().ok()
}

/// Whether `tid` is a thread of `pid` right now.
pub(crate) fn has_thread(pid: i32, tid: i32) -> bool {
    tid > 0 && fs::metadata(format!("/proc/{pid}/task/{tid}")).is_ok()
}
