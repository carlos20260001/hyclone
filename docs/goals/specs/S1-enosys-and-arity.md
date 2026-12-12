# S1: missing syscalls return ENOSYS; argument-count check

- **Status:** done (2026-12-08), see the commit that adds this line.
- **Needs:** nothing.

## Goal

A guest program that makes a syscall HyClone does not implement gets an
error it can handle, instead of being killed. And a syscall that HyClone
implements with the wrong number of arguments fails the build, instead of
silently dropping arguments.

## Current state (verified)

- `monika/dispatcher/gensyscalls.cpp` generates `monika_dispatcher.cpp` from
  the system's syscall table (`syscalls.o` in the guest-object export). For
  every syscall with no `_moni_` implementation it emits a *fatal stub*:
  print `fatal stub: _kern_<name>`, then `at_exit(1)` in a loop.
- Measured against the base system tree (PLAN.md §2.1), 128 of 303 syscalls
  have no implementation. (Superseded: 107 of the 289 in the x86_64 table
  on 2026-12-12; see `../SYSCALL-INVENTORY.md`.)
- The generator only matches names. Three implemented syscalls take fewer
  arguments than the system passes: `_moni_dup2` (no `flags`, so `dup3`'s
  `O_CLOEXEC` is lost), `_moni_accept` (no `flags`, so `accept4`'s are
  lost), `_moni_fsync` (no `dataOnly`). Nothing reports this.

## Design

1. **Stubs return `ENOSYS`.** The generated stub logs
   `hyclone: unimplemented syscall _kern_<name>` once per syscall (through
   `hostcalls->printf` and `servercalls->debug_output`, as today), then
   returns `HAIKU_POSIX_ENOSYS` converted to the syscall's return width, or
   nothing for a `void` syscall.
2. **A short deny-list stays fatal:** syscalls after which continuing is
   unsafe. Today: `restore_signal_frame` (returning from it would resume
   with a wrong stack).
3. **Argument counts are checked.** The generator gains an optional third
   argument, a file to which it writes `<name> <argument count>` for every
   syscall in the table. A check script compares that with the argument
   count of every `_moni_*` definition in `monika/linux/*.cpp`. A mismatch
   fails, unless it is in `monika/dispatcher/arity-exceptions.txt`, which
   names each known one and why. An exception that no longer mismatches
   also fails, so the list only shrinks. S2 empties it.

## Files

- `monika/dispatcher/gensyscalls.cpp`: stub body, deny-list, table output.
- `monika/dispatcher/CMakeLists.txt`: pass the table path.
- `monika/dispatcher/arity-exceptions.txt`: new.
- `tests/guest/check_arity.py`: new; run by ctest in guest builds.
- `CMakeLists.txt`: the ctest entry.

## Tests

- The check runs as ctest `syscall_arity` in every guest build, and fails on
  a new mismatch or a stale exception.
- A guest program that calls an unimplemented syscall gets `ENOSYS` and
  keeps running: covered by S4's suite; for S1, checked by hand with a
  syscall the base set reaches, and by `bash` still running.
- `restore_signal_frame` stays fatal: the generated file is checked for it.

## Done when

Guest builds generate non-fatal stubs, the arity check runs in ctest with
every known mismatch listed as an exception, and `bash` runs as before.

## Result (2026-12-08)

- The guest objects' table has 289 syscalls: 179 implemented, 109 now
  return `ENOSYS`, `restore_signal_frame` stays fatal.
- coreutils' `sync` (`_kern_sync`, unimplemented) now returns and the
  program continues, with one `hyclone: unimplemented syscall _kern_sync`
  line; before, it killed the process. `bash` runs as before and hits no
  stub.
- The arity check found **eight** mismatches, not the three PLAN.md knew:
  `accept`, `create_pipe`, `dup2`, `find_thread`, `fsync`,
  `get_next_team_info`, `get_team_info`, and `mutex_switch_lock`, whose
  arguments are *shifted* (the system passes `fromMutex, fromFlags, toMutex,
  name, toFlags, timeout`; monika reads `fromMutex, toMutex, name, flags,
  timeout`). All eight are in `arity-exceptions.txt`; S2 fixes them.

## Risks

- A program that used to die early may now run on with a failed syscall and
  misbehave later. The once-per-syscall log line makes that visible.
