//! User and group ids, and the system calls that were left (R2g): the
//! C++ `server_usermap.cpp` calls (`uid_for`, `gid_for`, `hostuid_for`,
//! `hostgid_for`), the id calls of `process.cpp` (`getuid`, `getgid`,
//! `setreuid`, `setregid`, `getgroups`, `setgroups`), and from
//! `system.cpp` and `shutdown.cpp` `get_safemode_option`,
//! `set_scheduler_mode`, `get_scheduler_mode` and `shutdown`.
//!
//! The ids a team holds are the guest's (after the user map), with a
//! saved id each. Changing them follows the kernel's rules
//! (`usergroup.cpp:common_setresuid`): a team whose effective user is not
//! root may only switch among its real, effective and saved ids. The C++
//! server recorded any change. For ids in the host range the host also
//! refuses what the host user may not do: `setreuid` and friends answer
//! the host ids to set first, then are called again to record the change.
//!
//! Locks: the teams lock only, never held across guest memory I/O; the
//! user map is immutable.

use std::sync::atomic::Ordering;

use haiku_abi::B_ENTRY_NOT_FOUND;
use hyclone_auth::RemotePtr;
use hyclone_kernel::{Status, TeamId};
use hyclone_proto::ServercallId;
use hyclone_vfs::{MIN_HOST_GID, MIN_HOST_UID};

use crate::{
    ipc::{caller, int, size, write},
    server::Server,
};

/// The most supplementary groups a team may have (Linux's `NGROUPS_MAX`);
/// the C++ server has no bound.
pub const MAX_GROUPS: usize = 65_536;

/// The longest safe-mode option name read.
pub const MAX_OPTION_NAME: usize = 256;

/// The longest safe-mode option value written back (with its NUL).
pub const MAX_OPTION_VALUE: usize = 4096;

/// `SCHEDULER_MODE_LOW_LATENCY` and `SCHEDULER_MODE_POWER_SAVING`.
const SCHEDULER_MODES: [i32; 2] = [0, 1];

/// An `int` id as the C++ server returns it: the 32 bits, sign-extended.
fn word(id: u32) -> i64 {
    i64::from(id.cast_signed())
}

/// Runs one of these calls for team `pid`, or `None` if `call` is not one.
pub(crate) fn dispatch(
    server: &Server,
    pid: i32,
    call: ServercallId,
    args: [i64; 6],
) -> Option<Result<i64, Status>> {
    use ServercallId as C;
    let [a1, a2, a3, a4, a5, _] = args;
    let users = &server.users;
    let result = match call {
        C::UidFor => {
            Ok(u32::try_from(a1).map_or(i64::from(int(a1)), |host| word(users.guest_uid(host))))
        }
        C::GidFor => {
            Ok(u32::try_from(a1).map_or(i64::from(int(a1)), |host| word(users.guest_gid(host))))
        }
        C::HostuidFor => Ok(u32::try_from(int(a1))
            .ok()
            .and_then(|guest| users.host_uid(guest))
            .map_or(-1, i64::from)),
        C::HostgidFor => Ok(u32::try_from(int(a1))
            .ok()
            .and_then(|guest| users.host_gid(guest))
            .map_or(-1, i64::from)),
        C::Getuid => {
            team_ids(server, pid).map(|ids| word(if a1 != 0 { ids.euid } else { ids.uid }))
        }
        C::Getgid => {
            team_ids(server, pid).map(|ids| word(if a1 != 0 { ids.egid } else { ids.gid }))
        }
        C::Setreuid => set_ids(
            server,
            pid,
            Kind::User,
            (int(a1), int(a2)),
            a3 != 0,
            (a4, a5),
        )
        .map(|()| 0),
        C::Setregid => set_ids(
            server,
            pid,
            Kind::Group,
            (int(a1), int(a2)),
            a3 != 0,
            (a4, a5),
        )
        .map(|()| 0),
        C::Getgroups => getgroups(server, pid, size(a1), a2),
        C::Setgroups => setgroups(server, pid, size(a1), a2, a3),
        C::GetSafemodeOption => {
            get_safemode_option(server, pid, (a1, size(a2)), (a3, a4)).map(|()| 0)
        }
        C::SetSchedulerMode => {
            let mode = int(a1);
            if SCHEDULER_MODES.contains(&mode) {
                server.scheduler_mode.store(mode, Ordering::Relaxed);
                Ok(0)
            } else {
                Err(Status::BAD_VALUE)
            }
        }
        C::GetSchedulerMode => Ok(i64::from(server.scheduler_mode.load(Ordering::Relaxed))),
        _ => return None,
    };
    Some(result)
}

fn team_ids(server: &Server, pid: i32) -> Result<hyclone_kernel::GuestIds, Status> {
    server
        .teams()
        .team(TeamId(pid))
        .map(|team| team.ids)
        .ok_or(Status::BAD_VALUE)
}

/// Which ids `set_ids` changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    User,
    Group,
}

/// A team's real, effective and saved ids of one kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IdSet {
    real: u32,
    effective: u32,
    saved: u32,
}

/// `usergroup.cpp:common_setresuid` and `common_setresgid`, with the saved
/// id left alone (monika passes none): the ids `current` becomes when
/// asked for `real` and `effective` (`None` leaves one alone), or EPERM
/// (`B_NOT_ALLOWED`). `privileged` is the kernel's `is_privileged`: the
/// effective user id is 0. With `set_all` (`setuid` semantics) a real id
/// sets all three if privileged, else only the effective id. Otherwise a
/// team that is not privileged may set its real id only to its real or
/// effective id, and its effective id only to one of its three; setting the
/// real id to another also sets the saved id.
fn next_ids(
    current: IdSet,
    (real, effective): (Option<u32>, Option<u32>),
    set_all: bool,
    privileged: bool,
) -> Result<IdSet, Status> {
    let mut saved = current.saved;
    let mut effective = effective;
    let real = match real {
        None => current.real,
        Some(id) if set_all => {
            if privileged {
                return Ok(IdSet {
                    real: id,
                    effective: id,
                    saved: id,
                });
            }
            effective = Some(id);
            current.real
        }
        Some(id) => {
            if !privileged && id != current.real && id != current.effective {
                return Err(Status::NOT_ALLOWED);
            }
            if id != current.real {
                saved = id;
            }
            id
        }
    };
    let effective = match effective {
        None => current.effective,
        Some(id) => {
            if !privileged && id != current.effective && id != current.real && id != current.saved {
                return Err(Status::NOT_ALLOWED);
            }
            id
        }
    };
    Ok(IdSet {
        real,
        effective,
        saved,
    })
}

/// `setreuid` and `setregid` (the C++ `server_hserver_call_setreuid`), by
/// the kernel's rules ([`next_ids`]): -1 leaves an id alone. With the two
/// host addresses, the host ids for the guest ids that change and are in
/// the host range are written there (-1 for none), and if there is one,
/// nothing is recorded yet: the caller sets the host ids and calls again
/// without the addresses, and the rules are applied again then.
fn set_ids(
    server: &Server,
    pid: i32,
    kind: Kind,
    (real, effective): (i32, i32),
    set_all: bool,
    (host_real, host_effective): (i64, i64),
) -> Result<(), Status> {
    if real == -1 && effective == -1 {
        return Err(Status::BAD_VALUE);
    }
    let given = |id: i32| (id != -1).then_some(id.cast_unsigned());
    let request = (given(real), given(effective));
    let next = |ids: &hyclone_kernel::GuestIds| -> Result<(IdSet, IdSet), Status> {
        let current = match kind {
            Kind::User => IdSet {
                real: ids.uid,
                effective: ids.euid,
                saved: ids.suid,
            },
            Kind::Group => IdSet {
                real: ids.gid,
                effective: ids.egid,
                saved: ids.sgid,
            },
        };
        Ok((current, next_ids(current, request, set_all, ids.euid == 0)?))
    };
    if host_real != 0 && host_effective != 0 {
        let (current, new) = next(&team_ids(server, pid)?)?;
        let host_of = |old: u32, new: u32| -> i64 {
            if old == new {
                return -1;
            }
            let host = match kind {
                Kind::User if new >= MIN_HOST_UID => server.users.host_uid(new),
                Kind::Group if new >= MIN_HOST_GID => server.users.host_gid(new),
                _ => None,
            };
            host.map_or(-1, i64::from)
        };
        let real_host = host_of(current.real, new.real);
        let effective_host = host_of(current.effective, new.effective);
        let process = caller(server, pid)?;
        write(&process, host_real, &real_host)?;
        write(&process, host_effective, &effective_host)?;
        if real_host != -1 || effective_host != -1 {
            return Ok(());
        }
    }
    let mut teams = server.teams();
    let team = teams.team_mut(TeamId(pid)).ok_or(Status::BAD_VALUE)?;
    let (_, new) = next(&team.ids)?;
    let ids = &mut team.ids;
    match kind {
        Kind::User => (ids.uid, ids.euid, ids.suid) = (new.real, new.effective, new.saved),
        Kind::Group => (ids.gid, ids.egid, ids.sgid) = (new.real, new.effective, new.saved),
    }
    Ok(())
}

/// `getgroups`: with a count of 0, how many groups the team has;
/// otherwise the groups, into a list with room for at least that many.
fn getgroups(server: &Server, pid: i32, count: usize, list: i64) -> Result<i64, Status> {
    let groups = server
        .teams()
        .team(TeamId(pid))
        .map(|team| team.groups.clone())
        .ok_or(Status::BAD_VALUE)?;
    let length = i64::try_from(groups.len()).map_err(|_| Status::BAD_VALUE)?;
    if count == 0 {
        return Ok(length);
    }
    if count < groups.len() {
        return Err(Status::BAD_VALUE);
    }
    let bytes: Vec<u8> = groups.iter().flat_map(|g| g.to_ne_bytes()).collect();
    caller(server, pid)?
        .write_bytes(size(list), &bytes)
        .map_err(|_| Status::BAD_ADDRESS)?;
    Ok(length)
}

/// `setgroups`: without `host_list`, records the groups; with it, writes
/// there the host groups of those in the host range and returns how many,
/// or 0 if the team has every one of them already (then the host's need
/// not change).
fn setgroups(
    server: &Server,
    pid: i32,
    count: usize,
    list: i64,
    host_list: i64,
) -> Result<i64, Status> {
    // usergroup.cpp:_user_setgroups: only a team whose effective user is
    // root, before anything else (EPERM).
    if team_ids(server, pid)?.euid != 0 {
        return Err(Status::NOT_ALLOWED);
    }
    if count > MAX_GROUPS {
        return Err(Status::BAD_VALUE);
    }
    let process = caller(server, pid)?;
    let mut bytes = vec![0; count.checked_mul(4).ok_or(Status::BAD_VALUE)?];
    if count != 0 {
        process
            .read_bytes(size(list), &mut bytes)
            .map_err(|_| Status::BAD_ADDRESS)?;
    }
    let groups: Vec<u32> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| u32::from_ne_bytes(*chunk))
        .collect();
    if host_list == 0 {
        server
            .teams()
            .team_mut(TeamId(pid))
            .ok_or(Status::BAD_VALUE)?
            .groups = groups;
        return Ok(0);
    }
    let current = server
        .teams()
        .team(TeamId(pid))
        .map(|team| team.groups.clone())
        .ok_or(Status::BAD_VALUE)?;
    // Guest groups are `int`s: the host range is compared as the C++
    // server does, so negative ones are below it.
    let in_range: Vec<u32> = groups
        .into_iter()
        .filter(|&g| g.cast_signed() >= MIN_HOST_GID.cast_signed())
        .collect();
    if in_range.iter().all(|g| current.contains(g)) {
        return Ok(0);
    }
    let host: Vec<u8> = in_range
        .iter()
        .map(|&g| server.users.host_gid(g).map_or(-1, i64::from))
        .flat_map(i64::to_ne_bytes)
        .collect();
    process
        .write_bytes(size(host_list), &host)
        .map_err(|_| Status::BAD_ADDRESS)?;
    i64::try_from(in_range.len()).map_err(|_| Status::BAD_VALUE)
}

/// `get_safemode_option`: the server's environment variable of that name
/// (safe-mode options cannot be given otherwise yet, as in the C++
/// server). The value, with its NUL, is written into the buffer up to its
/// size, read from `size_address`, and the whole size written back there.
fn get_safemode_option(
    server: &Server,
    pid: i32,
    (name, name_size): (i64, usize),
    (buffer, size_address): (i64, i64),
) -> Result<(), Status> {
    if name_size > MAX_OPTION_NAME {
        return Err(Status::BAD_VALUE);
    }
    let process = caller(server, pid)?;
    let mut bytes = vec![0; name_size];
    process
        .read_bytes(size(name), &mut bytes)
        .map_err(|_| Status::BAD_ADDRESS)?;
    let name = std::str::from_utf8(&bytes).map_err(|_| Status::from_code(B_ENTRY_NOT_FOUND))?;
    if name.is_empty() || name.contains(['=', '\0']) {
        return Err(Status::from_code(B_ENTRY_NOT_FOUND));
    }
    let mut value = std::env::var_os(name)
        .ok_or(Status::from_code(B_ENTRY_NOT_FOUND))?
        .into_encoded_bytes();
    value.push(0);
    if value.len() > MAX_OPTION_VALUE {
        return Err(Status::BAD_VALUE);
    }
    let room: u64 = process
        .read(RemotePtr::new(size(size_address)))
        .map_err(|_| Status::BAD_ADDRESS)?;
    let written = usize::try_from(room).map_or(value.len(), |room| room.min(value.len()));
    process
        .write_bytes(size(buffer), value.get(..written).unwrap_or_default())
        .map_err(|_| Status::BAD_ADDRESS)?;
    let total = u64::try_from(value.len()).map_err(|_| Status::BAD_VALUE)?;
    write(&process, size_address, &total)
}
