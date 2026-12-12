# S3: new syscalls

- **Status:** not started.
- **Needs:** S1, S4.

## Goal

Implement the missing syscalls that common command-line programs reach.

## Current state

107 of the 289 syscalls of the x86_64 table are stubs (2026-12-12; the
earlier "128 of 303" counted the 14 32-bit-only `atomic_*` calls and predates
the timers). Every one is inventoried in
[`../SYSCALL-INVENTORY.md`](../SYSCALL-INVENTORY.md): its kernel
implementation, its callers in the system's userspace, an impact class, a
Linux mapping and an effort, with a recommended order (milestones S3-M1 to
S3-M5). Which ones programs reach at run time is still not measured.

## Design

1. **Measure first.** Run the S4 suite and a list of programs (coreutils,
   `bash` scripts, `git`, `python3`, `curl`, `ssh`) with S1's log lines
   collected; rank the stubs by how many programs hit them.
2. **Then implement in that order.** Expected near the top (PLAN.md §2.1):
   - `close_range`: Linux `close_range`, keeping monika's protected
     descriptors (`sMinProtectedFd` in `loader_servercalls.cpp`) open.
   - `get_loadavg`: from `/proc/loadavg`.
   - `sendmsg` and `recvmsg`: with `SCM_RIGHTS` descriptor passing.
   - `wait_for_objects` and the event queue calls: used by network
     programs; on top of `poll` and the server's ports and semaphores.
3. Each new syscall gets an S4 test in the same change.

## Done so far

- Timers (2026-12-08, for G1): `create_timer`, `delete_timer`, `get_timer`
  on Linux POSIX timers, `set_timer` reworked; team timers on the
  monotonic, real-time and CPU clocks, with `SIGEV_NONE` and `SIGEV_SIGNAL`
  (the signal value passes through). The timer table is per process and
  reset in a forked child. Not implemented: timers bound to one thread
  (`threadID >= 0`), another team's CPU clock, and `SIGEV_THREAD`, where the
  kernel itself starts the notification thread; these return
  `B_NOT_SUPPORTED`. Test: `tests/guest/programs/timers.c` (15 checks, all
  pass); it joins S4's suite.

## Files

`monika/linux/*.cpp`; server calls where a syscall needs the server
(`wait_for_objects` on ports and semaphores).

## Done when

Every stub hit by the measured program list is implemented and tested, or
listed in this spec with the reason it stays a stub.
