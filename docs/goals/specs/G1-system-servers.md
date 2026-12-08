# G1: system servers start

- **Status:** not started.
- **Needs:** S1 (a missing syscall no longer kills the server).

## Goal

`launch_daemon`, `registrar` and `app_server` start under HyClone.

## Current state (verified 2026-11-28)

All three segfault at start, on the base prefix with the `12ad0480dc` guest
objects. Small libbe programs (`mimeset`, `listarea`, `catattr`) work.
`launch_daemon` started by the server leaves a zombie `haiku_loader`.

## Lead (2026-12-08)

S1's arity check found `mutex_switch_lock` with shifted arguments (S2): monika
uses an integer flag as a mutex pointer. The system's condition variables
and mutex switching go through it, which multi-threaded servers use and
`bash` does not. Fix it (S2) and retry before debugging further.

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
