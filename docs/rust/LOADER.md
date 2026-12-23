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
