# S3: new syscalls

- **Status:** not started.
- **Needs:** S1, S4.

## Goal

Implement the missing syscalls that common command-line programs reach.

## Current state

128 syscalls are stubs (S1). Which ones programs reach is not measured.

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

## Files

`monika/linux/*.cpp`; server calls where a syscall needs the server
(`wait_for_objects` on ports and semaphores).

## Done when

Every stub hit by the measured program list is implemented and tested, or
listed in this spec with the reason it stays a stub.
