//! The user map: how host user and group ids become the guest's, and the
//! prefix's `etc/passwd` and `etc/group` (the C++ `server_usermap.cpp` and
//! `sys/linux/server_usermap.cpp`).
//!
//! The host's users and groups are read from `/etc/passwd` and
//! `/etc/group` ([`HostDb`]). The server's own user and group are the
//! guest's 0, the system's single user. Every other host user, sorted by
//! id, gets a guest id from [`MIN_HOST_UID`] up (groups from
//! [`MIN_HOST_GID`]); a host id the map does not know passes through
//! unchanged, and a guest id it does not know has no host id. Host names
//! of ids below 1000 get a `host-` prefix, so they do not take the names
//! of the guest's own system users.
//!
//! [`UserMap::prefix_files`] then rewrites the prefix's `passwd` and
//! `group` as the C++ server does: the guest's user 0 takes the host
//! user's name, the guest's own entries below the host range stay, an
//! entry in the host range stays only if a host user of that name exists
//! (its ids updated), and every host user not listed yet is added.
//!
//! **Differences from the C++ server**, all deliberate:
//!
//! - A line that cannot be parsed is skipped; the C++ `std::stoi` throws
//!   and the server ends. At most [`MAX_DB`] bytes of a file are read.
//! - The owner is the guest's 0 even when the host's `passwd` does not
//!   list it (the C++ code then mapped the first user listed, usually the
//!   host's `root`, to 0); its name is then `$USER`, or `user`.
//! - A host id listed twice gets one guest id, and the owner's ids are
//!   never given a second one (the C++ map took the last, which could
//!   take 0 from the owner).
//! - Added entries are written in guest id order (the C++ order is a hash
//!   map's); group members are joined without a trailing comma; a group
//!   line with no member field has no members (the C++ parser took the id
//!   as a member); the added root group's member is the owner's user name
//!   (the C++ code wrote its group name).

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// The first guest user id given to host users other than the owner.
pub const MIN_HOST_UID: u32 = 2000;

/// The first guest group id given to host groups other than the owner's.
pub const MIN_HOST_GID: u32 = 2000;

/// The largest `passwd` or `group` file read, host or guest.
pub const MAX_DB: u64 = 1 << 20;

/// Host ids below this get a `host-` prefix on their names.
const HOST_SYSTEM_IDS: u32 = 1000;

/// One line of a `passwd` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasswdEntry {
    /// The user name.
    pub name: Vec<u8>,
    /// The password field (`x`).
    pub password: Vec<u8>,
    /// The user id.
    pub uid: u32,
    /// The primary group id.
    pub gid: u32,
    /// The comment field.
    pub info: Vec<u8>,
    /// The home directory.
    pub home: Vec<u8>,
    /// The shell.
    pub shell: Vec<u8>,
}

impl PasswdEntry {
    /// An entry with the C++ `User`'s defaults.
    fn new(name: &[u8], uid: u32, gid: u32) -> Self {
        Self {
            name: name.to_vec(),
            password: b"x".to_vec(),
            uid,
            gid,
            info: Vec::new(),
            home: b"/boot/home".to_vec(),
            shell: b"/bin/bash".to_vec(),
        }
    }

    /// Parses `name:password:uid:gid:info:home:shell`.
    #[must_use]
    pub fn parse(line: &[u8]) -> Option<Self> {
        let fields: Vec<&[u8]> = line.split(|&b| b == b':').collect();
        let [name, password, uid, gid, info, home, shell] = fields.as_slice() else {
            return None;
        };
        if name.is_empty() {
            return None;
        }
        Some(Self {
            name: name.to_vec(),
            password: password.to_vec(),
            uid: number(uid)?,
            gid: number(gid)?,
            info: info.to_vec(),
            home: home.to_vec(),
            shell: shell.to_vec(),
        })
    }

    fn render(&self, out: &mut Vec<u8>) {
        for field in [&self.name[..], &self.password] {
            out.extend_from_slice(field);
            out.push(b':');
        }
        out.extend_from_slice(format!("{}:{}:", self.uid, self.gid).as_bytes());
        out.extend_from_slice(&self.info);
        out.push(b':');
        out.extend_from_slice(&self.home);
        out.push(b':');
        out.extend_from_slice(&self.shell);
        out.push(b'\n');
    }
}

/// One line of a `group` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupEntry {
    /// The group name.
    pub name: Vec<u8>,
    /// The password field (`x`).
    pub password: Vec<u8>,
    /// The group id.
    pub gid: u32,
    /// The members' user names.
    pub members: Vec<Vec<u8>>,
}

impl GroupEntry {
    fn new(name: &[u8], gid: u32, members: Vec<Vec<u8>>) -> Self {
        Self {
            name: name.to_vec(),
            password: b"x".to_vec(),
            gid,
            members,
        }
    }

    /// Parses `name:password:gid[:member,member...]`.
    #[must_use]
    pub fn parse(line: &[u8]) -> Option<Self> {
        let fields: Vec<&[u8]> = line.split(|&b| b == b':').collect();
        let (name, password, gid, members) = match fields.as_slice() {
            [name, password, gid] => (name, password, gid, &b""[..]),
            [name, password, gid, members] => (name, password, gid, *members),
            _ => return None,
        };
        if name.is_empty() {
            return None;
        }
        Some(Self {
            name: name.to_vec(),
            password: password.to_vec(),
            gid: number(gid)?,
            members: members
                .split(|&b| b == b',')
                .filter(|member| !member.is_empty())
                .map(<[u8]>::to_vec)
                .collect(),
        })
    }

    fn render(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.name);
        out.push(b':');
        out.extend_from_slice(&self.password);
        out.extend_from_slice(format!(":{}:", self.gid).as_bytes());
        out.extend_from_slice(&self.members.join(&b","[..]));
        out.push(b'\n');
    }
}

/// A decimal id, as the files write them.
fn number(field: &[u8]) -> Option<u32> {
    if field.is_empty() || !field.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(field).ok()?.parse().ok()
}

/// The lines of a file, at most [`MAX_DB`] bytes of it.
fn lines(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    let end = usize::try_from(MAX_DB).map_or(text.len(), |max| text.len().min(max));
    text.get(..end)
        .unwrap_or_default()
        .split(|&b| b == b'\n')
        .filter(|line| !line.is_empty())
}

/// A name for host id `id`: with the `host-` prefix below 1000.
fn host_name(name: &[u8], id: u32) -> Vec<u8> {
    if id < HOST_SYSTEM_IDS {
        [&b"host-"[..], name].concat()
    } else {
        name.to_vec()
    }
}

/// A host user, as the map sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostUser {
    /// Its name (`host-` prefixed below 1000).
    pub name: Vec<u8>,
    /// Its host user id.
    pub uid: u32,
    /// Its host primary group id.
    pub gid: u32,
}

/// A host group, as the map sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostGroup {
    /// Its name (`host-` prefixed below 1000).
    pub name: Vec<u8>,
    /// Its host group id.
    pub gid: u32,
    /// Its members' user names, as the host lists them.
    pub members: Vec<Vec<u8>>,
}

/// The host's users and groups. The first user and the first group are
/// the server's own (the owner).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostDb {
    users: Vec<HostUser>,
    groups: Vec<HostGroup>,
}

impl HostDb {
    /// The users and groups of the host files `passwd` and `group`, for a
    /// server running as `owner` (user, group). `fallback` names the owner
    /// when `passwd` does not list it.
    #[must_use]
    pub fn parse(owner: (u32, u32), passwd: &[u8], group: &[u8], fallback: &[u8]) -> Self {
        let (uid, gid) = owner;
        let mut users = vec![HostUser {
            name: host_name(fallback, uid),
            uid,
            gid,
        }];
        let mut found_owner = false;
        for user in lines(passwd).filter_map(PasswdEntry::parse) {
            let entry = HostUser {
                name: host_name(&user.name, user.uid),
                uid: user.uid,
                gid: user.gid,
            };
            if user.uid == uid && !found_owner {
                found_owner = true;
                users[0] = entry;
            } else {
                users.push(entry);
            }
        }
        let mut groups = vec![HostGroup {
            name: users[0].name.clone(),
            gid,
            members: Vec::new(),
        }];
        let mut found_group = false;
        for entry in lines(group).filter_map(GroupEntry::parse) {
            let entry = HostGroup {
                name: host_name(&entry.name, entry.gid),
                gid: entry.gid,
                members: entry.members,
            };
            if entry.gid == gid && !found_group {
                found_group = true;
                groups[0] = entry;
            } else {
                groups.push(entry);
            }
        }
        Self { users, groups }
    }

    /// The host's `/etc/passwd` and `/etc/group` (at most [`MAX_DB`] bytes
    /// each), for a server running as `owner`; `$USER` (or `user`) names
    /// the owner if `passwd` does not.
    ///
    /// # Errors
    ///
    /// Either file cannot be read (the C++ server refuses to start then).
    pub fn read(owner: (u32, u32)) -> std::io::Result<Self> {
        use std::io::Read;
        let read = |path: &str| -> std::io::Result<Vec<u8>> {
            let mut text = Vec::new();
            std::fs::File::open(path)?
                .take(MAX_DB)
                .read_to_end(&mut text)?;
            Ok(text)
        };
        let passwd = read("/etc/passwd")?;
        let group = read("/etc/group")?;
        let fallback = std::env::var("USER")
            .ok()
            .filter(|name| !name.is_empty() && !name.contains([':', '\n', ',']))
            .unwrap_or_else(|| "user".to_owned());
        Ok(Self::parse(owner, &passwd, &group, fallback.as_bytes()))
    }

    /// The owner: the server's own user.
    #[must_use]
    pub fn owner(&self) -> &HostUser {
        &self.users[0]
    }

    /// The owner's group.
    #[must_use]
    pub fn owner_group(&self) -> &HostGroup {
        &self.groups[0]
    }
}

/// The map's tables.
#[derive(Debug, PartialEq, Eq, Default)]
struct Tables {
    uids: BTreeMap<u32, u32>,
    gids: BTreeMap<u32, u32>,
    host_uids: BTreeMap<u32, u32>,
    host_gids: BTreeMap<u32, u32>,
}

/// How host user and group ids map to the guest's (see the module
/// documentation). Cheap to clone: the tables are shared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserMap {
    owner: (u32, u32),
    tables: Arc<Tables>,
}

/// Gives each id of `ids` (in id order, `owner` excluded, each once) a
/// guest id from `first` up, into `forward` (host to guest) and `reverse`.
fn number_ids(
    ids: impl Iterator<Item = u32>,
    owner: u32,
    first: u32,
    forward: &mut BTreeMap<u32, u32>,
    reverse: &mut BTreeMap<u32, u32>,
) {
    let sorted: BTreeSet<u32> = ids.filter(|&id| id != owner).collect();
    for (host, guest) in sorted.into_iter().zip(first..) {
        forward.insert(host, guest);
        reverse.insert(guest, host);
    }
}

impl UserMap {
    /// The minimal map: `uid` and `gid` (the server's own) are the guest's
    /// 0, and nothing else is mapped.
    #[must_use]
    pub fn owner(uid: u32, gid: u32) -> Self {
        let mut tables = Tables::default();
        tables.uids.insert(uid, 0);
        tables.gids.insert(gid, 0);
        tables.host_uids.insert(0, uid);
        tables.host_gids.insert(0, gid);
        Self {
            owner: (uid, gid),
            tables: Arc::new(tables),
        }
    }

    /// The minimal map for a server running as this process's user and
    /// group.
    #[must_use]
    pub fn of_this_process() -> Self {
        let (uid, gid) = crate::sys::current_user();
        Self::owner(uid, gid)
    }

    /// The full map of the host's users and groups.
    #[must_use]
    pub fn of_host(db: &HostDb) -> Self {
        let (uid, gid) = (db.owner().uid, db.owner_group().gid);
        let mut tables = Tables::default();
        tables.uids.insert(uid, 0);
        tables.gids.insert(gid, 0);
        tables.host_uids.insert(0, uid);
        tables.host_gids.insert(0, gid);
        number_ids(
            db.users.iter().skip(1).map(|user| user.uid),
            uid,
            MIN_HOST_UID,
            &mut tables.uids,
            &mut tables.host_uids,
        );
        number_ids(
            db.groups.iter().skip(1).map(|group| group.gid),
            gid,
            MIN_HOST_GID,
            &mut tables.gids,
            &mut tables.host_gids,
        );
        Self {
            owner: (uid, gid),
            tables: Arc::new(tables),
        }
    }

    /// The host user and group the guest's 0 is.
    #[must_use]
    pub fn host_owner(&self) -> (u32, u32) {
        self.owner
    }

    /// The guest's view of a host user (unknown ones pass through).
    #[must_use]
    pub fn guest_uid(&self, host: u32) -> u32 {
        self.tables.uids.get(&host).copied().unwrap_or(host)
    }

    /// The guest's view of a host group (unknown ones pass through).
    #[must_use]
    pub fn guest_gid(&self, host: u32) -> u32 {
        self.tables.gids.get(&host).copied().unwrap_or(host)
    }

    /// The host user behind a guest's, if the map has one.
    #[must_use]
    pub fn host_uid(&self, guest: u32) -> Option<u32> {
        self.tables.host_uids.get(&guest).copied()
    }

    /// The host group behind a guest's, if the map has one.
    #[must_use]
    pub fn host_gid(&self, guest: u32) -> Option<u32> {
        self.tables.host_gids.get(&guest).copied()
    }

    /// The prefix's new `passwd` and `group`, from their current contents
    /// (empty if missing) and the host's users (see the module
    /// documentation).
    #[must_use]
    pub fn prefix_files(&self, db: &HostDb, passwd: &[u8], group: &[u8]) -> (Vec<u8>, Vec<u8>) {
        (self.passwd(db, passwd), self.group(db, group))
    }

    fn passwd(&self, db: &HostDb, current: &[u8]) -> Vec<u8> {
        // The host users other than the owner, by name (the first listed).
        let mut by_name: BTreeMap<&[u8], &HostUser> = BTreeMap::new();
        for user in db.users.iter().skip(1) {
            by_name.entry(&user.name).or_insert(user);
        }
        let mut entries = Vec::new();
        let mut root = false;
        for mut user in lines(current).filter_map(PasswdEntry::parse) {
            if user.uid == 0 {
                root = true;
                user.name.clone_from(&db.owner().name);
            } else if user.uid >= MIN_HOST_UID {
                let Some(host) = by_name.remove(&user.name[..]) else {
                    continue;
                };
                user.uid = self.guest_uid(host.uid);
                user.gid = self.guest_gid(host.gid);
            }
            entries.push(user);
        }
        let mut added: Vec<PasswdEntry> = by_name
            .into_values()
            .map(|host| {
                PasswdEntry::new(
                    &host.name,
                    self.guest_uid(host.uid),
                    self.guest_gid(host.gid),
                )
            })
            .collect();
        added.sort_by(|a, b| (a.uid, &a.name).cmp(&(b.uid, &b.name)));
        entries.extend(added);
        if !root {
            entries.push(PasswdEntry::new(&db.owner().name, 0, 0));
        }
        let mut out = Vec::new();
        for entry in &entries {
            entry.render(&mut out);
        }
        out
    }

    fn group(&self, db: &HostDb, current: &[u8]) -> Vec<u8> {
        let mut by_name: BTreeMap<&[u8], &HostGroup> = BTreeMap::new();
        for group in db.groups.iter().skip(1) {
            by_name.entry(&group.name).or_insert(group);
        }
        let mut entries = Vec::new();
        let mut root = false;
        for mut group in lines(current).filter_map(GroupEntry::parse) {
            if group.gid == 0 {
                root = true;
                group.name.clone_from(&db.owner_group().name);
            } else if group.gid >= MIN_HOST_GID {
                let Some(host) = by_name.remove(&group.name[..]) else {
                    continue;
                };
                group.gid = self.guest_gid(host.gid);
                group.members.clone_from(&host.members);
            }
            entries.push(group);
        }
        let mut added: Vec<GroupEntry> = by_name
            .into_values()
            .map(|host| GroupEntry::new(&host.name, self.guest_gid(host.gid), host.members.clone()))
            .collect();
        added.sort_by(|a, b| (a.gid, &a.name).cmp(&(b.gid, &b.name)));
        entries.extend(added);
        if !root {
            entries.push(GroupEntry::new(
                &db.owner_group().name,
                0,
                vec![db.owner().name.clone()],
            ));
        }
        let mut out = Vec::new();
        for entry in &entries {
            entry.render(&mut out);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::{GroupEntry, HostDb, MIN_HOST_GID, MIN_HOST_UID, PasswdEntry, UserMap};

    const PASSWD: &[u8] = b"root:x:0:0:root:/root:/bin/bash\n\
        daemon:x:1:1:daemon:/usr/sbin:/usr/sbin/nologin\n\
        carlos:x:1000:1000:Carlos,,,:/home/carlos:/bin/bash\n\
        broken line\n\
        bob:x:1001:1001::/home/bob:/bin/sh\n\
        nobody:x:65534:65534:nobody:/nonexistent:/usr/sbin/nologin\n";
    const GROUP: &[u8] = b"root:x:0:\n\
        adm:x:4:syslog,carlos\n\
        carlos:x:1000:\n\
        bob:x:1001\n\
        users:x:100:carlos,bob\n";

    fn db() -> HostDb {
        HostDb::parse((1000, 1000), PASSWD, GROUP, b"fallback")
    }

    #[test]
    fn the_owner_is_the_guests_root_and_others_are_numbered_by_id() {
        let map = UserMap::of_host(&db());
        assert_eq!(map.guest_uid(1000), 0);
        assert_eq!(map.host_uid(0), Some(1000));
        // root 0, daemon 1, bob 1001, nobody 65534, in id order.
        assert_eq!(map.guest_uid(0), MIN_HOST_UID);
        assert_eq!(map.guest_uid(1), MIN_HOST_UID + 1);
        assert_eq!(map.guest_uid(1001), MIN_HOST_UID + 2);
        assert_eq!(map.guest_uid(65534), MIN_HOST_UID + 3);
        assert_eq!(map.host_uid(MIN_HOST_UID + 2), Some(1001));
        // Unknown ids: a host one passes through, a guest one has none.
        assert_eq!(map.guest_uid(4242), 4242);
        assert_eq!(map.host_uid(4242), None);
        // Groups: root 0, adm 4, users 100, bob 1001.
        assert_eq!(map.guest_gid(1000), 0);
        assert_eq!(map.guest_gid(0), MIN_HOST_GID);
        assert_eq!(map.guest_gid(4), MIN_HOST_GID + 1);
        assert_eq!(map.guest_gid(100), MIN_HOST_GID + 2);
        assert_eq!(map.host_gid(MIN_HOST_GID + 3), Some(1001));
    }

    #[test]
    fn the_minimal_map_maps_only_the_owner() {
        let users = UserMap::owner(1000, 100);
        assert_eq!(users.guest_uid(1000), 0);
        assert_eq!(users.guest_uid(5), 5);
        assert_eq!(users.host_uid(0), Some(1000));
        assert_eq!(users.host_uid(7), None);
        assert_eq!(users.guest_gid(100), 0);
        assert_eq!(users.host_gid(0), Some(100));
    }

    #[test]
    fn host_system_names_are_prefixed() {
        let db = db();
        assert_eq!(db.owner().name, b"carlos");
        assert_eq!(db.owner_group().name, b"carlos");
        assert!(db.users.iter().any(|u| u.name == b"host-root"));
        assert!(db.users.iter().any(|u| u.name == b"nobody"));
        assert!(db.groups.iter().any(|g| g.name == b"host-adm"));
    }

    #[test]
    fn an_owner_missing_from_passwd_is_still_root() {
        let db = HostDb::parse((1234, 1234), PASSWD, GROUP, b"me");
        assert_eq!(db.owner().name, b"me");
        let map = UserMap::of_host(&db);
        assert_eq!(map.guest_uid(1234), 0);
        // The host's root is not the guest's root.
        assert_eq!(map.guest_uid(0), MIN_HOST_UID);
    }

    #[test]
    fn a_duplicate_of_the_owners_id_does_not_take_0() {
        let passwd = b"carlos:x:1000:1000::/h:/s\ntwin:x:1000:1000::/h:/s\n";
        let db = HostDb::parse((1000, 1000), passwd, b"", b"x");
        let map = UserMap::of_host(&db);
        assert_eq!(map.guest_uid(1000), 0);
        assert_eq!(map.host_uid(MIN_HOST_UID), None);
    }

    #[test]
    fn a_fresh_prefix_gets_root_and_every_host_user() {
        let map = UserMap::of_host(&db());
        let (passwd, group) = map.prefix_files(&db(), b"", b"");
        let passwd = String::from_utf8(passwd).unwrap();
        let group = String::from_utf8(group).unwrap();
        assert_eq!(
            passwd,
            "host-root:x:2000:2000::/boot/home:/bin/bash\n\
             host-daemon:x:2001:1::/boot/home:/bin/bash\n\
             bob:x:2002:2003::/boot/home:/bin/bash\n\
             nobody:x:2003:65534::/boot/home:/bin/bash\n\
             carlos:x:0:0::/boot/home:/bin/bash\n"
        );
        assert_eq!(
            group,
            "host-root:x:2000:\n\
             host-adm:x:2001:syslog,carlos\n\
             host-users:x:2002:carlos,bob\n\
             bob:x:2003:\n\
             carlos:x:0:carlos\n"
        );
    }

    #[test]
    fn the_guests_own_entries_are_kept_and_host_ones_updated() {
        let map = UserMap::of_host(&db());
        let current = b"root:x:0:0:Root:/boot/home:/bin/zsh\n\
            sshd:x:100:100::/var:/bin/false\n\
            bob:x:2009:2009::/boot/home/bob:/bin/bash\n\
            gone:x:2010:2010::/boot/home:/bin/bash\n";
        let (passwd, _) = map.prefix_files(&db(), current, b"");
        let passwd = String::from_utf8(passwd).unwrap();
        let lines: Vec<&str> = passwd.lines().collect();
        assert_eq!(lines[0], "carlos:x:0:0:Root:/boot/home:/bin/zsh");
        assert_eq!(lines[1], "sshd:x:100:100::/var:/bin/false");
        assert_eq!(lines[2], "bob:x:2002:2003::/boot/home/bob:/bin/bash");
        assert!(!passwd.contains("gone"));
        assert_eq!(lines.iter().filter(|l| l.starts_with("bob:")).count(), 1);
        // No second root.
        assert_eq!(
            passwd
                .lines()
                .filter(|line| line.split(':').nth(2) == Some("0"))
                .count(),
            1,
            "{passwd}"
        );
        // Running again changes nothing.
        let (again, _) = map.prefix_files(&db(), passwd.as_bytes(), b"");
        assert_eq!(again, passwd.as_bytes());
    }

    #[test]
    fn hostile_lines_are_skipped() {
        assert_eq!(PasswdEntry::parse(b"a:x:-1:0:::"), None);
        assert_eq!(PasswdEntry::parse(b"a:x:99999999999:0:::"), None);
        assert_eq!(PasswdEntry::parse(b":x:1:1:::"), None);
        assert_eq!(PasswdEntry::parse(b"a:x:1:1::"), None);
        assert_eq!(GroupEntry::parse(b"g:x:"), None);
        assert_eq!(GroupEntry::parse(b"g:x:5").unwrap().members.len(), 0);
        assert_eq!(GroupEntry::parse(b"g:x:5:a,,b,").unwrap().members.len(), 2);
        let db = HostDb::parse((1, 1), b"\n\n:::\n\xff:x:1:1:::\n", b"\n", b"me");
        assert_eq!(db.owner().name, b"host-\xff");
        let db = HostDb::parse((1, 1), b"", b"", b"me");
        assert_eq!(db.owner().name, b"host-me");
    }
}
