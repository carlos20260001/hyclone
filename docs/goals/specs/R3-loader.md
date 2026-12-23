# R3: the loader in Rust

- **Status:** R2 (`HYCLONE_RUST_LOADER`, on by default since 2026-12-23); see
  docs/rust/LOADER.md §6 for the results and what remains.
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

## Kernel differences left in the loader (C3, 2026-12-20)

Found by the kernel-behaviour suite (docs/tests/kernel-behaviour.md) and
traced to the loader; to fix in the port or before it:

- **Address range reservations** (`resize_area_tests`,
  `unreserve_area_tests`). `loader_reservedrange.cpp` keeps a reservation
  as one range with the areas mapped into it, while the kernel keeps
  reservations as areas of their own that areas carve up
  (`vm/VMUserAddressSpace.cpp`: `_InsertAreaIntoReservedRegion`,
  `CanResizeArea`/`ResizeArea`: an area grows into and over reservations
  and gives them back when it shrinks; `vm/vm.cpp:vm_unreserve_address_range`
  removes only whole reservations inside the range, never areas). With
  monika's `_moni_unreserve_address_range` unmapping the whole range, a
  live area inside it is unmapped (the third case crashes), and
  `loader_unregister_reserved_range`'s tail loop never advances its
  iterator. Since C3 an exact reservation over memory in use is refused
  (`B_BAD_VALUE`) instead of mapped over it, so the
  `loader_reservedrange.cpp:54` assertion no longer aborts the loader;
  `resize_area_tests` still fails on the reservation's size after a
  resize.
- **The debug nub's profiler** (`profiler_detach_test`): `loader_debugger.cpp`
  handles only `READ_MEMORY`, `SET_TEAM_FLAGS`, `SET_THREAD_FLAGS` and
  `CONTINUE_THREAD`. `B_DEBUG_MESSAGE_START_PROFILER` (2000) and
  `STOP_PROFILER` need per-thread sampling timers, the sample buffer area
  and `B_DEBUGGER_MESSAGE_PROFILER_UPDATE` messages, and the profilers
  must end when the debugger goes (`debug/user_debugger.cpp`: the nub's
  `B_DEBUG_MESSAGE_START_PROFILER` case, `_user_remove_team_debugger`).
