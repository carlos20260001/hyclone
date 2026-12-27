//! The port and semaphore servercalls (R2a, ARCHITECTURE.md §18): one
//! request sequence, from this test process as the guest, whose transcript
//! must equal the golden `tests/fixtures/transcripts/ports_and_semaphores.txt`
//! (see `harness/mod.rs`). [`NOTES`] cites the kernel for each step whose
//! result is not obvious, and for each where the C++ server differed.
//! Ids are named by order of appearance.

mod harness;

use std::{thread, time::Duration};

use haiku_abi::{
    B_ABSOLUTE_TIMEOUT, B_DO_NOT_RESCHEDULE, B_RELATIVE_TIMEOUT, B_TIMEOUT, haiku_port_info,
    haiku_port_message_info,
};
use harness::{
    Client, Context, Note, Transcript, address, address_mut, length, pid, system_time, word,
};
use hyclone_proto::ServercallId as Call;

/// The steps checked against the kernel sources whose result is not
/// obvious, or where the C++ server answered otherwise. A note marked
/// "WRONG" holds the kernel's result in the golden file where the Rust
/// server answers otherwise: a known bug, failing until it is fixed.
const NOTES: &[Note] = &[
    Note {
        step: "acquire_sem_etc: absolute in the past",
        kernel: "sem.cpp:switch_sem_etc: only a negative absolute timeout fails at once;\n\
                 1 us is waited for and times out (B_TIMED_OUT).",
    },
    Note {
        step: "acquire_sem_etc: B_CAN_INTERRUPT",
        kernel: "sem.cpp:_user_acquire_sem_etc adds B_CAN_INTERRUPT to every call, so the\n\
                 flag is accepted and a unit taken. C++ server: B_BAD_VALUE.",
    },
    Note {
        step: "acquire_sem_etc: 1 of 1, no wait",
        kernel: "sem.cpp:switch_sem_etc: the B_CAN_INTERRUPT step took a unit, so this\n\
                 one would block: B_WOULD_BLOCK. C++ server: B_OK.",
    },
    Note {
        step: "release_sem_etc: B_RELEASE_ALL",
        kernel: "sem.cpp:release_sem_etc: with B_RELEASE_ALL the count is net_count -\n\
                 count, 0 with no waiter: B_OK and no change. C++ server: B_BAD_VALUE.",
    },
    Note {
        step: "release_sem_etc: count 0",
        kernel: "sem.cpp:release_sem_etc: count <= 0 without B_RELEASE_ALL is B_BAD_VALUE.\n\
                 C++ server: B_OK.",
    },
    Note {
        step: "acquire_sem_etc: count 2^31",
        kernel: "sem.cpp:switch_sem_etc: the count is an int32, so 2^31 is negative:\n\
                 B_BAD_VALUE (count <= 0). C++ server: B_OK, adding units.",
    },
    Note {
        step: "get_sem_count: after the 2^31 acquire",
        kernel: "sem.cpp:get_sem_count: unchanged by the refused acquire. C++ server: 0.",
    },
    Note {
        step: "acquire_sem: blocked, released, deleted",
        kernel: "sem.cpp:uninit_sem_locked (from delete_sem_internal) unblocks the waiters\n\
                 with B_BAD_SEM_ID.",
    },
    Note {
        step: "create_port: capacity 4097",
        kernel: "port.cpp:create_port: queueLength above MAX_QUEUE_LENGTH (4096) is\n\
                 B_BAD_VALUE.",
    },
    Note {
        step: "find_port: with the NUL",
        kernel: "WRONG: port.cpp:_user_find_port copies the name with user_strlcpy, so it\n\
                 ends at its first NUL and \"mailbox\\0\" finds port0. The Rust server\n\
                 compares the whole length (B_NAME_NOT_FOUND), although create_port\n\
                 keeps a name up to its first NUL (hyclone-kernel port.rs).",
    },
    Note {
        step: "find_port: 40 bytes",
        kernel: "port.cpp:_user_find_port keeps B_OS_NAME_LENGTH - 1 bytes: 31 x, no such\n\
                 port.",
    },
    Note {
        step: "port_count: closed",
        kernel: "port.cpp:port_count: a closed port still counts its queued message.",
    },
    Note {
        step: "read_port: closed, queued",
        kernel: "port.cpp:read_port_etc: a closed port is B_BAD_PORT_ID only once empty.",
    },
    Note {
        step: "close_port: twice",
        kernel: "port.cpp:close_port only sets the capacity to 0: closing again is B_OK.\n\
                 C++ server: B_BAD_PORT_ID.",
    },
    Note {
        step: "get_port_message_info_etc",
        kernel: "port.cpp:writev_port_etc: sender and group are the writer's euid and\n\
                 egid, 0 for this team, which registered no ids.",
    },
    Note {
        step: "write_port from address 1 with size 0",
        kernel: "port.cpp:_user_write_port_etc: a buffer that is not NULL must pass\n\
                 IS_USER_ADDRESS whatever the size; 1 is below USER_BASE: B_BAD_ADDRESS.",
    },
    Note {
        step: "write_port: deleted, oversized",
        kernel: "WRONG: port.cpp:_user_write_port_etc refuses a buffer below USER_BASE\n\
                 (0x100000 on x86_64, IS_USER_ADDRESS) with B_BAD_ADDRESS before\n\
                 writev_port_etc looks at the port. The Rust server: B_BAD_PORT_ID.",
    },
    Note {
        step: "write_port: 256 KiB + 1 at a bad address",
        kernel: "WRONG: port.cpp:_user_write_port_etc: B_BAD_ADDRESS for address 8, below\n\
                 USER_BASE, before writev_port_etc checks PORT_MAX_MESSAGE_SIZE. The Rust\n\
                 server: B_BAD_VALUE (the size check), and the C++ server B_BAD_ADDRESS.",
    },
    Note {
        step: "read_port: blocked, written, deleted",
        kernel: "port.cpp:uninit_port wakes the reader with B_BAD_PORT_ID.",
    },
    Note {
        step: "get_next_port_info: walk",
        kernel: "WRONG: port.cpp:_get_next_port_info walks the team's port list by index:\n\
                 both ports, then B_BAD_PORT_ID, returning before it writes the cookie, so\n\
                 the cookie stays at 2 (_user_get_next_port_info copies it back\n\
                 unchanged). The Rust server ends with B_BAD_VALUE and cookie -1 (as the\n\
                 C++ server, which also missed the last port).",
    },
    Note {
        step: "get_next_port_info: no such team",
        kernel: "WRONG: port.cpp:_user_get_next_port_info: a NULL info is B_BAD_VALUE\n\
                 before the team is looked up. The Rust server: B_BAD_TEAM_ID.",
    },
    Note {
        step: "get_next_port_info: negative cookie",
        kernel: "WRONG: port.cpp:_get_next_port_info: no index matches -1, so\n\
                 B_BAD_PORT_ID. The Rust server: B_BAD_VALUE.",
    },
    Note {
        step: "find_port: twins",
        kernel: "port.cpp:find_port returns the first port sPortsByName.Lookup meets: in one\n\
                 bucket the newest, unless a resize reversed the chain (OpenHashTable.h:\n\
                 _Insert, _Resize). The kernel allows either twin, so this golden freezes\n\
                 a choice: the older, port3, the Rust server's rule (hyclone-server-core\n\
                 ipc.rs: find_port takes the first of port_names). The newer would be\n\
                 kernel-correct too; changing the rule means updating this step.",
    },
    Note {
        step: "find_port: twin after deleting the first",
        kernel: "port.cpp:delete_port removes only that port from sPortsByName: the twin is\n\
                 found. C++ server: B_NAME_NOT_FOUND.",
    },
    Note {
        step: "acquire_sem_etc: negative relative",
        kernel: "syscall_restart.h:syscall_restart_handle_timeout_pre keeps a timeout\n\
                 <= 0 relative; sem.cpp:switch_sem_etc then answers B_WOULD_BLOCK.\n\
                 C++ server: no reply.",
    },
];

fn port_info(t: &Transcript, info: &haiku_port_info) -> String {
    let name: Vec<u8> = info
        .name
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c.cast_unsigned())
        .collect();
    format!(
        "port {} team {} name {:?} capacity {} queued {} read {}",
        t.name("port", i64::from(info.port)),
        t.name("team", i64::from(info.team)),
        String::from_utf8_lossy(&name),
        info.capacity,
        info.queue_count,
        info.total_count
    )
}

/// The request sequence. Every step's result goes into the transcript.
#[expect(
    clippy::too_many_lines,
    reason = "one linear script reads best as one function"
)]
fn run(context: &Context) -> Transcript {
    let socket = context.socket.as_path();
    let mut t = Transcript::new();
    let mut g = Client::connect(socket);
    let relative = i64::from(B_RELATIVE_TIMEOUT);
    let absolute = i64::from(B_ABSOLUTE_TIMEOUT);
    let timeout = i64::from(B_TIMEOUT);

    // --- Semaphores
    let name = b"counter";
    let sem = g.call(Call::CreateSem, &[2, address(name), length(name)]);
    t.created("create_sem", "sem", sem);
    let mut count = -99i32;
    let s = g.call(Call::GetSemCount, &[sem, address_mut(&mut count)]);
    t.note("get_sem_count", format!("{} count {count}", word(s)));
    let s = g.call(Call::AcquireSemEtc, &[sem, 3, relative, 0]);
    t.status("acquire_sem_etc: 3 of 2, no wait", s);
    let s = g.call(Call::AcquireSemEtc, &[sem, 3, relative, 2000]);
    t.status("acquire_sem_etc: 3 of 2, 2 ms", s);
    let s = g.call(Call::AcquireSemEtc, &[sem, 3, absolute, 1]);
    t.status("acquire_sem_etc: absolute in the past", s);
    let s = g.call(
        Call::AcquireSemEtc,
        &[sem, 3, absolute, system_time() + 2000],
    );
    t.status("acquire_sem_etc: absolute 2 ms ahead", s);
    let s = g.call(Call::AcquireSemEtc, &[sem, 1, relative | absolute, 0]);
    t.status("acquire_sem_etc: both flags", s);
    let s = g.call(Call::AcquireSemEtc, &[sem, 1, 1, 0]);
    t.status("acquire_sem_etc: B_CAN_INTERRUPT", s);
    let s = g.call(Call::AcquireSemEtc, &[sem, 0, 0, 0]);
    t.status("acquire_sem_etc: count 0", s);
    let s = g.call(Call::AcquireSemEtc, &[sem + 1000, 1, 0, 0]);
    t.status("acquire_sem_etc: unknown id", s);
    let s = g.call(Call::AcquireSem, &[sem]);
    t.status("acquire_sem", s);
    let s = g.call(Call::AcquireSemEtc, &[sem, 1, relative, 0]);
    t.status("acquire_sem_etc: 1 of 1, no wait", s);
    let s = g.call(
        Call::ReleaseSemEtc,
        &[sem, 4, i64::from(B_DO_NOT_RESCHEDULE)],
    );
    t.status("release_sem_etc: 4", s);
    let s = g.call(Call::ReleaseSemEtc, &[sem, 1, 8]);
    t.status("release_sem_etc: B_RELEASE_ALL", s);
    let s = g.call(Call::ReleaseSemEtc, &[sem, 0, 0]);
    t.status("release_sem_etc: count 0", s);
    let s = g.call(Call::ReleaseSem, &[sem]);
    t.status("release_sem", s);
    let s = g.call(Call::GetSemCount, &[sem, address_mut(&mut count)]);
    t.note(
        "get_sem_count: after releases",
        format!("{} count {count}", word(s)),
    );
    let s = g.call(Call::AcquireSemEtc, &[sem, 1 << 31, relative, 0]);
    t.status("acquire_sem_etc: count 2^31", s);
    let s = g.call(Call::GetSemCount, &[sem, address_mut(&mut count)]);
    t.note(
        "get_sem_count: after the 2^31 acquire",
        format!("{} count {count}", word(s)),
    );
    let s = g.call(Call::GetSemCount, &[sem, 8]);
    t.status("get_sem_count: bad address", s);
    let s = g.call(Call::DeleteSem, &[sem]);
    t.status("delete_sem", s);
    let s = g.call(Call::AcquireSem, &[sem]);
    t.status("acquire_sem: deleted", s);
    let s = g.call(Call::ReleaseSem, &[sem]);
    t.status("release_sem: deleted", s);
    let s = g.call(Call::DeleteSem, &[sem]);
    t.status("delete_sem: twice", s);
    let s = g.call(Call::CreateSem, &[-1, 0, 0]);
    t.status("create_sem: negative count", s);
    let s = g.call(Call::CreateSem, &[1, 8, 4]);
    t.status("create_sem: bad name address", s);
    let unnamed = g.call(Call::CreateSem, &[1, 0, 0]);
    t.created("create_sem: no name", "sem", unnamed);
    let s = g.call(Call::DeleteSem, &[unnamed]);
    t.status("delete_sem: no name", s);

    // A waiter on another connection wakes on release, then on delete.
    let sem = g.call(Call::CreateSem, &[0, address(b"gate"), 4]);
    t.created("create_sem: gate", "sem", sem);
    let path = socket.to_owned();
    let waiter = thread::spawn(move || {
        let mut other = Client::connect(&path);
        let first = other.call(Call::AcquireSem, &[sem]);
        let second = other.call(Call::AcquireSem, &[sem]);
        (first, second)
    });
    thread::sleep(Duration::from_millis(50));
    g.call(Call::ReleaseSem, &[sem]);
    thread::sleep(Duration::from_millis(50));
    g.call(Call::DeleteSem, &[sem]);
    let (first, second) = waiter.join().unwrap();
    t.note(
        "acquire_sem: blocked, released, deleted",
        format!("{} {}", word(first), word(second)),
    );

    // --- Ports
    let s = g.call(Call::CreatePort, &[0, address(b"p"), 1]);
    t.status("create_port: capacity 0", s);
    let s = g.call(Call::CreatePort, &[4097, address(b"p"), 1]);
    t.status("create_port: capacity 4097", s);
    let s = g.call(Call::CreatePort, &[1, 8, 4]);
    t.status("create_port: bad name address", s);
    let name = b"mailbox";
    let port = g.call(Call::CreatePort, &[2, address(name), length(name)]);
    t.created("create_port", "port", port);
    let found = g.call(Call::FindPort, &[address(name), length(name)]);
    t.found("find_port", "port", found);
    let s = g.call(Call::FindPort, &[address(b"mail"), 4]);
    t.status("find_port: a prefix", s);
    let s = g.call(Call::FindPort, &[address(b"mailbox\0"), 8]);
    t.found("find_port: with the NUL", "port", s);
    let long = [b'x'; 40];
    let s = g.call(Call::FindPort, &[address(&long), 40]);
    t.status("find_port: 40 bytes", s);

    let write = |g: &mut Client, code: i64, data: &[u8], flags: i64, wait: i64| {
        g.call(
            Call::WritePortEtc,
            &[port, code, address(data), length(data), flags, wait],
        )
    };
    let s = write(&mut g, 7, b"hello", 0, 0);
    t.status("write_port", s);
    // A real buffer of no bytes: an empty literal's address is dangling
    // (1), below any user address (port.cpp:_user_write_port_etc).
    let s = write(&mut g, 8, &b"hello"[..0], 0, 0);
    t.status("write_port: empty", s);
    let s = g.call(Call::WritePortEtc, &[port, 8, 1, 0, 0, 0]);
    t.status("write_port from address 1 with size 0", s);
    let s = write(&mut g, 9, b"x", timeout, 0);
    t.status("write_port: full, no wait", s);
    let s = write(&mut g, 9, b"x", timeout, 1000);
    t.status("write_port: full, 1 ms", s);
    let s = g.call(Call::WritePortEtc, &[port, 9, 8, 4, timeout, 0]);
    t.status("write_port: full, bad buffer", s);
    let s = g.call(Call::PortCount, &[port]);
    t.status("port_count", s);
    let s = g.call(Call::PortBufferSizeEtc, &[port, 0, 0]);
    t.status("port_buffer_size_etc", s);

    // SAFETY: plain C structures; all zeroes is a valid value.
    let mut info: haiku_port_info = unsafe { std::mem::zeroed() };
    let s = g.call(Call::GetPortInfo, &[port, address_mut(&mut info)]);
    let text = port_info(&t, &info);
    t.note("get_port_info", format!("{} {text}", word(s)));
    let s = g.call(Call::GetPortInfo, &[port, 8]);
    t.status("get_port_info: bad address", s);

    // SAFETY: as above.
    let mut message: haiku_port_message_info = unsafe { std::mem::zeroed() };
    let size = i64::try_from(size_of::<haiku_port_message_info>()).unwrap();
    let s = g.call(
        Call::GetPortMessageInfoEtc,
        &[port, address_mut(&mut message), size - 1, 0, 0],
    );
    t.status("get_port_message_info_etc: short size", s);
    let s = g.call(
        Call::GetPortMessageInfoEtc,
        &[port, address_mut(&mut message), size, 0, 0],
    );
    t.note(
        "get_port_message_info_etc",
        format!(
            "{} size {} sender {} group {} team {}",
            word(s),
            message.size,
            message.sender,
            message.sender_group,
            t.name("team", i64::from(message.sender_team))
        ),
    );

    let mut code = 0i32;
    let mut buffer = [0u8; 3];
    let read = |g: &mut Client, flags: i64, buffer: &mut [u8; 3], code: &mut i32| {
        g.call(
            Call::ReadPortEtc,
            &[port, address_mut(code), address_mut(buffer), 3, flags, 0],
        )
    };
    let s = read(&mut g, 0, &mut buffer, &mut code);
    t.note(
        "read_port: short buffer",
        format!("{} code {code} {buffer:?}", word(s)),
    );
    let s = read(&mut g, 0, &mut buffer, &mut code);
    t.note(
        "read_port: empty message",
        format!("{} code {code}", word(s)),
    );
    let s = read(&mut g, timeout, &mut buffer, &mut code);
    t.status("read_port: nothing queued, no wait", s);
    let s = g.call(Call::PortBufferSizeEtc, &[port, timeout, 1000]);
    t.status("port_buffer_size_etc: nothing queued, 1 ms", s);

    let s = write(&mut g, 1, b"last", 0, 0);
    t.status("write_port: before close", s);
    let s = g.call(Call::ClosePort, &[port]);
    t.status("close_port", s);
    let s = g.call(Call::ClosePort, &[port]);
    t.status("close_port: twice", s);
    let s = write(&mut g, 1, b"more", 0, 0);
    t.status("write_port: closed", s);
    let s = g.call(Call::PortCount, &[port]);
    t.status("port_count: closed", s);
    let s = read(&mut g, 0, &mut buffer, &mut code);
    t.note(
        "read_port: closed, queued",
        format!("{} code {code}", word(s)),
    );

    let s = g.call(Call::SetPortOwner, &[port, pid()]);
    t.status("set_port_owner: self", s);
    let s = g.call(Call::SetPortOwner, &[port, pid() + 1_000_000]);
    t.status("set_port_owner: no such team", s);
    let s = g.call(Call::DeletePort, &[port]);
    t.status("delete_port", s);
    let s = g.call(Call::PortCount, &[port]);
    t.status("port_count: deleted", s);
    let s = g.call(Call::DeletePort, &[port]);
    t.status("delete_port: twice", s);
    let s = g.call(Call::FindPort, &[address(name), length(name)]);
    t.status("find_port: deleted", s);
    let s = g.call(Call::SetPortOwner, &[port, pid()]);
    t.status("set_port_owner: deleted", s);

    let s = g.call(Call::WritePortEtc, &[port, 1, 8, 256 * 1024 + 1, 0, 0]);
    t.status("write_port: deleted, oversized", s);
    let big = g.call(Call::CreatePort, &[1, address(b"big"), 3]);
    t.created("create_port: big", "port", big);
    let s = g.call(Call::WritePortEtc, &[big, 1, 8, 256 * 1024 + 1, 0, 0]);
    t.status("write_port: 256 KiB + 1 at a bad address", s);
    g.call(Call::DeletePort, &[big]);

    // A reader on another connection wakes on write, then on delete.
    let port = g.call(Call::CreatePort, &[1, address(b"wake"), 4]);
    t.created("create_port: wake", "port", port);
    let path = socket.to_owned();
    let reader = thread::spawn(move || {
        let mut other = Client::connect(&path);
        let mut code = 0i32;
        let mut buffer = [0u8; 8];
        let first = other.call(
            Call::ReadPortEtc,
            &[
                port,
                address_mut(&mut code),
                address_mut(&mut buffer),
                8,
                0,
                0,
            ],
        );
        let second = other.call(
            Call::ReadPortEtc,
            &[
                port,
                address_mut(&mut code),
                address_mut(&mut buffer),
                8,
                0,
                0,
            ],
        );
        (first, code, second)
    });
    thread::sleep(Duration::from_millis(50));
    g.call(Call::WritePortEtc, &[port, 42, address(b"hi"), 2, 0, 0]);
    thread::sleep(Duration::from_millis(50));
    g.call(Call::DeletePort, &[port]);
    let (first, code, second) = reader.join().unwrap();
    t.note(
        "read_port: blocked, written, deleted",
        format!("{} code {code} {}", word(first), word(second)),
    );

    // The team walk over consecutive ports.
    let a = g.call(Call::CreatePort, &[1, address(b"walk"), 4]);
    let b = g.call(Call::CreatePort, &[1, address(b"walk"), 4]);
    t.created("create_port: walk a", "port", a);
    t.created("create_port: walk b", "port", b);
    let mut cookie = 0i32;
    let mut walked = Vec::new();
    for _ in 0..8 {
        // SAFETY: as above.
        let mut info: haiku_port_info = unsafe { std::mem::zeroed() };
        let s = g.call(
            Call::GetNextPortInfo,
            &[pid(), address_mut(&mut cookie), address_mut(&mut info)],
        );
        if s != 0 {
            walked.push(format!("end {} cookie {cookie}", word(s)));
            break;
        }
        walked.push(t.name("port", i64::from(info.port)));
    }
    t.note("get_next_port_info: walk", walked.join(", "));
    let s = g.call(
        Call::GetNextPortInfo,
        &[pid() + 1_000_000, address_mut(&mut cookie), 0],
    );
    t.status("get_next_port_info: no such team", s);
    cookie = -1;
    let s = g.call(
        Call::GetNextPortInfo,
        &[pid(), address_mut(&mut cookie), address_mut(&mut info)],
    );
    t.status("get_next_port_info: negative cookie", s);

    // Same-named ports: the first is found; then the twin.
    let s = g.call(Call::FindPort, &[address(b"walk"), 4]);
    t.found("find_port: twins", "port", s);
    g.call(Call::DeletePort, &[a]);
    let s = g.call(Call::FindPort, &[address(b"walk"), 4]);
    t.found("find_port: twin after deleting the first", "port", s);

    // Last, on a connection of its own: the C++ server never answers this
    // one, and the harness's reconnect after it ends the C++ team.
    let path = socket.to_owned();
    let negative = thread::spawn(move || {
        let mut other = Client::connect(&path);
        let sem = other.call(Call::CreateSem, &[0, 0, 0]);
        other.call(Call::AcquireSemEtc, &[sem, 1, relative, -5])
    })
    .join()
    .unwrap();
    t.status("acquire_sem_etc: negative relative", negative);
    t
}

#[test]
fn the_ports_and_semaphores_transcript_matches_its_golden() {
    harness::check("ports_and_semaphores", run, NOTES);
}
