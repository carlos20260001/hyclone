# The loader in Rust (R3)

- **Spec:** docs/goals/specs/R3-loader.md.
- **Crates:** `hyclone-loader-core` (safe logic, tested on the host),
  `haiku-loader` (the binary; every `unsafe` block in its `sys` module),
  `hyclone-loader-spikes` (the three first tests).
- **Build option:** `HYCLONE_RUST_LOADER` (CMake, off): installs the Rust
  loader as `bin/haiku_loader` in place of the C++ one.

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
thread. The C++ loader's hostcalls take `std::mutex` locks (the
directory table, user mutexes, reserved ranges, the subsystem locks, the
thread table, the debugger's thread flags, the semaphore table),
allocate (paths, `/proc` files) and use the thread's one server
connection. What a handler reaches, from the POSIX async-signal-safe
functions a guest may call there (traced through monika, `monika/linux`):

| Guest call in a handler | monika → loader | C++ loader: lock or state |
|---|---|---|
| `write`, `read`, `sigaction`, `sigprocmask`, `kill`, `raise`, `sem_post`, `waitpid`, `nanosleep` | host syscalls (and monika's futexes) | none |
| `open` | `vchroot_expandat`, `register_fd` servercalls; `opendir` | the connection; the directory table |
| `close` | `is_protected_fd`; `closedir`; `unregister_fd` | an atomic; the directory table; the connection |
| `dup2`, `pipe` | `dupdir`; `register_dup_fd`/`register_fd`; `vchroot_unexpand`, `snprintf` | the directory table; the connection; allocation |
| `unlink`, `rename`, `stat`, `chdir` | path servercalls | the connection |
| `_exit` | `at_exit` | `std::exit`: atexit handlers and destructors |
| `fork` | `fork` | every lock, allocation, the connection |
| `getpid`, `find_thread`, `system_time` | `tls_get`, `system_time` | none |

Two failures follow in the C++ loader: a handler that interrupts a
hostcall holding a lock and takes the same lock deadlocks the thread
(`std::mutex` is not recursive), and a handler's servercall while the
thread waits for a reply writes a second request into the same socket,
so the two calls read each other's replies. The loader's own
`SIGREQUEST` handler is itself such a case: it allocates, throws, and
runs `_moni_clone_area`, which takes the reserved-range lock the
interrupted thread may hold.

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
4. **A handler's servercall while its thread waits for a reply** finds
   the connection busy (a per-thread flag) and fails with
   `B_WOULD_BLOCK`, reported once per process, instead of corrupting
   both calls. Doing it properly needs a server-side secondary connection
   for a thread (ARCHITECTURE.md §25, "What is left").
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

| C++ (`haiku_loader/`) | Rust |
|---|---|
| `main.cpp` (options, arguments, start-up) | `hyclone-loader-core::{options, args}`; `haiku-loader/src/main.rs` (`run`) |
| `sys/linux/loader_commpage.cpp` | `main.rs:make_commpage` (`haiku_abi::hostcalls`, `servercalls::table`, generated by `build.rs` from `hyclone_proto::SERVERCALLS`) |
| `sys/linux/loader_servercalls.cpp` | `hyclone-loader-core::protocol` (call, interrupt, requests); `haiku-loader/src/servercalls.rs` |
| `loader_requests.cpp`, `sys/linux/loader_requests.cpp` | `protocol::LoaderRequest`; `requests.rs` (request thread) |
| `sys/linux/loader_runtime.cpp` | `sys/dl.rs`; `core::elf::{load_segments, image_layout}` |
| `loader_elf.cpp`, `sys/linux/loader_exec.cpp`, `loader_spawn.cpp`, `loader_fork.cpp` | `core::{elf, exec}`; `process.rs` |
| `sys/linux/loader_spawn_thread.cpp`, `loader_tls.cpp` | `threads.rs`; `sys/{thread, tls, jump}.rs` |
| `loader_mutex.cpp`, `loader_lock.cpp`, `loader_idmap.cpp`, `sys/linux/loader_semaphore.cpp` | `core::{usermutex, idmap}`; `hostcalls.rs`; `locks.rs` |
| `loader_reservedrange.cpp` | `core::reserved` |
| `loader_debugger.cpp`, `sys/linux/loader_debugger.cpp` | `core::debugger`; `debugger.rs` |
| `sys/linux/loader_vchroot.cpp` | `core::vchroot` |
| `sys/linux/loader_readdir.cpp` | `dirs.rs`, `sys/dir.rs` |
| `sys/linux/loader_sysinfo.cpp`, `loader_systemtime.cpp`, `loader_pty.cpp`, `loader_ids.cpp`, `loader_signal.cpp` | `core::{sysinfo, procfs}`; `hostcalls.rs`; `sys/proc.rs` |
| `sys/linux/loader_registration.cpp` | `main.rs` (`register_*`), `threads.rs:register_area` |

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
- A new thread starts with its creator's guest mask
  (`thread.cpp:create_thread`), not the host's blocked one it inherits.
  `exec` restores the guest's mask before `execve`, and `spawn` passes it
  to `posix_spawn`, so new images do not start blocked.

### 3.2 Threads end without unwinding

`sys::jump::enter` saves the callee-saved registers and the stack pointer
before calling a thread's guest entry; `exit_thread` and the kill handler
call `leave`, which returns from `enter`. The system's `exit_thread` runs
no user code either (`thread.cpp:thread_exit`). The C++ loader used
`pthread_exit`, a forced unwind, which cannot cross Rust frames built with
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

`process::fork` takes the reserved-range lock (unless the caller holds
it) and every `SignalMutex` in the order `locks.rs` documents, forks, and
releases them in both processes. In the child, the other threads' records
and user mutex waiters are dropped, the debugger is reset, the thread id
slot set, a connection made (`wait_for_fork_unlock`), a request thread
started and the shared areas mapped again from their files.

## 5. Deliberate differences from the C++ loader

Each is the system's behaviour where the loader emulates the kernel
(source cited), or a fix of the C++ code:

1. `SIGPIPE` and the fault handlers are left as the process got them (§1).
2. Hostcalls block the guest's signals except at their waits; a handler's
   servercall while its thread waits for a reply is refused with
   `B_WOULD_BLOCK` (the C++ loader interleaved the two on one socket).
3. Requests are handled on a request thread, not in the signal handler.
4. Threads end without unwinding; `exit_thread` on the main thread ends the
   team (`thread.cpp:thread_exit`); `at_exit` is `_exit` (the guest's exit
   path ran its handlers).
5. A new thread starts with its creator's guest mask
   (`thread.cpp:create_thread`).
6. User mutex waits are interruptible (`locks/user_mutex.cpp:
   _user_mutex_lock` adds `B_CAN_INTERRUPT`; libroot retries
   `B_INTERRUPTED`), and a waiter handed the mutex as its timeout passes
   gets `B_OK` (the C++ loader returned `B_TIMED_OUT` with the lock held).
7. `fork` takes every loader lock first; the child forgets the other
   threads' records and mutex waiters.
8. A thread's attributes are copied before its creator goes on (the C++
   trampoline read them after); a joined thread's whole stack is unmapped
   (the C++ loader unmapped only the guard's size).
9. The host `PATH` for a host program has no empty first component (the
   C++ loader's started with `:`, the current directory).
10. ELF checks: a malformed file is not a guest executable (the C++ code
    called `exit(202)` for some and read past the mapping for others);
    only 64-bit little-endian images are guest images.
11. Symbolic links in `vchroot_expandlink` are followed at most 16 times
    (`fs/vfs.cpp`'s `MAX_SYMLINKS`); the C++ loader looped on a cycle.
12. Reservations: no assertion aborts the guest, an unmap affects every
    mapping it touches, and splitting a reservation terminates.
13. runtime_loader is registered as `B_LIBRARY_IMAGE`
    (`elf.cpp:elf_load_user_image`; the C++ field was uninitialised), with
    its data segments counted as data (the C++ code added them to the
    text).
14. `B_DEBUG_MESSAGE_READ_MEMORY` takes 1 to 1024 bytes, else
    `B_BAD_VALUE`, and the reply is cut after the data read
    (`debug/user_debugger.cpp`); the C++ loader copied any size into a
    1024-byte reply.
15. `B_DEBUG_MESSAGE_START_PROFILER` (2000, the system's value; HyClone's
    header has 16) and `STOP_PROFILER` are answered as the kernel's nub
    does (`debug/user_debugger.cpp`: interval at least
    `B_DEBUG_MIN_PROFILE_INTERVAL`, `B_BAD_VALUE` for a thread profiled
    already, `B_BAD_THREAD_ID` for another team's, the update `stopped`),
    and the profiles end with the debugger. No samples are taken yet: the
    sample area is the debugger's, which the kernel clones into itself and
    the loader cannot map (§6).
16. The process's own descriptors at start-up are registered except the
    loader's (its connection and request pipe).
17. `get_process_usage` of another team and `get_cpu_info`'s active time
    are in microseconds, as `bigtime_t` is (the C++ loader gave
    milliseconds and seconds).
18. `tls_get` and `tls_set` outside the 64 slots answer null and do
    nothing (the C++ loader indexed past the array).
19. Id map handles are numbers, not heap pointers.
20. The program's `user_space_program_args` is fully set
    (`disable_user_addons` was uninitialised); names are cut to their
    fields (the C++ `strcpy` could overflow them).
