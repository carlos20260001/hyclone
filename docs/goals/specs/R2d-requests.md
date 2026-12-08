# R2d: server-to-client requests and signals

- **Status:** not started.
- **Needs:** R2c.

## Goal

The server can ask a client thread to do something (`request_ack`,
`request_read`, `request_reply`, delivered with `SIGREQUEST`), as the C++
server does for remote operations.

## Current state (verified)

C++: `server_requests.cpp`, `thread.cpp` (`SendRequest`, `RequestAck`),
`haiku_loader/sys/linux/loader_requests.cpp` (the client side opens a
secondary connection and answers). The Rust server checks `request_ack`'s
claim and returns `B_BAD_VALUE` because nothing can be pending.

## Design

Per-thread request queues; `SIGREQUEST` sent with `tgkill` only to held
processes' threads; the secondary connection registered as non-primary.

## Done when

The request round trip works between the Rust server and the C++ loader,
tested with a scripted client.
