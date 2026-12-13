# R2d: server-to-client requests and signals

- **Status:** in progress (2026-12-13): the request mechanism
  (`request_ack`, `request_read`, `request_reply`, `SIGREQUEST` to one
  thread through the held pidfd) and `transfer_area` are ported and tested
  (ARCHITECTURE.md §21); `install_team_debugger`, the other requester,
  waits for the debugger calls (R2f). The scripted handler of
  `tests/requests.rs` answers both the Rust and the C++ server alike; a run
  with the C++ loader itself waits for the switch tests (R2g).
- **Needs:** R2c.

## Goal

The server can ask a client thread to do something (`request_ack`,
`request_read`, `request_reply`, delivered with `SIGREQUEST`), as the C++
server does for remote operations.

## Current state (verified)

C++: `server_requests.cpp`, `thread.cpp` (`SendRequest`, `RequestAck`),
`haiku_loader/sys/linux/loader_requests.cpp` (the client side opens a
secondary connection and answers). Before R2d the Rust server checked
`request_ack`'s claim and returned `B_BAD_VALUE` because nothing could be
pending; it now serves the whole protocol (`requests.rs`).

## Design

One request at a time per thread (a second requester waits its turn, as
behind the C++ `RequestLock`), kept with the thread's events;
`SIGREQUEST` sent through a thread pidfd (or `tgkill` on kernels before
6.9) only to threads of processes the registry holds; the secondary
connection registered as non-primary.

## Done when

The request round trip works between the Rust server and the C++ loader,
tested with a scripted client.
