# Architecture fix: a guest thread's end and identity

Status: M1 and M2 merged; M3 done (see "M3 status" below). Design of
2026-12-24, written by the procedure in
[../bug-fixing.md](../bug-fixing.md). This document is the plan for fixing the bug
below. It defines the milestones. Subagents write the code and other
subagents review it; see "How the work is done".

## The error

`crates/hyclone-auth/tests/auth.rs`
`thread_signals_go_only_to_the_processs_own_threads` fails about once in
ten workspace runs, at `assert!(handle.signal_thread(other_tid, 0).is_err())`:
a thread that has just been joined is still signalled.

## Diagnosis (diagnosing-bugs skill)

The diagnosis used a throwaway loop: a test binary of its own, with one test
that spawns a thread, joins it and signals it, 2000 rounds. It was removed
after the diagnosis. Milestone M1 turns it into the regression test.

| Run | Rounds | Signalled after `join` | Still in `/proc/self/task` after `join` |
|---|---|---|---|
| 1 | 2000 | 2 | 38 |
| 2 | 2000 | 3 | 26 |
| 3 | 2000 | 4 | 52 |

The binary has one test and no other thread, so thread-id reuse cannot be
the cause (hypothesis 2, ruled out).

**Confirmed cause (hypothesis 1).** Linux wakes `pthread_join` early in a
thread's exit, when it clears the thread's tid (`CLONE_CHILD_CLEARTID`, in
`exit_mm`). That is before `exit_notify`/`release_task` take the task out of
the process. During that window, `pidfd_open(tid, PIDFD_THREAD)`,
`/proc/<pid>/task/<tid>` and `pidfd_send_signal` all still succeed.

The probe took the thread's pidfd while the thread was alive, then polled it
after the join:

| Run | Rounds | pidfd not yet readable right after `join` | Signalled once the pidfd is readable |
|---|---|---|---|
| 1 | 2000 | 153 | 0 |
| 2 | 2000 | 673 | 0 |
| 3 | 2000 | 389 | 0 |

So the readable thread pidfd is the kernel's event for "this thread has
ended". The `join` return and the `/proc` listing are not.

**A second, related defect (by design, not yet observed).** The server names
a guest thread by its Linux tid everywhere:
- `dispatch.rs:211` (`peer.owns_thread`) checks a thread's claim;
- `team_calls.rs:706` (`kill_thread`) and `requests.rs:158` (server-to-thread
  requests) signal by tid.

Linux reuses tids soon after a thread is reaped. A signal or request meant
for an ended guest thread can therefore reach a new thread of the same team.

## What the kernel promises (source of truth)

The pinned tree is `hyclone-deps/airos/src/system/kernel/`.

- `thread.cpp:allocate_thread_id`: thread ids come from a monotonic counter
  (`sNextThreadID`) that wraps only at `INT_MAX` and skips ids still in use.
  An ended thread's id is not handed out again soon.
- `signal.cpp:send_signal_to_thread_id`: `Thread::Get(id)` returns NULL once
  the thread is gone, and the call answers `B_BAD_THREAD_ID`. `kill_thread`
  (`thread.cpp:thread_kill_thread`) goes the same way.
- Verified in M3: in `thread.cpp:thread_exit` the thread leaves the
  thread hash's lookups before `wait_for_thread` waiters are woken, so any
  call on the id after `wait_for_thread` returns fails:
  - lines 2386–2390: under `sThreadHashLock`, `thread->visible = false`
    ("mark invisible in global hash/list, so it's no longer accessible");
  - `TeamThreadTables.h:91–95`: `Lookup(id, visibleOnly = true)` returns
    NULL for an invisible entry, and `Thread::Get` (thread.cpp:393–394)
    and `Thread::GetAndLock` (412–426) look up with that default, so
    `send_signal_to_thread_id` (signal.cpp:1619–1623) answers
    `B_BAD_THREAD_ID` from then on;
  - lines 2440–2458, later in the same function: `exit.sem` is set to -1,
    the death entries are filled, and `delete_sem(cachedExitSem)` wakes
    the waiters, whose `acquire_sem_etc` in `wait_for_thread_etc`
    (2740–2747) returns `B_BAD_SEM_ID`, the normal exit;
  - the entry itself is removed from the hash only in `Thread::~Thread`
    (lines 360–362), after the last reference goes; until then it is
    invisible, which is what every lookup sees.

## Design

1. **A thread handle, not a tid.** `hyclone-auth` gets a `ThreadHandle`:
   - it is the thread's own pidfd (`PIDFD_THREAD`), opened when the thread
     is registered, while it is checked to be the peer's;
   - it signals through that pidfd only (`pidfd_send_signal`), so it can
     never reach a later thread that reuses the tid;
   - `ended()` is the pidfd polled readable with a timeout of 0.

   The tid-taking `signal_thread` stays only where a raw claim must be
   checked (`owns_thread`). There it also refuses a thread whose freshly
   opened thread pidfd is already readable.
2. **The server's thread table is the truth for a guest thread's life,** as
   the kernel's thread hash is:
   - each registered guest thread keeps its `ThreadHandle`;
   - the thread is ended when its pidfd is readable, or when the loader
     reports its exit, whichever comes first;
   - `kill_thread`, requests and every by-id call look the thread up in the
     table and answer `B_BAD_THREAD_ID` for an ended or unknown thread. A
     thread found alive is signalled through its handle.
3. **Waiting for a thread in the loader** (`threads.rs` `wait_for_thread`,
   `take_ended`) returns only once the server also sees the thread as ended.
   Either the exit report comes first, or the loader waits on the thread
   pidfd after `join`. This gives the kernel's order: after
   `wait_for_thread` returns, calls on the id fail.
4. **Guest thread ids against Linux tids** (design question, decided in M4):
   guest ids stay Linux tids. With item 1, a reused tid can no longer
   receive what was meant for its predecessor. Making ids monotonic as the
   kernel does would need a translation in monika, the loader and the
   server. M4 records the decision and its reason.

The test's property becomes exact. "Ended" means the thread's pidfd is
readable, which is an event to wait for, not a sleep or a retry. Once it is
readable, the signal must be refused every time.

## Milestones

Each milestone is written by one subagent and reviewed by another, and I
verify it (see below). The no-cheating rule
(`memory: no-test-cheating`) applies to all of them.

| # | Milestone | Done when |
|---|---|---|
| M1 | **Regression tests at the right seam.** A test that turns the diagnosis loop into a check: for 2000 rounds, take the thread pidfd while alive, join, wait for the pidfd to be readable, then the signal must be refused. A second test opens a `ThreadHandle`, lets the thread end, starts new threads until one reuses the tid (bounded) and checks that the old handle signals nothing. The existing test is rewritten to wait for the pidfd event instead of signalling right after `join`, and the change is stated in its comment and in the report. | Both new tests are red against the current code where they should be (shown), and green after M2. The old flake no longer reproduces in 100 runs of the auth tests. |
| M2 | **`ThreadHandle` in `hyclone-auth`.** Open, signal, `ended()`, owned fd, with SAFETY comments on any new `unsafe`. `owns_thread` and `send_thread_signal` refuse a thread whose pidfd is readable. | M1 green; fuzz and Miri where they apply; unit tests for an ended thread, a thread of another process, and tid ≤ 0. |
| M3 | **The server's thread table holds the handles** (hyclone-server-core): `kill_thread`, requests and by-id calls go through the table. An ended thread answers `B_BAD_THREAD_ID`, as `send_signal_to_thread_id` does. Verify the `thread_exit` order claim above. | A differential test of kill and request on an ended thread; kernel suite ≥ 49 of 52; the `servercalls` fuzz runs 10 minutes clean. |
| M4 | **The loader's `wait_for_thread` order, and the thread-id decision.** After `wait_for_thread` returns, every call on the id fails. Record the decision on monotonic ids with its cost. | A guest test that calls wait_for_thread, then `kill_thread` and `send_signal`, expecting `B_BAD_THREAD_ID`. LOADER.md and ARCHITECTURE.md updated. |
| M5 | **The R3 review follow-ups** (separate from this error, same way of working): a restarted call keeps what is left of its relative timeout (`syscall_restart_handle_timeout_pre`); records from alternate-stack handlers are pruned; the area registry is not held across the cross-process copy in `write_debugger_area`; handlers wait during uninterruptible waits as the kernel defers them; a test shows a write into the named sample area succeeding. | One commit per item, each with its test, and the reviewer's findings resolved. |

### M3 status

Done on branch `thread-table`:

- `hyclone-kernel`: a thread's record keeps the host's handle on it (the
  `HostThread` trait: `ended`, `signal`). `Teams::thread`, `thread_mut`
  and `next_thread_of` no longer find a thread whose handle says it has
  ended, as `Thread::Get` no longer finds an invisible thread;
  `ended_thread` finds such a record for its removal.
- `hyclone-server-core`: the claim check of `connect` (and of
  `connect_secondary`, `request_ack`, `interrupt_call`) takes the handle
  (`guest::claim_thread`: the thread pidfd; before Linux 6.9, the tid
  checked against the peer at each use), and `connect` files it with the
  thread. A record of an ended thread with the same tid is forgotten
  first, as its disconnect would forget it. `kill_thread` and the
  server-to-thread requests signal through the record's handle only;
  every by-id call answers as for an unknown thread once the thread has
  ended (`kill_thread`, requests: `B_BAD_THREAD_ID`; `transfer_area`:
  `B_BAD_VALUE`, its answer for an unknown thread).
- Tests: `tests/thread_table.rs` (real threads over a socket: an ended
  thread answers as an unknown id; a reused tid is not reached through a
  stale record, then is reached through its own once it connects),
  `dispatch::tests` (simulated: the same with a request, and a thread that
  ends right after its claim was checked), and the table's own rules in
  `hyclone-kernel/tests/kernel.rs`.
- Not changed: `team_info.thread_count` still counts filed records, ended
  ones included, until their exit is reported; `set_thread_priority`
  still calls `sched_setscheduler` by tid after the table check (no pidfd
  form), which narrows but does not close HARDENING.md's open item.

Order: M1 then M2 (the seam first), then M3 and M4. M5 can run in parallel
with M3 and M4 if its files do not overlap theirs.

## How the work is done

- **Writer subagent per milestone**: works in its own worktree, writes the
  failing test first (it must be red), then the fix. It reports every test
  or expectation it changed, with the reason and a citation.
- **Reviewer subagent per milestone**: a different agent, read-only. It works
  from the code, not the writer's explanation. It checks soundness (the
  `unsafe` fence, signal safety, locks), the kernel parity claims against the
  sources, and that no test was weakened. Its findings go back to the writer
  until nothing blocks.
- **Verification (me)**: rebuild, and run the gates, the auth tests 100 times,
  the kernel suite, guest bash, G1, restart and security. Then merge, and
  push only when the owner says so.
