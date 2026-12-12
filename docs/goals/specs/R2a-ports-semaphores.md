# R2a: port and semaphore servercalls in the Rust server

- **Status:** done (2026-12-12): every call ported and tested, and the
  differential harness agrees with the C++ server except for the listed,
  deliberate differences (ARCHITECTURE.md §18). Its security and deadlock
  phases continue in docs/rust/HARDENING.md.
- **Needs:** nothing (the objects are in `hyclone-kernel`, ARCHITECTURE.md §15).

## Goal

The Rust server answers every port and semaphore servercall as the C++ one
does.

## Current state (verified)

`hyclone-kernel` has `Port`, `Semaphore`, `Workers`, `IdTable`; the Rust
server (`hyclone-server-core`) returns `ENOSYS` for these calls. C++:
`port.cpp` (`create_port`, `close_port`, `delete_port`, `find_port`,
`get_port_info`, `get_next_port_info`, `port_count`,
`port_buffer_size_etc`, `set_port_owner`, `write_port_etc`,
`read_port_etc`, `get_port_message_info_etc`), `hsemaphore.cpp`
(`create_sem`, `delete_sem`, `acquire_sem`, `acquire_sem_etc`,
`release_sem`, `release_sem_etc`, `get_sem_count`, `get_system_sem_count`).

## Design

- Registries of ports and semaphores in the server state, by `IdTable`, with
  a name index for `find_port`, and per-team ownership so a team's objects
  go when it exits (as the C++ `Process::AddOwningSemaphore` and friends).
- Names and buffers read from and written to the guest through
  `RemotePtr`/`ProcessHandle`; lengths checked before any allocation.
- Flags as the C++ server reads them (`B_RELATIVE_TIMEOUT`,
  `B_ABSOLUTE_TIMEOUT`, `B_CAN_INTERRUPT`; what the C++ code ignores is
  ignored and listed).
- `haiku-abi` binds `haiku_port_info`, `haiku_sem_info` already; the server
  writes them through layout-checked mirrors like `ThreadInfo`.

## Tests

- A Rust integration test drives the server through a socket pair, as a
  client would, for each call and its error cases.
- A differential harness: the same request sequence against the C++ and
  Rust servers gives the same replies (start of R2's trace-replay tool).

## Done when

Every listed call is ported, tested, and the differential harness agrees on
its sequences.
