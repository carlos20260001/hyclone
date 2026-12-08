# R2c: images and the remaining team and thread calls

- **Status:** not started.
- **Needs:** R2a.

## Goal

Images (`register_image`, `unregister_image`, `get_image_info`,
`get_next_image_info`, …) and the rest of the team and thread calls
(`spawn`, `exec` hand-off, `wait_for_team`, `wait_for_thread`,
`set_thread_priority`, `rename_thread`, `suspend_thread`, `resume_thread`,
`send_data`/`receive_data`, `get_team_info`, `get_next_thread_info`, …).

## Current state

C++: `image.cpp`, `process.cpp`, `thread.cpp`. The Rust server has
`connect`, `disconnect`, `fork`, `get_thread_info`, and `Teams`.

## Design

Port, keeping `set_thread_priority`'s fallback (no `CAP_SYS_NICE`), the
`fork`/`exec` re-registration rules from phase 1, and signals through
pidfds (`ProcessHandle::signal`).

## Done when

The calls are ported with integration tests and agree with the C++ server
in the differential harness.
