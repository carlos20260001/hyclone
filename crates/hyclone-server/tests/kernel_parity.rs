//! Behaviour the Rust server keeps as the system's kernel does, where the
//! kernel-behaviour suite (docs/tests/kernel-behaviour.md) found it
//! differing: each test cites the kernel function it follows. Run against
//! the Rust server only; this test process is the guest.

mod harness;

use std::{
    fs::File,
    os::fd::AsRawFd,
    process::{Command, Stdio},
};

use haiku_abi::{
    B_BAD_VALUE, B_BUSY, B_FILE_ERROR, B_NOT_ALLOWED, B_READ_AREA, B_WRITE_AREA, HAIKU_AT_FDCWD,
    haiku_area_info,
};
use harness::{Client, Context, Running, address, address_mut, length, zeroed};
use hyclone_proto::ServercallId as Call;

/// The checks share one server: a process names one tracer at a time
/// (`PR_SET_PTRACER`), so a second server could not read this process's
/// memory while the first runs.
#[test]
fn the_rust_server_follows_the_kernel() {
    let server = Running::start(
        std::path::Path::new(env!("CARGO_BIN_EXE_hyclone_server")),
        "kparity",
    );
    let context = server.context();
    node_locks(&context);
    clone_permission(&context);
}

fn status(code: i32) -> i64 {
    i64::from(code)
}

/// Registers this process's descriptor `fd` as a guest opening of `/boot`.
fn register(g: &mut Client, fd: i32) -> i64 {
    let path = b"/boot";
    g.call(
        Call::RegisterFd,
        &[
            i64::from(fd),
            i64::from(HAIKU_AT_FDCWD),
            address(path),
            length(path),
            1,
        ],
    )
}

/// `fs/vfs.cpp:common_lock_node`, `common_unlock_node`, `get_new_fd`,
/// `vfs_unlock_vnode_if_locked`.
fn node_locks(context: &Context) {
    let mut g = Client::connect(&context.socket);
    let path = context.scratch.join("locked");
    let first = File::create(&path).unwrap();
    let second = File::open(&path).unwrap();
    let third = File::open(&path).unwrap();
    let (a, b, c) = (first.as_raw_fd(), second.as_raw_fd(), third.as_raw_fd());
    assert_eq!(register(&mut g, a), 0, "open while unlocked");

    assert_eq!(g.call(Call::LockNode, &[a.into()]), 0, "lock");
    // Locked by any descriptor, this one included: B_BUSY.
    assert_eq!(g.call(Call::LockNode, &[a.into()]), status(B_BUSY));
    assert_eq!(g.call(Call::LockNode, &[b.into()]), status(B_BUSY));
    // No new descriptor for a locked node.
    assert_eq!(register(&mut g, c), status(B_BUSY), "open while locked");
    // Only the locking descriptor unlocks.
    assert_eq!(g.call(Call::UnlockNode, &[b.into()]), status(B_BAD_VALUE));
    assert_eq!(g.call(Call::UnlockNode, &[a.into()]), 0, "unlock");
    assert_eq!(g.call(Call::UnlockNode, &[a.into()]), status(B_BAD_VALUE));
    assert_eq!(register(&mut g, c), 0, "open after unlock");

    // A bad descriptor.
    assert_eq!(g.call(Call::LockNode, &[9999]), status(B_FILE_ERROR));
    assert_eq!(g.call(Call::UnlockNode, &[9999]), status(B_FILE_ERROR));

    // Closing the locking descriptor releases the lock.
    assert_eq!(g.call(Call::LockNode, &[b.into()]), 0, "lock again");
    assert_eq!(g.call(Call::UnregisterFd, &[b.into()]), 0, "close");
    assert_eq!(g.call(Call::LockNode, &[a.into()]), 0, "lock after close");
}

/// `vm/vm.cpp:vm_clone_area`: a team's own area need not be cloneable
/// (the guest shares it first: not shared yet is `B_BAD_VALUE`); another
/// team's must be, shared or not (`B_NOT_ALLOWED`).
fn clone_permission(context: &Context) {
    let mut g = Client::connect(&context.socket);
    let mut info: haiku_area_info = zeroed();
    harness::put(&mut info.name, b"plain");
    info.size = 0x1000;
    info.protection = (B_READ_AREA | B_WRITE_AREA).cast_unsigned();
    info.address = std::ptr::without_provenance_mut(0x5000_0000);
    let plain = g.call(Call::RegisterArea, &[address(&info), 0]);
    assert!(plain > 0, "register_area: {plain}");
    let mut path = [0u8; 512];
    assert_eq!(
        g.call(
            Call::GetSharedAreaPath,
            &[plain, address_mut(&mut path), 512]
        ),
        status(B_BAD_VALUE),
        "own area, not shared yet"
    );

    let mut child = Command::new("cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let child_pid = i64::from(child.id());
    assert_eq!(g.call(Call::Fork, &[child_pid]), 0, "fork");
    let mut cookie = 0u64;
    let mut copy: haiku_area_info = zeroed();
    let s = g.call(
        Call::GetNextAreaInfo,
        &[
            child_pid,
            address_mut(&mut cookie),
            address_mut(&mut copy),
            0,
        ],
    );
    assert_eq!(s, 0, "the child's copy");
    assert_eq!(
        g.call(
            Call::GetSharedAreaPath,
            &[i64::from(copy.area), address_mut(&mut path), 512]
        ),
        status(B_NOT_ALLOWED),
        "another team's area, not cloneable"
    );
    drop(child.stdin.take());
    let _ = child.wait();
}
