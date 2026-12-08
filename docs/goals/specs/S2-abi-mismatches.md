# S2: fix the argument mismatches

- **Status:** code done (2026-12-08); the behaviour tests wait for S4.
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

## Result (2026-12-08)

- All eight fixed; `arity-exceptions.txt` is empty and the check passes.
- `mutex_switch_lock` takes the system's six arguments; the loader's
  hostcall unblocks with `fromFlags` and locks with `toFlags`.
- `dup2` takes `flags` (`O_CLOEXEC`; `O_CLOFORK` accepted, ignored: Linux
  has no close-on-fork), and `dup2(fd, fd)` returns `fd` again: before, it
  called Linux `dup3`, which refuses equal descriptors.
- `accept` uses `accept4` with the guest's `SOCK_NONBLOCK`/`SOCK_CLOEXEC`
  (`0x40000`/`0x80000`); `create_pipe` uses `pipe2` with `O_NONBLOCK`/
  `O_CLOEXEC`; unknown flags are `B_BAD_VALUE`, as the system's kernel does.
- `fsync(fd, dataOnly)` calls `fdatasync` when asked.
- `get_team_info`/`get_next_team_info` accept any size up to the full
  struct and copy only that much, as the system's kernel does.
- `find_thread(NULL)` returns the caller's thread; a name gives
  `B_NAME_NOT_FOUND` until the server can look threads up by name (S3).
- Checked: the guest build, every ctest suite, `bash` with pipes. **Not
  checked:** the flag behaviours themselves (`dup3` then `exec`, `accept4`
  non-blocking, `pipe2` flags, `fdatasync`): they need S4's guest programs.
- The `mutex_switch_lock` fix did not by itself let the system servers
  start: their crash was a different drift (G1).

