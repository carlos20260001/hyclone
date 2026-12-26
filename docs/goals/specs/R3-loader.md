# R3: the loader in Rust

- **Status:** done. The Rust loader is the only one: the C++ loader
  (`haiku_loader/`) and the `HYCLONE_RUST_LOADER` option were deleted in
  9de2449 (docs/rust/architecture-cxx-removal.md, milestone D1; REMOVAL.md
  row "Loader", R3). Guest builds install the Rust loader as
  `bin/haiku_loader` (`cmake/RustLoader.cmake`). The R3 rest
  (reservations, profiler samples and `remove_team_debugger`, a handler's
  servercalls, aarch64 assembly) was on branch `r3-rest`; see
  docs/rust/LOADER.md §6 for the results and §7 for what remains.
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

Port `haiku_loader/*` (the C++ loader, since deleted) behind
`HYCLONE_RUST_LOADER` (since removed); the commpage tables from
`hyclone-proto`'s types; the per-thread server connection with
`PR_SET_PTRACER`.

## Done when

S4 and `bash` pass with the Rust loader against both servers.

## Kernel differences left in the loader (C3, 2026-12-20)

Found by the kernel-behaviour suite (docs/tests/kernel-behaviour.md) and
traced to the loader. State on 2026-12-23 (branch `r3-rest`):

- **Address range reservations** (`resize_area_tests`,
  `unreserve_area_tests`): **fixed**. The loader's table
  (`hyclone-loader-core::reserved`) keeps reservations as the kernel does
  (`vm/VMUserAddressSpace.cpp`: `_InsertAreaIntoReservedRegion`,
  `CanResizeArea`/`ResizeArea`, `UnreserveAddressRange`), and monika's
  `_moni_unreserve_address_range` and `_moni_resize_area` follow it
  (`vm/vm.cpp:vm_resize_area`, `vm_unreserve_address_range`). Both tests
  pass (docs/rust/LOADER.md §5 item 12, §7 item 1).
- **The debug nub's profiler** (`profiler_detach_test`): **fixed** for the
  test, with samples: sampling timers on each profiled thread, the
  samples copied into the debugger's area at `STOP_PROFILER`
  (`write_debugger_area`), and `_kern_remove_team_debugger` a servercall
  served as `_user_remove_team_debugger`. Left: updates while a profile
  runs (LOADER.md §7 item 2).
- **A handler's servercall during a servercall**: **fixed**, on secondary
  connections (LOADER.md §3.1b).
- **The descriptor table size** (`pipe_fd_table_full_test`) and **signal
  restart in monika's own waits** (`syscall_restart_test`): not fixed,
  with the reasons in LOADER.md §7 item 7 (both need monika-wide
  changes).
