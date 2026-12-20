# C3: the parity quirks

- **Status:** not started.
- **Needs:** R2g (the Rust server is the default).

## Goal

Decide, and fix where wrong, the C++ behaviours the Rust port copied for
parity (ARCHITECTURE.md §12, §15, §16).

## The rule (2026-12-20)

The system's own kernel sources (`hyclone-deps/airos/src/system/kernel/…`)
and tests of what userland programs observe decide each quirk; the C++
HyClone server is one more implementation to compare with, not the
oracle (ARCHITECTURE.md §24.1a). A difference from the C++ server stands
when the system's source agrees; each decision cites the file and
function.

## The list

| Quirk | Where | Proposed |
|---|---|---|
| A read on a closed, empty port waits for its timeout | `Port::read` | Fail at once with `B_BAD_PORT_ID`, as the system does |
| A relative timeout at or below 0 fails with `B_TIMED_OUT`; the system's kernel answers `B_WOULD_BLOCK` (`port.cpp:1356-1357`, found in antipattern pass 17) | `Timeout::relative_micros` | `B_WOULD_BLOCK`, as the system does |
| Stack bounds in `get_thread_info` come from `/proc` fields that hold the main thread's stack and 0 (antipattern pass 17, O5) | `ThreadInfo::of`, C++ `server_fill_thread_info` | The loader reports each thread's stack to the server (it does, in `register_thread_info`); the Rust server reports that stack since R2c (ARCHITECTURE.md §20), the C++ server still reads `/proc` |
| `get_sem_count` never negative | `Semaphore::count` | Report waiting threads as a negative count |
| Releasing a semaphore wakes all waiters | `Semaphore::release` | FIFO hand-off; check `B_RELEASE_ALL` |
| Guest bit `0x4000` maps to `O_DIRECT` and back | `hyclone-convert` | Drop the alias |
| `O_DSYNC` alone sets guest `O_SYNC`/`O_RSYNC` | `hyclone-convert` | Map each flag exactly |
| Thread priority from `rt_priority` (normal = 0) | `ThreadInfo::of` | Report the priority the thread set |
| A woken waiter takes its worker slot back while holding the port or semaphore lock: deadlock with a call that holds a slot and wants the lock (found 2026-12-09, antipattern pass 15) | C++ `server_worker_run_wait` callers (`port.cpp`, `hsemaphore.cpp`); fixed in the Rust kernel | Release the lock before retaking the slot, then lock and check again, as `hyclone-kernel` does |

## Design

One change per quirk, each with a guest test (S4) showing the new behaviour,
and the parity fixtures updated deliberately (`xtask fixtures`).

## Done when

Each row is fixed or recorded as kept with a reason.
