# S4: guest syscall test suite

- **Status:** not started.
- **Needs:** S1.

## Goal

A suite of small guest programs that checks HyClone's syscalls from inside
a guest, run in CI on every push.

## Design

- `tests/guest/`: C programs compiled with the guest toolchain from the
  guest-object build (`generated.x86_64/cross-tools-x86_64`) against the
  base set's development headers (`haiku_devel`).
- One program per area (files, descriptors, sockets, processes, signals,
  user ids, ports, semaphores, areas, threads), each printing `PASS`/`FAIL`
  lines and exiting non-zero on failure.
- A runner script starts a server, runs each program under `haiku_loader`,
  and collects S1's unimplemented-syscall log lines as a report.
- The guest CI job runs it after the `bash` test; with the Rust server (R2g)
  it runs against both servers.

## Programs already written

`tests/guest/programs/timers.c` (timers, `alarm`, `setitimer`, fork). Built
by hand so far with the guest cross compiler against the prefix's
`libroot.so` and the objects' glue (`crti.o`, `start_dyn.o`,
`init_term_dyn.o`, `crtn.o`); S4 adds the build rule.

## Struct layout check

S1's arity check only sees argument counts. The G1 crash was a struct
whose fields the system reordered (`thread_creation_attributes`). Add a
check that compiles HyClone's `shared_headers` structs and the system
tree's (`headers/private/system`, `headers/os`) side by side and compares
`sizeof` and every field's `offsetof`, for every struct both define; run it
in the guest build like `syscall_arity`.

## Tests

The suite is the test. First cases: the `getresuid` family, `dup3`
`O_CLOEXEC`, `accept4` flags, `close_range`, and a call to a known stub
returning `ENOSYS`.

## Done when

The suite runs in CI, its first cases pass or are marked as expected
failures that name their step (S2, S3).

## Risks

`haiku_devel` comes from the release manifest, whose system commit is newer
than the guest objects (V2); headers and libraries may disagree. If so,
build the suite against the headers of the base system tree instead.
