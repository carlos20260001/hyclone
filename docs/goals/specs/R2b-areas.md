# R2b: areas and shared memory

- **Status:** in progress (2026-12-12): every area servercall ported and
  tested (ARCHITECTURE.md §19); `transfer_area` stops after its argument
  checks until requests exist (R2d). The socket-level differential
  harness agrees with the C++ server except the documented differences
  (2026-12-13, ARCHITECTURE.md §19); S4's guest area tests wait for S4.
- **Needs:** R2a.

## Goal

Areas (`create_area`, `clone_area`, `delete_area`, `resize_area`,
`set_area_protection`, `area_for`, `find_area`, `get_area_info`,
`get_next_area_info`, `transfer_area`, `share_area`, …) in the Rust server.

## Current state (verified)

C++: `area.cpp`, `server_memory.cpp`, `sys/linux/server_memory.cpp`.
Shared areas are files in `<runtime dir>/shm/`, created with
`O_CREAT|O_EXCL|O_NOFOLLOW`; the guest maps them by the host path the server
returns. File-backed areas reopen a client's descriptor through
`/proc/<pid>/fd/<n>` (only for held, live processes since phase 1).

## Design

Port as is, on `RuntimeDir`'s `shm` descriptor (already opened and emptied by
the Rust server), with names checked (no `/`, `.`, `..`), and the
descriptor reopen behind `ProcessHandle`. Area ids from `IdTable`.

## Tests

Integration tests per call; S4 area tests against both servers.

## Done when

The area calls are ported and S4's area tests pass on the Rust server.
