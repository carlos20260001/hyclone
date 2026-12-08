# G1: system servers start

- **Status:** in progress: launch_daemon starts its jobs, registrar runs, app_server stays up with `TARGET_SCREEN`; the CI test and the one-minute fresh-prefix run are not done.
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

## Found and fixed (2026-12-08, second part)

- launch_daemon launched every job as `/system/servers/...` and got ENOENT:
  the prefix had no `/system`. The server now creates the kernel's root
  links (`system`, `tmp`, `var`, besides `bin`, `lib`, `etc`, `packages`)
  in `hyclone_server/fs/rootfs.cpp`, and never deletes a real directory
  there. After it: registrar, debug_server, package_daemon, syslog_daemon,
  mount_server, net_server and mcp_server run; `roster` answers.
- `shared_headers/haiku_tls.h` lacked the system's `TLS_MALLOC_SLOT` and
  `TLS_LOCALE_SLOT`, so `tls_allocate()` gave slots 6 and 7 to applications
  and the locale data was overwritten (app_server crashed in `sscanf`).
- app_server with `TARGET_SCREEN=10901` stays up and listens on 10901.
  Without a target it has no screen; Desktop::Init fails and app_server then
  crashes in `font_metrics_changed()`: `~Desktop` deletes the shared area
  without clearing the pointer `set_shared_font_generation()` keeps. That
  is a use-after-free in the system's app_server (fix there: clear the
  pointer in `~Desktop`), not in HyClone.

## Next

- Implement `_kern_create_timer` and friends (logged as unimplemented).
- The `/var/shared_memory` ramfs mount fails (No such device).
- Add the CI test; run for a minute from a fresh prefix.
- Report the `~Desktop` use-after-free to the system's maintainers.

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
