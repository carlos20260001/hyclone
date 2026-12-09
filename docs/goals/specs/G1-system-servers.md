# G1: system servers start

- **Status:** done (2026-12-09), with app_server on the remote screen only; see "Limits". The test passes for 60 s on fresh prefixes (twice in a row, locally).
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

## Found and fixed (2026-12-08, third part)

- `_kern_create_timer` and the other timer calls (S3, "Done so far").
- `ramfs`: launch_daemon's init job mounts one on `/var/shared_memory`;
  the server had no such file system ("No such device"). Each mount is now
  a new directory in the server's runtime directory
  (`hyclone_server/fs/ramfs.cpp`). With it, the "init" target succeeds.
- A deadlock in the server, exposed by the first guest mount that
  succeeds (ramfs): `VfsService::Mount` held the VFS lock and then took the
  node monitor's lock (`NotifyMount`), while `start_watching` holds the node
  monitor's lock and takes the VFS lock (`IoContext::AddMonitor`).
  launch_daemon does both at start, from two threads, so about one fresh
  start in five hung with every launch_daemon thread waiting on the server
  (caught with gdb). `Mount` and `Unmount` now only report what to
  announce; the syscall handlers announce it after releasing the VFS lock.
- Zombies: launch_daemon reaps an ended job with `wait_for_thread(team)`,
  but the loader's `wait_for_thread` only knew its own threads and returned
  ESRCH, so every ended job stayed a Linux zombie. With jobs that crash and
  are relaunched (below), about 700 piled up a minute, the container's pid
  limit (2048) ran out, and the server aborted when it could not start a
  thread. The loader now waits for and reaps a child team there
  (`waitid`, with the timeout through a pidfd).
- The test: `tests/guest/system_servers.sh` and the CI step "The system
  servers start and keep running (G1)".

## Limits

- app_server only runs with a remote screen: the whole guest session needs
  `TARGET_SCREEN=<port>`, and its listener has no authentication, so run it
  only in a private network namespace (G2 decides how it is reached).
- Without a target, a client that asks for a desktop makes app_server
  crash: `Desktop::Init` fails for lack of a screen and `~Desktop` frees the
  shared area without clearing the pointer `set_shared_font_generation()`
  keeps; the next `font_metrics_changed()` writes to freed memory. A bug in
  the system's app_server (fix: `set_shared_font_generation(NULL)` in
  `~Desktop`, before `delete_area`), not reported yet.
- net_server (no `AF_LINK` sockets), media_server ("Bad file descriptor")
  and mcp_server crash at start, and launch_daemon relaunches them at once,
  forever (it has no restart throttle: "TODO: take restart throttle into
  account"); about 1200 process starts in 30 s, which costs CPU. Making
  them run is S3 work; until then a prefix setting could disable them.
- Every `ramfs` mount leaves its directory in the runtime directory until
  logout; the server does not clean them up yet.

## Design

1. Backtrace each crash on the host with gdb (the container has none):
   addresses mapped to images through `/proc/<pid>/maps` and the guest
   toolchain's `addr2line` on the packages' binaries.
2. Fix the cause in monika, the loader or the server; expected kinds: a
   syscall with a wrong return convention, a missing commpage field, an
   area or port call the C++ server answers wrongly.
3. Repeat until `registrar` and `app_server` stay up.

## Tests

`tests/guest/system_servers.sh <install> <prefix>`: starts the server
(and so launch_daemon), checks for `DURATION` seconds (default 60) that
`roster` answers (registrar) and lists debug_server, package_daemon,
syslog_daemon and mount_server, then that app_server with a remote screen
stays up and listens. The app_server part runs only in a private network
namespace (`unshare --net`, as the user or through `sudo -n`), and is
skipped otherwise. CI runs it on a fresh prefix.

## Done when

The three run for a minute without crashing, from a fresh prefix.

## Risks

The cause may be a gap between the guest objects (`12ad0480dc`) and the
newer system package from the release manifest; test both with our own
`haiku.hpkg` (`build-system-packages.sh`) to tell.
