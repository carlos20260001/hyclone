//! R2f's servercalls (ARCHITECTURE.md §23): the messaging service, system
//! notifications, node monitoring and the debugger calls, from this test
//! process as the guest and, for the messaging service, as the registrar,
//! which reads the commands the server writes into the first messaging
//! area's file. Each transcript must equal its golden file in
//! `tests/fixtures/transcripts/` (see `harness/mod.rs`); each sequence's
//! notes cite the kernel.
//!
//! Areas, ports and semaphores are named by order of appearance; a
//! notification is shown as its opcode and what it names (`self`, `the
//! other thread`, a node by order of appearance), not by id.

mod harness;

use std::{
    os::unix::fs::FileExt,
    thread,
    time::{Duration, Instant},
};

use harness::{Client, Context, Note, Transcript, address, address_mut, elsewhere, length, pid, tid};
use hyclone_proto::ServercallId as Call;


fn word(bytes: &[u8], at: usize) -> Option<i32> {
    Some(i32::from_ne_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// The integer fields and strings of a flat message (`KMessage`).
fn fields(bytes: &[u8]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let size = word(bytes, 4)
        .and_then(|s| usize::try_from(s).ok())
        .unwrap_or(0);
    let mut at = 28;
    while at + 20 <= size.min(bytes.len()) {
        let (Some(kind), Some(field_size)) = (word(bytes, at), word(bytes, at + 12)) else {
            break;
        };
        let Ok(field_size) = usize::try_from(field_size) else {
            break;
        };
        let header = usize::from(u16::from_ne_bytes([bytes[at + 16], bytes[at + 17]]));
        let name_end = bytes[at + 18..].iter().position(|&b| b == 0).unwrap_or(0);
        let name = String::from_utf8_lossy(&bytes[at + 18..at + 18 + name_end]).into_owned();
        let value = bytes.get(at + header..at + field_size).unwrap_or_default();
        let shown = match kind.cast_unsigned().to_be_bytes() {
            [b'L', b'O', b'N', b'G'] => word(value, 0).map(i64::from),
            [b'L', b'L', b'N', b'G'] => value
                .get(..8)
                .and_then(|v| v.try_into().ok())
                .map(i64::from_ne_bytes),
            _ => None,
        }
        .map_or_else(
            || {
                format!(
                    "{:?}",
                    String::from_utf8_lossy(value.get(4..).unwrap_or_default())
                )
            },
            |v| v.to_string(),
        );
        out.push((name, shown));
        if field_size == 0 {
            break;
        }
        at = (at + field_size).next_multiple_of(4);
    }
    out
}

/// The messages in the first area's file of `ctx`'s server (`area`),
/// each as its fields; waits up to 2 s for at least `wanted`.
fn sent(ctx: &Context, area: i64, wanted: usize) -> Vec<Vec<(String, String)>> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let mut messages = Vec::new();
        if let Ok(file) = std::fs::File::open(ctx.shm.join(area.to_string())) {
            let mut bytes = vec![0u8; 16384];
            if file.read_exact_at(&mut bytes, 0).is_ok() {
                let count = word(&bytes, 16).unwrap_or(0).clamp(0, 256);
                let mut at = usize::try_from(word(&bytes, 20).unwrap_or(0)).unwrap_or(0);
                for _ in 0..count {
                    let (Some(size), Some(next)) = (word(&bytes, at + 8), word(&bytes, at)) else {
                        break;
                    };
                    let size = usize::try_from(size).unwrap_or(0);
                    let data = bytes.get(at + 12..at + size).unwrap_or_default();
                    let targets = usize::try_from(word(data, 4).unwrap_or(0)).unwrap_or(0);
                    messages.push(fields(data.get(8 + targets * 8..).unwrap_or_default()));
                    at = usize::try_from(next).unwrap_or(0);
                }
            }
        }
        if messages.len() >= wanted || Instant::now() >= deadline {
            return messages;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// The notifications as the transcript shows them: each message's fields,
/// with thread and team ids named.
fn shown(t: &Transcript, messages: &[Vec<(String, String)>], other: i64) -> String {
    let name = |value: &str| match value.parse::<i64>() {
        Ok(v) if v == pid() => "self".to_owned(),
        Ok(v) if v == other => "the other thread".to_owned(),
        _ => value.to_owned(),
    };
    let _ = t;
    let parts: Vec<String> = messages
        .iter()
        .map(|m| {
            m.iter()
                .map(|(k, v)| format!("{k}={}", name(v)))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    format!("[{}]", parts.join("; "))
}

fn create_sem(g: &mut Client, name: &[u8]) -> i64 {
    g.call(Call::CreateSem, &[0, address(name), length(name)])
}

fn create_port(g: &mut Client, name: &[u8]) -> i64 {
    g.call(Call::CreatePort, &[16, address(name), length(name)])
}

fn system(ctx: &Context) -> Transcript {
    let mut t = Transcript::new();
    let mut g = Client::connect(&ctx.socket);
    let lock = create_sem(&mut g, b"msg lock");
    let counter = create_sem(&mut g, b"msg counter");
    t.status(
        "register_messaging_service with a bad semaphore",
        g.call(Call::RegisterMessagingService, &[lock, 999_999]),
    );
    let area = g.call(Call::RegisterMessagingService, &[lock, counter]);
    t.created("register_messaging_service", "area", area);
    t.status(
        "register_messaging_service again",
        g.call(Call::RegisterMessagingService, &[lock, counter]),
    );
    let port = create_port(&mut g, b"watcher");
    t.status(
        "start_watching_system, bad port",
        g.call(Call::StartWatchingSystem, &[-1, 0x1f, 999_999, 1]),
    );
    t.status(
        "start_watching_system, bad object",
        g.call(Call::StartWatchingSystem, &[-2, 0x1f, port, 1]),
    );
    t.status(
        "start_watching_system, bad flags",
        g.call(Call::StartWatchingSystem, &[-1, 0x20, port, 1]),
    );
    t.status(
        "start_watching_system, this team's threads",
        g.call(Call::StartWatchingSystem, &[pid(), 0x1c, port, 7]),
    );
    let name = b"renamed";
    let other = elsewhere(&ctx.socket, move |c| {
        let me = tid();
        c.call(Call::RenameThread, &[me, address(name), length(name)]);
        me
    });
    let messages = sent(ctx, area, 6);
    t.note("the thread notifications", shown(&t, &messages, other));
    // Every team's thread creations, from another thread of this team.
    t.status(
        "start_watching_system, every team's thread creations",
        g.call(Call::StartWatchingSystem, &[-1, 0x04, port, 9]),
    );
    let before = messages.len();
    let third = elsewhere(&ctx.socket, |_| tid());
    let later = sent(ctx, area, before + 4);
    t.note(
        "the creation seen by every team's listener",
        shown(&t, later.get(before..).unwrap_or_default(), third),
    );
    t.status(
        "stop_watching_system, another token",
        g.call(Call::StopWatchingSystem, &[pid(), 0x1c, port, 8]),
    );
    t.status(
        "stop_watching_system",
        g.call(Call::StopWatchingSystem, &[pid(), 0x1c, port, 7]),
    );
    t.status(
        "unregister_messaging_service",
        g.call(Call::UnregisterMessagingService, &[]),
    );
    t.status(
        "unregister_messaging_service again",
        g.call(Call::UnregisterMessagingService, &[]),
    );
    t
}

/// The steps of [`system`] checked against the kernel sources whose result
/// is not obvious, or where the C++ server answered otherwise. A note
/// marked "WRONG" holds the kernel's result in the golden file where the
/// Rust server answers otherwise: a known bug, failing until it is fixed.
const SYSTEM_NOTES: &[Note] = &[
    Note {
        step: "register_messaging_service with a bad semaphore",
        kernel: "messaging/MessagingService.cpp:MessagingService::RegisterService: the\n\
                 semaphore's get_sem_info fails, B_BAD_SEM_ID.",
    },
    Note {
        step: "register_messaging_service again",
        kernel: "MessagingService::RegisterService: a registered service is B_BAD_VALUE.",
    },
    Note {
        step: "start_watching_system, bad port",
        kernel: "WRONG: system_info.cpp:SystemNotificationService::StartListening checks\n\
                 only that the port id is not negative: B_OK. The Rust server:\n\
                 B_BAD_PORT_ID.",
    },
    Note {
        step: "start_watching_system, bad object",
        kernel: "StartListening: an object below -1 is B_BAD_VALUE.",
    },
    Note {
        step: "start_watching_system, bad flags",
        kernel: "StartListening: a flag outside B_WATCH_SYSTEM_ALL is B_BAD_VALUE.",
    },
    Note {
        step: "the thread notifications",
        kernel: "system_info.cpp:SystemNotificationService::EventOccurred turns\n\
                 THREAD_ADDED, THREAD_NAME_CHANGED and THREAD_REMOVED into opcodes 3, 5\n\
                 and 4 for the listeners of the thread's team, once each. C++ server: team\n\
                 and thread swapped (nothing heard), and each sent twice.",
    },
    Note {
        step: "the creation seen by every team's listener",
        kernel: "EventOccurred also adds the listeners of object -1, which asked for\n\
                 creations only; the deletion is the team listener's. C++ server: the team\n\
                 named as the thread, twice.",
    },
    Note {
        step: "stop_watching_system, another token",
        kernel: "SystemNotificationService::StopListening: no such listener,\n\
                 B_ENTRY_NOT_FOUND.",
    },
    Note {
        step: "unregister_messaging_service again",
        kernel: "MessagingService::UnregisterService: the caller is no longer the\n\
                 server team, B_BAD_VALUE.",
    },
];

fn nodes(ctx: &Context) -> Transcript {
    let mut t = Transcript::new();
    let mut g = Client::connect(&ctx.socket);
    let lock = create_sem(&mut g, b"msg lock");
    let counter = create_sem(&mut g, b"msg counter");
    let area = g.call(Call::RegisterMessagingService, &[lock, counter]);
    t.created("register_messaging_service", "area", area);
    let port = create_port(&mut g, b"watcher");
    t.status(
        "start_watching the mounts",
        g.call(Call::StartWatching, &[-1, -1, 0x10, port, 1]),
    );
    t.status(
        "stop_watching the mounts",
        g.call(Call::StopWatching, &[-1, -1, port, 1]),
    );
    t.status(
        "stop_watching again",
        g.call(Call::StopWatching, &[-1, -1, port, 1]),
    );
    t.status(
        "stop_notifying with nothing watched",
        g.call(Call::StopNotifying, &[port, 1]),
    );
    // A directory watched through its entry ref; a file made in it.
    std::fs::create_dir_all(ctx.scratch.join("watched")).unwrap();
    let path = b"/watched";
    let mut stat = [0u8; 128];
    let at_fdcwd = i64::from(haiku_abi::HAIKU_AT_FDCWD);
    t.status(
        "read_stat of the directory",
        g.call(
            Call::ReadStat,
            &[
                at_fdcwd,
                address(path),
                length(path),
                0,
                address_mut(&mut stat),
                i64::try_from(size_of::<haiku_abi::haiku_stat>()).unwrap(),
            ],
        ),
    );
    let dev = i64::from(i32::from_ne_bytes(stat[..4].try_into().unwrap()));
    let ino = i64::from_ne_bytes(stat[8..16].try_into().unwrap());
    t.status(
        "register_fd of the directory",
        g.call(
            Call::RegisterFd,
            &[77, at_fdcwd, address(path), length(path), 0],
        ),
    );
    t.status(
        "register_entry_ref of the directory",
        g.call(Call::RegisterEntryRef, &[dev, ino, 77]),
    );
    t.status(
        "start_watching the directory",
        g.call(Call::StartWatching, &[dev, ino, 0x08, port, 2]),
    );
    std::fs::write(ctx.scratch.join("watched/new"), b"x").unwrap();
    let messages = sent(ctx, area, 1);
    let mut shown_messages = Vec::new();
    for message in &messages {
        let parts: Vec<String> = message
            .iter()
            .map(|(k, v)| match k.as_str() {
                "device" if v.parse::<i64>().ok() == Some(dev) => {
                    "device=the directory's".to_owned()
                }
                "directory" if v.parse::<i64>().ok() == Some(ino) => "directory=it".to_owned(),
                "node" => format!(
                    "node={}",
                    t.seen("node", v.parse::<i64>().unwrap_or(-1) & i64::MAX)
                ),
                _ => format!("{k}={v}"),
            })
            .collect();
        shown_messages.push(parts.join(" "));
    }
    t.note("the creation", format!("[{}]", shown_messages.join("; ")));
    t.status("stop_notifying", g.call(Call::StopNotifying, &[port, 2]));
    t.status(
        "stop_notifying again",
        g.call(Call::StopNotifying, &[port, 2]),
    );
    t
}

/// The steps of [`nodes`] checked against the kernel sources whose result
/// is not obvious, or where the C++ server answered otherwise. A note
/// marked "WRONG" holds the kernel's result in the golden file where the
/// Rust server answers otherwise: a known bug, failing until it is fixed.
const NODES_NOTES: &[Note] = &[
    Note {
        step: "stop_notifying with nothing watched",
        kernel: "fs/node_monitor.cpp:NodeMonitorService::RemoveUserListeners: no listener\n\
                 removed, B_ENTRY_NOT_FOUND.",
    },
    Note {
        step: "stop_notifying again",
        kernel: "As above: B_ENTRY_NOT_FOUND.",
    },
];


fn debugger(ctx: &Context) -> Transcript {
    let mut t = Transcript::new();
    let mut g = Client::connect(&ctx.socket);
    let line = b"differential harness";
    t.status(
        "debug_output",
        g.call(Call::DebugOutput, &[address(line), length(line)]),
    );
    t.status(
        "debug_output of a bad address",
        g.call(Call::DebugOutput, &[16, 4]),
    );
    t.status(
        "install_default_debugger, bad port",
        g.call(Call::InstallDefaultDebugger, &[999_999]),
    );
    let port = create_port(&mut g, b"debugger");
    t.status(
        "install_default_debugger",
        g.call(Call::InstallDefaultDebugger, &[port]),
    );
    t.status(
        "install_team_debugger of no team",
        g.call(Call::InstallTeamDebugger, &[i64::from(i32::MAX - 7), port]),
    );
    let lock = create_sem(&mut g, b"write lock");
    let nub = create_port(&mut g, b"nub");
    t.status(
        "register_nub with no debugger",
        g.call(Call::RegisterNub, &[nub, tid(), lock]),
    );
    t
}

/// The steps of [`debugger`] checked against the kernel sources whose result
/// is not obvious, or where the C++ server answered otherwise. A note
/// marked "WRONG" holds the kernel's result in the golden file where the
/// Rust server answers otherwise: a known bug, failing until it is fixed.
const DEBUGGER_NOTES: &[Note] = &[
    Note {
        step: "install_team_debugger of no team",
        kernel: "debug/user_debugger.cpp:install_team_debugger: prepare_debugger_change\n\
                 finds no team, B_BAD_TEAM_ID.",
    },
];


#[test]
fn the_system_notifications_transcript_matches_its_golden() {
    harness::check("system_notifications", system, SYSTEM_NOTES);
}

#[test]
fn the_node_monitoring_transcript_matches_its_golden() {
    harness::check("node_monitoring", nodes, NODES_NOTES);
}

#[test]
fn the_debugger_calls_transcript_matches_its_golden() {
    harness::check("debugger_calls", debugger, DEBUGGER_NOTES);
}
