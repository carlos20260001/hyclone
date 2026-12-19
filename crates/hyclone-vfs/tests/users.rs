//! The prefix's `passwd` and `group` written from the user map, over a
//! temporary prefix.

use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

use hyclone_vfs::{HostDb, UserMap, Vfs, VfsPath, write_user_files};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hcusers-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn db() -> HostDb {
    HostDb::parse(
        (1000, 1000),
        b"root:x:0:0::/root:/bin/sh\ncarlos:x:1000:1000::/home/carlos:/bin/bash\nbob:x:1001:1001::/h:/s\n",
        b"root:x:0:\ncarlos:x:1000:\nbob:x:1001:\n",
        b"x",
    )
}

#[test]
fn a_fresh_prefix_gets_passwd_and_group() {
    let scratch = Scratch::new();
    let prefix = scratch.0.join("prefix");
    let db = db();
    let users = UserMap::of_host(&db);
    write_user_files(&prefix, &users, &db).unwrap();
    let etc = prefix.join("boot/system/etc");
    let passwd = fs::read_to_string(etc.join("passwd")).unwrap();
    assert_eq!(
        passwd,
        "host-root:x:2000:2000::/boot/home:/bin/bash\n\
         bob:x:2001:2001::/boot/home:/bin/bash\n\
         carlos:x:0:0::/boot/home:/bin/bash\n"
    );
    let group = fs::read_to_string(etc.join("group")).unwrap();
    assert_eq!(group, "host-root:x:2000:\nbob:x:2001:\ncarlos:x:0:carlos\n");
    // The VFS set-up takes user 0's home from it.
    let vfs = Vfs::standard(&prefix, users).unwrap();
    let home = VfsPath::parse(b"/boot/home/config").unwrap();
    assert!(vfs.read_stat(&VfsPath::root(), home, true).is_ok());
}

#[test]
fn guest_entries_stay_and_a_symlink_is_replaced_not_followed() {
    let scratch = Scratch::new();
    let prefix = scratch.0.join("prefix");
    let etc = prefix.join("boot/system/etc");
    fs::create_dir_all(&etc).unwrap();
    fs::write(
        etc.join("passwd"),
        "root:x:0:0:Root:/boot/home/me:/bin/zsh\nsshd:x:100:100::/var:/bin/false\n",
    )
    .unwrap();
    // `group` is a symlink to a host file outside the prefix.
    let outside = scratch.0.join("outside");
    fs::write(&outside, "host data\n").unwrap();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o600)).unwrap();
    symlink(&outside, etc.join("group")).unwrap();

    let db = db();
    write_user_files(&prefix, &UserMap::of_host(&db), &db).unwrap();
    let passwd = fs::read_to_string(etc.join("passwd")).unwrap();
    assert!(passwd.starts_with(
        "carlos:x:0:0:Root:/boot/home/me:/bin/zsh\nsshd:x:100:100::/var:/bin/false\n"
    ));
    assert_eq!(fs::read_to_string(&outside).unwrap(), "host data\n");
    assert!(
        !fs::symlink_metadata(etc.join("group"))
            .unwrap()
            .is_symlink()
    );
    assert!(
        fs::read_to_string(etc.join("group"))
            .unwrap()
            .contains("carlos:x:0:carlos\n")
    );
    // Written twice, the same.
    write_user_files(&prefix, &UserMap::of_host(&db), &db).unwrap();
    assert_eq!(fs::read_to_string(etc.join("passwd")).unwrap(), passwd);
}
