# C3: the parity quirks

- **Status:** in progress: parts A (ports, semaphores, waits) and B (locks,
  process groups, signals, areas) and the kernel gaps are merged on `koan`;
  the rows not marked fixed remain (the kernel suite passes 49 of 52 since
  the R3 rest, 2026-12-23, branch `r3-rest`).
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
| **Fixed (9875ae3, C3 part A):** A read on a closed, empty port waits for its timeout | `Port::read` | Fail at once with `B_BAD_PORT_ID`, as the system does |
| **Fixed for ports and semaphores (9875ae3, 0d88e11, C3 part A; `Timeout::relative_micros` itself is unchanged for the other calls):** A relative timeout at or below 0 fails with `B_TIMED_OUT`; the system's kernel answers `B_WOULD_BLOCK` (`port.cpp:1356-1357`, found in antipattern pass 17) | `Timeout::relative_micros` | `B_WOULD_BLOCK`, as the system does |
| Stack bounds in `get_thread_info` come from `/proc` fields that hold the main thread's stack and 0 (antipattern pass 17, O5) | `ThreadInfo::of`, C++ `server_fill_thread_info` | The loader reports each thread's stack to the server (it does, in `register_thread_info`); the Rust server reports that stack since R2c (ARCHITECTURE.md §20), the C++ server still reads `/proc` |
| **Fixed (0d88e11, C3 part A):** `get_sem_count` never negative | `Semaphore::count` | Report waiting threads as a negative count |
| **Fixed (0d88e11, C3 part A; `B_RELEASE_ALL` and `B_RELEASE_IF_WAITING_ONLY` work):** Releasing a semaphore wakes all waiters | `Semaphore::release` | FIFO hand-off; check `B_RELEASE_ALL` |
| Guest bit `0x4000` maps to `O_DIRECT` and back | `hyclone-convert` | Drop the alias |
| `O_DSYNC` alone sets guest `O_SYNC`/`O_RSYNC` | `hyclone-convert` | Map each flag exactly |
| Thread priority from `rt_priority` (normal = 0) | `ThreadInfo::of` | Report the priority the thread set |
| A woken waiter takes its worker slot back while holding the port or semaphore lock: deadlock with a call that holds a slot and wants the lock (found 2026-12-09, antipattern pass 15) | C++ `server_worker_run_wait` callers (`port.cpp`, `hsemaphore.cpp`); fixed in the Rust kernel | Release the lock before retaking the slot, then lock and check again, as `hyclone-kernel` does |

## Differences from the kernel found by the kernel tests (2026-12-20)

`tests/guest/kernel_behaviour.sh` runs the system's own userland kernel
tests against a server (docs/tests/kernel-behaviour.md has the full table
for both servers). Each row is a case where the Rust server (R2g build)
does not behave as the kernel does; kernel sources are under
`src/system/kernel/` of the pinned tree. "Where" says whether the cause is
known to be in the server or in the loader/runtime; "not traced" means the
test shows the difference but nobody has followed it to its code yet. The
C++ column says whether the C++ server behaves the same (same) or not.

| Difference | Test | Kernel | Where | C++ |
|---|---|---|---|---|
| A conflicting `F_SETLK` fails with `EWOULDBLOCK`, not `EACCES` | `advisory_locking_test` | `fs/vfs.cpp:common_fcntl` calls `acquire_advisory_lock` with no descriptor, which answers `B_PERMISSION_DENIED` when it must not wait | **fixed** in monika (`0e7977d`): `_moni_fcntl` | same |
| **Fixed (9875ae3):** `port_buffer_size` on a closed, empty port waits (extends the first row of the list above) | `port_close_test_1` | `port.cpp:_get_port_message_info_etc`: closed and empty is `B_BAD_PORT_ID` at once | server (`Port`) | same |
| **Fixed (9875ae3):** `close_port` does not wake a thread blocked in `read_port` or `port_buffer_size` (`delete_port` does, and `close_port` wakes a blocked writer) | `port_wakeup_test_6`, `_8` | `port.cpp:close_port` notifies `read_condition` and `write_condition` with `B_BAD_PORT_ID`; `read_port_etc` and `_get_port_message_info_etc` return it | server (`Port`) | same |
| **Fixed (0bfe996):** `select()` returns the number of ready descriptors but clears every set (terminal descriptors 0-2) | `select_check` | `events/wait_for_objects.cpp:common_select` sets each descriptor's bits for the events it counts | guest syscall layer: monika's `_moni_select` copied the host's read set into the write and error sets | same |
| **Fixed (952ec89, ff689e4, branch `kernel-gaps`):** `_kern_wait_for_objects` is not implemented; it needs a wait on several server objects and host descriptors at once, a new servercall (S3) | `wait_for_objects_test` | `events/wait_for_objects.cpp:_user_wait_for_objects`, `common_wait_for_objects` | server: servercall `wait_for_objects`, server objects selected, descriptors copied and polled with an eventfd (ARCHITECTURE.md §25) | same |
| **Fixed (0d88e11; `_kern_kill_thread` 0bfad56, 51e3809, branch `kernel-gaps`):** Semaphore waiters are not served in order: with count 1, a waiter for 2 queued first does not stop a later waiter for 1, which gets it at once; `get_sem_count` then says 0, not -4 (the rows `get_sem_count` and FIFO hand-off above); `_kern_kill_thread` on the waiter is not implemented | `sem_acquire_test1` | `sem.cpp:switch_sem_etc` (the count goes negative, waiters queue), `remove_thread_from_sem` (a killed waiter's count goes to the next waiters in order), `get_sem_count`; `thread.cpp:kill_thread` | server (`Semaphore`); missing (`_kern_kill_thread`) | same |
| `_kern_lock_node` is not implemented | `lock_node_test` | `fs/vfs.cpp:common_lock_node` (`B_BUSY` for another descriptor) | **fixed** (`5fef710`): servercalls `lock_node`/`unlock_node`, `register_fd` refuses a locked node (`get_new_fd`); the runner expected the failure in `Lock`, the kernel fails the second open | same |
| `_kern_memory_advice` is not implemented | `madvise_dontneed_test` | `vm/vm.cpp:_user_memory_advice` | **fixed** in monika (`45d3f74`), with `ram_size` from the pages in memory (`fill_area_info`) | same |
| **Fixed (11a706b):** `_kern_mutex_sem_acquire` is not implemented (`sem_wait`, `sem_timedwait`); the tests still fail for other reasons (signal restart; the `SigCodeLinuxToB` log flood for `SI_TKILL` is gone since 9f2d980) | `signal_suspend_resume_test`, `syscall_restart_test` | `locks/user_mutex.cpp:_user_mutex_sem_acquire` | monika (host futex on the `sem_t` value) | same |
| **Fixed (`_kern_unblock_threads` b172d2e; the interrupted wait and `_kern_kill_thread` 0bfad56, 51e3809, branch `kernel-gaps`, ARCHITECTURE.md §25):** `_kern_unblock_threads` and, for a thread blocked in `_kern_block_thread`, `_kern_kill_thread` are not implemented (`kill_thread` needs a thread-kill signal handler in the loader and an end to the thread's servercall); a caught signal without `SA_RESTART` does not interrupt `_kern_block_thread` | `user_block_thread_test` | `thread.cpp:_user_block_thread` (`B_INTERRUPTED`, `wait_status` left armed), `_user_unblock_threads`, `kill_thread` | server (`interrupt_call`, `kill_thread`) and loader (`EINTR` on the reply, `SIGKILLTHR` handler) | same (C++ returns before the unblock) |
| **Fixed (R3 rest, 2026-12-23, branch `r3-rest`):** The debug nub's `B_DEBUG_MESSAGE_START_PROFILER` (2000) is not implemented, nor `_kern_remove_team_debugger` | `profiler_detach_test` | `debug/user_debugger.cpp`, the nub thread's `B_DEBUG_MESSAGE_START_PROFILER` case, `profiling_do_sample`, `_user_remove_team_debugger` | loader (sampling timers, the samples copied into the debugger's area at `STOP_PROFILER`), server (`remove_team_debugger`, `write_debugger_area`), monika (`_moni_remove_team_debugger`); updates while a profile runs are left (docs/rust/LOADER.md §7) | C++ server: `ENOSYS` |
| Signal restart: `snooze` with `SA_RESTART` returns `B_INTERRUPTED`; `read` on a pipe with a handler and no `SA_RESTART` is not interrupted (it returns the data written after the signal); a `write` blocked on a full pipe does not complete after the reader takes 256 bytes (the rest of the test does not run) | `syscall_restart_test` | `signal.cpp:handle_signals` (an interrupted syscall is restarted when `SA_RESTART` is set, else returns `B_INTERRUPTED`; ignored signals do not interrupt); `fs/fifo.cpp` (a writer waits for room for its bytes, not for a whole host pipe page) | monika, not the server; recorded in R4 (no `SA_RESTART` known to the interrupted call; `kill()` of a non-main thread; host pipe pages); the kernel's `_user_send_signal` refuses `kill()` of a non-main thread (`B_BAD_TEAM_ID`), so the test's "27 ok" needs checking against the system. Not fixed in the R3 rest (2026-12-23): calls that wait in the server restart or end as the kernel's, also under a handler's own calls (docs/rust/LOADER.md §3.1b), but monika's own waits need per-thread `SA_RESTART` state monika lacks (LOADER.md §7 item 7) | same |
| `setpgid` does not wake a parent waiting in `waitpid(0)`: it keeps waiting for a child that left its group | `wait_test_2 group`, `wait_test_4 group` | `team.cpp:_user_setpgid` notifies `dead_children.condition_variable`; `wait_for_child` re-checks the group and answers `ECHILD` | **fixed** in monika (`d103c0c`): `_moni_wait_for_child` waited with `P_ALL` for child 0 and < -1; now the group, re-checked on each child change | same |
| The descriptor table is larger than the kernel's (`pipe()` succeeds after 4096 `dup()`s) | `pipe_fd_table_full_test` | `headers/private/kernel/vfs.h`: `DEFAULT_FD_TABLE_SIZE` 256, `MAX_FD_TABLE_SIZE` 8192; `fs/vfs.cpp:vfs_new_io_context` inherits the parent's size | monika/loader: the host `RLIMIT_NOFILE`; not fixed in the R3 rest (2026-12-23): it needs monika to refuse every new descriptor past the guest's size, since the host gives the lowest free number and would spill into the loader's range (docs/rust/LOADER.md §7 item 7); recorded in R4 | C++ also hangs in `pipe()` with a full table |
| `mkfifo` in `/tmp` fails with `ENOENT` (the FIFO case of the test skips) | `pipe_fd_table_full_test` | `fs/vfs.cpp:_user_create_fifo` (rootfs and BFS take FIFOs) | not traced | same |
| SIGILL for `ud2` carries the host's `ILL_ILLOPN` (11), not `ILL_ILLOPC` (10) | `illegal_instruction_test` | `arch/x86/arch_int.cpp:x86_unexpected_exception` | **fixed** in monika (`f9d9639`): `SigCodeLinuxToB` | same |
| `mmap(MAP_SHARED)` past the end of the file succeeds | `mmap_invalid_tests` | `vm/vm.cpp:_vm_map_file`: a non-private mapping beyond `virtual_end` is `B_BAD_VALUE` | **fixed** in monika (`a726767`): `_moni_map_file` | same |
| `clone_area` with write access of a read-only area in the same team fails with `B_BAD_VALUE` | `set_area_protection_test1` | `vm/vm.cpp:vm_clone_area` limits protection only across address spaces | **fixed** (`2539025`): server checks the team first; monika shares an own area before cloning. The test's own values assume an older kernel: the child's clone of its parent's area is `B_NOT_ALLOWED` (`vm_clone_area`), which the runner now checks | same |
| **Fixed (R3 rest, 2026-12-23, branch `r3-rest`):** `resize_area` of an area inside a reservation aborts the loader (`loader_reservedrange.cpp:54` assertion) | `resize_area_tests` | `vm/vm.cpp:vm_resize_area`; `vm/VMUserAddressSpace.cpp:CanResizeArea`, `ResizeArea` (the reservation follows the area), `_RandomizeAddress` | loader and monika: the abort is gone (`2f449d5`); the Rust loader's table keeps the kernel's model and monika's `_moni_resize_area` follows it; a randomized reservation is placed at a random offset as the kernel places it (the host packed it next to the last mapping, so the page after it was taken) | C++ loader: unchanged |
| **Fixed (R3 rest, 2026-12-23, branch `r3-rest`):** Unreserving a range around a live area crashes the team (third case) | `unreserve_area_tests` | `vm/vm.cpp:vm_unreserve_address_range`; `vm/VMUserAddressSpace.cpp:UnreserveAddressRange` (removes only whole reservations) | monika's `_moni_unreserve_address_range` unmaps only the whole reservations inside the range, and the table removes only those | C++ loader: unchanged |

Part B (2026-12-20, branch `c3-vfs-teams-areas`): the items above
marked fixed; with them the Rust server behaves as the kernel in 38 of
the 52 cases (30 before). The rows left are in R3 (loader) and R4
(monika), or belong to part A (ports, semaphores, `wait_for_objects`,
`mutex_sem_acquire`, `unblock_threads`, `kill_thread`, `select`).

Not a difference: `mmap_resize_test` (the team stops for the debugger, as
the kernel's `vm_page_fault` hands a fault to a debugger before sending
SIGSEGV; the test's comment expects SIGBUS, which the kernel does not
send).

## Design

One change per quirk, each with a guest test (S4) showing the new behaviour,
and the parity fixtures updated deliberately (`xtask fixtures`).

## Done when

Each row is fixed or recorded as kept with a reason.

Branch `kernel-gaps` (2026-12-21, ARCHITECTURE.md §25): a caught signal
without `SA_RESTART` interrupts a call blocked in the server
(`interrupt_call`), `_kern_kill_thread` works, and `_kern_wait_for_objects`
is implemented; 46 of the 52 cases as the kernel behaves (43 after C3).
Still open in this list: signal restart for `snooze` and pipes (R4),
`signal_suspend_resume_test` (times out; not traced further), and the
loader and monika rows recorded in R3 and R4.
