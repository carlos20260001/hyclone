//! The image, team and thread servercalls (R2c, ARCHITECTURE.md §20):
//! request sequences, from this test process as the guest (each connection
//! one of its threads), whose transcripts must equal their golden files in
//! `tests/fixtures/transcripts/` (see `harness/mod.rs`); each sequence's
//! notes cite the kernel.
//!
//! Image ids are named by order of registration, threads by role (`main`
//! is the test's own thread), teams as `self`, `server` and `child`.
//! Values the host decides (thread and image counts from `/proc`, times)
//! are left out, or kept in steps of their own.

mod harness;
#[path = "../../hyclone-server-core/tests/stops/mod.rs"]
mod stops;

use std::{
    path::{Path, PathBuf},
    sync::mpsc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use haiku_abi::{
    B_ABSOLUTE_TIMEOUT, B_NO_MEMORY, B_RELATIVE_TIMEOUT, haiku_extended_image_info,
    haiku_image_info, haiku_image_type_B_APP_IMAGE, haiku_image_type_B_LIBRARY_IMAGE,
    haiku_team_info, haiku_thread_info, haiku_thread_state_B_THREAD_SUSPENDED, user_thread,
};
use harness::{
    Client, Context, Note, Transcript, address, address_mut, length, pid, put, size_word, text,
    tid, word, zeroed,
};
use hyclone_proto::ServercallId as Call;

/// The steps of [`images`] checked against the kernel sources whose result
/// is not obvious, or where the C++ server answered otherwise. A note
/// marked "WRONG" holds the kernel's result in the golden file where the
/// Rust server answers otherwise: a known bug, failing until it is fixed.
/// Cookies are checked too: the kernel's walks give each its value, and
/// leave it unchanged when they fail.
const IMAGES_NOTES: &[Note] = &[
    Note {
        step: "get_image_info: short size",
        kernel: "WRONG: image.cpp:_user_get_image_info refuses only a size above\n\
                 sizeof(image_info) and copies the size asked for: B_OK. The Rust server:\n\
                 B_BAD_VALUE.",
    },
    Note {
        step: "get_image_info: unknown id",
        kernel: "WRONG: image.cpp:_get_image_info: an unknown id is B_ENTRY_NOT_FOUND.\n\
                 The Rust server: B_BAD_VALUE.",
    },
    Note {
        step: "get_image_info: -1",
        kernel: "WRONG: as for an unknown id, B_ENTRY_NOT_FOUND.",
    },
    Note {
        step: "get_next_image_info: team 0",
        kernel: "image.cpp:_get_next_image_info: team 0 is B_CURRENT_TEAM.\n\
                 WRONG: image.cpp:_get_next_image_info ends the walk with B_ENTRY_NOT_FOUND;\n\
                 the Rust server ends it with B_BAD_VALUE.\n\
                 WRONG: the cookie is the index of the next image (image.cpp:\n\
                 _get_next_image_info, (*cookie)++), unchanged at the end; the Rust server\n\
                 writes the next image's id, then -1.",
    },
    Note {
        step: "get_next_image_info: self",
        kernel: "WRONG: image.cpp:_get_next_image_info ends the walk with B_ENTRY_NOT_FOUND;\n\
                 the Rust server ends it with B_BAD_VALUE.\n\
                 WRONG: the cookie is the index of the next image (image.cpp:\n\
                 _get_next_image_info, (*cookie)++), unchanged at the end; the Rust server\n\
                 writes the next image's id, then -1.",
    },
    Note {
        step: "get_next_image_info: unknown team",
        kernel: "WRONG: image.cpp:_get_next_image_info: Team::Get fails, B_BAD_TEAM_ID (on\n\
                 the system team 1 is the kernel's; here there is none). The Rust server:\n\
                 B_BAD_VALUE.",
    },
    Note {
        step: "get_next_image_info: short size",
        kernel: "WRONG: image.cpp:_user_get_next_image_info refuses only a size above\n\
                 sizeof(image_info): B_OK. The Rust server: B_BAD_VALUE.",
    },
    Note {
        step: "get_next_image_info: cookie -1",
        kernel: "WRONG: image.cpp:_get_next_image_info: no image at index -1,\n\
                 B_ENTRY_NOT_FOUND. The Rust server: B_BAD_VALUE.",
    },
    Note {
        step: "get_next_image_info: cookie past the end",
        kernel: "WRONG: as for cookie -1, B_ENTRY_NOT_FOUND.",
    },
    Note {
        step: "unregister_image: twice",
        kernel: "WRONG: image.cpp:unregister_image: an id the team does not have is\n\
                 B_ENTRY_NOT_FOUND. The Rust server: B_BAD_VALUE; the C++ server: B_OK.",
    },
    Note {
        step: "image_relocated: unregistered",
        kernel: "image.cpp:_user_image_relocated returns nothing and only logs an unknown\n\
                 id; the servercall's status is the server's own. C++ server: B_OK.",
    },
    Note {
        step: "get_image_info: unregistered",
        kernel: "WRONG: image.cpp:_get_image_info: B_ENTRY_NOT_FOUND.",
    },
    Note {
        step: "get_next_image_info: after unregistering",
        kernel: "WRONG: image.cpp:_get_next_image_info ends the walk with B_ENTRY_NOT_FOUND;\n\
                 the Rust server ends it with B_BAD_VALUE.\n\
                 WRONG: the cookie is the index of the next image (image.cpp:\n\
                 _get_next_image_info, (*cookie)++), unchanged at the end; the Rust server\n\
                 writes the next image's id, then -1.",
    },
    Note {
        step: "get_next_image_info: with the second app",
        kernel: "image.cpp:register_image appends to the team's image_list, and ids are\n\
                 not reused: registration order. C++ server: reused id 0, newest first.\n\
                 WRONG: image.cpp:_get_next_image_info ends the walk with B_ENTRY_NOT_FOUND;\n\
                 the Rust server ends it with B_BAD_VALUE.\n\
                 WRONG: the cookie is the index of the next image (image.cpp:\n\
                 _get_next_image_info, (*cookie)++), unchanged at the end; the Rust server\n\
                 writes the next image's id, then -1.",
    },
    Note {
        step: "wait_for_app_load: after a failure",
        kernel: "team.cpp:load_image_internal returns the result the child passed to\n\
                 image.cpp:notify_loading_app. C++ server: B_OK.",
    },
    Note {
        step: "wait_for_app_load: the poster, another team waiting",
        kernel: "image.cpp:notify_loading_app wakes only the poster's own team->loading_info,\n\
                 set by its parent: another team never takes it. C++ server: gave it to\n\
                 whichever team waited first.",
    },
    Note {
        step: "wait_for_app_load: another team",
        kernel: "As above: another team's wait is not woken. C++ server: B_OK.",
    },
];

/// The steps of [`teams_and_threads`] checked against the kernel sources whose result
/// is not obvious, or where the C++ server answered otherwise. A note
/// marked "WRONG" holds the kernel's result in the golden file where the
/// Rust server answers otherwise: a known bug, failing until it is fixed.
/// Cookies are checked too: the kernel's walks give each its value, and
/// leave it unchanged when they fail.
const TEAMS_NOTES: &[Note] = &[
    Note {
        step: "get_next_team_info: walk",
        kernel: "WRONG: team.cpp:_get_next_team_info walks ids upwards (the lower id\n\
                 first), sets *cookie = ++slot (the id + 1), and ends with B_BAD_TEAM_ID,\n\
                 again on the next call, before _user_get_next_team_info copies the cookie\n\
                 back: unchanged. The Rust server: the server first with cookie -2, the\n\
                 end B_BAD_VALUE with cookie -1.",
    },
    Note {
        step: "get_thread_info: stack",
        kernel: "thread.cpp:fill_thread_info reports the stack the thread was given: here\n\
                 the one it registered. C++ server: one from /proc.",
    },
    Note {
        step: "get_thread_info: long name",
        kernel: "thread.cpp:rename_thread keeps B_OS_NAME_LENGTH - 1 bytes.",
    },
    Note {
        step: "get_next_thread_info: walk",
        kernel: "thread.cpp:_get_next_thread_info: the main thread first, the cookie the\n\
                 thread's id, B_BAD_VALUE past the last. WRONG: the kernel leaves the\n\
                 cookie at the last thread's id (it returns before writing it); the Rust\n\
                 server sets it to -1.",
    },
    Note {
        step: "get_next_thread_info: cookie -1",
        kernel: "WRONG: thread.cpp:_get_next_thread_info: no thread has id -1, so it takes\n\
                 the thread with the next greater id: B_OK. The Rust server: B_BAD_VALUE.\n\
                 (The test sets the cookie to -1 itself.)",
    },
    Note {
        step: "get_next_thread_info: unknown team",
        kernel: "WRONG: thread.cpp:_get_next_thread_info: Team::GetAndLock fails,\n\
                 B_BAD_VALUE. The Rust server: B_BAD_TEAM_ID.",
    },
    Note {
        step: "set_thread_priority: 121",
        kernel: "WRONG: thread.cpp:thread_set_thread_priority clamps to\n\
                 THREAD_MAX_SET_PRIORITY (120) and returns the old priority\n\
                 (scheduler.cpp:scheduler_set_thread_priority), here 0. The Rust server:\n\
                 B_BAD_VALUE.",
    },
    Note {
        step: "set_thread_priority: -1",
        kernel: "WRONG: clamped to THREAD_MIN_SET_PRIORITY (1); the old priority, 120.\n\
                 The Rust server: B_BAD_VALUE.",
    },
    Note {
        step: "set_thread_priority: unknown thread",
        kernel: "thread.cpp:thread_set_thread_priority: B_BAD_THREAD_ID.",
    },
    Note {
        step: "set_thread_priority: 15",
        kernel: "WRONG: the old priority, 1. The Rust server: B_OK.",
    },
    Note {
        step: "set_thread_priority: 110, real time",
        kernel: "WRONG: the old priority, 15. The Rust server: B_OK.",
    },
    Note {
        step: "set_thread_priority: another thread",
        kernel: "thread.cpp:thread_set_thread_priority returns the other thread's old\n\
                 priority, 0, which the Rust server's B_OK equals.",
    },
    Note {
        step: "set_thread_priority: 10",
        kernel: "WRONG: the old priority, 110. The Rust server: B_OK.",
    },
    Note {
        step: "get_thread_info: after priorities",
        kernel: "WRONG: thread.cpp:fill_thread_info reports thread->priority, 10. The Rust\n\
                 server: 0.",
    },
    Note {
        step: "get_thread_info: second after priorities",
        kernel: "WRONG: as above, 5. The Rust server: 0.",
    },
];

/// The steps of [`waits`] checked against the kernel sources whose result
/// is not obvious, or where the C++ server answered otherwise. A note
/// marked "WRONG" holds the kernel's result in the golden file where the
/// Rust server answers otherwise: a known bug, failing until it is fixed.
/// Cookies are checked too: the kernel's walks give each its value, and
/// leave it unchanged when they fail.
const WAITS_NOTES: &[Note] = &[
    Note {
        step: "suspend_thread: another thread",
        kernel: "WRONG: thread.cpp:suspend_thread (thread_suspend_thread) stops another\n\
                 thread of the team too: B_OK. The Rust server: ENOSYS (not implemented).",
    },
    Note {
        step: "wait_for_resume: suspended itself, before resume_thread",
        kernel: "thread.cpp:thread_suspend_thread on the caller stops it until\n\
                 resume_thread. C++ server: only changed the reported state.",
    },
    Note {
        step: "resume_thread: the sleeper",
        kernel: "thread.cpp:thread_resume_thread: the sleeper is still suspended, B_OK.\n\
                 C++ server: B_BAD_THREAD_ID, the thread having left.",
    },
    Note {
        step: "send_data: 64 KiB + 1 at a bad address",
        kernel: "WRONG: thread.cpp:_user_send_data refuses address 8, below USER_BASE\n\
                 (IS_USER_ADDRESS), with B_BAD_ADDRESS before send_data_etc checks\n\
                 THREAD_MAX_MESSAGE_SIZE. The Rust server: B_NO_MEMORY; the C++ server:\n\
                 B_BAD_ADDRESS.",
    },
    Note {
        step: "send_data: address 0x1, size 0",
        kernel: "thread.cpp:_user_send_data checks the address (buffer != NULL &&\n\
                 !IS_USER_ADDRESS(buffer)) before send_data_etc looks at the size:\n\
                 B_BAD_ADDRESS, even for an empty message.",
    },
    Note {
        step: "block_thread: unblocked already",
        kernel: "thread.cpp:_user_block_thread returns a wait_status already <= 0 at\n\
                 once.",
    },
    Note {
        step: "block_thread: relative 0",
        kernel: "syscall_restart.h keeps a relative 0; thread.cpp:\n\
                 thread_block_with_timeout times out at once: B_TIMED_OUT.",
    },
];

/// The steps of [`exec_and_fork`] checked against the kernel sources, as
/// [`IMAGES_NOTES`].
const EXEC_NOTES: &[Note] = &[
    Note {
        step: "get_next_image_info: the new image",
        kernel: "WRONG: team.cpp:exec_team drops the old images, and\n\
                 image.cpp:_get_next_image_info ends with B_ENTRY_NOT_FOUND. The Rust\n\
                 server: B_BAD_VALUE.",
    },
    Note {
        step: "wait_for_fork_unlock: no fork",
        kernel: "No kernel call: team.cpp:fork_team copies the team before the child\n\
                 runs, so no child waits. That no answer comes has no event to wait on:\n\
                 the step is bounded by the harness's REPLY_WAIT (5 s).",
    },
];

/// A connection on a new thread of this process (a new guest thread),
/// which runs `body`; its thread id is returned at once, before `body`
/// runs.
fn spawn<R: Send + 'static>(
    socket: &Path,
    body: impl FnOnce(&mut Client) -> R + Send + 'static,
) -> (i64, JoinHandle<R>) {
    let socket = socket.to_owned();
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut client = Client::connect(&socket);
        tx.send(tid()).unwrap();
        body(&mut client)
    });
    (rx.recv().unwrap(), handle)
}

/// A connection on a new thread that stays until the sender is dropped.
fn parked(socket: &Path) -> (i64, mpsc::Sender<()>, JoinHandle<()>) {
    let (stop, stopped) = mpsc::channel::<()>();
    let (tid, handle) = spawn(socket, move |_| {
        let _ = stopped.recv();
    });
    (tid, stop, handle)
}

/// Whether `handle` is still running after a while: a wait that has not
/// returned.
fn still_waiting<R>(handle: &JoinHandle<R>) -> String {
    thread::sleep(Duration::from_millis(200));
    if handle.is_finished() {
        "returned".to_owned()
    } else {
        "waiting".to_owned()
    }
}

fn register_image(g: &mut Client, kind: u32, name: &[u8]) -> i64 {
    let mut info: haiku_extended_image_info = zeroed();
    info.basic_info.type_ = kind;
    info.basic_info.text_size = 4096;
    info.basic_info.data_size = 512;
    put(&mut info.basic_info.name, name);
    g.call(
        Call::RegisterImage,
        &[address(&info), size_word::<haiku_extended_image_info>()],
    )
}

fn describe_image(t: &Transcript, info: &haiku_image_info) -> String {
    format!(
        "{} type {} text {} data {} name {}",
        t.name("image", i64::from(info.id)),
        info.type_,
        info.text_size,
        info.data_size,
        text(&info.name)
    )
}

/// `team`'s images through `get_next_image_info`, recorded.
fn walk_images(t: &mut Transcript, g: &mut Client, label: &'static str, team: i64) {
    let mut cookie = 0i32;
    let mut walked = Vec::new();
    for _ in 0..8 {
        let mut info: haiku_image_info = zeroed();
        let s = g.call(
            Call::GetNextImageInfo,
            &[
                team,
                address_mut(&mut cookie),
                address_mut(&mut info),
                size_word::<haiku_image_info>(),
            ],
        );
        if s != 0 {
            walked.push(format!("end {} cookie {cookie}", word(s)));
            break;
        }
        walked.push(format!("{} cookie {cookie}", describe_image(t, &info)));
    }
    t.note(label, walked.join("; "));
}

/// Images and the app-load notification.
fn images(context: &Context) -> Transcript {
    let mut t = Transcript::new();
    let mut g = Client::connect(&context.socket);
    let image_size = size_word::<haiku_image_info>();

    let s = g.call(Call::RegisterImage, &[0, 8]);
    t.status("register_image: wrong size", s);
    let s = g.call(
        Call::RegisterImage,
        &[8, size_word::<haiku_extended_image_info>()],
    );
    t.status("register_image: bad address", s);
    let app = register_image(&mut g, haiku_image_type_B_APP_IMAGE, b"/bin/app");
    t.created("register_image: app", "image", app);
    let lib = register_image(&mut g, haiku_image_type_B_LIBRARY_IMAGE, b"/lib/libroot.so");
    t.created("register_image: library", "image", lib);

    let mut info: haiku_image_info = zeroed();
    let s = g.call(
        Call::GetImageInfo,
        &[lib, address_mut(&mut info), image_size],
    );
    let shown = describe_image(&t, &info);
    t.note("get_image_info", format!("{} {shown}", word(s)));
    for (label, id, at, size) in [
        (
            "get_image_info: short size",
            lib,
            address_mut(&mut info),
            image_size - 1,
        ),
        (
            "get_image_info: unknown id",
            999,
            address_mut(&mut info),
            image_size,
        ),
        ("get_image_info: -1", -1, address_mut(&mut info), image_size),
        ("get_image_info: bad address", lib, 8, image_size),
    ] {
        let s = g.call(Call::GetImageInfo, &[id, at, size]);
        t.status(label, s);
    }

    walk_images(&mut t, &mut g, "get_next_image_info: team 0", 0);
    walk_images(&mut t, &mut g, "get_next_image_info: self", pid());
    walk_images(&mut t, &mut g, "get_next_image_info: unknown team", 1);
    let mut cookie = 0i32;
    let s = g.call(
        Call::GetNextImageInfo,
        &[
            0,
            address_mut(&mut cookie),
            address_mut(&mut info),
            image_size - 1,
        ],
    );
    t.status("get_next_image_info: short size", s);
    let s = g.call(
        Call::GetNextImageInfo,
        &[0, 8, address_mut(&mut info), image_size],
    );
    t.status("get_next_image_info: bad cookie", s);
    let s = g.call(
        Call::GetNextImageInfo,
        &[0, address_mut(&mut cookie), 8, image_size],
    );
    t.status("get_next_image_info: bad info", s);
    for (label, start) in [
        ("get_next_image_info: cookie -1", -1),
        ("get_next_image_info: cookie past the end", 500),
    ] {
        cookie = start;
        let s = g.call(
            Call::GetNextImageInfo,
            &[
                0,
                address_mut(&mut cookie),
                address_mut(&mut info),
                image_size,
            ],
        );
        t.note(label, format!("{} cookie {cookie}", word(s)));
    }

    // A relocated library tells no one; an unregistered image is gone.
    let s = g.call(Call::ImageRelocated, &[lib]);
    t.status("image_relocated: library", s);
    let s = g.call(Call::UnregisterImage, &[app]);
    t.status("unregister_image", s);
    let s = g.call(Call::UnregisterImage, &[app]);
    t.status("unregister_image: twice", s);
    let s = g.call(Call::ImageRelocated, &[app]);
    t.status("image_relocated: unregistered", s);
    let s = g.call(
        Call::GetImageInfo,
        &[app, address_mut(&mut info), image_size],
    );
    t.status("get_image_info: unregistered", s);
    walk_images(
        &mut t,
        &mut g,
        "get_next_image_info: after unregistering",
        0,
    );
    let second = register_image(&mut g, haiku_image_type_B_APP_IMAGE, b"/bin/second");
    t.created("register_image: after unregistering", "image", second);
    walk_images(
        &mut t,
        &mut g,
        "get_next_image_info: with the second app",
        0,
    );

    // The app image relocated: a parent waiting on another thread hears.
    let (_, parent) = spawn(&context.socket, |parent| {
        parent.call(Call::WaitForAppLoad, &[pid()])
    });
    thread::sleep(Duration::from_millis(100));
    let s = g.call(Call::ImageRelocated, &[second]);
    t.status("image_relocated: app", s);
    t.status(
        "wait_for_app_load: woken by image_relocated",
        parent.join().unwrap(),
    );

    // A failure notified, then collected (once).
    let s = g.call(Call::NotifyLoadingApp, &[i64::from(B_NO_MEMORY)]);
    t.status("notify_loading_app: failure", s);
    let s = g.call(Call::WaitForAppLoad, &[pid()]);
    t.status("wait_for_app_load: after a failure", s);
    let start = Instant::now();
    let s = g.call(Call::WaitForAppLoad, &[pid()]);
    t.note(
        "wait_for_app_load: nothing left",
        format!(
            "{} after 2 s {}",
            word(s),
            start.elapsed() >= Duration::from_secs(2)
        ),
    );
    let s = g.call(Call::NotifyLoadingApp, &[0]);
    t.status("notify_loading_app: success", s);
    let collected = harness::elsewhere(&context.socket, |parent| {
        parent.call(Call::WaitForAppLoad, &[pid()])
    });
    t.status("wait_for_app_load: from another thread", collected);

    // A notice is the poster's parent's (or the poster's): another team, a
    // child of the poster here, waits for it.
    let out = context.scratch.join("app-load");
    let (mut child, _, known) = start_child(
        &mut t,
        &mut g,
        &context.socket,
        &out,
        &format!("app_load:{}", pid()),
    );
    t.note(
        "wait_for_app_load: another team connected",
        known.to_string(),
    );
    let s = g.call(Call::NotifyLoadingApp, &[0]);
    t.status("notify_loading_app: another team waiting", s);
    thread::sleep(Duration::from_millis(300));
    let s = g.call(Call::WaitForAppLoad, &[pid()]);
    t.status("wait_for_app_load: the poster, another team waiting", s);
    t.note("wait_for_app_load: another team", child_result(&out));
    let _ = child.kill();
    let _ = child.wait();
    t
}

/// What a team reports, without what the host decides.
fn describe_team(t: &Transcript, info: &haiku_team_info) -> String {
    format!(
        "{} argc {} args {} nub thread {} nub port {} uid {} gid {}",
        t.name("team", i64::from(info.team)),
        info.argc,
        text(&info.args),
        info.debugger_nub_thread,
        info.debugger_nub_port,
        info.uid,
        info.gid
    )
}

fn team_info(g: &mut Client, team: i64) -> (i64, haiku_team_info) {
    let mut info: haiku_team_info = zeroed();
    let s = g.call(Call::GetTeamInfo, &[team, address_mut(&mut info)]);
    (s, info)
}

fn thread_info(g: &mut Client, thread: i64) -> (i64, haiku_thread_info) {
    let mut info: haiku_thread_info = zeroed();
    let s = g.call(Call::GetThreadInfo, &[thread, address_mut(&mut info)]);
    (s, info)
}

/// What a thread reports, without what the host decides.
fn describe_thread(t: &Transcript, (s, info): (i64, haiku_thread_info)) -> String {
    if s != 0 {
        return word(s);
    }
    format!(
        "{} team {} name {} priority {} sem {}",
        t.name("thread", i64::from(info.thread)),
        t.name("team", i64::from(info.team)),
        text(&info.name),
        info.priority,
        info.sem
    )
}

/// Team and thread information, names and priorities.
#[expect(
    clippy::too_many_lines,
    reason = "one linear script reads best as one function"
)]
fn teams_and_threads(context: &Context) -> Transcript {
    let mut t = Transcript::new();
    t.name_as("thread", tid(), "main");
    t.name_as("team", context.server, "server");
    let mut g = Client::connect(&context.socket);
    let me = tid();

    let mut info: haiku_team_info = zeroed();
    info.team = i32::try_from(pid()).unwrap();
    info.argc = 2;
    put(&mut info.args, b"app -x");
    info.debugger_nub_thread = -1;
    info.debugger_nub_port = -1;
    let s = g.call(Call::RegisterTeamInfo, &[address(&info)]);
    t.status("register_team_info", s);
    let mut other = info;
    other.team += 1;
    let s = g.call(Call::RegisterTeamInfo, &[address(&other)]);
    t.status("register_team_info: another team", s);
    let s = g.call(Call::RegisterTeamInfo, &[8]);
    t.status("register_team_info: bad address", s);

    let (second, stop, parked_thread) = parked(&context.socket);
    t.name_as("thread", second, "second");
    register_image(&mut g, haiku_image_type_B_APP_IMAGE, b"/bin/app");
    for (label, counts, team) in [
        (
            "get_team_info: current",
            "get_team_info: current, counts",
            0,
        ),
        ("get_team_info: self", "get_team_info: self, counts", pid()),
    ] {
        let (s, info) = team_info(&mut g, team);
        let shown = describe_team(&t, &info);
        t.note(label, format!("{} {shown}", word(s)));
        t.note(
            counts,
            format!("threads {} images {}", info.thread_count, info.image_count),
        );
    }
    let (s, system) = team_info(&mut g, 1);
    t.note(
        "get_team_info: system",
        format!(
            "{} {} nub thread {} nub port {}",
            word(s),
            t.name("team", i64::from(system.team)),
            system.debugger_nub_thread,
            system.debugger_nub_port
        ),
    );
    let (s, _) = team_info(&mut g, i64::from(i32::MAX));
    t.status("get_team_info: unknown team", s);
    let s = g.call(Call::GetTeamInfo, &[0, 8]);
    t.status("get_team_info: bad address", s);

    // Teams are shown by the rank of their id (the walk's order is the
    // ids'), and the cookie by how it relates to the team just returned.
    let mut cookie = 0i32;
    let mut walked = Vec::new();
    let mut seen = Vec::new();
    let ranks = {
        let mut ids = [pid(), context.server];
        ids.sort_unstable();
        ids
    };
    for _ in 0..6 {
        let mut info: haiku_team_info = zeroed();
        let before = cookie;
        let s = g.call(
            Call::GetNextTeamInfo,
            &[address_mut(&mut cookie), address_mut(&mut info)],
        );
        if s != 0 {
            let at = if cookie == before {
                "unchanged".to_owned()
            } else {
                cookie.to_string()
            };
            walked.push(format!("{} nothing cookie {at}", word(s)));
            let s = g.call(
                Call::GetNextTeamInfo,
                &[address_mut(&mut cookie), address_mut(&mut info)],
            );
            walked.push(format!("again {}", word(s)));
            break;
        }
        let team = i64::from(info.team);
        seen.push(t.name("team", team));
        let rank = match ranks.iter().position(|&id| id == team) {
            Some(0) => "the lower id",
            Some(_) => "the higher id",
            None => "another id",
        };
        let at = if i64::from(cookie) == team + 1 {
            "id + 1".to_owned()
        } else if cookie > 0 {
            t.name("team", i64::from(cookie))
        } else {
            cookie.to_string()
        };
        walked.push(format!("{} {rank} cookie {at}", word(s)));
    }
    seen.sort();
    walked.push(format!("teams {}", seen.join(", ")));
    t.note("get_next_team_info: walk", walked.join("; "));
    let mut info: haiku_team_info = zeroed();
    let s = g.call(Call::GetNextTeamInfo, &[8, address_mut(&mut info)]);
    t.status("get_next_team_info: bad cookie", s);
    cookie = 0;
    let s = g.call(Call::GetNextTeamInfo, &[address_mut(&mut cookie), 8]);
    t.status("get_next_team_info: bad info", s);

    // Threads: what the loader registers about each.
    let mut info: haiku_thread_info = zeroed();
    info.thread = i32::try_from(me).unwrap();
    info.team = i32::try_from(pid()).unwrap();
    put(&mut info.name, b"worker");
    info.priority = 15;
    info.sem = 77;
    info.stack_base = std::ptr::without_provenance_mut(0x10_0000);
    info.stack_end = std::ptr::without_provenance_mut(0x20_0000);
    let s = g.call(Call::RegisterThreadInfo, &[address(&info)]);
    t.status("register_thread_info", s);
    let mut wrong = info;
    wrong.thread += 1;
    let s = g.call(Call::RegisterThreadInfo, &[address(&wrong)]);
    t.status("register_thread_info: another thread", s);
    let mut wrong = info;
    wrong.team += 1;
    let s = g.call(Call::RegisterThreadInfo, &[address(&wrong)]);
    t.status("register_thread_info: another team", s);
    let s = g.call(Call::RegisterThreadInfo, &[8]);
    t.status("register_thread_info: bad address", s);
    let seen = thread_info(&mut g, me);
    t.note("get_thread_info", describe_thread(&t, seen));
    t.note(
        "get_thread_info: stack",
        format!(
            "{:#x} {:#x}",
            seen.1.stack_base.addr(),
            seen.1.stack_end.addr()
        ),
    );
    let seen = thread_info(&mut g, second);
    t.note("get_thread_info: second", describe_thread(&t, seen));
    let seen = thread_info(&mut g, i64::from(i32::MAX));
    t.note("get_thread_info: unknown thread", describe_thread(&t, seen));

    let long = [b'n'; 40];
    let unknown = harness::elsewhere(&context.socket, move |other| {
        other.call(
            Call::RenameThread,
            &[i64::from(i32::MAX), address(&long), length(&long)],
        )
    });
    t.status("rename_thread: unknown thread", unknown);
    let name = b"renamed thread";
    let s = g.call(Call::RenameThread, &[me, address(name), length(name)]);
    t.status("rename_thread", s);
    let seen = thread_info(&mut g, me);
    t.note("get_thread_info: renamed", describe_thread(&t, seen));
    let s = g.call(Call::RenameThread, &[me, 8, 4]);
    t.status("rename_thread: bad address", s);
    let long = [b'x'; 64];
    let s = g.call(Call::RenameThread, &[me, address(&long), length(&long)]);
    t.status("rename_thread: 64 bytes", s);
    let seen = thread_info(&mut g, me);
    t.note("get_thread_info: long name", describe_thread(&t, seen));
    let s = g.call(Call::RenameThread, &[second, address(b"other"), 5]);
    t.status("rename_thread: another thread", s);
    let seen = thread_info(&mut g, second);
    t.note("get_thread_info: other renamed", describe_thread(&t, seen));

    let mut cookie = 0i32;
    let mut walked = Vec::new();
    for _ in 0..6 {
        let mut info: haiku_thread_info = zeroed();
        let s = g.call(
            Call::GetNextThreadInfo,
            &[0, address_mut(&mut cookie), address_mut(&mut info)],
        );
        if s != 0 {
            walked.push(format!(
                "end {} cookie {}",
                word(s),
                t.name("thread", i64::from(cookie))
            ));
            break;
        }
        walked.push(format!(
            "{} cookie {}",
            t.name("thread", i64::from(info.thread)),
            t.name("thread", i64::from(cookie))
        ));
    }
    t.note("get_next_thread_info: walk", walked.join("; "));
    let mut info: haiku_thread_info = zeroed();
    cookie = -1;
    let s = g.call(
        Call::GetNextThreadInfo,
        &[0, address_mut(&mut cookie), address_mut(&mut info)],
    );
    t.status("get_next_thread_info: cookie -1", s);
    cookie = 0;
    let s = g.call(
        Call::GetNextThreadInfo,
        &[
            i64::from(i32::MAX),
            address_mut(&mut cookie),
            address_mut(&mut info),
        ],
    );
    t.status("get_next_thread_info: unknown team", s);
    let s = g.call(Call::GetNextThreadInfo, &[0, 8, address_mut(&mut info)]);
    t.status("get_next_thread_info: bad cookie", s);

    for (label, thread, priority) in [
        ("set_thread_priority: 121", me, 121),
        ("set_thread_priority: -1", me, -1),
        (
            "set_thread_priority: unknown thread",
            i64::from(i32::MAX),
            10,
        ),
        ("set_thread_priority: 15", me, 15),
        ("set_thread_priority: 110, real time", me, 110),
        ("set_thread_priority: another thread", second, 5),
        ("set_thread_priority: 10", me, 10),
    ] {
        let s = g.call(Call::SetThreadPriority, &[thread, priority]);
        t.status(label, s);
    }
    let seen = thread_info(&mut g, me);
    t.note(
        "get_thread_info: after priorities",
        describe_thread(&t, seen),
    );
    let seen = thread_info(&mut g, second);
    t.note(
        "get_thread_info: second after priorities",
        describe_thread(&t, seen),
    );
    drop(stop);
    parked_thread.join().unwrap();
    t
}

/// The guest's `user_thread`, read as the server writes it.
fn wait_status(user: &user_thread) -> i32 {
    // SAFETY: a valid, aligned i32; read volatile because the server
    // writes it from outside this program.
    unsafe { std::ptr::read_volatile(&raw const user.wait_status) }
}

fn set_wait_status(user: &mut user_thread, status: i32) {
    // SAFETY: a valid, aligned i32, written volatile as the server reads it
    // from outside this program.
    unsafe { std::ptr::write_volatile(&raw mut user.wait_status, status) };
}

/// The blocking calls and their wake-ups across connections.
#[expect(
    clippy::too_many_lines,
    reason = "one linear script reads best as one function"
)]
fn waits(context: &Context) -> Transcript {
    // suspend_thread of another thread stops it from its handler of the
    // request signal, as the loader's (this process is the guest).
    stops::install();
    let mut t = Transcript::new();
    t.name_as("thread", tid(), "main");
    let mut g = Client::connect(&context.socket);
    let me = tid();
    let socket = context.socket.as_path();
    let relative = i64::from(B_RELATIVE_TIMEOUT);

    // suspend_thread, resume_thread, wait_for_resume.
    let (second, stop, parked_thread) = parked(socket);
    t.name_as("thread", second, "second");
    let s = g.call(Call::SuspendThread, &[second]);
    t.status("suspend_thread: another thread", s);
    let s = g.call(Call::SuspendThread, &[i64::from(i32::MAX)]);
    t.status("suspend_thread: unknown thread", s);
    let s = g.call(Call::ResumeThread, &[i64::from(i32::MAX)]);
    t.status("resume_thread: unknown thread", s);
    let s = g.call(Call::ResumeThread, &[second]);
    t.status("resume_thread: not suspended", s);
    let s = g.call(Call::WaitForResume, &[]);
    t.status("wait_for_resume: not suspended", s);

    let (sleeper, waited) = spawn(socket, |client| {
        let me = tid();
        let suspended = client.call(Call::SuspendThread, &[me]);
        let resumed = client.call(Call::WaitForResume, &[]);
        (suspended, resumed)
    });
    t.name_as("thread", sleeper, "sleeper");
    t.note(
        "wait_for_resume: suspended itself, before resume_thread",
        still_waiting(&waited),
    );
    let s = g.call(Call::ResumeThread, &[sleeper]);
    t.status("resume_thread: the sleeper", s);
    let (suspended, resumed) = waited.join().unwrap();
    t.note(
        "suspend_thread, wait_for_resume: the sleeper",
        format!("{} {}", word(suspended), word(resumed)),
    );

    let (spawned, waited) = spawn(socket, |client| {
        let mut info: haiku_thread_info = zeroed();
        info.thread = i32::try_from(tid()).unwrap();
        info.team = i32::try_from(pid()).unwrap();
        info.state = haiku_thread_state_B_THREAD_SUSPENDED;
        let registered = client.call(Call::RegisterThreadInfo, &[address(&info)]);
        let resumed = client.call(Call::WaitForResume, &[]);
        (registered, resumed)
    });
    t.name_as("thread", spawned, "spawned");
    t.note(
        "wait_for_resume: registered suspended, before resume_thread",
        still_waiting(&waited),
    );
    let s = g.call(Call::ResumeThread, &[spawned]);
    t.status("resume_thread: the spawned thread", s);
    let (registered, resumed) = waited.join().unwrap();
    t.note(
        "register_thread_info, wait_for_resume: the spawned thread",
        format!("{} {}", word(registered), word(resumed)),
    );

    // send_data and receive_data: one message at a time.
    let (receiver, received) = spawn(socket, |client| {
        let mut out = Vec::new();
        for capacity in [16usize, 2] {
            let mut sender = 0i32;
            let mut buffer = vec![0u8; capacity];
            let code = client.call(
                Call::ReceiveData,
                &[
                    address_mut(&mut sender),
                    address_mut(buffer.as_mut_slice()),
                    i64::try_from(capacity).unwrap(),
                ],
            );
            out.push((code, i64::from(sender), buffer));
        }
        out
    });
    t.name_as("thread", receiver, "receiver");
    thread::sleep(Duration::from_millis(100));
    let s = g.call(Call::SendData, &[receiver, 7, address(b"hello"), 5]);
    t.status("send_data: to a waiting receiver", s);
    let s = g.call(Call::SendData, &[receiver, -9, address(b"world"), 5]);
    t.status("send_data: while one is unread", s);
    let messages: Vec<String> = received
        .join()
        .unwrap()
        .into_iter()
        .map(|(code, sender, data)| {
            format!(
                "code {} from {} {:?}",
                word(code),
                t.name("thread", sender),
                String::from_utf8_lossy(&data)
            )
        })
        .collect();
    t.note("receive_data: both messages", messages.join("; "));
    let s = g.call(Call::SendData, &[i64::from(i32::MAX), 1, address(b"x"), 1]);
    t.status("send_data: unknown thread", s);
    let s = g.call(Call::SendData, &[me, 1, 8, 64 * 1024 + 1]);
    t.status("send_data: 64 KiB + 1 at a bad address", s);
    let s = g.call(Call::SendData, &[me, 1, 8, 4]);
    t.status("send_data: bad address", s);
    let s = g.call(Call::SendData, &[me, 1, 1, 0]);
    t.status("send_data: address 0x1, size 0", s);
    // An empty message from a real buffer: a pointer to an empty literal
    // is dangling (0x1), below USER_BASE, which thread.cpp:_user_send_data
    // refuses (`buffer != NULL && !IS_USER_ADDRESS(buffer)`).
    let empty = [0u8; 1];
    let s = g.call(Call::SendData, &[me, 3, address(&empty[..0]), 0]);
    t.status("send_data: to itself, empty", s);
    let mut sender = 0i32;
    let mut buffer = [0u8; 4];
    let code = g.call(
        Call::ReceiveData,
        &[address_mut(&mut sender), address_mut(&mut buffer), 4],
    );
    t.note(
        "receive_data: from itself",
        format!(
            "{} from {}",
            word(code),
            t.name("thread", i64::from(sender))
        ),
    );
    g.call(Call::SendData, &[me, 4, address(b"abc"), 3]);
    let s = g.call(Call::ReceiveData, &[address_mut(&mut sender), 8, 4]);
    t.status("receive_data: bad buffer", s);
    g.call(Call::SendData, &[me, 5, address(b"abc"), 3]);
    let s = g.call(Call::ReceiveData, &[8, address_mut(&mut buffer), 4]);
    t.status("receive_data: bad sender address", s);
    g.call(Call::SendData, &[me, 6, address(b"abc"), 3]);
    let s = g.call(
        Call::ReceiveData,
        &[address_mut(&mut sender), address_mut(&mut buffer), 0],
    );
    t.status("receive_data: no room", s);

    // block_thread and unblock_thread, through the wait_status word.
    let s = g.call(Call::BlockThread, &[relative, 1000]);
    t.status("block_thread: no user_thread", s);
    let s = g.call(Call::UnblockThread, &[me, 0]);
    t.status("unblock_thread: no user_thread", s);
    let mut user: Box<user_thread> = Box::new(zeroed());
    set_wait_status(&mut user, 1);
    let s = g.call(Call::RegisterUserThread, &[address_mut(&mut *user)]);
    t.status("register_user_thread", s);
    let s = g.call(Call::BlockThread, &[relative, 20_000]);
    t.note(
        "block_thread: 20 ms",
        format!("{} word {}", word(s), wait_status(&user)),
    );
    let s = g.call(Call::UnblockThread, &[me, -5]);
    t.note(
        "unblock_thread: itself",
        format!("{} word {}", word(s), wait_status(&user)),
    );
    let s = g.call(Call::BlockThread, &[0, 0]);
    t.status("block_thread: unblocked already", s);
    set_wait_status(&mut user, 1);
    let s = g.call(Call::BlockThread, &[i64::from(B_ABSOLUTE_TIMEOUT), 1]);
    t.status("block_thread: absolute, in the past", s);
    set_wait_status(&mut user, 1);
    let s = g.call(Call::BlockThread, &[relative, 0]);
    t.status("block_thread: relative 0", s);
    let s = g.call(Call::UnblockThread, &[second, 0]);
    t.status("unblock_thread: a thread with no user_thread", s);
    let s = g.call(Call::UnblockThread, &[i64::from(i32::MAX), 0]);
    t.status("unblock_thread: unknown thread", s);

    let (blocked, result) = spawn(socket, |client| {
        let mut user: Box<user_thread> = Box::new(zeroed());
        set_wait_status(&mut user, 1);
        let registered = client.call(Call::RegisterUserThread, &[address_mut(&mut *user)]);
        let status = client.call(Call::BlockThread, &[0, 0]);
        (registered, status, wait_status(&user))
    });
    t.name_as("thread", blocked, "blocked");
    t.note(
        "block_thread: no timeout, before unblock_thread",
        still_waiting(&result),
    );
    let s = g.call(Call::UnblockThread, &[blocked, -3]);
    t.status("unblock_thread: the blocked thread", s);
    let (registered, status, seen) = result.join().unwrap();
    t.note(
        "block_thread: woken",
        format!("{} {} word {seen}", word(registered), word(status)),
    );
    drop(stop);
    parked_thread.join().unwrap();
    t
}

/// The environment variables of the helper below.
const CHILD_SOCKET: &str = "HCDIFF_CHILD_SOCKET";
const CHILD_OUT: &str = "HCDIFF_CHILD_OUT";
const CHILD_CALL: &str = "HCDIFF_CHILD_CALL";

/// Not a test: a child process of the sequences (this test binary, asked
/// for this function alone), so another team. It connects, makes one
/// waiting call (`fork`: `wait_for_fork_unlock`; `app_load:<team>`:
/// `wait_for_app_load`), and writes the reply word to a file.
#[test]
#[ignore = "a helper process of the sequences"]
fn child_helper() {
    let (Some(socket), Some(out), Some(call)) = (
        std::env::var_os(CHILD_SOCKET),
        std::env::var_os(CHILD_OUT),
        std::env::var(CHILD_CALL).ok(),
    ) else {
        return;
    };
    let mut client = Client::connect(Path::new(&socket));
    let s = match call.strip_prefix("app_load:") {
        Some(team) => client.call(Call::WaitForAppLoad, &[team.parse().unwrap()]),
        None => client.call(Call::WaitForForkUnlock, &[]),
    };
    std::fs::write(out, word(s)).unwrap();
}

/// Starts [`child_helper`] for `call`, writing to `out`; returns it once the
/// server knows its team (and a moment more, for its call to arrive), and
/// whether it did.
fn start_child(
    t: &mut Transcript,
    g: &mut Client,
    socket: &Path,
    out: &Path,
    call: &str,
) -> (std::process::Child, i64, bool) {
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_helper", "--ignored", "--test-threads=1"])
        .env(CHILD_SOCKET, socket)
        .env(CHILD_OUT, out)
        .env(CHILD_CALL, call)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let child_pid = i64::from(child.id());
    t.name_as("team", child_pid, "child");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut known = false;
    while !known && Instant::now() < deadline {
        known = team_info(g, child_pid).0 == 0;
        thread::sleep(Duration::from_millis(20));
    }
    thread::sleep(Duration::from_millis(200));
    (child, child_pid, known)
}

/// What the child wrote, waiting up to 5 s for it.
fn child_result(out: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !out.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    std::fs::read_to_string(out).unwrap_or_else(|_| "nothing".to_owned())
}

/// `exec`, the hand-off from the old image to the new one, and
/// `wait_for_fork_unlock`.
fn exec_and_fork(context: &Context) -> Transcript {
    let mut t = Transcript::new();
    let mut old = Client::connect(&context.socket);
    let socket = context.socket.clone();

    let mut info: haiku_team_info = zeroed();
    info.team = i32::try_from(pid()).unwrap();
    info.argc = 4;
    let s = old.call(Call::RegisterTeamInfo, &[address(&info)]);
    t.status("register_team_info: the old image", s);
    let image = register_image(&mut old, haiku_image_type_B_APP_IMAGE, b"/bin/old");
    t.created("register_image: the old image", "image", image);
    let name = b"old image";
    let port = old.call(Call::CreatePort, &[1, address(name), 9]);
    t.created("create_port: the old image", "port", port);

    // exec(false) after a failed attempt: a connect does not wait.
    let s = old.call(Call::Exec, &[1]);
    t.status("exec: starting", s);
    let s = old.call(Call::Exec, &[0]);
    t.status("exec: failed", s);
    let quick = harness::elsewhere(&socket, |client| client.call(Call::GetServerPid, &[]));
    t.note(
        "connect: after a failed exec",
        if quick == context.server {
            "answered".to_owned()
        } else {
            word(quick)
        },
    );
    // The server sees that connection end: the old image is the team's
    // last thread.
    thread::sleep(Duration::from_millis(100));

    let s = old.call(Call::Exec, &[1]);
    t.status("exec: again", s);
    let path = socket.clone();
    let new = thread::spawn(move || {
        let mut new = Client::connect(&path);
        let mut cookie = 0i32;
        let mut image: haiku_image_info = zeroed();
        let images = new.call(
            Call::GetNextImageInfo,
            &[
                0,
                address_mut(&mut cookie),
                address_mut(&mut image),
                size_word::<haiku_image_info>(),
            ],
        );
        let port = new.call(Call::FindPort, &[address(name), 9]);
        let mut info: haiku_team_info = zeroed();
        let team = new.call(Call::GetTeamInfo, &[0, address_mut(&mut info)]);
        (images, port, team, info.argc)
    });
    t.note("connect: during exec", still_waiting(&new));
    let s = old.call(Call::Disconnect, &[]);
    t.status("disconnect: the old image", s);
    drop(old);
    let (images, port, team, argc) = new.join().unwrap();
    t.status("get_next_image_info: the new image", images);
    t.found("find_port: the new image", "port", port);
    t.note(
        "get_team_info: the new image",
        format!("{} argc {argc}", word(team)),
    );

    // wait_for_fork_unlock: the child connects and waits; the parent's
    // fork call releases it.
    let mut parent = Client::connect(&socket);
    let out: PathBuf = context.scratch.join("fork-unlock");
    let (mut child, child_pid, known) = start_child(&mut t, &mut parent, &socket, &out, "fork");
    t.note(
        "wait_for_fork_unlock: the child, before fork",
        if !known {
            "not connected".to_owned()
        } else if out.exists() {
            "returned".to_owned()
        } else {
            "waiting".to_owned()
        },
    );
    let s = parent.call(Call::Fork, &[child_pid]);
    t.status("fork: the waiting child", s);
    t.note(
        "wait_for_fork_unlock: the child, after fork",
        child_result(&out),
    );
    let _ = child.kill();
    let _ = child.wait();

    // A team no fork made waits for ever: last, on a thread of its own.
    let never = harness::elsewhere(&socket, |client| client.call(Call::WaitForForkUnlock, &[]));
    t.status("wait_for_fork_unlock: no fork", never);
    t
}

#[test]
fn the_images_transcript_matches_its_golden() {
    harness::check("images", images, IMAGES_NOTES);
}

#[test]
fn the_teams_and_threads_transcript_matches_its_golden() {
    harness::check("teams_and_threads", teams_and_threads, TEAMS_NOTES);
}

#[test]
fn the_waits_transcript_matches_its_golden() {
    harness::check("waits", waits, WAITS_NOTES);
}

#[test]
fn the_exec_and_fork_transcript_matches_its_golden() {
    harness::check("exec_and_fork", exec_and_fork, EXEC_NOTES);
}
