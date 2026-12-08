# S2: fix the argument mismatches

- **Status:** not started.
- **Needs:** S1 (the arity check finds them).

## Goal

Every syscall monika implements takes the arguments the system passes; the
S1 check's exception list is empty.

## Current state (verified 2026-12-08 by the S1 check)

| Syscall | System passes | monika takes | Effect |
|---|---|---|---|
| `mutex_switch_lock` | `fromMutex, fromFlags, toMutex, name, toFlags, timeout` | `fromMutex, toMutex, name, flags, timeout` | **Shifted:** `fromFlags` is used as the `toMutex` pointer and `toMutex` as the name. Likely crashes multi-threaded programs that switch mutexes (condition variables): a candidate cause of G1 |
| `dup2` | `ofd, nfd, flags` | `ofd, nfd` | `dup3(…, O_CLOEXEC)` leaks the descriptor across `exec` |
| `accept` | `socket, address, length, flags` | `socket, address, length` | `accept4`'s `SOCK_NONBLOCK`/`SOCK_CLOEXEC` lost: a non-blocking server can hang |
| `create_pipe` | `fds, flags` | `fds` | `pipe2`'s `O_CLOEXEC`/`O_NONBLOCK` lost |
| `fsync` | `fd, dataOnly` | `fd` | `fdatasync` becomes `fsync` (harmless) |
| `get_team_info` | `id, info, size` | `id, info` | The caller's struct size is ignored |
| `get_next_team_info` | `cookie, info, size` | `cookie, info` | The same |
| `find_thread` | `name` | — | Not implemented: monika panics |

## Design

- **`mutex_switch_lock` first:** take the six arguments in the system's
  order and pass both flags through to the loader's hostcall (whose
  signature changes the same way), then check G1 again.
- `_moni_dup2(ofd, nfd, flags)`: map guest `O_CLOEXEC` and call Linux `dup3`
  (or `dup2` when `flags` is 0, which keeps `dup2(fd, fd)` working: `dup3`
  refuses equal descriptors). Keep the protected-descriptor range check.
- `_moni_accept(socket, address, length, flags)` and
  `_moni_create_pipe(fds, flags)`: map the flags and call `accept4`/`pipe2`.
- `_moni_fsync(fd, dataOnly)`: `fdatasync` when set.
- `get_team_info`/`get_next_team_info`: take `size`, copy at most that many
  bytes (older callers with a smaller struct).
- `find_thread(name)`: implement (S3) or keep as a stub that returns
  `B_NAME_NOT_FOUND` for a name and the caller's thread for `NULL`.
- Remove each line from `arity-exceptions.txt` with its fix.

## Files

`monika/linux/threading.cpp`, `io.cpp`, `socket.cpp`, `process.cpp`; the
loader's `mutex_switch_lock` hostcall (`haiku_loader/loader_mutex.cpp`,
`shared_headers/extended_commpage.h`); the socket and fcntl value tables;
`monika/dispatcher/arity-exceptions.txt`.

## Tests

S4's suite: a condition variable wait and signal across threads (exercises
`mutex_switch_lock`); `dup3` with `O_CLOEXEC` then `exec` and check the
descriptor is closed; `accept4` with `SOCK_NONBLOCK` returns `EAGAIN` with no
client; `pipe2(O_CLOEXEC)`; `fdatasync` succeeds. The arity check passes
with no exceptions. G1's servers are retried after the `mutex_switch_lock`
fix.

## Done when

The arity exceptions list is empty and the S4 cases pass.
