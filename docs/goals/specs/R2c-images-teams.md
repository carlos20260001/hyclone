# R2c: images and the remaining team and thread calls

- **Status:** in progress (2026-12-12): every image, team and thread
  servercall of the C++ server is ported and tested except
  `get_extended_team_info`, which waits for the VFS (R2e)
  (ARCHITECTURE.md §20). The differential harness agrees with the C++
  server except the documented differences (2026-12-13), so the "done
  when" below is met but for `get_extended_team_info`.
- **Needs:** R2a.

## Goal

Images (`register_image`, `unregister_image`, `get_image_info`,
`get_next_image_info`, …) and the rest of the team and thread calls
(`spawn`, `exec` hand-off, `wait_for_team`, `wait_for_thread`,
`set_thread_priority`, `rename_thread`, `suspend_thread`, `resume_thread`,
`send_data`/`receive_data`, `get_team_info`, `get_next_thread_info`, …).

## Current state

C++: `image.cpp`, `process.cpp`, `thread.cpp`. The Rust server has
`connect`, `disconnect`, `fork`, `get_thread_info`, and `Teams`, and since
2026-12-12 the calls listed in ARCHITECTURE.md §20 (`image.rs`,
`team_calls.rs`, tests in `tests/teams.rs`).

Of the calls named in the goal, `spawn`, `wait_for_team` and
`wait_for_thread` are not servercalls: the loader does them on Linux
(`fork` + `exec`, `waitpid`, thread joins), so the server has nothing to
port for them. `kill_team` and `kill_thread` have no servercall in the
C++ server either (SYSCALL-INVENTORY.md); they belong to S3.

## Design

Port, keeping `set_thread_priority`'s fallback (no `CAP_SYS_NICE`), the
`fork`/`exec` re-registration rules from phase 1, and signals through
pidfds (`ProcessHandle::signal`).

## Done when

The calls are ported with integration tests and agree with the C++ server
in the differential harness.
