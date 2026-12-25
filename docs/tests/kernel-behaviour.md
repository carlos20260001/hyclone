# The system's kernel tests as a measure of the server

The source of truth for the server's behaviour is the system's own kernel
sources and tests of what userland programs observe (ARCHITECTURE.md
§24.1a). The system tree pinned in `tools/airos-objects/pins.env` carries
its own userland kernel tests in `src/tests/system/kernel/`. This suite
builds the ones that run as guest programs and check behaviour the server
implements, runs them against an installed server, and compares what they
observe with what the kernel does.

- Build: `tests/guest/kernel/build.sh <system tree> <system build dir>
  <output dir>` (inside `localhost/hyclone-objects-env`). The sources are
  compiled in place from the pinned tree; nothing is copied into this
  repository. `tests/guest/kernel/tests.list` names the tests built.
- Run: `tests/guest/kernel_behaviour.sh <install dir> <prefix> [test ...]`
  (`KTESTS=<output dir>`). It prints test, expected, observed and
  PASS/FAIL/TIMEOUT/MISSING, and exits 1 unless every test behaves as the
  kernel does.

## How the tests are built

The cross-toolchain of the guest-object build
(`generated.x86_64/cross-tools-x86_64`, gcc 13.3 for `x86_64-unknown-haiku`)
compiles each test with the jam include order (`build/jam/HeadersRules`,
`FStandardHeaders`, plus the private kernel and system headers the tests'
Jamfiles ask for) from the pinned tree's `headers/`. The gcc driver links
with the Haiku link spec (executables are shared objects started by
`start_dyn.o`), taking the glue objects (`crti.o`, `crtn.o`,
`start_dyn.o`, `init_term_dyn.o`) and `libroot.so` from the system build
(`objects/haiku/x86_64/release/system`), `libstdc++.so` from the
`gcc_syslibs` bootstrap package, and `libnetwork.so` and `libbe.so` from
the system build when present (jam builds them on demand when `JAM` names
`jam0`). Each test is also linked with `liblinebuf.so`, built from this
repository's `tests/guest/kernel/linebuf.c`: its constructor makes standard
output line-buffered, so a test killed at its timeout has written what it
printed (`LD_PRELOAD` cannot do it: the variable reaches the host's dynamic
loader through the loader processes' environment). It is found through the
run path `/boot/home/kernel-tests`. At run time the prefix's own libraries
are used. The 50 binaries and the library take about 750 KiB.

In CI the tests are built in the object-build step, which has the
cross-toolchain, into `kernel-tests` next to `objects` and cached with it
(the cache key includes `tests/guest/kernel/*`); the guest job then runs
them against the Rust server, non-blocking for now.

## How the runner works

One server per run on the given prefix; the binaries are copied to
`/boot/home/kernel-tests` in it. Each test runs as `bash -c` in the guest
with `/tmp` as its directory, under `timeout`, through a pseudo-terminal
(`script`): standard input and output are terminals, as when the tests are
run by hand, and processes a test leaves behind cannot hold the capture
open. Input is either at end of file or, for the tests that wait on
standard input, an empty terminal that stays open. A test's own processes
left behind (a test binary or its shell; never the system servers, which
launch_daemon may start during a test) get 6 s, then are killed. Bounds:
the first 64 KiB of each test's output are kept and the rest counted; the
server log is cut at 16 MiB (a reader drains the rest); everything goes to
a temporary directory on tmpfs that is deleted at the end; nothing is
written per poll, and nothing stays between runs. A failure during which
the server logged a stub, or the loader printed `unimplemented syscall` or
`Unimplemented nub thread operation`, is reported as MISSING with the
calls. `SHOW=1` prints each test's output; `KEEP_LOG=<file>` keeps the
server log.

Every row is judged on how the test ended as well as on its output (since
2026-12-24): each case states the end the kernel gives, from the test's own
code (`ends`: an exit status, by default 0; `killed` for the tests that
block until the timeout; `fault`, SIGSEGV or a stop for the debugger, only
for `mmap_resize_test` and `set_area_protection_test1`, whose faults the
kernel source explains). A crash, a stop for the debugger, a kill at the
timeout or another status fails any other row. A command of several
programs waits for the one that matters (`wait $pid`; a bare `wait`
returns 0) and prints the others' statuses as `[kb-part <name> <status>]`
lines for its check. `tests/guest/kernel_checks_selftest.sh` runs the
checks on canned transcripts, the kernel's and broken ones (a child that
faults, a hang after the last line, a crash while blocked, out-of-order or
failing waits, a skipped case, a failing part), with no guest; on the
harness before that change it judged 17 broken cases wrongly.

A known timing dependence of the system's test: `wait_for_objects_test`'s
check requires the events in the kernel's order (port 2 writable,
semaphore 1, semaphore 2, port 1's message, port 2 writable again, the
notifier's end). The test spaces them by its notifier's `snooze(1000000)`
calls, so the order holds only while the test thread does not stall for
more than a second: a longer stall can merge the first write event with
semaphore 1's into one wait, or let later events overtake one another.
The check is not loosened for it; a failure there is first checked for
such a stall.

## Triage

Every test in `src/tests/system/kernel/` (files and subdirectories). R:
runs as a guest program and checks behaviour the server implements (built
and run here). N: needs something the runtime does not provide. T: not a
test (benchmark, stress loop or manual tool).

| Test | | Reason |
|---|---|---|
| `advisory_locking_test.cpp` | R | `fcntl` advisory locks; a manual tool, scripted here with two processes |
| `durable_write.cpp` | R | write, `fsync`, rename, `fsync` of the directory, then `--check` |
| `fibo_exec.cpp` | R | `fork` + `execv` + `wait_for_thread` on teams |
| `fibo_fork.cpp` | R | `fork` + `wait_for_thread` on teams |
| `fibo_load_image.cpp` | R | `load_image` + `resume_thread` + `wait_for_thread` |
| `fifo_poll_test.cpp` | R | `poll` on a pipe from `popen` until end of file |
| `fp_excepts.c` | R | SIGFPE delivery and its `si_code` for trapping FP exceptions |
| `illegal_instruction_test.cpp` | R | SIGILL with `ILL_ILLOPC` for `ud2` |
| `lock_node_test.cpp` | R | `BNode::Lock` (`_kern_lock_node`); a manual tool, scripted with two processes |
| `null_poll_test.cpp` | R | `poll` POLLOUT on `/dev/null` |
| `pipe_fd_table_full_test.cpp` | R | `pipe` with a full FD table (EMFILE), `pipe2`, FIFO ENXIO |
| `port_close_test_1.cpp`, `port_close_test_2.cpp` | R | port calls after `close_port` |
| `port_delete_test.cpp` | R | port calls after `delete_port` |
| `port_multi_read_test.cpp` | R | 20 threads blocked in `read_port`, one message each |
| `port_wakeup_test_1.cpp` … `port_wakeup_test_9.cpp` | R | blocked `write_port`/`read_port`/`port_buffer_size` woken by a read, write, close or delete |
| `profiler_detach_test.cpp` | R | team debugger installed, profilers started, debugger removed |
| `select_check.cpp` | R | `select` on fds 0-2 |
| `select_close_test.cpp` | R | `select` while another thread closes one of its fds |
| `sem_acquire_test1.cpp` | R | a blocked `acquire_sem_etc` waiter killed: who gets the count |
| `sigint_bug113_test.cpp` | R | signal mask and dispositions a program finds after exec |
| `signal_fpu_test.cpp` | R | SSE registers kept across signal handlers |
| `signal_suspend_resume_test.cpp` | R | threads suspended in handlers with `sigsuspend`, SA_RESTART, ignored signals |
| `sigsuspend_test.cpp` | R | `sigsuspend` with `alarm` |
| `syscall_restart_test.cpp` | R | blocking calls interrupted by a signal: ignored, handled, SA_RESTART |
| `user_block_thread_test.cpp` | R | `_kern_block_thread`/`_kern_unblock_thread` and `wait_status` |
| `wait_for_objects_test.cpp` | R | `wait_for_objects` on semaphores, ports, an fd and a thread |
| `wait_test_1.c` … `wait_test_4.cpp` | R | `wait`/`waitpid` with process groups and orphans (2 and 4 also with an argument: `waitpid(0)`) |
| `vm/cow_bug113_test.cpp` | R | copy-on-write of an area across `fork` |
| `vm/madvise_dontneed_test.cpp` | R | `MADV_DONTNEED` on private, shared and file memory |
| `vm/mmap_cut_tests.cpp` | R | `munmap`/`mprotect` cutting file mappings, across `fork` |
| `vm/mmap_fixed_test.cpp` | R | `MAP_FIXED` over an existing mapping |
| `vm/mmap_invalid_tests.cpp` | R | invalid `mmap` offsets, `resize_area` on a mapping |
| `vm/mmap_read_self_test.cpp` | R | `pread` into a shared mapping of the same file |
| `vm/mmap_resize_test.cpp` | R | touching a mapping past the file's end after `ftruncate` |
| `vm/resize_area_tests.cpp` | R | `resize_area` against address range reservations |
| `vm/set_area_protection_test1.cpp` | R | `set_area_protection` with clones and CoW copies across `fork` |
| `vm/transfer_area_test.cpp` | R | `_kern_transfer_area` to another team (receiver and sender) |
| `vm/unreserve_area_tests.cpp` | R | `_kern_unreserve_address_range` with areas inside |
| `vm/mlock_test.cpp` | T | not in the Jamfile and broken: `create_area(B_EXACT_ADDRESS)` at NULL, arithmetic on `void*` |
| `vm/page_fault_cache_merge_test.cpp` | T | endless fork/area stress loop, no result |
| `vm/reserved_areas_test.cpp` | T | eats memory until allocation fails, then calls `debugger()` |
| `hello_avx.c` | N | AVX demo program (needs AVX; no system behaviour checked) |
| `mtrr_power_test.c` | N | MTRR range arithmetic for the kernel's x86 code |
| `spinlock_contention.cpp` | T | simulation of the kernel's SMP message spinlocks, a benchmark |
| `syscall_time.cpp` | T | benchmark: time per `_kern_is_computer_on` |
| `path_resolution_test.cpp` | T | benchmark: `lstat` time per path, no check |
| `yield_test.cpp` | T | endless real-time `_kern_thread_yield` loop, never ends |
| `live_query.cpp` | T | interactive tool for live queries (needs a query-capable volume) |
| `node_monitor_test.cpp` | T | interactive tool: prints node monitor messages until quit (BApplication) |
| `cache/block_cache_test.cpp` | N | kernel-internal unit test linked with `libkernelland_emu` |
| `cache/file_map_test.cpp` | N | kernel-internal unit test of `file_map.cpp` with `libkernelland_emu` |
| `cache/pages_io_test.cpp` | N | kernel-internal test of the file cache's page I/O code |
| `cache/cache_control.cpp` | N | tool for the cache module syscalls (`CACHE_SYSCALLS`), kernel modules |
| `cache/file_cache_resize_races_test.cpp` | T | endless truncate/read race stress for the file cache, no result |
| `device_import/VkHostImport.cpp` | N | GPU driver memory import; not built by jam |
| `device_manager/` (`dma_resource_test`, `listdev`, `playground/`) | N | the device manager (kernel-internal, drivers) |
| `disk_device_manager/` | N | the disk device manager (kernel add-on tests) |
| `file_corruption/` | N | a checksumming file system, driver and disk system (kernel add-ons) |
| `fs/KPathTest.cpp` | N | kernel-internal unit test of `KPath` |
| `scheduler/` | N | the kernel scheduler built against `libkernelland_emu` |
| `slab/Slab.cpp` | N | the slab allocator (kernel-internal) |
| `swap/swap_test_heap.cpp` | N | needs swap |
| `unit/` | N | kernel add-on unit tests (lock tests) |
| `util/` | N | kernel utility classes' unit tests (`libkernelutilstest`) |

Counts: 50 runnable tests (R; 52 rows below, as `wait_test_2` and
`wait_test_4` also run with an argument), 16 entries that need what the
runtime does not provide (N; a directory counts once), 10 that are not
tests (T).

## Expected results

From each test's own checks and comments, and from the kernel source it
exercises (paths under `src/system/kernel/` unless given). "Test alone"
marks the cases where the test prints but does not decide, so the kernel
source decides. Each case's expectation is in the table under Results, next
to what each server did; the runner's `check_<test>` functions encode them.

## Results (2026-12-20)

Both servers built from the R2g tree (koan at 61b5293): the Rust server
(`HYCLONE_RUST_SERVER=ON`, `hyclone-deps/install-r2g`) and the C++ server
(`hyclone-deps/install-r2g-cxx`; `hyclone-deps/install` is an older build).
Each on its own copy of an untouched prefix filled from
`tools/manifests/x86_64-20261208-1138.json`, run one after the other
inside `localhost/hyclone-objects-env` (`--network=none`):

```sh
podman run --rm --network=none --userns=keep-id -v $PWD:$PWD:z -v $D:$D:z \
  -e KTESTS=$D/kernel-tests localhost/hyclone-objects-env:latest \
  sh $PWD/tests/guest/kernel_behaviour.sh $D/install-r2g $D/<prefix copy>
```

| Server | PASS | FAIL | TIMEOUT | MISSING |
|---|---|---|---|---|
| Rust | 30 | 10 | 5 | 7 |
| C++ | 29 | 11 | 5 | 7 |

After C3 (parts A and B merged, 2026-12-20; the same run on the combined
tree's Rust server, `hyclone-deps/install-c3`):

| Server | PASS | FAIL | TIMEOUT | MISSING |
|---|---|---|---|---|
| Rust, after C3 | 43 | 3 | 2 | 4 |

After the kernel gaps (branch `kernel-gaps`, `ff689e4`, built into
`hyclone-deps/install-kgaps`, same prefix and image, 2026-12-21; the
baseline `install-c3` rerun the same day gave 43):

| Server | PASS | FAIL | TIMEOUT | MISSING |
|---|---|---|---|---|
| Rust, kernel gaps | 46 | 3 | 2 | 1 |

Now PASS: `user_block_thread_test` (a caught signal interrupts
`_kern_block_thread` with `wait_status` left armed; before, the read of
the reply failed and the call answered ENOSYS), `sem_acquire_test1`
(`_kern_kill_thread`: the killed waiter's place goes to thread 2) and
`wait_for_objects_test` (ARCHITECTURE.md §25). Unchanged:
`syscall_restart_test` (TIMEOUT: `snooze` and pipe restart are in monika,
R4; the blocked pipe `write` stops it before the semaphore cases),
`signal_suspend_resume_test` (TIMEOUT), `profiler_detach_test`,
`pipe_fd_table_full_test`, `resize_area_tests`, `unreserve_area_tests`.

The R3 rest (branch `r3-rest`, default options, `hyclone-deps/install-r3b`,
2026-12-23): **49 of 52**. Now PASS: `resize_area_tests`,
`unreserve_area_tests` (the kernel's reservation model in the loader and
monika) and `profiler_detach_test` (sampling, `remove_team_debugger`);
docs/rust/LOADER.md §6.1. Unchanged: `pipe_fd_table_full_test`,
`signal_suspend_resume_test` (TIMEOUT), `syscall_restart_test`
(TIMEOUT), with the reasons in LOADER.md §7 item 7.

The rows below give each part's own run.

After C3 part A (branch `c3-ipc-waits`, the Rust server and libroot
built from it into `hyclone-deps/install-c3a`, same prefix and image,
2026-12-20): **Rust 35 PASS, 9 FAIL, 2 TIMEOUT, 6 MISSING** (was 30).
Now PASS: `port_close_test_1`, `port_close_test_2`, `port_wakeup_test_6`,
`port_wakeup_test_8` (closed ports, 9875ae3) and `select_check` (monika's
`select`, 0bfe996). Changed but still not PASS: `sem_acquire_test1`
(the count is -4 and the waiters queue in order, 0d88e11; MISSING only
`_kern_kill_thread`); `user_block_thread_test` (`_kern_unblock_threads`
works, b172d2e; a caught signal still does not interrupt
`_kern_block_thread`, and `_kern_kill_thread` is missing);
`signal_suspend_resume_test` and `syscall_restart_test` no longer miss
`_kern_mutex_sem_acquire` (11a706b) but time out on signal restart (the
log flood of `SigCodeLinuxToB` during the first is gone since 9f2d980;
the count is the same with 9f2d980 and 09ff28d); `wait_for_objects_test` still
misses `_kern_wait_for_objects`. The rows below are the R2g run.

PASS means the server behaves as the kernel does; FAIL and TIMEOUT that it
does not (TIMEOUT: the test was killed while the kernel would have let it
finish); MISSING names the calls the loader reported as unimplemented
during the test. The Rust server's differences are items in
docs/goals/specs/C3-parity-quirks.md, "Differences from the kernel found by
the kernel tests".

| Test | Kernel's behaviour | Kernel source | Rust | C++ |
|---|---|---|---|---|
| `advisory_locking_test` | an overlapping `F_SETLK` from another process fails with EACCES; disjoint ranges lock (test alone: a manual tool, scripted) | fs/vfs.cpp:common_fcntl, acquire_advisory_lock (`B_PERMISSION_DENIED` when not waiting) | FAIL: `EWOULDBLOCK` | FAIL: `EWOULDBLOCK` |
| `durable_write` | write, fsync, rename and directory fsync succeed; `--check` reads it back | fs/vfs.cpp:_user_fsync, common_rename | PASS | PASS |
| `fibo_exec` | prints 21 for 8 | team.cpp:fork_team, exec_team; thread.cpp:wait_for_thread_etc | PASS | PASS |
| `fibo_fork` | prints 21 for 8 | team.cpp:fork_team; thread.cpp:wait_for_thread_etc | PASS | PASS |
| `fibo_load_image` | prints 21 for 8 | team.cpp:load_image_internal; thread.cpp:wait_for_thread_etc | PASS | PASS |
| `fifo_poll_test` | reads 1, 2, 3; at end of file only POLLHUP, so the loop ends (test alone: no assert; the kernel decides that it ends) | fs/fifo.cpp:Inode::Select (read readiness needs data; B_SELECT_DISCONNECTED when no writer) | PASS | PASS |
| `fp_excepts_test` | SIGFPE with FPE_FLTINV, then FPE_FLTOVF | arch/x86/arch_int.cpp:x86_unexpected_exception | PASS | PASS |
| `illegal_instruction_test` | SIGILL with ILL_ILLOPC (10) | arch/x86/arch_int.cpp:x86_unexpected_exception | FAIL: `si_code` 11 (`ILL_ILLOPN`) | FAIL: `si_code` 11 (`ILL_ILLOPN`) |
| `lock_node_test` | a second process's `BNode::SetTo` (open) fails with B_BUSY while the first holds the lock (test alone: a manual tool, scripted; corrected in C3: the test fails in `Lock` only if the open succeeds) | fs/vfs.cpp:get_new_fd, common_lock_node | MISSING: `_kern_lock_node` | MISSING: `_kern_lock_node` |
| `null_poll_test` | POLLOUT at once on /dev/null | device_manager/devfs.cpp:devfs_select (no select hook: notify now); events/wait_for_objects.cpp:common_poll | PASS | PASS |
| `pipe_fd_table_full_test` | EMFILE without a hang; failed pipes leak nothing; FIFO ENXIO leaves no writer (the test fills at most 4096 descriptors) | fs/vfs.cpp:_user_create_pipe; headers/private/kernel/vfs.h DEFAULT_FD_TABLE_SIZE (256, inherited) | FAIL: EMFILE cases pass; after 4096 `dup()`s `pipe()` still succeeds; FIFO case skipped (`mkfifo` ENOENT) | FAIL: `pipe()` with a full table hangs (cases 1 and 2); after 4096 `dup()`s `pipe()` succeeds; FIFO case skipped |
| `port_close_test_1` | after close: write B_BAD_PORT_ID; queued messages read; then port_buffer_size B_BAD_PORT_ID at once | port.cpp:writev_port_etc, read_port_etc, _get_port_message_info_etc (closed and empty: B_BAD_PORT_ID) | TIMEOUT: queued messages as the kernel; the last `port_buffer_size` waits | TIMEOUT: queued messages as the kernel; the last `port_buffer_size` waits |
| `port_close_test_2` | as above; the last read_port B_BAD_PORT_ID at once | port.cpp:read_port_etc | TIMEOUT: queued messages as the kernel; the last `read_port` waits | TIMEOUT: queued messages as the kernel; the last `read_port` waits |
| `port_delete_test` | every call after delete_port: B_BAD_PORT_ID | port.cpp:delete_port, get_locked_port | PASS | PASS |
| `port_multi_read_test` | 20 blocked readers each get one message | port.cpp:read_port_etc, writev_port_etc | PASS | PASS |
| `port_wakeup_test_1` | a write blocked on a full port completes after a read | port.cpp:writev_port_etc, read_port_etc (write_condition) | PASS | PASS |
| `port_wakeup_test_2` | a read blocked on an empty port gets the next write | port.cpp:read_port_etc | PASS | PASS |
| `port_wakeup_test_3` | a blocked port_buffer_size returns the next message's size | port.cpp:_get_port_message_info_etc | PASS | PASS |
| `port_wakeup_test_4` | a blocked write returns B_BAD_PORT_ID on close_port | port.cpp:close_port (NotifyAll(B_BAD_PORT_ID)) | PASS | PASS |
| `port_wakeup_test_5` | a blocked write returns B_BAD_PORT_ID on delete_port | port.cpp:uninit_port | PASS | PASS |
| `port_wakeup_test_6` | a blocked read returns B_BAD_PORT_ID on close_port | port.cpp:close_port, read_port_etc | TIMEOUT: the blocked `read_port` is not woken by `close_port` | TIMEOUT: the blocked `read_port` is not woken by `close_port` |
| `port_wakeup_test_7` | a blocked read returns B_BAD_PORT_ID on delete_port | port.cpp:uninit_port, read_port_etc | PASS | PASS |
| `port_wakeup_test_8` | a blocked port_buffer_size returns B_BAD_PORT_ID on close_port | port.cpp:close_port, _get_port_message_info_etc | TIMEOUT: the blocked `port_buffer_size` is not woken by `close_port` | TIMEOUT: the blocked `port_buffer_size` is not woken by `close_port` |
| `port_wakeup_test_9` | a blocked port_buffer_size returns B_BAD_PORT_ID on delete_port | port.cpp:uninit_port | PASS | PASS |
| `profiler_detach_test` | profilers start on every thread, the debugger goes, next round works: PASS | debug/user_debugger.cpp:install_team_debugger, the nub's B_DEBUG_MESSAGE_START_PROFILER, _user_remove_team_debugger | PASS since the R3 rest (2026-12-23; was MISSING: debug nub message 2000, then `_kern_remove_team_debugger`) | MISSING: debug nub message 2000 (`B_DEBUG_MESSAGE_START_PROFILER`) |
| `select_check` | terminal fds 0-2 (empty input): `select()` 3, each writable only (test alone: prints only; the kernel decides) | events/wait_for_objects.cpp:common_select; add-ons/kernel/generic/tty/tty.cpp:tty_select | FAIL: `select()` 3, every set cleared | FAIL: this run: the loader did not start (`failed to register runtime_loader image`); the run before: `select()` 3, every set cleared |
| `select_close_test` | closing a selected fd does not wake `select()`: it keeps waiting (test alone: prints only; the kernel decides) | fs/fd.cpp:deselect_select_infos (B_EVENT_INVALID); events/wait_for_objects.cpp:wait_for_objects_sync::Notify (wakes only for selected events) | PASS (blocks) | PASS (blocks) |
| `sem_acquire_test1` | count -4; killing the first waiter (2) wakes thread2 (1), not thread3 (2) | sem.cpp:remove_thread_from_sem, switch_sem_etc, get_sem_count; thread.cpp:thread_kill_thread | PASS since `kernel-gaps`; R2g: MISSING: thread 2 gets the count at once (waiters not in order), count 0; `_kern_kill_thread` | MISSING: thread 2 gets the count at once (waiters not in order), count 0; `_kern_kill_thread` |
| `sigint_bug113_test` | after exec: every handler SIG_DFL or SIG_IGN, no flags (test alone: prints only; the kernel decides) | team.cpp:Team::ResetSignalsOnExec | PASS | PASS |
| `signal_fpu_test` | SSE registers survive every handler return: PASSED | arch/x86/64/thread.cpp:arch_setup_signal_frame, arch_restore_signal_frame | PASS | PASS |
| `signal_suspend_resume_test` | every suspend/resume handshake completes: PASSED | signal.cpp:handle_signals, _user_sigsuspend; locks/user_mutex.cpp (sem_timedwait) | MISSING: `_kern_mutex_sem_acquire`; no handshake | MISSING: `_kern_mutex_sem_acquire`; no handshake |
| `sigsuspend_test` | the handler runs inside sigsuspend, which then returns | signal.cpp:_user_sigsuspend | PASS | PASS |
| `syscall_restart_test` | 27 cases ok: ignored signal, handler without and with SA_RESTART, for snooze, read, write, semaphores, accept, recv | signal.cpp:handle_signals (syscall restart) | TIMEOUT: `snooze` with `SA_RESTART`: `B_INTERRUPTED`; `read` without `SA_RESTART` not interrupted; the blocked `write` never completes; 4 of 27 ok | TIMEOUT: `snooze` with `SA_RESTART`: `B_INTERRUPTED`; `read` without `SA_RESTART` not interrupted; the blocked `write` never completes; 4 of 27 ok |
| `user_block_thread_test` | PASS, 0 failures | thread.cpp:_user_block_thread, user_block_thread, _user_unblock_thread(s) | PASS since `kernel-gaps`; R2g: MISSING: a caught signal without `SA_RESTART` does not interrupt; `_kern_kill_thread`, `_kern_unblock_threads`; 4 of 7 | MISSING: the wait returns before the unblock; `_kern_kill_thread`, `_kern_unblock_threads`; 4 of 7 |
| `wait_for_objects_test` | port 2 writable at once, then sem 1, sem 2, port 1 read, port 2 writable, thread gone; then waits (test alone: loops forever; the kernel decides the order) | events/wait_for_objects.cpp:_user_wait_for_objects | PASS since `kernel-gaps`; R2g: MISSING: `_kern_wait_for_objects` | MISSING: `_kern_wait_for_objects` |
| `wait_test_1` | wait and waitpid fail with ECHILD | team.cpp:wait_for_child | PASS | PASS |
| `wait_test_2` | child 1 reaped once (status 1), then ECHILD | team.cpp:wait_for_child | PASS | PASS |
| `wait_test_2_group` | `waitpid(0)`: ECHILD only (child 1 left the group) | team.cpp:wait_for_child, _user_setpgid (notifies the waiting parent) | FAIL: waits for child 1 (status 1), then ECHILD | FAIL: waits for child 1 (status 1), then ECHILD |
| `wait_test_3` | child 1 reaped once, then ECHILD; the orphan's parent becomes 1 (test alone: the orphan's parent is printed, not checked) | team.cpp:wait_for_child, team_remove_team (children move to the kernel team) | PASS | PASS |
| `wait_test_4` | child 1 reaped once (status 1), then ECHILD | team.cpp:wait_for_child | PASS | PASS |
| `wait_test_4_group` | `waitpid(0)`: ECHILD only, after child 1's setpgrp | team.cpp:_user_setpgid, wait_for_child | FAIL: waits for child 1 (status 1), then ECHILD | FAIL: waits for child 1 (status 1), then ECHILD |
| `cow_bug113_test` | the child's write does not reach the parent: test OK | vm/vm.cpp:vm_copy_area | PASS | PASS |
| `madvise_dontneed_test` | all checks passed | vm/vm.cpp:_user_memory_advice | MISSING: `_kern_memory_advice` | MISSING: `_kern_memory_advice` |
| `mmap_cut_tests` | exit 0 | vm/vm.cpp:_user_unmap_memory, _user_set_memory_protection | PASS | FAIL: the team crashes (stops for the debugger) |
| `mmap_fixed_test` | exit 0 | vm/vm.cpp:_user_map_file | PASS | PASS |
| `mmap_invalid_tests` | negative offset fails; `resize_area` of a mapping fails; private past the end works, shared past the end fails | vm/vm.cpp:_vm_map_file (shared beyond virtual_end: B_BAD_VALUE) | FAIL: a shared mapping past the end succeeds | FAIL: a shared mapping past the end succeeds |
| `mmap_read_self_test` | exit 0 | vm/vm.cpp:_user_map_file | PASS | PASS |
| `mmap_resize_test` | SIGSEGV (not SIGBUS, as the comment says) unless a debugger takes the fault (test alone: says SIGBUS; the kernel sends SIGSEGV) | vm/vm.cpp:vm_page_fault | PASS (stops for the debugger) | PASS (stops for the debugger) |
| `resize_area_tests` | exit 0 | vm/vm.cpp:vm_resize_area, _user_reserve_address_range; vm/VMUserAddressSpace.cpp:ResizeArea, _RandomizeAddress | PASS since the R3 rest (2026-12-23; was FAIL: loader assertion, then the reservation's size) | FAIL: loader assertion (`loader_reservedrange.cpp:54`) |
| `set_area_protection_test1` | same-team clone with write succeeds; the forked child's clone of its parent's area, which is not `B_CLONEABLE_AREA`, fails with `B_NOT_ALLOWED` and the child exits 1 (lines 36–41; corrected in C3: the test's own expected values assume an older kernel); the parent's `set_area_protection` calls succeed, but `areas[3]` is its own text (line 59), and `B_READ_AREA \| B_WRITE_AREA` drops `B_EXECUTE_AREA`, so its next instruction fetch faults: SIGSEGV, or it stops for the debugger (it never reaches `wait_for_thread`, lines 141–144) | vm/vm.cpp:vm_clone_area (no limit within one team; another team's area must be cloneable), vm_set_area_protection, fix_protection (adds kernel bits only), vm_map_cache (a private map has no `protection_max`; runtime_loader/images.cpp:389–391 maps the text private); arch/x86/paging/64bit/X86PagingMethod64Bit.cpp (no `B_EXECUTE_AREA`: `X86_64_PTE_NOT_EXECUTABLE`); vm_page_fault | PASS (2026-12-24, check tightened: child refused and exits without its area lines, no parent error, the parent stops for the debugger; a probe keeping `B_EXECUTE_AREA` runs clean with the child's status 1) | FAIL: `clone_area` fails with `B_BAD_VALUE` (C3 run; not re-run) |
| `transfer_area_test` | the receiver reads the sender's text | vm/vm.cpp:transfer_area | PASS | PASS |
| `unreserve_area_tests` | UNRESERVE_PASS | vm/vm.cpp:vm_unreserve_address_range; vm/VMUserAddressSpace.cpp:UnreserveAddressRange | PASS since the R3 rest (2026-12-23; was FAIL: crashes after 2 of 6 cases) | FAIL: crashes after 2 of 6 cases (stops for the debugger) |

### The Rust server after C3 part B (2026-12-20)

Branch `c3-vfs-teams-areas` (`0e7977d`..`5fef710`), built with
`HYCLONE_RUST_SERVER=ON` into `hyclone-deps/install-c3b` and run as
above on a copy of the same prefix: **38 of 52** as the kernel behaves
(30 before). Now PASS: `advisory_locking_test`,
`illegal_instruction_test`, `lock_node_test`, `madvise_dontneed_test`,
`mmap_invalid_tests`, `set_area_protection_test1`, `wait_test_2_group`,
`wait_test_4_group` (the last two and `lock_node_test`,
`set_area_protection_test1` with the expectations corrected in the table
above). Unchanged: `resize_area_tests` now fails on the reservation's size
instead of aborting the loader; `unreserve_area_tests`,
`profiler_detach_test`, `syscall_restart_test` and
`pipe_fd_table_full_test` are recorded in R3/R4
(docs/goals/specs/C3-parity-quirks.md); the port, semaphore, `select`,
`wait_for_objects` and blocking-call rows belong to part A.

Between the servers: the C++ server hangs in `pipe()` with a full
descriptor table, crashes in `mmap_cut_tests`, and returns from
`_kern_block_thread` before the unblock after a caught signal; the Rust
server does none of these. The C++ server's loader sometimes fails to
start a program (`loader_load_runtime: failed to register runtime_loader
image`): `select_check` in the run above, `fibo_exec` in an earlier one.
The other results matched the development runs made while the runner was
being written.
