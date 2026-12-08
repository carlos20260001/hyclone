# G1: system servers start

- **Status:** in progress: the servers no longer crash; launch_daemon does not launch them yet.
- **Needs:** S1 (a missing syscall no longer kills the server).

## Goal

`launch_daemon`, `registrar` and `app_server` start under HyClone.

## Current state (verified 2026-11-28)

All three segfault at start, on the base prefix with the `12ad0480dc` guest
objects. Small libbe programs (`mimeset`, `listarea`, `catattr`) work.
`launch_daemon` started by the server leaves a zombie `haiku_loader`.

## Found and fixed (2026-12-08)

- The crash: every new thread died in glibc's `pthread_create`
  (`allocate_stack`, writing its thread descriptor), called from the loader's
  `loader_spawn_thread`. Cause: `thread_creation_attributes` drifted. The
  system moved `priority` below `pthread` in 29fcc40483 (2026-05-11, "Move
  thread_creation_attributes.priority lower to avoid padding"); HyClone's
  copy in `shared_headers/thread_defs.h` had the old order, so the loader
  read the stack *size* as the stack *address*. Fixed by matching the
  system's layout. `bash` never spawns a thread, which is why it ran.
- S2's `mutex_switch_lock` fix was checked first and did not change the
  crash.
- After the fix: `registrar` runs; `launch_daemon` (started by the server)
  runs instead of leaving a zombie; `app_server` starts and stops with
  "be_roster is not valid. Is the registrar running?" when `registrar` is
  started by hand, because applications find the registrar through
  launch_daemon, which only knows the services it started.

## Next

Find out why launch_daemon starts none of its jobs (`registrar` first):
its configuration in `boot/system/data/launch`, its log, and what it waits
for. Then `app_server`.

## Design

1. Backtrace each crash on the host with gdb (the container has none):
   addresses mapped to images through `/proc/<pid>/maps` and the guest
   toolchain's `addr2line` on the packages' binaries.
2. Fix the cause in monika, the loader or the server; expected kinds: a
   syscall with a wrong return convention, a missing commpage field, an
   area or port call the C++ server answers wrongly.
3. Repeat until `registrar` and `app_server` stay up.

## Tests

A CI step starts `launch_daemon` and checks that `registrar` and
`app_server` are running after it (their teams listed by `ps`).

## Done when

The three run for a minute without crashing, from a fresh prefix.

## Risks

The cause may be a gap between the guest objects (`12ad0480dc`) and the
newer system package from the release manifest; test both with our own
`haiku.hpkg` (`build-system-packages.sh`) to tell.
