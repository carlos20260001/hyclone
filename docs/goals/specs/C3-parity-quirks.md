# C3: the parity quirks

- **Status:** not started.
- **Needs:** R2g (the Rust server is the default).

## Goal

Decide, and fix where wrong, the C++ behaviours the Rust port copied for
parity (ARCHITECTURE.md §12, §15, §16).

## The list

| Quirk | Where | Proposed |
|---|---|---|
| A read on a closed, empty port waits for its timeout | `Port::read` | Fail at once with `B_BAD_PORT_ID`, as the system does |
| `get_sem_count` never negative | `Semaphore::count` | Report waiting threads as a negative count |
| Releasing a semaphore wakes all waiters | `Semaphore::release` | FIFO hand-off; check `B_RELEASE_ALL` |
| Guest bit `0x4000` maps to `O_DIRECT` and back | `hyclone-convert` | Drop the alias |
| `O_DSYNC` alone sets guest `O_SYNC`/`O_RSYNC` | `hyclone-convert` | Map each flag exactly |
| Thread priority from `rt_priority` (normal = 0) | `ThreadInfo::of` | Report the priority the thread set |

## Design

One change per quirk, each with a guest test (S4) showing the new behaviour,
and the parity fixtures updated deliberately (`xtask fixtures`).

## Done when

Each row is fixed or recorded as kept with a reason.
