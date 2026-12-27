# The loader in Rust (R3)

- **Spec:** docs/goals/specs/R3-loader.md.
- **Crates:** `hyclone-loader-core` (safe logic, tested on the host),
  `haiku-loader` (the binary; every `unsafe` block in its `sys` module),
  `hyclone-loader-spikes` (the three first tests).
- **Build:** `cmake/RustLoader.cmake` builds it with Cargo and installs it
  as `bin/haiku_loader`, in guest builds only (`HYCLONE_BUILD_GUEST`).
- **History:** the Rust loader replaced a C++ one (`haiku_loader/`). It
  became the default on 2026-12-23 (the option `HYCLONE_RUST_LOADER`, by
  the project owner's decision once the security suite and the checks of
  §6 passed), and the C++ loader and the option were deleted in 9de2449
  (2026-12-25, docs/rust/architecture-cxx-removal.md milestone D1). Its
  sources are in the history before that commit; §6 and §6.1 are dated
  records of runs made while it still existed.

## 1. The three first tests

ARCHITECTURE.md §6.1 named three behaviours of a Rust `std` binary that
matter in a process shared with guest code. Each is a test in
`crates/hyclone-loader-spikes/tests/std_runtime.rs`, over two small
programs: `std-main` (an ordinary `fn main`) and `no-main`
(`#![no_main]` with a C `main`, linked with `std` but without its
start-up, `std::rt::lang_start`).

### 1.1 `SIGPIPE`

Observed (rustc 1.99.1, glibc, the build image):

| | `SIGPIPE` | after `exec` | `yes` exec'd, reader gone after one line |
|---|---|---|---|
| `std-main` | ignored | ignored (whatever it was given) | survives, exits 1 (write error) |
| `no-main` | as inherited | as inherited | killed by `SIGPIPE` |

`std`'s start-up sets `SIGPIPE` to `SIG_IGN` unconditionally, and an
ignored signal stays ignored across `execve`. A loader built as an
ordinary binary would hand every guest an ignored `SIGPIPE` (`yes | head`
would loop on write errors), and could not even restore the right value:
by the time `main` runs, whether the parent had ignored the signal is
lost. `no_main` keeps what the process was given, which is the kernel's
own rule for `exec` (`team.cpp:Team::ResetSignalsOnExec` keeps ignored
dispositions). **Conclusion:** the loader is `#![no_main]`; it never
touches `SIGPIPE`. The end-to-end proof, `yes | head -1` in a guest
`bash`, is in §6.

### 1.2 `SIGSEGV`, `SIGBUS` and alternate stacks

| | `SIGSEGV`/`SIGBUS` | main thread altstack | `std::thread` altstack | `pthread_create` altstack |
|---|---|---|---|---|
| `std-main` | `std` handlers | yes | yes | no |
| `no-main` | default | no | no | no |

A guest handler installed with `sigaction` (as monika does) replaces
`std`'s and gets the fault, on the main thread and on a `pthread_create`
thread, in both programs. So `std`'s handlers do give way, but they
leave an alternate stack on the main thread that a guest handler with
`SA_ONSTACK` would run on (a `SIGSTKSZ` stack the guest did not ask
for), and they report a stack overflow on their own when the guest has
no handler. `no_main` installs neither. **Conclusion:** with `no_main`,
the loader adds no handler and no alternate stack; guest threads are
`pthread_create` threads, never `std::thread`s, so none gets one either.
`std` is otherwise usable (`std::env`, `std::sync`, `std::fs`): nothing
makes it unsuitable, and no part needs `no_std`.

### 1.3 What a guest signal handler can reach

A guest handler runs guest code, which can call any syscall, so any
hostcall or servercall can run on top of an interrupted one on the same
thread. Hostcalls take locks (the directory table, user mutexes,
reserved ranges, the subsystem locks, the thread table, the debugger's
thread flags, the semaphore table), allocate (paths, `/proc` files) and
use the thread's server connection. What a handler reaches, from the POSIX async-signal-safe
functions a guest may call there (traced through monika, `monika/linux`):

| Guest call in a handler | monika → loader | Lock or state it reaches |
|---|---|---|
| `write`, `read`, `sigaction`, `sigprocmask`, `kill`, `raise`, `sem_post`, `waitpid`, `nanosleep` | host syscalls (and monika's futexes) | none |
| `open` | `vchroot_expandat`, `register_fd` servercalls; `opendir` | the connection; the directory table |
| `close` | `is_protected_fd`; `closedir`; `unregister_fd` | an atomic; the directory table; the connection |
| `dup2`, `pipe` | `dupdir`; `register_dup_fd`/`register_fd`; `vchroot_unexpand`, `snprintf` | the directory table; the connection; allocation |
| `unlink`, `rename`, `stat`, `chdir` | path servercalls | the connection |
| `_exit` | `at_exit` | the process's exit path |
| `fork` | `fork` | every lock, allocation, the connection |
| `getpid`, `find_thread`, `system_time` | `tls_get`, `system_time` | none |

Two failures follow unless the loader prevents them: a handler that
interrupts a hostcall holding a lock and takes the same lock deadlocks
the thread (the locks are not recursive), and a handler's servercall
while the thread waits for a reply writes a second request into the same
socket, so the two calls read each other's replies. A `SIGREQUEST`
handler that handled the request itself would be such a case: it would
allocate and run `_moni_clone_area`, which takes the reserved-range lock
the interrupted thread may hold.

**Design for the Rust loader** (each rule implemented in §3):

1. **Hostcalls run with signals blocked, as kernel calls do.** On entry a
   hostcall blocks every catchable signal except the synchronous ones
   (`SIGSEGV`, `SIGBUS`, `SIGILL`, `SIGFPE`, `SIGTRAP`); the outermost
   entry saves the guest's mask and the last exit restores it
   (`sys::signals::Blocked`, counted per thread). A guest handler
   therefore never runs on top of loader code holding a lock or
   allocating: it runs when the call returns, or at one of the call's
   waits.
2. **Waits are the only places a handler can run**, and only at the
   outermost level: `Blocked::wait` restores the guest's mask for the
   wait (a servercall's reply, a user mutex, a thread join, a child's
   end) only when nothing else is held (count 1). Every loader lock
   takes a count of its own, so a wait under a lock stays blocked. That
   is the kernel's rule as well: handlers run on return from a call or
   at its interruptible waits, never in the middle.
3. **Hot hostcalls that touch nothing shared** (`tls_*`,
   `system_time*`, `get_sigrt*`, `is_protected_fd`) skip the mask: they
   are async-signal-safe as written (no lock, no allocation).
4. **A handler's servercall while its thread waits for a reply** goes on
   a secondary connection of the thread, one level above the waiting
   call, which goes on waiting on its own connection (§3.1b). Up to three
   handlers' calls can wait on top of each other; a fourth is refused
   with `B_WOULD_BLOCK`, reported once per process.
5. **The loader's own handlers are async-signal-safe.** `SIGREQUEST`
   writes the target thread's id into a pipe and returns; a request
   thread created at start-up (and again after `fork`) reads it and
   handles the request outside signal context, on a connection that
   acknowledges it for the target thread. `SIGKILLTHR` interrupts the
   call in progress and closes the connection with system calls only,
   then leaves the guest code (§3.4).
6. **Locks across `fork`.** The `fork` hostcall takes every loader lock,
   in one order, before `fork` and releases them in both processes, so
   the child never inherits a lock another thread held.

## 2. What is where

| Part | Rust |
|---|---|
| Options, arguments, start-up | `hyclone-loader-core::{options, args}`; `haiku-loader/src/main.rs` (`run`) |
| The commpage | `main.rs:make_commpage` (`haiku_abi::hostcalls`, `servercalls::table`, generated by `build.rs` from `hyclone_proto::SERVERCALLS`) |
| Servercalls | `hyclone-loader-core::protocol` (call, interrupt, requests); `haiku-loader/src/servercalls.rs` |
| Requests from the server | `protocol::LoaderRequest`; `requests.rs` (request thread) |
| Loading runtime_loader | `sys/dl.rs`; `core::elf::{load_segments, image_layout}` |
| ELF checks, `exec`, `spawn`, `fork` | `core::{elf, exec}`; `process.rs` |
| Threads, TLS | `threads.rs`; `sys/{thread, tls, jump}.rs` |
| User mutexes, locks, id maps, semaphores | `core::{usermutex, idmap}`; `hostcalls.rs`; `locks.rs` |
| Address range reservations | `core::reserved` |
| The team debugger | `core::debugger`; `debugger.rs` |
| Guest and host paths (vchroot) | `core::vchroot` |
| Directory streams | `dirs.rs`, `sys/dir.rs` |
| System information, time, ptys, ids, signals | `core::{sysinfo, procfs}`; `hostcalls.rs`; `sys/proc.rs` |
| Registration of threads, images and areas | `main.rs` (`register_*`), `threads.rs:register_area` |

`hyclone-loader-core` is `#![forbid(unsafe_code)]` and denies `unwrap`,
`expect`, indexing and unchecked arithmetic; it runs under Miri
(`tools/run-checks.sh miri`) and its ELF parser is fuzzed
(`fuzz/fuzz_targets/loader_elf.rs`). `haiku-loader` denies `unsafe_code`
outside `sys` (§4).

## 3. How the design of §1.3 is built

### 3.1 Signals

- `sys::signals::Blocked` counts sections per thread; `SignalMutex`
  (`locks.rs`) takes one before its lock, so a guest handler can never run
  on top of a held loader lock. The reserved-range lock, which monika
  holds across hostcalls, keeps a section open from `lock_reserved_range_data`
  to `unlock_reserved_range_data`.
- `signals::wait` is the only place the guest's mask comes back: the reply
  of a servercall, a user mutex wait, a thread join, a child's end. Only at
  the outermost level, so a wait under a lock stays blocked.
- Only the reply of a servercall whose wait a signal ends
  (`protocol::signals_interrupt`: the semaphore and port waits,
  `block_thread`, `wait_for_objects`, the calls the kernel makes wait with
  `B_CAN_INTERRUPT`). Every other servercall waits with only `SIGKILLTHR`
  and `SIGREQUEST` open (`signals::wait_for_kill`): `send_data` and
  `receive_data` wait with `B_KILL_CAN_INTERRUPT`, and the kernel runs the
  handlers of signals that came during such a wait once the call returns
  (`thread.h:thread_is_interrupted`, `signal.cpp:handle_signals`). (A first
  version opened the guest's mask for every reply, so a handler that jumped
  out of `receive_data` left the server's call waiting, and the message
  sent next went to that call.)
- A new thread starts with its creator's guest mask
  (`thread.cpp:create_thread`), not the host's blocked one it inherits.
  `exec` restores the guest's mask before `execve`, and `spawn` passes it
  to `posix_spawn`, so new images do not start blocked.

### 3.1a What the review of 493199c changed

- **Guest memory** is copied by the host kernel (`process_vm_readv`,
  `process_vm_writev` on the process itself), as the system's kernel
  copies user memory: a bad pointer is `B_BAD_ADDRESS`, never a fault in
  the loader, and no reference is made to memory guest threads write.
- **No loader lock is held across a servercall or a guest access**: the
  profiler's lookups are made before its table is locked, a directory
  stream is taken out of the table for a `readdir`, the semaphore table is
  released before the guest's `usedSem` is written.
- **A thread starts with every signal blocked**; the guest's mask comes
  with the guest code (`jump::enter` sets it once the context is saved), so
  the start-up (TLS, names, servercalls) cannot be interrupted by a guest
  handler, and a kill before the guest code runs ends the thread at its
  first wait instead of hanging its creator. Waiting to be resumed (at its
  start, or stopped for the debugger) only `SIGKILLTHR` is open.
- **`wait_for_thread`**: waiters wait on the thread's exit record (a futex
  word the thread sets as it ends), interruptibly; the first that finds it
  ended takes the record and is the only one to `pthread_join` and unmap
  (`hyclone_loader_core::threads`, tested with two waiters).
- **Waits left without the loader's code running** (a kill, or a guest
  handler's `siglongjmp` out of a wait), and calls made on top of a wait
  by a guest handler, are handled alike, without telling them apart (which
  would need the handler's own help): the kernel ends an interrupted call
  before the handler runs, so a call on top of a wait ends the wait.
  (Servercalls: replaced by the secondary connections of §3.1b, which
  tell the two cases apart by the stack.) A user mutex wait is recorded in a thread slot that owns
  a reference to the waiter (`sys::futex::wait_slot`); the thread's next
  mutex call takes it out of the queue and wakes it (a wait still asleep
  ends with `B_INTERRUPTED`, which libroot retries); one handed the mutex
  meanwhile is revoked and the mutex handed on. A thread killed in its wait
  marks its waiter gone in the handler; one handed the mutex already keeps
  it, as the kernel's killed thread keeps a user mutex its wait had got.
- **The debugger write lock** and the port write are waits only a kill
  ends (`debug/user_debugger.cpp:debugger_write`: `B_KILL_CAN_INTERRUPT`);
  a kill there ends the call and is acted on once the lock is given back,
  so the lock is always released and a thread stuck on a port nobody
  reads can still be killed.
- **Kill**: the connection is shut down, not closed, in the handler, and
  closed by the thread itself afterwards, so a read in progress can never
  use a number another thread was given meanwhile.
- **Descriptors**: the loader's go into its range, the top eighth of the
  table as the soft limit was at start-up (128 of 1024;
  `sys::sock::floor`), with one `F_DUPFD_CLOEXEC` from its floor (no
  probe-then-`dup2` race); the guest has everything below, and
  `is_protected_fd` is the floor (a first version put the floor at 64,
  which made monika refuse `close` and `dup2` from there:
  `tests/guest/programs/loader.c` opens 200 descriptors and closes and
  `dup2`s the high ones); directory streams read a
  loader-owned duplicate of the guest's descriptor, so `dupdir` no longer
  closes and re-creates guest numbers.
- **The nub thread** gets a stack of its own, freed when the next nub
  joins it (one shared stack could be used by a nub still leaving it
  and the next one at once).
- **The guest's mask is set and taken back inside the assembly** of
  `jump::enter`: set once the context is saved, and blocked again, with
  the context cleared, as soon as the guest entry returns, so a kill never
  finds a frame that is returning. glibc's internal signals (32 and 33,
  `SIGCANCEL` and `SIGSETXID`) are taken out of that raw mask: a raw
  `rt_sigprocmask` could otherwise leave them blocked, which glibc's own
  calls never do.
- **Copies of guest memory need `process_vm_readv`/`writev`**: podman's
  default seccomp profile allows them (`/usr/share/containers/seccomp.json`:
  `SCMP_ACT_ALLOW`, no condition); whether Docker's default refuses them is
  unconfirmed. The loader checks at start-up and stops with one message
  when they are refused, instead of answering `B_BAD_ADDRESS` everywhere.
- **`leave`** restores MXCSR and the x87 control word as `enter` found
  them; the commpage tables' size is asserted at compile time.
- **The loader's TLS of a guest thread lives inside the guest's stack**:
  glibc places a thread's TLS and descriptor at the top of a stack given
  with `pthread_attr_setstack`. A guest that overruns its stack into the
  top, or frees the stack before the thread ends, corrupts the loader's
  data for that thread, as it would corrupt its own libroot's on the
  system.

### 3.1b A handler's servercalls during a servercall

The kernel ends an interruptible wait before a handler runs and, when the
handler has `SA_RESTART`, restarts the call after it
(`signal.cpp:handle_signals`); the handler's own calls are ordinary
calls. Here the call's wait is a read of its reply on the thread's
connection, during which the guest's signals are open (§1.3, rule 2), so
a handler runs on top of the read. Its calls cannot go on that
connection (the two would read each other's replies), so:

- **Levels.** Each thread has its primary connection (level 0) and up to
  three secondary ones (`sys::sock::secondary`), each opened the first
  time a handler's call needs it with the servercall `connect_secondary
  (pid, tid, level)`, which the server checks as it checks `connect` (the
  claimed thread must be the peer's) and files as a connection that is
  not primary: its calls run as the thread's, its end ends nothing. A call
  runs one level above the innermost call in progress.
- **The waiting call is interrupted when the handler starts.** monika's
  signal trampolines report each guest handler as it starts
  (`signal_handler_enter(restart, frame)`, two hostcalls new in the R3
  fix round) and as it returns
  (`signal_handler_leave`). A handler that starts while the thread's
  innermost call waits interrupts that call at once (`interrupt_call`),
  as the kernel ends an interrupted call before the handler runs; when
  the handler has `SA_RESTART`, returns, and the call comes back
  `B_INTERRUPTED`, the call is made again, as `handle_signals` restarts
  it, keeping what is left of a relative timeout: the restart sends the
  time the timeout ends at as an absolute one, as
  `syscall_restart_handle_timeout_pre` gives it to a restarted call
  (`hyclone_loader_core::timeout::restarted`). The kernel's other users of
  `syscall_restart_handle_timeout_pre`: `_user_mutex_lock`,
  `_user_mutex_switch_lock` and `_user_mutex_sem_acquire` are the loader's
  mutex hostcalls and monika's futex, and `_user_wait_for_thread_etc` of a
  thread the loader's futex wait: each fixes an absolute end at entry
  (`Deadline`, or monika's absolute `FUTEX_WAIT_BITSET`), and the host
  restarts a futex wait with its expiry. `wait_for_thread_etc` of a child
  team waits on a pidfd with `poll`, which the host never restarts: it
  used to retry with the whole timeout, and now retries with what is left
  until an end fixed at entry. `_user_snooze_etc` and `_user_sigwait` are
  monika's host `clock_nanosleep` and `rt_sigtimedwait`, which end with
  `B_INTERRUPTED` after any handler instead of restarting (§7 item 7,
  `syscall_restart_test`). `_user_switch_sem_etc`, `_user_writev_port_etc`
  and `_user_event_queue_wait` are neither servercalls nor hostcalls.
  Without `SA_RESTART` the
  call answers `B_INTERRUPTED`. `interrupt_call`'s fourth word names the
  connection: bit 0 a kill, bits 8 to 15 the level.
- **A handler's call, or a call after a jump.** The loader counts the
  handlers running. A call made with more handlers running than when the
  innermost call in progress started is a handler's, on the next level. A
  handler that jumps out (`siglongjmp`) never reports its return: its
  record (the trampoline's frame, and whether it ran on the alternate
  stack) is dropped once a later call or handler runs above that frame on
  the same stack, the thread's own (bounds recorded at
  `register_thread`) or the alternate one. The records of handlers on the
  alternate stack go by the count instead: the loader notes how many
  handlers ran when the first one on the alternate stack started, and
  once a call or handler runs on the thread's own stack the count goes
  back to that, however many there were (Linux delivers every signal on
  the alternate stack while the thread runs on it, so none of them can
  still run). (A first version dropped such a record only while the new
  call also ran on the alternate stack; three jumps out of waits from an
  `SA_ONSTACK` handler then took every level, and beyond eight records
  nothing was dropped.) A call in progress with no
  handler above it any more was left by that jump: it was interrupted
  when the handler started (so it can take nothing, a semaphore count
  for example, meant for a later wait), and its connection, which still
  has that call's reply to come, is replaced (a secondary one closed; the
  primary one reconnected with `connect` before the old one is closed,
  which the server takes as the thread's new connection, as after
  `exec`). When the stack cannot tell (a handler that switched to a
  stack of its own with `swapcontext`, or a jump from deep below the
  trampoline's frame), the record stays: the thread's calls go one level
  up, and the connection of a call that may still be live is never
  closed. (A first version told the cases apart by comparing stack
  addresses alone, which misjudged both, and could close a connection a
  live waiter then read.)
- **A kill** interrupts every call in progress, at every level, as killed
  and shuts every connection of the thread down; the thread closes them.
  At a thread's end and in a forked child the secondary connections are
  closed.
- The C++ server answers `connect_secondary` with `ENOSYS`; with it, a
  handler's call during a call fails with `HAIKU_POSIX_ENOSYS` (the
  connection is not made) and the waiting call is untouched.

`tests/guest/programs/loader.c` checks it: a thread waits in `read_port`,
a handler interrupts the wait and writes a port; with `SA_RESTART` the
wait goes on and gets the message written after the handler, without it
the wait ends with `B_INTERRUPTED`, and in both the handler's call
succeeded; a handler that jumps out of the wait leaves the thread's later
calls working, and the message written after the jump queued; a
handler that jumps out of `acquire_sem` leaves the next wait, from a
deeper frame, the release that follows; and a handler on an alternate
signal stack makes its call while the wait goes on.

### 3.2 Threads end without unwinding

`sys::jump::enter` saves the callee-saved registers and the stack pointer
before calling a thread's guest entry; `exit_thread` and the kill handler
call `leave`, which returns from `enter`. The system's `exit_thread` runs
no user code either (`thread.cpp:thread_exit`). `pthread_exit`, a forced
unwind, could not be used: it cannot cross Rust frames built with
`panic = "abort"`. `exit_thread` on the main thread ends the team, as the
kernel does (`thread_exit`: "The main thread is exiting. Shut down the
whole team.").

### 3.3 Requests

`SIGREQUEST`'s handler writes the target thread's id into a pipe. The
request thread (a loader thread created at start-up and again in a forked
child, every signal blocked, guest TLS set up for the monika code it runs)
acknowledges the request for that thread on a new connection, reads it,
handles it with the connection as its servercall connection
(`servercalls::use_socket`), answers and disconnects. Its descriptors are
in the loader's protected range.

### 3.4 Kill

The `SIGKILLTHR` handler (`threads.rs:kill_handler`) on the main thread
ends the team by the signal; on another thread it sends `interrupt_call`
for the call in progress as a kill and closes the connection (system
calls only), then leaves the guest code. The call's number is updated
before its request is sent, so the handler names the call in progress (a
first version named the previous call, and the killed thread's place in a
semaphore queue was never given up: `sem_acquire_test1`).

### 3.5 Fork

`process::fork` takes monika's subsystem locks (its stand-ins for the
kernel's locks: signals, timers, debug output) in id order, then the
reserved-range lock (unless the caller holds it) and every `SignalMutex`
in the order `locks.rs` documents, forks, and releases them in both
processes: the child copies each one's data in a consistent state, as
`team.cpp:fork_team` copies a team's state under its locks, and its one
thread finds them free. In the child, the forking thread's new id becomes
the owner of the raw locks it held. (A first version left the subsystem
locks alone; a child that inherited the signal lock held deadlocked on its
first `sigaction`: `tests/guest/programs/loader.c` forks 100 times while
another thread loops on `sigaction`.) In the child, the other threads' records
and user mutex waiters are dropped, the debugger is reset, the thread id
slot set, a connection made (`wait_for_fork_unlock`), a request thread
started and the shared areas mapped again from their files.

## 4. The `unsafe` inventory

**Total: 112 sites** (2026-12-26, with the page protections restored after `fork`; 111 on 2026-12-24, 104 before the R3 rest), all in `crates/haiku-loader/src/sys/`;
`hyclone-loader-core` has none (`forbid(unsafe_code)`), and the rest of
`haiku-loader` denies `unsafe_code`. A site is an `unsafe` block, an
`unsafe impl`, an `#[unsafe(...)]` attribute, an `unsafe extern "C" fn`
definition or an `unsafe extern` block. `python3 -I
tools/loader-unsafe.py --markdown` prints the table below from the code
(file, enclosing function, the SAFETY comment's first line); update both
in the same commit as any change, so the count can be watched.

Why each kind cannot be safe:

| Module | Sites | What | Why `unsafe` |
|---|---|---|---|
| `sys/proc.rs` | 25 | C library calls: ids, `fork`, `execve`, `posix_spawn`, `waitid`, pidfd `poll`, clocks, `localtime_r`, `getrusage`, `sysconf`, `uname`, `sem_open`, the pty calls, `_exit`, `prctl`; the variadic `printf` hostcall over `vdprintf` | foreign functions; `fork` duplicates the process with other threads' state |
| `sys/dl.rs` | 12 | `dlopen`/`dlsym`/`dladdr` of runtime_loader, entering it, the `test_executable` hook and the original it keeps, calls of monika's `_moni_clone_area` and `_moni_set_area_protection` looked up by name inside the call | foreign code and transmuted symbol addresses; writing another image's data |
| `sys/dir.rs` | 9 | a loader-owned duplicate of a guest descriptor (in the loader's range), `fdopendir`, `readdir`, `telldir`/`seekdir`/`rewinddir`, `closedir`, closing a guest descriptor on monika's request; `Send` for `DIR*` | foreign calls on a C stream pointer and descriptor numbers |
| `sys/sock.rs` | 10 | `socket`/`connect`, `read`, `write`, owned `Conn` close, `F_DUPFD_CLOEXEC` into the loader's range, `pipe2`, `shutdown` of the thread's connections (the primary one and the secondary ones of §3.1b) | foreign calls; async-signal-safe paths cannot use `std::net` |
| `sys/guest.rs` | 9 | copies in and out of guest memory with `process_vm_readv`/`writev` on the process itself, the `Plain` marker for what may be copied in, the guest's mutex word as an `AtomicI32` | guest pointers (only the kernel can check them; it does here) |
| `sys/thread.rs` | 8 | `pthread_create` on the guest's stack, a single `pthread_join` (the handle is consumed), names, the thread's own stack, the start hand-off on the creator's stack | foreign calls; a pointer to the creator's frame shared until the new thread signals |
| `sys/signals.rs` | 10 | `pthread_sigmask`, `sigaction`, `tgkill`, `sigaltstack` (whether a handler runs on the alternate stack), the empty `sigset_t` constant, the kill-only mask, taking glibc's internal signals out of a raw mask | foreign calls; a zeroed C struct |
| `sys/mem.rs` | 7 | the loader's own `Mapping` (`mmap`, `mprotect`, writes, `munmap`, each checked against the mapping), `MAP_FIXED` of a shared area's file over pages `/proc/self/maps` shows mapped, and their protections set back as `/proc/self/maps` showed them | raw memory |
| `sys/tls.rs` | 4 | the guest's TLS slots and `user_thread` in the loader's TLS | raw pointers into thread-local storage handed to guest code |
| `sys/futex.rs` | 6 | `FUTEX_WAIT`, `FUTEX_WAKE` (on a word, and on an address only), the thread's mutex wait slot (a reference to the waiter it owns, taken back once, and marked gone by the kill handler) | raw system calls; a reference kept by a thread-local slot |
| `sys/profile.rs` | 8 | the profiler's sampling timers (`timer_create` on another thread's user-time clock (`CPUCLOCK_VIRT`) with `SIGEV_THREAD_ID`, `timer_settime`, `timer_delete`, `Send` for the timer id), the zeroed `sigevent`, the interrupted instruction and frame pointers read from the handler's `ucontext_t` (one block per architecture) | foreign calls; a C struct; the kernel's context of a running handler |
| `sys/jump.rs` | 3 | entering guest code (saving the context and the floating-point control state, then setting the guest's mask) and leaving it (`global_asm!`, one for x86_64 and one for aarch64), and their declarations | assembly; leaving abandons frames |
| `sys/entry.rs` | 1 | `#[unsafe(no_mangle)] main` | the C entry point of a `no_main` binary |

| Site | In | SAFETY (first line) |
|---|---|---|
| `crates/haiku-loader/src/sys/dir.rs:18` | `-` | a DIR is used by one thread at a time: the directory table hands |
| `crates/haiku-loader/src/sys/dir.rs:35` | `duplicate` | `copy` is a new descriptor nothing else owns. |
| `crates/haiku-loader/src/sys/dir.rs:45` | `open` | fdopendir takes the descriptor, owned (given up by `fd`); |
| `crates/haiku-loader/src/sys/dir.rs:49` | `open` | `raw` was given up by `fd` and fdopendir did not take |
| `crates/haiku-loader/src/sys/dir.rs:59` | `read` | `self.0` is a live stream; readdir's entry is valid until |
| `crates/haiku-loader/src/sys/dir.rs:75` | `seek` | a live stream and a position telldir gave for it. |
| `crates/haiku-loader/src/sys/dir.rs:81` | `rewind` | a live stream. |
| `crates/haiku-loader/src/sys/dir.rs:89` | `drop` | the stream is live and dropped once; closedir closes the |
| `crates/haiku-loader/src/sys/dir.rs:103` | `close_guest` | a guest descriptor below the loader's range, closed on the |
| `crates/haiku-loader/src/sys/dl.rs:27` | `-` | the handle and the addresses inside runtime_loader stay valid |
| `crates/haiku-loader/src/sys/dl.rs:29` | `-` | as above; nothing in `Runtime` is mutated after `open`. |
| `crates/haiku-loader/src/sys/dl.rs:34` | `dlerror` | dlerror returns null or a string valid until the next dl call |
| `crates/haiku-loader/src/sys/dl.rs:46` | `symbol` | `handle` is a live dlopen handle; `name` a C string. |
| `crates/haiku-loader/src/sys/dl.rs:69` | `open` | dlopen of HyClone's own runtime_loader, a shared object |
| `crates/haiku-loader/src/sys/dl.rs:77` | `open` | a zeroed Dl_info is valid; dladdr fills it for an address |
| `crates/haiku-loader/src/sys/dl.rs:92` | `open` | the `runtime_loader` symbol is the entry function with |
| `crates/haiku-loader/src/sys/dl.rs:108` | `hook_test_executable` | `export` is `__gRuntimeLoader`, a pointer to runtime_loader's |
| `crates/haiku-loader/src/sys/dl.rs:143` | `clone_area` | `f` is runtime_loader's `_moni_clone_area`, found by name |
| `crates/haiku-loader/src/sys/dl.rs:158` | `set_area_protection` | `f` is runtime_loader's `_moni_set_area_protection`, |
| `crates/haiku-loader/src/sys/dl.rs:167` | `run` | the entry of runtime_loader, given the arguments block and |
| `crates/haiku-loader/src/sys/dl.rs:181` | `original_test_executable` | `f` is the function runtime_loader's export held, with this |
| `crates/haiku-loader/src/sys/entry.rs:9` | `-` | the one `main` symbol of the link: the binary is no_main, so the |
| `crates/haiku-loader/src/sys/futex.rs:28` | `wait` | `word` is a live AtomicU32 (a u32 in memory) for the call; the |
| `crates/haiku-loader/src/sys/futex.rs:51` | `wake_address` | FUTEX_WAKE takes the address as a key and reads no memory. |
| `crates/haiku-loader/src/sys/futex.rs:65` | `wake` | `word` is a live AtomicU32 for the call; FUTEX_WAKE reads |
| `crates/haiku-loader/src/sys/futex.rs:102` | `enter` | the slot owned this reference (from Arc::into_raw). |
| `crates/haiku-loader/src/sys/futex.rs:114` | `take` | a non-null pointer in the slot is a reference the slot |
| `crates/haiku-loader/src/sys/futex.rs:133` | `leave` | the slot owns a reference to this waiter (see |
| `crates/haiku-loader/src/sys/guest.rs:34` | `read_into` | the local iovec covers `len` writable bytes at `buf` (the |
| `crates/haiku-loader/src/sys/guest.rs:56` | `write_from` | the local iovec covers `len` readable bytes at `data` (the |
| `crates/haiku-loader/src/sys/guest.rs:80` | `copies_work` | integers and raw pointers accept every bit pattern. |
| `crates/haiku-loader/src/sys/guest.rs:82` | `copies_work` | as above. |
| `crates/haiku-loader/src/sys/guest.rs:84` | `copies_work` | as above. |
| `crates/haiku-loader/src/sys/guest.rs:86` | `copies_work` | as above. |
| `crates/haiku-loader/src/sys/guest.rs:90` | `copies_work` | plain integers and raw pointers, and an `Option` of a function |
| `crates/haiku-loader/src/sys/guest.rs:102` | `read` | all size_of::<T>() bytes were written by the read, and |
| `crates/haiku-loader/src/sys/guest.rs:206` | `atomic` | non-null, aligned and mapped (checked by `new`, see there |
| `crates/haiku-loader/src/sys/jump.rs:224` | `-` | both functions are defined by the global_asm! above for this |
| `crates/haiku-loader/src/sys/jump.rs:261` | `enter` | `ctx` is this thread's context cell, alive for the thread. |
| `crates/haiku-loader/src/sys/jump.rs:288` | `leave` | `stack` was saved by `enter` on this thread, whose frame is |
| `crates/haiku-loader/src/sys/mem.rs:26` | `anonymous` | a new mapping at an address the kernel chooses; it cannot |
| `crates/haiku-loader/src/sys/mem.rs:56` | `protect` | a range of this mapping (checked); mprotect changes page |
| `crates/haiku-loader/src/sys/mem.rs:67` | `fill` | a range of this mapping (checked), which only the loader |
| `crates/haiku-loader/src/sys/mem.rs:84` | `put` | room for a T at offset inside this mapping (checked); |
| `crates/haiku-loader/src/sys/mem.rs:98` | `unmap` | the loader's own mapping, given up here: `self` is |
| `crates/haiku-loader/src/sys/mem.rs:125` | `map_file_over` | MAP_FIXED replaces mapped pages of the child's (checked |
| `crates/haiku-loader/src/sys/mem.rs:142` | `map_file_over` | a range of the mapping just made (the runs are cut to |
| `crates/haiku-loader/src/sys/proc.rs:9` | `pid` | getpid has no preconditions. |
| `crates/haiku-loader/src/sys/proc.rs:15` | `tid` | gettid has no preconditions. |
| `crates/haiku-loader/src/sys/proc.rs:21` | `ids` | the id getters have no preconditions. |
| `crates/haiku-loader/src/sys/proc.rs:35` | `groups` | getgroups(0, null) returns the count; the second call fills a |
| `crates/haiku-loader/src/sys/proc.rs:51` | `set_ptracer` | PR_SET_PTRACER takes a pid by value and touches no memory. |
| `crates/haiku-loader/src/sys/proc.rs:60` | `fork` | the loader forks from a hostcall holding every loader lock |
| `crates/haiku-loader/src/sys/proc.rs:84` | `execve` | the path and both null-terminated arrays point into CStrings |
| `crates/haiku-loader/src/sys/proc.rs:107` | `spawn` | the attributes are initialised and destroyed here; the path |
| `crates/haiku-loader/src/sys/proc.rs:146` | `reap` | a zeroed siginfo_t is valid; waitid fills it. |
| `crates/haiku-loader/src/sys/proc.rs:157` | `reap` | waitid succeeded for an exited child, so si_status is |
| `crates/haiku-loader/src/sys/proc.rs:186` | `wait_end` | pidfd_open returns a new descriptor this function owns and |
| `crates/haiku-loader/src/sys/proc.rs:216` | `clock` | clock_gettime writes the local timespec. |
| `crates/haiku-loader/src/sys/proc.rs:242` | `local_zone` | time and localtime_r write locals; tm_zone, when set, points |
| `crates/haiku-loader/src/sys/proc.rs:264` | `usage` | getrusage fills the zeroed local. |
| `crates/haiku-loader/src/sys/proc.rs:277` | `sysconf` | sysconf has no preconditions. |
| `crates/haiku-loader/src/sys/proc.rs:291` | `machine` | uname fills the zeroed local; the field is terminated. |
| `crates/haiku-loader/src/sys/proc.rs:320` | `sem_open` | a terminated name; sem_open's variadic mode and count are |
| `crates/haiku-loader/src/sys/proc.rs:331` | `openpt` | returns a new descriptor or -1. |
| `crates/haiku-loader/src/sys/proc.rs:337` | `grantpt` | acts on a descriptor number only. |
| `crates/haiku-loader/src/sys/proc.rs:343` | `unlockpt` | acts on a descriptor number only. |
| `crates/haiku-loader/src/sys/proc.rs:350` | `ptsname` | ptsname_r writes at most buf.len() bytes, terminated. |
| `crates/haiku-loader/src/sys/proc.rs:363` | `exit` | _exit ends the process; nothing of it runs again. |
| `crates/haiku-loader/src/sys/proc.rs:368` | `exit` | glibc's vdprintf, declared as <stdio.h> does (a va_list is |
| `crates/haiku-loader/src/sys/proc.rs:382` | `printf` | an unsafe function: its contract is the # Safety section above, |
| `crates/haiku-loader/src/sys/proc.rs:390` | `printf` | the caller's printf contract (above); vdprintf only formats |
| `crates/haiku-loader/src/sys/profile.rs:39` | `thread_cpu_clock` | a timer_t is the host kernel's timer id, which any thread of |
| `crates/haiku-loader/src/sys/profile.rs:48` | `start` | an all-zero sigevent is a valid value (integers and a |
| `crates/haiku-loader/src/sys/profile.rs:55` | `start` | both pointers are to live locals for the call; |
| `crates/haiku-loader/src/sys/profile.rs:70` | `start` | `timer.0` is the timer just created; `spec` is a live |
| `crates/haiku-loader/src/sys/profile.rs:86` | `drop` | the timer is this value's own, deleted once here; a |
| `crates/haiku-loader/src/sys/profile.rs:102` | `handler` | `context` is the ucontext_t the host kernel passed to |
| `crates/haiku-loader/src/sys/profile.rs:131` | `interrupted` | the caller's contract: a live ucontext_t, whose gregs |
| `crates/haiku-loader/src/sys/profile.rs:146` | `interrupted` | the caller's contract: a live ucontext_t, whose |
| `crates/haiku-loader/src/sys/signals.rs:13` | `EMPTY` | sigset_t is an array of integers; all zero bits is the empty set |
| `crates/haiku-loader/src/sys/signals.rs:35` | `blockable` | `set` is a local sigset_t; sigfillset and sigdelset only |
| `crates/haiku-loader/src/sys/signals.rs:47` | `without` | `set` is a local sigset_t; sigdelset only writes into it. |
| `crates/haiku-loader/src/sys/signals.rs:69` | `without_internal` | `set` is a local sigset_t; sigdelset only writes into it. |
| `crates/haiku-loader/src/sys/signals.rs:86` | `block` | both pointers are to live locals or the caller's set for the |
| `crates/haiku-loader/src/sys/signals.rs:93` | `set_mask` | `set` is a valid sigset_t for the call; no old mask is asked. |
| `crates/haiku-loader/src/sys/signals.rs:181` | `guest_mask` | a null set only reads the mask into the local `old`. |
| `crates/haiku-loader/src/sys/signals.rs:190` | `on_altstack` | a zeroed stack_t is a valid value; sigaltstack with no new |
| `crates/haiku-loader/src/sys/signals.rs:206` | `install` | the action is fully initialised (zeroed, then the handler, a |
| `crates/haiku-loader/src/sys/signals.rs:221` | `die_by` | sigaction with a zeroed action (SIG_DFL, no flags) and a |
| `crates/haiku-loader/src/sys/sock.rs:28` | `new` | sockaddr_un is plain integers; all zero is a valid value. |
| `crates/haiku-loader/src/sys/sock.rs:55` | `close` | the loader's own descriptor, owned by `self`, which is |
| `crates/haiku-loader/src/sys/sock.rs:75` | `floor` | sysconf has no preconditions. |
| `crates/haiku-loader/src/sys/sock.rs:88` | `dup_high` | F_DUPFD_CLOEXEC creates a new descriptor (owned by the |
| `crates/haiku-loader/src/sys/sock.rs:101` | `adopt` | `fd` is the caller's, handed over and replaced by `high`. |
| `crates/haiku-loader/src/sys/sock.rs:110` | `connect` | socket creates a new descriptor this function owns; connect |
| `crates/haiku-loader/src/sys/sock.rs:134` | `send_all` | `rest` is a live buffer for the call. |
| `crates/haiku-loader/src/sys/sock.rs:147` | `receive` | `buf` is a live, writable buffer for the call. |
| `crates/haiku-loader/src/sys/sock.rs:160` | `pipe` | pipe2 writes two new descriptors, owned from here, into the |
| `crates/haiku-loader/src/sys/sock.rs:171` | `shutdown` | shutdown acts on a socket number the caller's slot owns and |
| `crates/haiku-loader/src/sys/thread.rs:30` | `spawn` | the attributes are initialised, used for the one create and |
| `crates/haiku-loader/src/sys/thread.rs:58` | `spawn_loader_thread` | default attributes; `start` is a loader function and `arg` |
| `crates/haiku-loader/src/sys/thread.rs:63` | `spawn_loader_thread` | a thread just created, never joined. |
| `crates/haiku-loader/src/sys/thread.rs:74` | `join` | a joinable thread, joined only here (`Pthread` is not |
| `crates/haiku-loader/src/sys/thread.rs:89` | `set_name` | names the calling thread with a terminated string. |
| `crates/haiku-loader/src/sys/thread.rs:97` | `own_stack` | pthread_getattr_np initialises the attributes of the calling |
| `crates/haiku-loader/src/sys/thread.rs:142` | `notify` | the creator waits in `spawn_guest` until `started` is 1, |
| `crates/haiku-loader/src/sys/thread.rs:168` | `guest_trampoline` | `arg` is the creator's `Start`, live until `notify` (the |
| `crates/haiku-loader/src/sys/tls.rs:50` | `slot` | `slots()` is this thread's live array; `index` is in bounds, |
| `crates/haiku-loader/src/sys/tls.rs:61` | `init` | `user` and the slots are this thread's TLS, not yet given to |
| `crates/haiku-loader/src/sys/tls.rs:101` | `tls_get` | an in-bounds slot of this thread's array. |
| `crates/haiku-loader/src/sys/tls.rs:115` | `tls_set` | an in-bounds slot of this thread's array. |


## 5. Behaviour chosen deliberately

Each is the system's behaviour where the loader emulates the kernel
(source cited), or a robustness rule of the loader's own. (Until D1 this
section listed them as differences from the C++ loader.)

1. `SIGPIPE` and the fault handlers are left as the process got them (§1).
2. Hostcalls block the guest's signals except at their waits; a handler's
   servercall while its thread waits for a reply goes on a secondary
   connection, and the waiting call restarts or ends as the kernel's
   would (§3.1b).
3. Requests are handled on a request thread, not in the signal handler.
4. Threads end without unwinding; `exit_thread` on the main thread ends the
   team (`thread.cpp:thread_exit`); `at_exit` is `_exit` (the guest's exit
   path ran its handlers).
5. A new thread starts with its creator's guest mask
   (`thread.cpp:create_thread`).
6. User mutex waits are interruptible (`locks/user_mutex.cpp:
   _user_mutex_lock` adds `B_CAN_INTERRUPT`; libroot retries
   `B_INTERRUPTED`), and a waiter handed the mutex as its timeout passes
   gets `B_OK`.
7. `fork` takes every loader lock first; the child forgets the other
   threads' records and mutex waiters.
8. A thread's attributes are copied before its creator goes on; a joined
   thread's whole stack is unmapped.
9. The host `PATH` for a host program has no empty first component (which
   would be the current directory).
10. ELF checks: a malformed file is not a guest executable (never an exit
    or a read past the mapping); only 64-bit little-endian images are
    guest images.
11. Symbolic links in `vchroot_expandlink` are followed at most 16 times
    (`fs/vfs.cpp`'s `MAX_SYMLINKS`), so a cycle ends.
12. Reservations are the kernel's (`vm/VMUserAddressSpace.cpp`,
    `core::reserved`): an area takes its space out of a reservation,
    grows into and over the reservations that follow it and gives its
    tail back to the next one, at most to its first base; unreserving
    removes only whole reservations and never an area; a deleted area's
    space is free; a randomized reservation goes at a random offset from
    the bottom of the user space (`_RandomizeAddress`).
13. runtime_loader is registered as `B_LIBRARY_IMAGE`
    (`elf.cpp:elf_load_user_image`), with its data segments counted as
    data.
14. `B_DEBUG_MESSAGE_READ_MEMORY` takes 1 to 1024 bytes, else
    `B_BAD_VALUE`, and the reply is cut after the data read
    (`debug/user_debugger.cpp`).
15. `B_DEBUG_MESSAGE_START_PROFILER` (2000, the system's value; HyClone's
    header has 16) and `STOP_PROFILER` are answered as the kernel's nub
    does (`debug/user_debugger.cpp`: interval at least
    `B_DEBUG_MIN_PROFILE_INTERVAL`, `B_BAD_VALUE` for a thread profiled
    already, `B_BAD_THREAD_ID` for another team's, the update `stopped`),
    and the profiles end with the debugger. Samples are taken by a timer
    on the thread's user-time clock and copied into the debugger's area
    through the server when the profile stops (§7, 2: no update is sent
    while it runs). `_kern_remove_team_debugger` is served
    (`_user_remove_team_debugger`).
16. The process's own descriptors at start-up are registered except the
    loader's (its connection and request pipe).
17. `get_process_usage` of another team and `get_cpu_info`'s active time
    are in microseconds, as `bigtime_t` is.
18. `tls_get` and `tls_set` outside the 64 slots answer null and do
    nothing.
19. Id map handles are numbers, not heap pointers.
21. `wait_for_thread` on a thread of the team lets any number of waiters
    wait and gives each the exit value (`thread.cpp:wait_for_thread_etc`);
    the wait is interruptible (`B_INTERRUPTED`) and ends with
    `B_TIMED_OUT`, or `B_WOULD_BLOCK` for a zero timeout (returned as the
    host errnos monika converts). A waiter that comes after the thread was
    reclaimed gets `ESRCH` as before, where the kernel would still find it
    among the team's dead threads.
22. Bad guest pointers in hostcalls answer `B_BAD_ADDRESS` (`-EFAULT` for
    the hostcalls whose errors monika converts), never a fault.
20. The program's `user_space_program_args` is fully set
    (`disable_user_addons` included); names are cut to their fields.

## 6. Results (2026-12-23)

Built with `HYCLONE_RUST_LOADER=ON` from this branch, with the Rust
server (`hyclone-deps/install-r3`) and with the C++ server
(`install-r3c`), each run on a fresh copy of `hyclone-deps/prefix-fresh`
inside `localhost/hyclone-objects-env`.

- **Guest bash**, both servers: `echo; id; id -un` print
  `hello from bash`, `uid=0(<user>) gid=0(<user>) groups=0(<user>)` and the
  user's name, as with the C++ loader.
- **`yes | head`** (§1.1) in guest bash, both servers and the C++ loader:
  `yes | head -2` prints two lines and `PIPESTATUS` is `141 0` (`yes`
  killed by `SIGPIPE`); after `trap "" PIPE`, `1 0` and `yes: standard
  output: Broken pipe` (an inherited ignore kept).
- **G1** (`tests/guest/system_servers.sh`, 60 s): `0 failure(s)` with
  either server (the C++ server's run lists
  `_kern_estimate_max_scheduling_latency` as unimplemented, the server's).
- **Restart** (`tests/guest/restart.sh`, Rust server):
  `restart: 83707 entries, none changed`.
- **Security suite** (ctest `security`, `security_cxx` in the build tree):
  `ALL SECURITY TESTS PASSED`.
- **Kernel-behaviour suite** (Rust server): 46 of 52, as with the C++
  loader (`install-kgaps`, 46). The six that differ from the kernel are the
  baseline's: `pipe_fd_table_full_test`, `signal_suspend_resume_test`
  (TIMEOUT), `syscall_restart_test` (TIMEOUT), `resize_area_tests`,
  `unreserve_area_tests`, and `profiler_detach_test`, which now gets every
  `B_DEBUG_MESSAGE_START_PROFILER` answered (51 threads profiled) and stops
  at `_kern_remove_team_debugger`, which monika and the server lack (it was
  MISSING the nub message 2000 before).
- **S4**: the spec is "not started" (docs/goals/specs/S4-guest-test-suite.md);
  there is no suite to run yet.
- **Unit tests, Miri, fuzzing**: `cargo test --workspace` green;
  `hyclone-loader-core` is in `tools/run-checks.sh miri`; `loader_elf`
  fuzzed 10 minutes (fuzz/README.md). Miri over `hyclone-loader-core`
  alone: 36 tests, no undefined behaviour.

### 6.1 The R3 rest (2026-12-23, branch `r3-rest`)

Built with the default options (Rust loader, server and package reader)
into `hyclone-deps/install-r3b`, each check on a fresh copy of
`hyclone-deps/prefix-fresh` inside `localhost/hyclone-objects-env`:

- **Kernel-behaviour suite**: **49 of 52** (46 before). Now PASS:
  `resize_area_tests`, `unreserve_area_tests` (§5 item 12) and
  `profiler_detach_test` (`profiler_detach: 24 CPUs, 51 threads profiled`,
  30 rounds). Left: `pipe_fd_table_full_test`,
  `signal_suspend_resume_test` (TIMEOUT), `syscall_restart_test`
  (TIMEOUT), §7 item 7.
- **Loader checks** (`tests/guest/loader_checks.sh`): `0 failure(s)`,
  with the new checks: the profiler's samples in the debugger's area
  (300 samples at a 1 ms interval over 300 ms, none dropped),
  `remove_team_debugger` (then `B_BAD_VALUE`, then a new debugger), a
  handler's servercall during a wait with and without `SA_RESTART`, and
  calls after a handler jumped out of a wait.
- **Guest bash**: `id` and `yes | head -1`, `PIPESTATUS 141 0`.
- **G1** (60 s): `0 failure(s)`, no unimplemented syscall seen.
- **Restart**: `restart: 83707 entries, none changed`.
- **Security suite**: `ALL SECURITY TESTS PASSED` (both).
- **Gates**: `cargo fmt --check`, `cargo clippy --workspace --all-targets
  -D warnings`, `cargo test --workspace` green; `cargo deny`: advisories,
  bans, licenses, sources ok; loom (`tools/run-checks.sh loom`): 25
  models ok; Miri over `hyclone-loader-core`, `hyclone-convert` and
  `haiku-abi`: green (44 tests in the core crate). The full
  `tools/run-checks.sh miri` stopped at its 40-minute limit inside
  `hyclone-kernel`'s `log::tests::a_burst_then_a_few_per_window_and_the_dropped_count`
  (a crate this work does not change); `loader_elf` fuzzed 2 minutes
  (8 548 806 inputs, no crash). The `servercalls` fuzz target was not run
  for the new calls (its unit-test seeds were).
- **aarch64**: §7 item 5 (builds; not run).
- **Fix round after the review of `6e9b1fc`** (2026-12-24): kernel suite
  49 of 52; loader checks `0 failure(s)` (20 checks, with the jump out of
  `acquire_sem`, the alternate stack and the realtime signal); bash,
  G1 (`0 failure(s)`), restart (`83707 entries, none changed`) and the
  security suite pass; loom 25 ok; deny ok; `servercalls` fuzzed 10
  minutes with the new calls' seed (542 353 inputs, no crash);
  `loader_elf` 2 minutes (9 116 474 inputs). Miri: `hyclone-loader-core`
  44 tests ok; `hyclone-server-core` cannot run under Miri (its first
  test calls `getgid`, a foreign function Miri does not support);
  `hyclone-kernel`'s log test, unchanged here, exceeds the time limit.

### 6.2 D1: the C++ loader deleted (2026-12-25, branch `d1-loader`)

Built with the default options from 9de2449 into `hyclone-deps/install-d1`
(the installed `haiku_loader` has the marker `hyclone_loader_enter`), each
check on a fresh copy of `hyclone-deps/prefix-fresh` inside
`localhost/hyclone-objects-env`. D1 changed no Rust source; the loader is
built from the same sources as before.

- **Loader checks**: `0 failure(s)`.
- **Kernel-behaviour suite**: 49 of 52 (the three of §6.1) in the second
  full run. The first full run was 48 of 52: `mmap_cut_tests` failed once
  with `failed to create temporary file!` (its `shm_open` in
  `/var/shared_memory`, which launch_daemon mounts). Alone, it passed 5 of
  5 runs with this build and 5 of 5 with the build before D1
  (`install-m5`). Intermittent and not reproduced since: an open flake
  (§7 item 9).
- **G1** (60 s): `0 failure(s)`. **Restart**: `restart: 83707 entries,
  none changed`. **Guest bash**: `id`, and `yes | head -1` with
  `PIPESTATUS 141 0`.
- **Security suite** (ctest `security`, `security_cxx`): `ALL SECURITY
  TESTS PASSED` (both). Host-only build (`HYCLONE_BUILD_GUEST=OFF`): no
  loader target or install rule; ctest 4 of 4.
- **Gates**: `cargo fmt --check`, clippy `-D warnings`, `cargo test
  --workspace --no-fail-fast` green.

## 7. What remains

1. **The reservation model**: done (2026-12-23, §5 item 12):
   `resize_area_tests` and `unreserve_area_tests` pass. The hostcall
   table is unchanged; monika's `_moni_unreserve_address_range`,
   `_moni_resize_area`, `_moni_delete_area`, `_moni_unmap_memory` and
   `_moni_set_memory_protection` follow the new model.
2. **The profiler's samples**: done except updates while a profile runs.
   A timer on each profiled thread's user-time clock (`CPUCLOCK_VIRT`, so it never interrupts a call; one sample per tick at most) samples it
   (`profiler.rs`, `sys/profile.rs`; `SIGRTMIN + 4`, a fifth reserved
   realtime signal) into a slot of 4096 entries; `STOP_PROFILER` copies
   them into the debugger's sample area with the servercall
   `write_debugger_area` and reports their count and the dropped ticks.
   The server accepts that write only into the area the debugger itself
   named in its `START_PROFILER` message to the nub port, which it reads
   as the message passes through `write_port`, while the profile is live
   or once after its stop, with the area pinned for the copy (the
   debugger's calls that would delete, resize or unmap it wait for the copy;
   the area registry is not held across it).
   Left: the kernel's `B_DEBUGGER_MESSAGE_PROFILER_UPDATE` when the buffer
   reaches its flush threshold (it stops the thread until the debugger
   continues it, `profiling_flush`), image events, and the final update
   of a profiled thread that exits (`user_debug_thread_exiting`): a hit
   that finds the slot full is a dropped tick, and samples reach the area
   only at `STOP_PROFILER`. At most 64 threads are sampled at once; more
   are profiled without samples. `_kern_remove_team_debugger` is a
   servercall (the C++ server answers `ENOSYS`); `profiler_detach_test`
   passes.
3. **A handler's servercall during a servercall**: done (§3.1b), on
   secondary connections, three levels deep.
4. **An independent review** of the SAFETY comments and the lock graph
   (HARDENING.md R3): done twice (2026-12-23) for the code before this
   work; the new sites (`sys/profile.rs`, `signals::on_altstack`, the
   aarch64 assembly) have not had a second reader yet.
5. **aarch64**: `sys/jump.rs` has both architectures' functions, and the
   profiler reads either's registers. Checked to build only (`cargo check`
   of `haiku-loader` and `hyclone-loader-core` for
   `aarch64-unknown-linux-gnu` with `-Zbuild-std` in the checks image,
   which has no aarch64 standard library, and the binary's object file
   emitted; linking needs an aarch64 C toolchain the images lack). Never
   run on aarch64.
6. **The R1 → R2 and R2 → R3 gates**: passed over by the owner's
   decisions (the Rust loader the default since 2026-12-23, the C++ loader
   deleted in 9de2449); there is no other setting left to compare in CI.
7. **Kernel differences left in the loader or monika** (C3):
   - *The descriptor table size* (`pipe_fd_table_full_test`): not fixed.
     The kernel's table has 256 entries (`headers/private/kernel/vfs.h`
     `DEFAULT_FD_TABLE_SIZE`), grows to `MAX_FD_TABLE_SIZE` (8192) with
     `setrlimit` and is inherited (`fs/vfs.cpp:vfs_new_io_context`); the
     guest's is the host's soft `RLIMIT_NOFILE` below the loader's range.
     Lowering the host limit is not enough: the host gives the lowest free
     number, so a guest with a full table would get numbers in the
     loader's range. It needs monika to refuse, with `EMFILE`, every new
     descriptor at or above the guest's size (open, dup, `F_DUPFD`, pipe,
     socket, socketpair, accept and the directory, attribute and query
     opens) and to answer `RLIMIT_NOFILE` from that size.
   - *Signal restart* (`syscall_restart_test`): not fixed. Calls that
     wait in the server now restart or end as the kernel's (§3.1b,
     ARCHITECTURE.md §25), but monika's own waits do not: `snooze` is a
     host `clock_nanosleep`, which the host never restarts, and pipe
     reads and writes are the host's. Restarting them needs monika to
     know whether the handler that interrupted the call had `SA_RESTART`
     (per-thread state set by its signal trampolines; monika has no
     thread-local storage today) and to loop with the time left; a host
     pipe's writer also waits for a page, not for its bytes
     (`fs/fifo.cpp`).
8. **The fork check's intermittent failure** (written here, not in
   docs/rust/architecture-flakes-fix.md, which another branch is
   writing). `tests/guest/programs/loader.c`'s "fork while another thread
   takes the signal lock" ends its process about once in 200 runs under a
   CPU hog, with `_kern_debugger: mutex was not actually locked!` from
   the parent's main thread (`tests/guest/loader_check_loop.sh ... fork
   200`: 1 of 200 on this branch, 1 of 200 on d3505f6; the failing run's
   output, server log and stderr are kept).
   - *Cause (confirmed):* a race in the guest's libroot, not in HyClone.
     A new thread runs `__heap_thread_init` as it starts
     (`libroot/os/thread.c:thread_entry`), whose first call turns the
     heap multi-threaded (`posix/malloc/openbsd/wrapper.c:
     init_threaded_malloc`, `_malloc_init(1)` sets `malloc_mt`) while it
     holds only heap mutex 0. `mopts_nmutexes()` is 2 before and 8 after.
     `fork` (`posix/unistd/fork.c`) locks `mopts_nmutexes()` mutexes in
     `__heap_before_fork` and unlocks `mopts_nmutexes()` mutexes, read
     again, in `__heap_after_fork_parent`; when the new thread's
     initialisation falls between the two, the parent unlocks mutexes 2
     to 7, which it never locked. The probe (prints tagged `[DEBUG-flk]`
     of the fork index and whether the other thread had reached its
     loop) shows every failing run at its first or second fork, with the
     other thread not yet in its loop (10 failures in a 400-run loop,
     their logs kept); a loader cause (the user mutex table) would fail
     at any fork.
   - *Ruled out:* the loader's user mutex hand-off. Reading it against
     `locks/user_mutex.cpp:user_mutex_unblock` found a difference that
     is a bug of its own: with no waiter queued, `Table::unblock` clears
     `B_USER_MUTEX_LOCKED`, where the kernel clears only
     `B_USER_MUTEX_WAITING`, and with a waiter it hands the mutex over
     without checking that no one took it meanwhile (the kernel returns
     when `LOCKED` was already set). It needs a waiter that leaves
     without the mutex between an unlock and its unblock; nothing in this
     check does that. Not fixed here.
   - *Left:* the check forks before the other thread has started its
     sigaction loop, which the check does not mean to test. Waiting for
     that thread to be in its loop before the first fork (an event the
     thread sets) takes the libroot race out of the check; the race
     itself is libroot's (the same code runs on the system), to report
     upstream.
9. **`mmap_cut_tests`: one unexplained failure** (D1, 2026-12-25). In
   one full kernel-suite run (install-d1, while other agents' builds and
   tests ran on the host) the test printed `failed to create temporary
   file!`: its `shm_open("/shm-mmap-cut-fork-test", O_RDWR | O_CREAT |
   O_EXCL | O_NOFOLLOW)` failed (the name is cut to 23 characters, so it
   has no pid). The failing run's server log was not kept, so the errno
   is unknown. Not reproduced since, in 800 runs:
   - 200 runs of the test after all the suite's preceding tests, in one
     server session (`kernel_behaviour.sh <install> <prefix> <the tests
     before it> mmap_cut_tests ×200`), on install-d1 and on install-m5
     (before D1) at once: 400 of 400 PASS;
   - the same with 12 busy loops in each container (24 on 24 CPUs): 400
     of 400 PASS;
   - a probe doing the same `shm_open`, 400 times with the runtime
     directory's tmpfs (`/dev/shm`, 64 MB) free and 400 with it full:
     800 of 800 succeeded.

   The runtime directory never held more than 96 KB during the loops, and
   a full tmpfs does not refuse the create; out of space is ruled out for
   this setup. Names cannot collide between runs (each container has its
   own `/dev/shm` and prefix), and a leftover file would be removed by
   the test's `shm_unlink` before the open. Untested: a vanished
   `/var/shared_memory` ramfs mount (`ENOENT`), or a failed
   `vchroot_expandat` servercall under heavier load. Next time it fails,
   keep the server log (`KEEP_LOG`). The scripts, the probe and the logs
   are in `hyclone-deps/d1-flake/`.
10. **`restart.sh`: one `FAIL: no server`** (the coordinator's check of
    `d1-loader`, 2026-12-25, with two other agents' guest tests running;
    the rerun passed; the server log was lost). Not reproduced: 20 runs
    on `install-d1v` and 20 on `install-alldefault` (koan, before D1), the
    two lanes at once and the first nine of each alongside a kernel-suite
    run on `install-m5`: 40 of 40 `none changed` (one `install-alldefault`
    run counted 83723 entries instead of 83707, none changed). The old
    script waited only for a socket: the previous server's stays in the
    runtime directory, so only the first start could time out, and the
    server sets its socket up before anything slow (`main.rs`: runtime
    directory, `shm/`, then `listen`), so a timeout there means the
    server exited or hung before listening, which the script could not
    tell. Since babf6ac `restart.sh` waits for the server's
    `listening in` line, fails at once with the status of a server that
    exits, checks that each server ends by the TERM sent (143), and keeps
    the logs, the start, the status and the runtime directory's listing
    in `$RESTART_FAILURES/<run>/`. Open until it recurs with that
    evidence. Nothing points at D1: it changed no Rust source, and the
    same rate (0 of 20) holds for the build before it.
