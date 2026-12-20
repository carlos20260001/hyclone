# R4: monika in Rust

- **Status:** not started.
- **Needs:** R3, S1–S3; decision D9.

## Goal

The guest syscall layer in Rust (`monika-core`, `monika`; ARCHITECTURE.md
§4.5, §6.2): `no_std`, no allocator, no TLS, `panic = "abort"`, linked as
the one Rust static library into the guest `libroot.so` and
`runtime_loader`.

## Design

- The dispatcher generated from the guest-object export's syscall table,
  with S1's argument-count check built in (a mismatch fails the build).
- A spike first: link one `_moni_` function from Rust into `libroot.so` and
  check symbols (`nm -D`), relocation model, and `memcpy` resolution.

## Done when

S4 passes with the Rust monika.

## Kernel behaviour fixed in the C++ monika in C3 (keep in the port)

C3 (docs/goals/specs/C3-parity-quirks.md) fixed these in `monika/linux`;
the Rust monika must keep them, each as its kernel source says:
`F_SETLK` conflict `B_PERMISSION_DENIED` (`fs/vfs.cpp:common_fcntl`);
`waitpid(0)` and `waitpid(-group)` wait for the group only, checking it
again when a child changes, as `team.cpp:wait_for_child` (the host never
wakes a parent whose child left the group, so the wait asks without
waiting and blocks with `WNOWAIT` on any child); `_kern_memory_advice`
(`vm/vm.cpp:_user_memory_advice`) and an area's `ram_size` from the
pages in memory (`fill_area_info`); a shared file mapping past the end of
the file is `B_BAD_VALUE` (`_vm_map_file`); a team's own area is cloned
after sharing it, another team's needs `B_CLONEABLE_AREA`
(`vm_clone_area`); SIGILL for an invalid opcode is `ILL_ILLOPC`
(`arch/x86/arch_int.cpp`); `_kern_lock_node`/`_kern_unlock_node` and
`B_BUSY` for an open of a locked node (`fs/vfs.cpp:common_lock_node`,
`get_new_fd`); an exact reservation never maps over memory in use.

## Kernel differences left in monika (C3, 2026-12-20)

- **Signal restart** (`syscall_restart_test`, `user_block_thread_test`).
  monika makes host calls directly and cannot tell whether the signal that
  interrupted one had `SA_RESTART` (`signal.cpp:handle_signals` restarts a
  syscall then, else returns `B_INTERRUPTED`): the host never restarts
  `clock_nanosleep` (`snooze` with `SA_RESTART` returns `B_INTERRUPTED`).
  The signal trampoline would have to record the handled signal's flags
  per thread for the interrupted call to read. Two more causes: `kill()`
  of a thread that is not a team's main thread is a host `kill` of its
  thread group, so the signal reaches another thread (the read test is
  not interrupted); the kernel's `_user_send_signal` sends to
  `send_signal_to_team_id(id)`, which answers `B_BAD_TEAM_ID` for such an
  id (`Team::Get`), so on the kernel the test's handled cases would not
  be signalled at all: its "27 cases ok" expectation needs checking
  against the system before this is fixed. A write blocked on a full pipe
  waits for a whole free host pipe page, not for room for its bytes
  (`fs/fifo.cpp`): a host pipe cannot give that.
- **Descriptor table size** (`pipe_fd_table_full_test`): the table is the
  host's `RLIMIT_NOFILE`, not `DEFAULT_FD_TABLE_SIZE` (256) inherited by
  children (`headers/private/kernel/vfs.h`, `vfs_new_io_context`); the
  loader's own descriptors share the host table.
