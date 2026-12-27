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
    ids_from_status(&fs::read_to_string(format!("/proc/{pid}/status")).ok()?)
}

/// [`ids`] from the text of a `status` file. The kernel escapes the `Name:`
/// line, so a process name cannot fake a `Uid:` line before the real one.
fn ids_from_status(status: &str) -> Option<Ids> {
    let pair = |key: &str| -> Option<(u32, u32)> {
        let rest = status.lines().find_map(|l| l.strip_prefix(key))?;
        let mut fields = rest.split_whitespace();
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
pub fn parent(pid: i32) -> Option<i32> {
    parent_from_stat(&fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// [`parent`] from the text of a `stat` file. The process chooses its own
/// name (`prctl(PR_SET_NAME)`), spaces and `)` included, so the fields are
/// counted from after the *last* `)`: a name cannot shift them.
fn parent_from_stat(stat: &str) -> Option<i32> {
    let (_, rest) = stat.rsplit_once(')')?;
    let mut fields = rest.split_whitespace();
    let _state = fields.next()?;
    fields.next()?.parse().ok()
}

/// When the process started, in clock ticks after boot: field 22 of
/// `/proc/<pid>/stat`. With the pid, it names one process: a pid is not
/// reused while its process exists, and a later process with it started
/// later.
pub fn start_time(pid: i32) -> Option<u64> {
    start_time_from_stat(&fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// [`start_time`] from the text of a `stat` file, counted from after the
/// last `)` as [`parent_from_stat`] does.
fn start_time_from_stat(stat: &str) -> Option<u64> {
    let (_, rest) = stat.rsplit_once(')')?;
    // Field 3 (the state) is the first after the name; field 22 the 20th.
    rest.split_whitespace().nth(19)?.parse().ok()
}

/// Whether `tid` is a thread of `pid` right now.
pub(crate) fn has_thread(pid: i32, tid: i32) -> bool {
    tid > 0 && fs::metadata(format!("/proc/{pid}/task/{tid}")).is_ok()
}

#[cfg(test)]
mod tests {
    use super::{Ids, ids_from_status, parent_from_stat, start_time, start_time_from_stat};

    #[test]
    fn the_start_time_is_field_22_and_a_name_cannot_shift_it() {
        let fields: Vec<String> = (3..=25).map(|n| n.to_string()).collect();
        let tail = fields.join(" ");
        assert_eq!(start_time_from_stat(&format!("42 (bash) {tail}")), Some(22));
        assert_eq!(
            start_time_from_stat(&format!("42 (a) 9 9) {tail}")),
            Some(22)
        );
        assert_eq!(start_time_from_stat("42 (x) S 7"), None);
        let me = i32::try_from(std::process::id()).unwrap();
        assert!(start_time(me).is_some());
        assert_eq!(start_time(me), start_time(me));
    }

    #[test]
    fn a_name_cannot_fake_the_parent() {
        assert_eq!(parent_from_stat("42 (bash) S 7 42 42 0"), Some(7));
        // A name that looks like the end of the name field and a parent.
        assert_eq!(parent_from_stat("42 (x) S 1 ) S 7 42 42 0"), Some(7));
        // Spaces, a newline and a lone `(` in the name.
        assert_eq!(parent_from_stat("42 (a b\n( c) R 9 42 42 0"), Some(9));
        assert_eq!(parent_from_stat("42 (no closing paren S 7"), None);
        assert_eq!(parent_from_stat("42 (x) S notanumber"), None);
        assert_eq!(parent_from_stat(""), None);
    }

    #[test]
    fn ids_come_from_the_uid_and_gid_lines() {
        let status = "Name:\tUid: 0 0\nUmask:\t0022\nState:\tS (sleeping)\n\
                      Uid:\t1000\t1001\t1000\t1000\nGid:\t100\t101\t100\t100\n";
        assert_eq!(
            ids_from_status(status),
            Some(Ids {
                uid: 1000,
                euid: 1001,
                gid: 100,
                egid: 101,
            })
        );
        assert_eq!(ids_from_status("Uid:\t1000\n"), None);
    }
}
