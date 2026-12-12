# Syscall inventory: what monika does not implement yet

A planning inventory for [S3](specs/S3-new-syscalls.md) and the GUI steps
([G1](specs/G1-system-servers.md), [G2](specs/G2-nested-desktop.md)). It lists
every guest syscall that has no `_moni_` implementation, so it reaches the
generated ENOSYS stub ([S1](specs/S1-enosys-and-arity.md)), and says who
needs it and how it could be done on Linux.

Measured on 2026-12-12 against the guest objects in
`hyclone-deps/build-guest` and the air/OS tree at `12ad0480dc` (the same
revision G1 names). This is a static reading of the sources: nothing was run,
so "who reaches it" means "who calls it in the source tree", not a measured
hit count. S3's design step 1 (measure with S1's log lines) is still the way
to rank within a milestone.

## Summary

Counts, verified with `comm` (see "Method"):

| | Count |
|---|---|
| Syscalls in the guest table (`syscall_table.txt`, x86_64) | 289 |
| `_moni_` functions in `monika/linux/*.cpp` | 186 |
| ... of which are in the table (implemented) | 182 |
| ... of which are not in the table (dead or helper, see "Reverse check") | 4 |
| **Missing (ENOSYS stub, or fatal stub for `restore_signal_frame`)** | **107** |

`monika_implemented.txt` and the `_moni_` definitions in the sources agree
exactly (186 names each, no difference). S1 and S3 still say "128 of 303";
that was the base-system measurement before the timers and other work, and
303 counts the 14 `atomic_*` syscalls that exist only on 32-bit x86.

Missing syscalls by impact class and effort (one row per syscall; related
syscalls often share one piece of work, so the effort column overstates the
total for groups such as the event queue or the partition calls):

| Impact class | S | M | L | Total |
|---|---|---|---|---|
| A: system servers or common programs need it | 12 | 4 | 1 | **17** |
| B: specific features | 43 | 16 | 4 | **63** |
| C: kernel/boot/driver level, or no caller | 27 | 0 | 0 | **27** |
| **Total** | **82** | **20** | **5** | **107** |

By plan: 61 implement for real on Linux or the server, 22 emulate or return
a fixed answer, 24 keep ENOSYS (or, for `restore_signal_frame`, keep the
fatal stub).

By subsystem: threads/teams 13, semaphores/ports/IPC 24, memory/areas 5,
files/VFS 12, sockets/network 4, time 7, debugging 14, disk/devices 25,
system info 3.

The 17 A-class syscalls: `kill_team`, `kill_thread`, `unblock_threads`,
`estimate_max_scheduling_latency`, `get_sem_info`, `find_area`,
`mutex_sem_acquire`, `mutex_sem_release`, `wait_for_objects`, `close_range`,
`sync`, `sendmsg`, `recvmsg`, `get_loadavg`, `set_real_time_clock_is_gmt`,
`set_timezone`, `kernel_debugger`.

## Recommended implementation order

Each milestone could be one S3 work item (S3 says each new syscall gets an
S4 test in the same change). Within a milestone, use S3 step 1's measured
hit counts to order.

### S3-M1: what the running system servers reach (G1 follow-up)

G1 is done but net_server, media_server and mcp_server crash at start and
are relaunched forever. These are the missing calls those servers, the
registrar, launch_daemon and app_server reach in source. None is proven to
be the cause of a G1 crash (not checked); they are the first candidates.

| Syscall | Why first | Effort |
|---|---|---|
| `kill_team` | registrar shutdown, mcp_server, media_server, app_server, Deskbar's "kill" menu | S |
| `kill_thread` | launch_daemon `Job.cpp:721`, `BRoster` launch failure, app_server loopers | M (S for a team's main thread) |
| `unblock_threads` | every contended process-private `pthread_rwlock` | S |
| `get_sem_info` | media kit `SharedBufferList`, mcp_server `TeamTools` | S |
| `find_area` | media kit `BTimeSource` (every media node) | S |
| `estimate_max_scheduling_latency` | media kit `BMediaEventLooper` (fixed answer) | S |
| `sync` | registrar shutdown, mcp_server | S |
| `kernel_debugger` | registrar's final shutdown loop spins on it | S |
| `set_real_time_clock_is_gmt`, `set_timezone` | launch_daemon `InitRealTimeClockJob` at every start | S |

### S3-M2: S3's named list for common programs

The calls S3 already names, plus unnamed POSIX semaphores.

| Syscall | Note | Effort |
|---|---|---|
| `close_range` | S3: keep the loader's protected descriptors open | S |
| `get_loadavg` | S3: from `/proc/loadavg` | S |
| `sendmsg`, `recvmsg` | S3: with `SCM_RIGHTS` descriptor passing | M each |
| `mutex_sem_acquire`, `mutex_sem_release` | contended `sem_wait`/`sem_post` on unnamed semaphores fail today | M + S |

### S3-M3: waiting on objects (S3's named list; power_daemon)

| Syscall | Note | Effort |
|---|---|---|
| `wait_for_objects` | power_daemon (launched by default), `BDebugLooper`, netservices2 | L |
| `event_queue_create`, `event_queue_select`, `event_queue_wait` | `kqueue`/`kevent` in libbsd; one design shared with `wait_for_objects` | L together |

### S3-M4: B-class quick wins (one Linux call or a fixed answer each)

All S: `memory_advice`, `munlock`, `preallocate`, `sockatmark`, `sigpending`,
`get_cpu`, `get_thread_affinity`, `set_thread_affinity`, `system_time`,
`ktrace_output`, `wait_for_team`, `has_data`, `get_next_sem_info`,
`set_sem_owner`, `rename_attr`, `clear_caches`, `disable_debugger`,
`get_current_team`, `create_dir_entry_ref`, `writev_port_etc`, `get_cpuid`;
fixed answers: the nine disk-device lookups, `get_real_time_clock_is_gmt`,
`set_real_time_clock`, `set_clock`, `set_cpu_enabled`, `write_fs_info`,
`lock_node`/`unlock_node`, `read_kernel_image_symbols`,
`frame_buffer_update`.

### S3-M5: POSIX and XSI IPC, cancellation, CPU clocks

`realtime_sem_close`, `realtime_sem_get_value`, `realtime_sem_post`,
`realtime_sem_unlink`, `realtime_sem_wait` (and a rework of the existing
`realtime_sem_open`, see the semaphore table); `xsi_msg*` and `xsi_sem*`;
`switch_sem`, `switch_sem_etc`; `cancel_thread`; `get_cpuclockid` (with
CPU-clock support in `get_clock`).

### With R2f (debugger) or later

`debug_thread`, `set_debugger_breakpoint`, `clear_debugger_breakpoint`,
`remove_team_debugger`, `wait_for_debugger`, `get_memory_properties`;
introspection tools: `get_next_fd_info`, `get_next_socket_stat`.

### Keep ENOSYS

The 13 partition-modification calls, `register_file_device`,
`unregister_file_device`, the four `system_profiler_*` calls,
`analyze_scheduling`, `open_index_dir`, `remove_index`, `open_query` (no
indexes in HyClone; see the files table), and `restore_signal_frame` (stays
fatal; never reached). S3's "done when" asks for each to be listed in S3 with
its reason; the reasons are in the tables below.

## Method

So the inventory can be regenerated. All commands ran with `LC_ALL=C`.

1. Table: `awk '{print $1}' hyclone-deps/build-guest/monika/dispatcher/syscall_table.txt | sort -u` (289 names).
2. Implemented, two sources:
   - `sed 's/^_moni_//' .../monika_implemented.txt | sort -u` (186);
   - `grep -ohE '^[a-zA-Z_ *0-9]*\b_moni_[a-zA-Z0-9_]+\s*\(' hyclone/monika/linux/*.cpp`, names extracted, `sort -u` (186);
   - `comm -3` of the two: empty.
3. Missing: `comm -23 table implemented` (107). Reverse: `comm -13 table implemented` (4).
4. Cross-check of the table: the `_kern_*` declarations in
   `airos/headers/private/system/syscalls.h` (303) minus the table leaves only
   the 14 `atomic_*` (x86-only, `#if` in the header); nothing is in the table
   but not the header.
5. Kernel implementations: lines matching `(^|[ \t*])_user_[a-z0-9_]+\(` in
   `airos/src/system/kernel` and `src/add-ons/kernel` (`*.c`, `*.cpp`),
   declarations and calls filtered out; each missing name looked up there,
   then the definition read.
6. Callers: `grep -rnoE '\b_kern_[a-z0-9_]+\b' airos/src` over `*.c *.cpp *.h *.S`,
   excluding `src/system/kernel/`, `src/system/boot/`, `libroot/stubbed/`
   (generated stub tables), `bin/debug/strace/` (name tables only),
   `src/tests/`, `src/tools/`, `src/build/`. This covers libroot, libnetwork,
   runtime_loader, kits, servers, bin, apps, preferences, add-ons and libs.
   The enclosing function of each call was found by the last line above it
   that starts a definition, then checked by hand where it looked wrong.
7. Notable programs: `grep -rlw <libroot wrapper>` (for example `kill_team`,
   `find_area`, `get_sem_info`, `wait_for_objects`) over `src/servers`,
   `src/kits`, `src/apps`; default services from `airos/data/launch/system`
   and `data/launch/user`.
8. What HyClone links: `hyclone/libroot/os/CMakeLists.txt` (guest libroot
   objects used as-is, except `system_time`, `time` arch hooks and `tls`,
   replaced by HyClone), `hyclone/runtime_loader/CMakeLists.txt` (guest
   runtime_loader objects), and the monika sources named in each row.
9. Plans read: `GOALS.md`, `specs/S1`, `S3`, `G1`, `G2`, `R4`.

## Reverse check: `_moni_` functions with no syscall in the table

| Function | File | Status |
|---|---|---|
| `_moni_getuid` | `monika/linux/userid.cpp:18` | Dead: no syscall `getuid` in the table and no caller in monika. The system has `getresuid` (implemented). |
| `_moni_getgid` | `monika/linux/userid.cpp:13` | Dead: same, `getresgid` replaces it. |
| `_moni_setreuid` | `monika/linux/userid.cpp:55` | Not a syscall any more, but used: `_moni_setresuid` calls it (`userid.cpp:167`). A helper, not dead; could be made `static`. |
| `_moni_setregid` | `monika/linux/userid.cpp:23` | Same: `_moni_setresgid` calls it (`userid.cpp:181`). |

The dispatcher still emits `extern` declarations only for table syscalls, so
the two dead functions are linked into libroot but never dispatched.
Removing them would not orphan the `getuid`/`getgid` servercalls:
`_moni_getresuid`/`_moni_getresgid` and the `setres*` checks use them
(`userid.cpp:134-175`).

## Per-syscall inventory

Columns: **Kernel** is the `_user_` definition in the air/OS tree (paths
under `src/system/kernel/` unless longer). **Callers** are guest userspace
paths under `src/` (file:line of the `_kern_` call), with the libroot or kit
function that wraps it, then notable users of that wrapper. **Cls** is the
impact class, **Eff** the effort. "Server" means the HyClone server must
answer (kernel objects, ports, semaphores, areas, teams, notifications).

### Threads and teams (13)

| Syscall (argc) | Kernel and what it does | Callers | Cls | Linux plan | Eff |
|---|---|---|---|---|---|
| `kill_team` (1) | `team.cpp:4430`: kills every thread of a team. | `system/libroot/os/team.c:31` `kill_team()`; used by `servers/registrar/ShutdownProcess.cpp:1780,1861`, `servers/mcp/Process.cpp:228,239`, `servers/media/media_server.cpp:266`, `servers/app/Desktop.cpp:2924`, `apps/deskbar/TeamMenuItem.cpp:135`, ProcessController, input_server's team monitor. | A | `kill(pid, SIGKILL)` (team id is the Linux pid). Security: first ask the server that the pid is a HyClone team of this session, so a guest cannot kill unrelated host processes of the same user. | S |
| `kill_thread` (1) | `thread.cpp:3653`: kills one thread (the whole team if it is the main thread). | `system/libroot/os/thread.c:138` `kill_thread()`; used by `servers/launch/Job.cpp:721` (a job's main thread), `kits/app/Roster.cpp:1995` (launch failure), `servers/app/EventDispatcher.cpp:324`, `servers/app/MessageLooper.cpp:55`, input_server, registrar. | A | Main thread of a team (tid == pid): same as `kill_team`. Other threads: Linux cannot kill one thread from outside; `tgkill` the emulated `SIGKILLTHR` (`shared_headers/extended_signal.h:31`, `SIGRTMIN+0`) and have the loader install a handler that ends the thread. No such handler exists today (grep finds no use of `SIGKILLTHR` in `haiku_loader/` or `monika/`), so a bare `tgkill` would kill the whole process (default action of an RT signal). Uncertain: what happens to locks the killed thread holds (same as on the guest kernel). | M |
| `unblock_threads` (3) | `thread.cpp:4034`: `user_unblock_thread` for up to 128 threads. | `system/libroot/posix/pthread/pthread_rwlock.cpp:277` (process-private rwlock unlock, waking readers); `kits/shared/RWLockManager.cpp:285` (used by userlandfs FUSE). | A | Loop over the existing `unblock_thread` servercall (`threading.cpp:45`), or add a batch servercall. | S |
| `estimate_max_scheduling_latency` (1) | `scheduler/scheduler.cpp:906`: estimates a thread's worst wake-up latency from its core's load. | `system/libroot/os/scheduler.c:63`; used by `kits/media/MediaEventLooper.cpp:183` (every media node), MediaPlayer, CodyCam. | A | Fixed answer (a few ms); Linux exposes nothing equivalent. Today the stub's negative ENOSYS value becomes the node's "latency". | S |
| `cancel_thread` (2) | `thread.cpp:3660`: sets the thread's cancel function and sends it `SIGNAL_CANCEL_THREAD` (same team only). | `system/libroot/posix/pthread/pthread_cancel.cpp:56` `pthread_cancel()`. | B | Emulate: store the cancel function per thread (TLS or loader table) and `tgkill` a reserved RT signal whose loader handler calls it. Needs a free reserved signal; uncertain which. | M |
| `wait_for_team` (2) | `team.cpp:4340`: waits for a team to end and returns its exit status. | `system/libroot/os/team.c:16` `wait_for_team()`; no other in-tree user found. | B | Same path as `wait_for_thread` on the team's main thread (team id == main thread id); the loader already reaps child teams there (G1). | S |
| `has_data` (1) | `thread.cpp:3916`: whether a thread has a pending `send_data` message. | `system/libroot/os/thread.c:250` `has_data()`; used by Expander and ZipOMatic `GenericThread`, PoorMan. | B | Server: new servercall next to `send_data`/`receive_data`. | S |
| `get_thread_affinity` (3) | `thread.cpp:4113`: reads a thread's CPU mask. | `libs/gnu/sched_affinity.cpp:23,53` (`pthread_getaffinity_np`, `sched_getaffinity`). | B | `sched_getaffinity(tid)`, converting Linux `cpu_set_t` to the guest `CPUSet`. | S |
| `set_thread_affinity` (3) | `thread.cpp:4155`: sets a thread's CPU mask. | `libs/gnu/sched_affinity.cpp:16,38`; `add-ons/media/plugins/sunxi_cedar/CedarDecoder.cpp:461,564`. | B | `sched_setaffinity(tid)` with conversion; Linux permission checks apply. | S |
| `get_cpu` (0) | `thread.cpp:4105`: CPU the caller runs on. | `libs/gnu/sched_getcpu.cpp:29` (fallback when the CPU has neither RDPID nor RDTSCP). | B | `getcpu` syscall. | S |
| `sigpending` (1) | `signal.cpp:2473`: pending signals of thread and team. | `system/libroot/posix/signal/sigpending.cpp:39` `sigpending()`. | B | `rt_sigpending` plus `SigSetLinuxToB`. | S |
| `get_current_team` (0) | `team.cpp:4486`: the caller's team id. | No userspace caller found (libroot uses the TLS/`getpid`). | C | `getpid`; trivial, for completeness. | S |
| `restore_signal_frame` (1) | `signal.cpp:2570`: returns from a guest signal handler by restoring the saved context. | No userspace caller: only the kernel's signal trampoline (`kernel/arch/x86/64/signals_compat_asm.S:42` and per-arch commpage code). | C | Keep the fatal stub (`gensyscalls.cpp:40`). HyClone installs handlers with Linux `sigaction` and its own `__restore_rt` (`monika/linux/signal_restore.S`), so the guest trampoline is never used. | S |

### Semaphores, ports and other IPC (24)

Kernel paths are under `src/system/kernel/`. The guest semaphores (`create_sem`
and friends) live in the server (`hyclone_server/hsemaphore.cpp`); there is
no servercall for a semaphore's info, owner, or an atomic release-and-acquire
yet (servercall list: `shared_headers/servercall_defs.h`).

| Syscall (argc) | Kernel and what it does | Callers | Cls | Linux plan | Eff |
|---|---|---|---|---|---|
| `get_sem_info` (3) | `sem.cpp:1248`: fills `sem_info` (name, team, count, latest holder). | `system/libroot/os/sem.c:87` `_get_sem_info()`; used by `kits/media/SharedBufferList.cpp:486` (reclaims buffers whose semaphore is gone), `servers/mcp/TeamTools.cpp`, `bin/listsem.c`, `bin/ps.c`. | A | Server: new servercall. | S |
| `get_next_sem_info` (4) | `sem.cpp:1265`: iterates a team's semaphores. | `system/libroot/os/sem.c:94` `_get_next_sem_info()`; `bin/listsem.c`, `bin/ps.c`. | B | Server: new servercall (cookie iteration, as `get_next_port_info`). | S |
| `set_sem_owner` (2) | `sem.cpp:1290`: moves a semaphore to another team. | `system/libroot/os/sem.c:80`; `bin/release.c:62,72`; other uses are kernel drivers. | B | Server (as `set_port_owner`). | S |
| `switch_sem` (2) | `sem.cpp:1187`: releases one semaphore and acquires another atomically. | `system/libroot/os/sem.c:45` `switch_sem()`; no other in-tree user found. | B | Server: one call that does both under the semaphore lock. | M |
| `switch_sem_etc` (5) | `sem.cpp:1200`: same, with count, flags and timeout. | `system/libroot/os/sem.c:52`. | B | Server, with `switch_sem`. | M |
| `mutex_sem_acquire` (4) | `locks/user_mutex.cpp:660`: blocks on an unnamed POSIX semaphore's counter word (slow path). | `system/libroot/posix/semaphore.cpp:195` (`unnamed_sem_timedwait`, behind `sem_wait`/`sem_timedwait`); used by userlandfs FUSE and ported programs. | A | Host futex on the counter word, like the loader's user-mutex code (`haiku_loader/loader_mutex.cpp`); shared (`pshared`) semaphores need a non-private futex. Without it a contended `sem_wait` fails. | M |
| `mutex_sem_release` (2) | `locks/user_mutex.cpp:689`: wakes a waiter of an unnamed semaphore. | `system/libroot/posix/semaphore.cpp:147` (`unnamed_sem_post`). | A | `futex(FUTEX_WAKE)`, with `mutex_sem_acquire`. | S |
| `realtime_sem_close` (2) | `posix/realtime_sem.cpp:728`: closes a named POSIX semaphore. | `system/libroot/posix/semaphore.cpp:100` `sem_close()`. | B | See note below; Linux `sem_close` on the mapped `sem_t`. | M |
| `realtime_sem_get_value` (2) | `posix/realtime_sem.cpp:769`. | `system/libroot/posix/semaphore.cpp:300` `sem_getvalue()`. | B | Linux `sem_getvalue`. | S |
| `realtime_sem_post` (1) | `posix/realtime_sem.cpp:795`. | `system/libroot/posix/semaphore.cpp:204` `sem_post()`. | B | Linux `sem_post`. | S |
| `realtime_sem_unlink` (1) | `posix/realtime_sem.cpp:755`. | `system/libroot/posix/semaphore.cpp:112` `sem_unlink()`. | B | Linux `sem_unlink` (name must stay inside a per-prefix namespace; `/dev/shm` is shared with host programs). | S |
| `realtime_sem_wait` (3) | `posix/realtime_sem.cpp:806`: waits with flags and timeout. | `system/libroot/posix/semaphore.cpp:220,240,254` (`sem_timedwait`, `sem_trywait`). | B | Linux `sem_timedwait`/`sem_trywait`. | M |
| `writev_port_etc` (7) | `port.cpp:1917`: writes a port message gathered from an iovec. | No userspace caller found (libroot's `write_port_etc` uses `_kern_write_port_etc`). | C | Gather into one buffer and use the `write_port_etc` servercall; for completeness only. | S |
| `wait_for_objects` (4) | `events/wait_for_objects.cpp:1081`: waits on a mix of fds, semaphores, ports and threads. | `system/libroot/os/wait_for_objects.cpp:14,22`; used by `servers/power/power_daemon.cpp:161` (default service, `data/launch/system:109`), `kits/debug/DebugLooper.cpp:277`, `kits/network/libnetservices2/HttpSession.cpp:359`, `kits/device/SerialPort.cpp:477`. | A | fds only: `poll`. Semaphores, ports and threads: needs the server (it owns those objects) and a way to wake a `poll` (an eventfd per waiter, or a server-side wait that also watches the fds). S3 names it. | L |
| `event_queue_create` (1) | `events/event_queue.cpp:606`: creates an event queue fd (kqueue backend). | `libs/bsd/kqueue.cpp:19` `kqueue()`. | B | A real fd (e.g. `epoll_create1`) plus a monika table for non-fd objects. S3 names it. | L (with the two below) |
| `event_queue_select` (3) | `events/event_queue.cpp:640`: adds, changes or removes watched objects. | `libs/bsd/kqueue.cpp:154,186` `kevent()`. | B | `epoll_ctl` for fds; server for semaphores, ports, threads (same mechanism as `wait_for_objects`). | L |
| `event_queue_wait` (5) | `events/event_queue.cpp:691`: collects ready events with timeout. | `libs/bsd/kqueue.cpp:263` `kevent()`. | B | `epoll_wait` plus the server events. | L |
| `xsi_msgget` (2) | `posix/xsi_message_queue.cpp:597`. | `system/libroot/posix/sys/xsi_msg_queue.cpp:34` `msgget()`. | B | Linux `msgget`; IPC flag values converted. Note: SysV keys are shared with host programs of the IPC namespace (isolation question for P2/K1). | S |
| `xsi_msgctl` (3) | `posix/xsi_message_queue.cpp:487`. | `system/libroot/posix/sys/xsi_msg_queue.cpp:27` `msgctl()`. | B | Linux `msgctl`, converting `msqid_ds` both ways. | M |
| `xsi_msgsnd` (4) | `posix/xsi_message_queue.cpp:776`. | `system/libroot/posix/sys/xsi_msg_queue.cpp:51` `msgsnd()`. | B | Linux `msgsnd` (`long mtype` is 64-bit on both). | S |
| `xsi_msgrcv` (5) | `posix/xsi_message_queue.cpp:678`. | `system/libroot/posix/sys/xsi_msg_queue.cpp:42` `msgrcv()`. | B | Linux `msgrcv`. | S |
| `xsi_semget` (3) | `posix/xsi_semaphore.cpp:677`. | `system/libroot/posix/sys/xsi_sem.cpp:27` `semget()`. | B | Linux `semget`; same isolation note. | S |
| `xsi_semctl` (4) | `posix/xsi_semaphore.cpp:784`. | `system/libroot/posix/sys/xsi_sem.cpp:43,53` `semctl()`. | B | Linux `semctl`, converting `semid_ds` and the command values. | M |
| `xsi_semop` (3) | `posix/xsi_semaphore.cpp:1021`. | `system/libroot/posix/sys/xsi_sem.cpp:65` `semop()`. | B | Linux `semop` (`struct sembuf` layout to check). | S |

Note on named POSIX semaphores: `realtime_sem_open` is implemented, but
through Linux `sem_open` in the loader
(`haiku_loader/sys/linux/loader_semaphore.cpp:12-34`), and it never fills the
guest `sem_t`'s `u.named_sem_id`, which libroot passes to every other
`realtime_sem_*` call (`semaphore.cpp:100,204,220`). So the five missing calls
need `open` reworked too: either store an id that maps back to the Linux
`sem_t`, or move named semaphores to the server.

### Memory and areas (5)

| Syscall (argc) | Kernel and what it does | Callers | Cls | Linux plan | Eff |
|---|---|---|---|---|---|
| `find_area` (1) | `vm/vm.cpp:6350`: finds an area id by name, system-wide. | `system/libroot/os/area.c:53` `find_area()`; used by `kits/media/TimeSource.cpp:474` (`__timesource_buf_<id>`, every `BTimeSource`). | A | Server: it registers areas with their names (`register_area`); add a lookup-by-name servercall. | S |
| `memory_advice` (3) | `vm/vm.cpp:7086`: `MADV_NORMAL/SEQUENTIAL/RANDOM/WILLNEED` accepted, `MADV_DONTNEED` drops pages, `MADV_FREE` frees them. | `system/libroot/posix/sys/mman.cpp:186,199` (`madvise`, `posix_madvise`); `posix/malloc/debug/guarded_heap.cpp`; ported programs. | B | Linux `madvise` with the advice values converted. Uncertain: `MADV_DONTNEED` on HyClone's shared (memfd-backed) area mappings does not zero pages as it would on private memory; check against the guest kernel's semantics. | S |
| `munlock` (2) | `vm/vm.cpp:7244`: unlocks a range locked by `mlock`. | `system/libroot/posix/sys/mman.cpp:213` `munlock()`. | B | Linux `munlock` plus the `set_memory_lock` servercall, mirroring `_moni_mlock` (`monika/linux/mman.cpp:959`). | S |
| `clear_caches` (3) | `cpu.cpp:365`: flushes/invalidates instruction or data caches for a range. | `system/libroot/os/image.cpp:317` `clear_caches()`; `system/libroot/os/arch/riscv64/cachectl.cpp`; JIT-style users. | B | x86_64: nothing to do, return. arm64 (A1): `__builtin___clear_cache` in userspace. | S |
| `get_memory_properties` (4) | `vm/vm.cpp:7132`: protection and wiring of the area at an address (other teams need root). | `system/libroot/os/memory.cpp:16`; used by `kits/debugger/debugger_interface/local/LocalDebuggerInterface.cpp`. | B | Own team: protection from `/proc/self/maps` or the server's area table, lock from the server's `set_memory_lock` record. Other teams: server, owner check. | M |

### Files and VFS (12)

Kernel paths are under `src/system/kernel/fs/`.

| Syscall (argc) | Kernel and what it does | Callers | Cls | Linux plan | Eff |
|---|---|---|---|---|---|
| `close_range` (3) | `fd.cpp:1115`: closes (or marks close-on-exec) a range of fds. | `libs/bsd/closefrom.cpp:17,24` (`closefrom`, `close_range`); ported programs (ssh, shells, daemons). | A | Linux `close_range`, split around the loader's protected fds (`loader_is_protected_fd`, `haiku_loader/loader_protectedfd.h:4`; S3 names `sMinProtectedFd` in `loader_servercalls.cpp`) and unregistering each fd from the server as `_moni_close` does. Flag value to convert. | S |
| `sync` (0) | `vfs.cpp:9175` (calls `_kern_sync`, `vfs.cpp:8432`): syncs every mounted volume. | `system/libroot/posix/unistd/sync.c:35` `sync()`; used by `servers/registrar/ShutdownProcess.cpp:1391-1436`, `servers/mcp/DriverTools.cpp:366,397`, coreutils `sync`. | A | Linux `syncfs` on the prefix (cheaper and confined) or `sync`. | S |
| `preallocate` (3) | `vfs.cpp:9516`: reserves file space. | `system/libroot/posix/fcntl.cpp:105` `posix_fallocate()`. | B | Linux `fallocate(fd, 0, off, len)`. | S |
| `rename_attr` (4) | `vfs.cpp:10138`: renames an attribute, possibly between files. | `kits/storage/Node.cpp:291` `BNode::RenameAttr()`. | B | Server: attributes are server-managed (`get_attr_path`, `read_attr`, `remove_attr`); rename in its attribute store. | S |
| `lock_node` (1) | `vfs.cpp:9502`: mandatory exclusive lock of a vnode (others get `B_BUSY`, `vfs.cpp:6567-6571`). | `kits/storage/Node.cpp:225` `BNode::Lock()`; `system/libroot/os/arch/x86/compatibility.c:65` (32-bit only). | B | Emulate with `flock(LOCK_EX\|LOCK_NB)`. Uncertain: Linux locks are advisory, so other openers are not refused as on the guest. | S |
| `unlock_node` (1) | `vfs.cpp:9509`. | `kits/storage/Node.cpp:235` `BNode::Unlock()`; `compatibility.c:72` (32-bit); `add-ons/kernel/file_systems/fat/kernel_interface.cpp:3112` is kernel code (`#ifndef FS_SHELL`). | B | `flock(LOCK_UN)`, with `lock_node`. | S |
| `write_fs_info` (3) | `vfs.cpp:9137`: changes volume info (name). | `kits/storage/Volume.cpp:209` `BVolume::SetName()`. | B | Fixed answer `B_NOT_ALLOWED` (HyClone must not rename host file systems); possibly allow for its own `ramfs` mounts. | S |
| `get_next_fd_info` (4) | `vfs.cpp:9182`: iterates a team's open fds (root only). | `bin/fdinfo.cpp:75`. | B | `/proc/<pid>/fd` and `fdinfo`, or the server's fd registry; keep the root check through the server's uid emulation. | M |
| `create_dir_entry_ref` (4) | `vfs.cpp:9523`: `mkdir` relative to a (device, inode) directory ref. | No userspace caller found. | C | Server resolves the entry ref (as `open_dir_entry_ref`), then `mkdirat`; completeness only. | S |
| `open_index_dir` (1) | `vfs.cpp:10165`: opens a volume's index directory. | `system/libroot/os/fs_index.c:62` `fs_open_index_dir()`; `lsindex`, index_server. | B | Keep ENOSYS: HyClone has no indexes, and `read_index_stat`/`create_index` already return ENOSYS on purpose (`monika/linux/io.cpp:1452-1460`). Could return an empty directory instead. | S |
| `remove_index` (2) | `vfs.cpp:10211`. | `system/libroot/os/fs_index.c:32` `fs_remove_index()`. | B | Keep ENOSYS (no indexes). | S |
| `open_query` (6) | `vfs.cpp:10321`: opens a (live) attribute query on a volume. | `kits/storage/Query.cpp:322` `BQuery::Fetch()`; `system/libroot/os/fs_query.cpp:31` `open_query_etc()`; users: Tracker find and query windows, mail_daemon, index_server. `BRoster` skips volumes without the `BEOS:APP_SIG` index (`kits/app/Roster.cpp:335-345`), so it does not reach it. | B | Keep ENOSYS for now (no indexes). A real one is a server-side query walker over the attribute store, plus live updates through node monitoring: L. | L |

### Sockets and network (4)

| Syscall (argc) | Kernel and what it does | Callers | Cls | Linux plan | Eff |
|---|---|---|---|---|---|
| `sendmsg` (3) | `fs/socket.cpp:1147`: sends with a `msghdr` (scatter, address, control data). | `system/libnetwork/socket.cpp:323` `sendmsg()`; `bin/network/ping/ping6.c`, input_server `shortcut_catcher`, ported programs (ssh, D-Bus-style fd passing). | A | Linux `sendmsg`: convert the `msghdr` layout, the socket address (as `_moni_sendto` does, `monika/linux/socket.cpp:260`), flags, and control messages; `SCM_RIGHTS` fds pass through as Linux fds (S3). | M |
| `recvmsg` (3) | `fs/socket.cpp:1055`. | `system/libnetwork/socket.cpp:292` `recvmsg()`; `bin/network/ping/ping.c`, `ping6.c`, `traceroute6.c`. | A | Linux `recvmsg`, converting back; received `SCM_RIGHTS` fds must be registered with the server like other new fds, and must not land on protected fd numbers. | M |
| `sockatmark` (1) | `fs/socket.cpp:1312`: whether the socket is at the out-of-band mark. | `system/libnetwork/socket.cpp:429` `sockatmark()`. | B | `ioctl(fd, SIOCATMARK)`. | S |
| `get_next_socket_stat` (3) | `fs/socket.cpp:1348`: iterates the stack's sockets (`net_stat`). | `bin/network/netstat/netstat.cpp:270`. | B | Parse `/proc/net/{tcp,tcp6,udp,udp6,unix}` into `net_stat`. These list every socket in the network namespace (all host users), which the host user can read anyway. | M |

### Time (7)

Kernel paths are under `src/system/kernel/`. HyClone takes wall-clock time and
the time zone from the host (`_moni_get_timezone`, `monika/linux/time.cpp:16`;
`__arch_get_system_time_offset`, `hyclone/libroot/os/time.cpp`). Setting the
host clock needs `CAP_SYS_TIME`, which HyClone must not have.

| Syscall (argc) | Kernel and what it does | Callers | Cls | Linux plan | Eff |
|---|---|---|---|---|---|
| `set_real_time_clock_is_gmt` (1) | `real_time_clock.cpp:325`: whether the hardware clock keeps GMT or local time (root only). | `servers/launch/InitRealTimeClockJob.cpp:66` (launch_daemon, every start), `preferences/time/ZoneView.cpp:624`. | A | Emulate: accept and return `B_OK` (the host clock is always UTC; there is no hardware clock to configure). launch_daemon ignores the result, so today it only costs a log line. | S |
| `set_timezone` (3) | `real_time_clock.cpp:264`: sets the system time-zone offset and name (root only). | `servers/launch/InitRealTimeClockJob.cpp:95` (every start), `preferences/time/ZoneView.cpp:546`. | A | Emulate: accept and return `B_OK` without changing the host. Optional: store it in the server per session so `get_timezone` returns the guest's choice. Policy decision (host zone authoritative or guest zone); not decided anywhere yet. | S |
| `get_real_time_clock_is_gmt` (1) | `real_time_clock.cpp:351`. | `preferences/time/ZoneView.cpp:562`. | B | Fixed answer `true`, or the stored value from `set_real_time_clock_is_gmt`. | S |
| `set_real_time_clock` (1) | `real_time_clock.cpp:253`: sets wall-clock time (root only). | `system/libroot/os/time.cpp:65` `set_real_time_clock()`, `system/libroot/posix/time/stime.c:23` `stime()`. | B | Fixed answer `B_NOT_ALLOWED`; never call `settimeofday`/`clock_settime` on the host. | S |
| `set_clock` (2) | `UserTimer.cpp:1620`: sets `CLOCK_REALTIME` (root) or offsets the caller's thread/team CPU clock. | `system/libroot/posix/time/clock_support.cpp:94` `clock_settime()`. | B | `CLOCK_REALTIME`: `B_NOT_ALLOWED`; `CLOCK_MONOTONIC`: `B_BAD_VALUE` (as the kernel); CPU clocks: `B_NOT_SUPPORTED` (Linux cannot offset them). | S |
| `get_cpuclockid` (3) | `UserTimer.cpp:1704`: makes a CPU-time clock id for a team or thread (`id \| CPUCLOCK_*`). | `system/libroot/posix/time/clock_support.cpp:150,169` (`clock_getcpuclockid`, `pthread_getcpuclockid`). | B | Check the id exists, return the guest encoding; then teach `_moni_get_clock` (`monika/linux/time.cpp:26`, which returns ENOSYS for positive ids today) and the timer code to map it to Linux `MAKE_PROCESS_CPUCLOCK`/thread clocks (`monika/linux/linux_cpu_timers.h`). | M |
| `system_time` (0) | `real_time_clock.cpp:244`: monotonic microseconds. | `system/runtime_loader/elf.cpp:570-616`, `images.cpp:388,396`, only when `HAIKU_LOADER_TIMING=1` (`elf.cpp:568-570`). libroot's `system_time()` is HyClone's own (`hyclone/libroot/os/system_time.cpp`). | B | `clock_gettime(CLOCK_MONOTONIC)` scaled to µs, consistent with HyClone's `system_time()`. | S |

### Debugging and tracing (14)

Kernel paths are under `src/system/kernel/`. HyClone has the debugger
registration servercalls (`install_team_debugger`, `install_default_debugger`,
`register_nub`) and a loader side (`haiku_loader/loader_debugger.cpp`); the
debugger port protocol belongs to [R2f](specs/R2f-messaging.md).

| Syscall (argc) | Kernel and what it does | Callers | Cls | Linux plan | Eff |
|---|---|---|---|---|---|
| `kernel_debugger` (1) | `debug/debug.cpp:2629`: enters the kernel debugger with a message (root only). | `servers/registrar/ShutdownProcess.cpp:1468` (after `_kern_shutdown`, in an endless loop), `bin/debug/kernel_debugger.cpp:35`. | A | Emulate: print the message (`debug_output`), then block the calling thread instead of returning, so the registrar's terminal loop does not spin at 100% CPU calling the stub. | S |
| `ktrace_output` (1) | `debug/tracing.cpp:1857`: appends a line to the kernel trace buffer. | `system/libroot/os/debug.c:318` (`ktrace_vprintf`/`ktrace_printf`); `system/runtime_loader/utility.cpp:135` (only with `RUNTIME_LOADER_TRACING`); `KTRACE` macros in `kits/app/Message.cpp:59` and `servers/app/drawing/Overlay.cpp:20` when tracing is compiled in. | B | Forward to the `debug_output` servercall, or drop silently. | S |
| `read_kernel_image_symbols` (6) | `elf.cpp:2890`: copies the symbol table of a kernel image or the commpage. | `kits/debug/Image.cpp:416-482` (`KernelImage::Init`, `CommPageImage::Init`); `system/runtime_loader/commpage.cpp:70,82` (commpage symbol lookup for backtraces). | B | Fixed answer `B_BAD_IMAGE_ID` / `B_ENTRY_NOT_FOUND` (HyClone has no guest kernel image, and its commpage carries no symbol table); callers handle errors. | S |
| `disable_debugger` (1) | `debug/user_debugger.cpp:2992`: sets or clears "do not start a debugger on crash" for the team, returns the old state. | `system/libroot/os/debug.c:71`; `apps/mediaconverter/app/JobProcess.cpp`, `engine/NvencEncoder.cpp`. | B | Keep a per-team flag in the loader (or server) and honour it where a crash would notify the debugger. | S |
| `debug_thread` (1) | `debug/user_debugger.cpp:3105`: stops a thread and hands it to its team's debugger. | `system/libroot/os/debug.c:99`; `servers/app/Desktop.cpp:4708` (a direct-screen client that holds the lock too long), ProcessController, Debugger. | B | Server/R2f: stop the thread (as `suspend_thread`) and send the debugger message; needs the nub protocol. | M |
| `remove_team_debugger` (1) | `debug/user_debugger.cpp:3055`: detaches the team's debugger. | `system/libroot/os/debug.c:92`. | B | Server/R2f, opposite of `install_team_debugger`. | M |
| `wait_for_debugger` (0) | `debug/user_debugger.cpp:3160`: blocks until a debugger is installed. | `system/libroot/os/debug.c:115`. | B | Server/R2f: block until `install_team_debugger` for this team. | M |
| `set_debugger_breakpoint` (4) | `debug/user_debugger.cpp:3169`: installs a hardware break- or watchpoint in the caller's team. | `system/libroot/os/debug.c:122,136` (`set_debugger_breakpoint`, `set_debugger_watchpoint`). | B | Uncertain: `perf_event_open(PERF_TYPE_BREAKPOINT)` on the own threads is the only unprivileged Linux path known here; delivery to the guest debugger port is R2f work. | M |
| `clear_debugger_breakpoint` (2) | `debug/user_debugger.cpp:3203`. | `system/libroot/os/debug.c:129,143`. | B | With `set_debugger_breakpoint`. | M |
| `system_profiler_start` (1) | `debug/system_profiler.cpp:1577`: starts kernel sampling into a shared buffer. | `bin/debug/profile/profile.cpp:717`, `bin/debug/scheduling_recorder/scheduling_recorder.cpp:153`. | C | Keep ENOSYS: needs kernel-side sampling and scheduler events; `perf_event_open` could approximate sampling but system-wide profiling needs privileges HyClone must not have. | S |
| `system_profiler_next_buffer` (2) | `debug/system_profiler.cpp:1643`. | `profile.cpp:753`, `scheduling_recorder.cpp:187`. | C | Keep ENOSYS. | S |
| `system_profiler_stop` (0) | `debug/system_profiler.cpp:1673`. | `profile.cpp:771`, `scheduling_recorder.cpp:204`. | C | Keep ENOSYS. | S |
| `system_profiler_recorded` (1) | `debug/system_profiler.cpp:1695`: reads a boot-time recording. | `profile.cpp:800`, `scheduling_recorder.cpp:211`. | C | Keep ENOSYS (no guest boot). | S |
| `analyze_scheduling` (5) | `scheduler/scheduling_analysis.cpp:824`: analyzes the kernel's scheduler trace for a time range. | `bin/debug/time_stats/scheduling_analysis.cpp:147`. | C | Keep ENOSYS: depends on kernel scheduler tracing. | S |

### Disk devices and display (25)

Kernel paths are under `src/system/kernel/disk_device_manager/ddm_userland_interface.cpp`
unless noted (written `ddm:<line>`). HyClone manages no disk devices:
`_moni_get_next_disk_device_id` reports none and `_moni_start_watching_disks`
returns ENOSYS (`monika/linux/disk.cpp:14-25`). Answers below stay consistent
with "no devices". Every modification call would need raw block-device access
(root, or a loop device), which HyClone must not have; the guest's own disk
tools have no meaning on the host.

| Syscall (argc) | Kernel and what it does | Callers | Cls | Linux plan | Eff |
|---|---|---|---|---|---|
| `find_disk_device` (2) | `ddm:214`: device id for a device path. | `kits/storage/disk_device/DiskDeviceRoster.cpp:446` `GetDeviceForPath()`; mkfs, checkfs, mountvolume, DriveSetup. | B | Fixed answer `B_ENTRY_NOT_FOUND`. | S |
| `find_partition` (2) | `ddm:244`: partition id for a path. | `DiskDeviceRoster.cpp:464` `GetPartitionForPath()`. | B | Fixed answer `B_ENTRY_NOT_FOUND`. | S |
| `find_file_disk_device` (2) | `ddm:279`: id of a registered file (image) device. | `DiskDeviceRoster.cpp:490` `GetFileDeviceForPath()`; `bin/diskimage.cpp`. | B | Fixed answer `B_ENTRY_NOT_FOUND`. | S |
| `get_disk_device_data` (5) | `ddm:349`: copies a device's partition tree. | `kits/storage/disk_device/DiskDevice.cpp:425` `BDiskDevice::_GetData()`. | B | Fixed answer `B_ENTRY_NOT_FOUND` (no ids are ever handed out). | S |
| `get_file_disk_device_path` (3) | `ddm:443`: image file path of a file device. | `DiskDevice.cpp:380` `BDiskDevice::GetFilePath()`. | B | Fixed answer `B_ENTRY_NOT_FOUND`. | S |
| `get_disk_system_info` (2) | `ddm:474`: info on one disk system (file system or partitioning add-on). | `kits/storage/disk_device/DiskSystem.cpp:339`. | B | Fixed answer `B_ENTRY_NOT_FOUND`. Possible later: list the file systems HyClone can mount (`ramfs`, the host). | S |
| `get_next_disk_system_info` (2) | `ddm:492`: iterates disk systems. | `DiskDeviceRoster.cpp:118,142` (`GetNextDiskSystem`, `GetDiskSystem`); mkfs, DriveSetup. | B | Fixed answer `B_ENTRY_NOT_FOUND` (empty list). | S |
| `stop_watching_disks` (2) | `ddm:1406`: stops disk-device notifications to a port. | `DiskDeviceRoster.cpp:541` `StopWatching()`. | B | Return `B_OK` (nothing is watched), pairing with `start_watching_disks`. | S |
| `find_disk_system` (2) | `ddm:520`: disk system by name. | No userspace caller found. | C | Fixed answer `B_ENTRY_NOT_FOUND`. | S |
| `register_file_device` (1) | `ddm:404`: makes an image file a disk device. | `DiskDeviceRoster.cpp:158`; `bin/diskimage.cpp`. | C | Keep ENOSYS: would need a loop device (root). | S |
| `unregister_file_device` (2) | `ddm:425`. | `DiskDeviceRoster.cpp:167,176`. | C | Keep ENOSYS. | S |
| `initialize_partition` (5) | `ddm:1109`: writes a new file system or partition map. | `kits/storage/disk_device/jobs/InitializeJob.cpp:54`. | C | Keep ENOSYS (raw device writes). | S |
| `uninitialize_partition` (4) | `ddm:1187`. | `jobs/UninitializeJob.cpp:36`. | C | Keep ENOSYS. | S |
| `create_child_partition` (9) | `ddm:1263`. | `jobs/CreateChildJob.cpp:61`. | C | Keep ENOSYS. | S |
| `delete_child_partition` (4) | `ddm:1333`. | `jobs/DeleteChildJob.cpp:33`. | C | Keep ENOSYS. | S |
| `defragment_partition` (2) | `ddm:544`. | `jobs/DefragmentJob.cpp:31`. | C | Keep ENOSYS. | S |
| `repair_partition` (3) | `ddm:593`. | `jobs/RepairJob.cpp:33`. | C | Keep ENOSYS. | S |
| `resize_partition` (6) | `ddm:643`. | `jobs/ResizeJob.cpp:37`. | C | Keep ENOSYS. | S |
| `move_partition` (8) | `ddm:733`. | `jobs/MoveJob.cpp:81`. | C | Keep ENOSYS. | S |
| `set_partition_name` (5) | `ddm:774`. | `jobs/SetStringJob.cpp:65`. | C | Keep ENOSYS. | S |
| `set_partition_content_name` (3) | `ddm:849`. | `jobs/SetStringJob.cpp:71`. | C | Keep ENOSYS. | S |
| `set_partition_type` (5) | `ddm:902`. | `jobs/SetStringJob.cpp:75`. | C | Keep ENOSYS. | S |
| `set_partition_parameters` (5) | `ddm:978`. | `jobs/SetStringJob.cpp:81`. | C | Keep ENOSYS. | S |
| `set_partition_content_parameters` (3) | `ddm:1054`. | `jobs/SetStringJob.cpp:87`. | C | Keep ENOSYS. | S |
| `frame_buffer_update` (5) | `debug/frame_buffer_console.cpp:556`: tells the kernel debugger's on-screen console where the frame buffer is (root only). | `servers/app/drawing/interface/local/AccelerantHWInterface.cpp:860` (accelerant screen only). | C | Return `B_OK` (no kernel console). Not reached with the remote screen HyClone uses (G1, G2); a nested accelerant screen is not planned. | S |

### System information (3)

| Syscall (argc) | Kernel and what it does | Callers | Cls | Linux plan | Eff |
|---|---|---|---|---|---|
| `get_loadavg` (2) | `scheduler/scheduler_load.cpp:52`: copies the 1/5/15-minute load (`struct loadavg { uint32 ldavg[3]; long fscale; }`, `headers/private/system/scheduler_defs.h:65`). | `libs/bsd/getloadavg.cpp:18` `getloadavg()`; `uptime`, `top`-style tools. | A | `/proc/loadavg` (S3), or `sysinfo(2)` loads (fixed point, shift 16) rescaled to the guest `fscale`. | S |
| `set_cpu_enabled` (2) | `cpu.cpp:382`: enables or disables a CPU (root only). | ProcessController (`apps/processcontroller/ProcessController.cpp:503`), Pulse (`apps/pulse/CPUButton.cpp:242`, `PulseView.cpp:150`), `system/libroot/os/arch/x86/compatibility.c:86` (32-bit). | B | Fixed answer `B_NOT_ALLOWED`: taking host CPUs offline needs root and is not the guest's business. `cpu_enabled` is already implemented. | S |
| `get_cpuid` (3) | `arch/x86/arch_system_info.cpp:181`: runs CPUID on a given CPU. | Only `system/libroot/os/arch/x86/system_info.c:14` (32-bit x86). On x86_64, libroot's `get_cpuid()` executes CPUID itself (`system/libroot/os/arch/x86_64/system_info.cpp`), so app_server's `Painter.cpp:145`, `sched_getcpu` and the ffmpeg plugin never reach the syscall. | C | Not reached on x86_64; if ever needed, execute `cpuid` in monika. | S |

## Not checked / uncertain

- **Nothing was run.** Classes come from reading callers, not from S3 step 1's
  measurement. In particular it is not known which of these (if any) cause
  the G1 crashes of net_server, media_server and mcp_server; G1 attributes
  net_server's to `AF_LINK` sockets, which is not a missing syscall.
- Callers in ported software outside the air/OS tree (bash, coreutils, git,
  python, ssh in HaikuPorts packages) were not searched; their libc calls
  reach the same libroot wrappers listed here (for example `closefrom`,
  `sendmsg`, `sem_wait`, `madvise`, `posix_fallocate`, `getloadavg`, and
  `sched_getaffinity` through libgnu). Whether coreutils' `nproc` uses
  libgnu's `sched_getaffinity` on this system was not checked.
- Enclosing-function names were found by a heuristic and spot-checked; for
  `pthread_rwlock.cpp:277` the function is the process-private
  (`LocalRWLock`) unlock path, by reading, not by the heuristic.
- `kill_thread` for a non-main thread: the design (an `SIGKILLTHR` handler
  that ends the thread) is a proposal; the behaviour of a thread killed while
  it holds a loader or monika lock is not analysed.
- `cancel_thread`: which reserved realtime signal could carry the cancel
  request is not checked (`shared_headers/extended_signal.h` reserves a few).
- `lock_node`: Linux has no mandatory per-vnode lock; the `flock` emulation is
  weaker than the guest's `B_BUSY` semantics.
- `memory_advice`: `MADV_DONTNEED` semantics on HyClone's shared area mappings
  versus the guest kernel's `dont_need_address_range` not compared.
- `set_debugger_breakpoint`: whether `perf_event_open` breakpoints are allowed
  for an unprivileged user on the target hosts (`perf_event_paranoid`) is not
  checked.
- XSI IPC and named POSIX semaphores share Linux namespaces with host
  programs (SysV keys, `/dev/shm`); how P2/K1 isolate a prefix there is not
  decided.
- Struct layouts that a Linux mapping must convert (`msghdr`/`cmsghdr`,
  `msqid_ds`, `semid_ds`, `sembuf`, `net_stat`, `fd_info`, the guest
  `CPUSet`) were not compared field by field; S4's struct layout check is the
  place for that.
- The `close_range` and `memory_advice` flag/advice values were not compared
  with Linux's.
- Incidental finding, outside this inventory: `_moni_sync_memory` computes
  `linuxFlags` but passes the guest `flags` to `msync`
  (`monika/linux/mman.cpp:979-995`). Guest `MS_SYNC` (0x02,
  `mman.cpp:27`) is Linux `MS_INVALIDATE` (2), and guest `MS_INVALIDATE`
  (0x04) is Linux `MS_SYNC` (4), so `msync(MS_SYNC)` does not sync on the
  host. **Fixed 2026-12-12:** `msync` now gets `linuxFlags` (checked
  against the system's `sys/mman.h`, where the flags are 0x1/0x2/0x4).
