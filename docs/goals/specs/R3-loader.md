# R3: the loader in Rust

- **Status:** not started.
- **Needs:** R2g.

## Goal

`haiku_loader` in Rust (`hyclone-loader-core`, `haiku-loader`;
ARCHITECTURE.md §4.4).

## First, three tests (ARCHITECTURE.md §6.1)

1. A Rust `std` binary ignores `SIGPIPE`, and guest programs it execs
   inherit that: restore `SIG_DFL` before guest code runs, and prove it
   with `yes | head`.
2. `std`'s `SIGSEGV`/`SIGBUS` handlers and alternate stacks must give way to
   guest handlers.
3. Which hostcalls a guest signal handler can reach, and whether they take a
   lock (today `loader_mutex.cpp` uses `std::mutex`).

## Design

Port `haiku_loader/*` behind `HYCLONE_RUST_LOADER`; the commpage tables from
`hyclone-proto`'s types; the per-thread server connection with
`PR_SET_PTRACER`.

## Done when

S4 and `bash` pass with the Rust loader against both servers.
