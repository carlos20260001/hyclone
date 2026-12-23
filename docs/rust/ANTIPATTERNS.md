# Antipattern hunt

A running log of C++-to-Rust antipatterns found in the Rust port, and what
became of each. Every pass tries at least one category not tried before;
the list at the end says what to try next. The design and its record are in
[ARCHITECTURE.md](ARCHITECTURE.md) (§17 is the first pass).

Reference: the anti-pattern, FFI, concurrency and performance lists of
`RealAdarsh/cpp-to-rust-skill`, cloned at the repository root
(`cpp-to-rust-skill/`, git-ignored). It is a checklist; this repository's
own rules (ARCHITECTURE.md) win where they differ.

## How a pass is done

Before a pass, read the reference skill and [rust-rules.md](rust-rules.md),
the general rules drawn from the passes below.

1. Pick categories: the open findings below, plus at least one new one from
   "Next categories".
2. Scan with `grep` over `crates/` (not `generated.rs`, tests, build
   scripts) and read every hit; a hit is a finding only if the code is
   worse for it.
3. Fix what is clear-cut. Check with `cargo fmt --check`, `cargo clippy
   --workspace --all-targets -D warnings`, `cargo test --workspace`, and,
   where behaviour could change, a before/after comparison (package
   readers, the security suite for the server).
4. Log the pass: categories, findings with file and line, status.

Statuses: **fixed** (with the commit), **open** (with the plan), **fine**
(checked, not a problem here, and why).

Goal: at least 100 passes. **Passes done: 35.**

## Open findings

| Id | Where | What | Plan |
|---|---|---|---|
| O6 | `hyclone-kernel/src/area.rs` (`MAX_HELD_FILES`, `MAX_AREAS`) | The caps are global: one team can fill them and deny `share_area` to all others; nothing checks them against `RLIMIT_NOFILE` (a soft limit of 1024 would run out first, and `accept` would fail). | Per-team share of each cap; raise or check `RLIMIT_NOFILE` at start-up. With HARDENING R2b totals. |
| O7 | `team_calls::forked_locked` | Every guest `fork` clones the parent's whole image table (up to 16 384 images, ~16 MiB) under the teams lock. | `Arc<IdTable<Image>>`, copied on write (`Arc::make_mut` on register and unregister). |
| O8 | `hyclone-kernel` area and thread records | C++ sentinels and flags carried over: `Areas::area_for` returns -1 instead of `Option`; a user thread of 0 means "unregistered"; `set_exec(bool)`, `may_open(fd, write: bool)`, `Areas::share(.., writable: bool, ..)`. Two types are named `Released`. | Style; convert when the code is next touched. |

(O1–O4 were fixed in pass 3; O5 with R2c: `get_thread_info` reports the stack the loader registered.)

## Pass log

### Pass 1 — 2026-12-09 (`4b3b120`)

Categories: clones, `Rc`/`RefCell`, `Arc<Mutex>`, `unwrap`/`expect`,
`unsafe` documentation, FFI rules (panics, ownership, `repr(C)`, strings),
lock ordering.

- **fixed** `hpkg`: `toc_entries()` copied every name, string and inline
  datum out of a temporary attribute tree. Entries now consume the tree,
  after one borrowing `validate_toc()`. Entries of all 31 test packages
  identical before and after.
- **fixed** `hpkg`: `read_raw()` copied inline data; returns `Cow` now.
- **fixed** FFI: no panic guard at the entry points (`catch_unwind` added;
  the profiles abort anyway); the TOC was parsed twice; paths had to be
  UTF-8 (now bytes). C++ and Rust reader extract identical prefixes.
- **fixed** server: the teams lock was held across a registry call in
  `connect`; an unused field was silenced with `let _ =`; unchecked `as`.
- **fine**: no `Rc`/`RefCell`; no `&String`/`&Vec`/`&PathBuf`; typed errors;
  no `unwrap`/`expect` outside tests and build scripts; every `Mutex` guards
  state shared by threads.

### Pass 2 — 2026-12-09

New categories: C-style status codes, out-parameters, sentinel values,
`as` casts, index loops, boolean parameters, closed public enums, manual
cleanup instead of `Drop`, `unsafe impl`, recursion on untrusted input,
arithmetic and allocation sized by untrusted input.

- **fixed** `hpkg` (a crash on hostile input): the heap reader reserved
  room for one record per chunk from the header's claims (1-byte chunks of
  a 2 GiB heap: about 100 GB) before checking that the chunk table fits the
  bytes really in the file. A package of a few hundred bytes made the
  allocation fail and the process abort; under `HYCLONE_RUST_HPKG` that
  process is the server. The reservation now comes after the check, which
  bounds the count by half the stored heap. Regression test:
  `a_huge_chunk_count_is_refused_before_allocating` (it aborted with
  "memory allocation of 103079215056 bytes failed" before the fix).

- **fixed** server: handlers returned raw `i32` status codes with early
  `return B_…`; they return `Result<(), Status>` now, use `?`, and
  `dispatch` makes the wire word in one place (`reply`). Security suite:
  25 checks pass on the Rust server.
- **fixed** `hyclone-convert`: `seek_*` returned `-1` for "unknown"; they
  return `Option` now (the parity test maps `None` to the C++ `-1`).
- **fixed** server: `unlink_at(…, false/true)`; a `Unlink::File`/
  `Unlink::Directory` enum now.
- **fixed** `hpkg::Error`, `AuthError`, `ServerError` are
  `#[non_exhaustive]`: new failure kinds will not break callers.
- **open** O1–O4 above.
- **fine**: out-parameters: one, the FFI's `flatten` accumulator, which is
  the right shape for a depth-first flattening. Index loops: none (one
  `for _ in 0..=i32::MAX` bounds a search). `as`: the rest widen or use
  ABI constants. `unsafe impl`: only `Plain`, each with its invariant.
  `close`/`release` are the system's port and semaphore calls, not
  destructors. Recursion: the reader refuses nesting deeper than
  `limits::MAX_DEPTH` (256), which bounds every walk over a parsed tree.
  Arithmetic in the heap reader: every sum is bounded (chunks are at most
  64 KiB stored, their count by the table) or `checked_*`. The other
  allocations sized by the file are bounded by data already read (string
  table, stored chunks) or by `MAX_CHUNK_SIZE` (decompression).

### Pass 3 — 2026-12-09

Resolved the open findings, then new categories: memory orderings on
atomics, `Clone` on types that stand for a unique resource.

- **fixed** O1: `Status` is a `#[repr(transparent)]` newtype over
  `NonZeroI32` (`hyclone-kernel/src/status.rs`), with named codes;
  `Err(B_OK)` no longer compiles, and `Option<Status>` costs no space.
  `Port::delete` always returned `B_OK`, so it returns nothing now. The
  server builds its reply word with `status_word`.
- **fixed** O2: `hyclone-convert` takes and returns `LinuxErrno`/
  `GuestErrno`, `GuestOpenFlags`/`LinuxOpenFlags`, `GuestWhence`/
  `LinuxWhence`; a guest value can no longer be passed as a Linux one. The
  parity test (over 400 C++ cases) unwraps at its edge.
- **fixed** O3: `hpkg::Error::Invalid { part, problem }`: callers can tell
  header, heap, string table, attributes and TOC apart (`Part`); limits are
  a separate `LimitExceeded(Limit)`, since a too-large package is not a
  broken one. Tests now check which part failed.
- **fixed** O4: the server serves at most `MAX_CONNECTIONS` (16384) at
  once, each place held by a guard; connection threads get a 512 KiB stack.
  Test: `connections_beyond_the_limit_are_closed_and_places_come_back`.
- **fixed** (new): `std::thread::spawn` panics when the system refuses a
  thread, and with `panic = "abort"` that killed the server: the C++
  server's G1 death, waiting in the Rust one. `serve` and `Workers::spawn`
  use `thread::Builder` and drop that one connection or call instead.
- **fixed** (new): `Workers` took and gave slots by hand (`take()` …
  `give()`); a call that panicked in an unwinding build leaked its slot
  for good. Slots are now guards (`Slot`, `GivenUp`) that give back or
  take back on drop.
- **fine**: atomics: one `Relaxed` (connection ids, which need uniqueness,
  not order), the place counter uses acquire/release. `Clone`: `Peer` and
  `ProcessHandle` share one pidfd through an `Arc`; `PidFd` itself is not
  `Clone`, so no descriptor has two owners.
- Security suite on the Rust server: 25 checks pass.

### Pass 4 — 2026-12-09

New categories: indexing and slicing that can panic on untrusted input;
standard-library functions re-implemented by hand; begin/end pairs that
can be left half done.

- **fixed** (new): `Registry` held a pidfd for every forked child, and
  `Teams` a team, until a `disconnect`; a child that died before its first
  servercall (`fork` then `_exit`) leaked both until its PID was reused.
  `Registry::sweep` now forgets the dead and returns their PIDs, and the
  server drops their teams, after each `connect` and `fork`. Amortized: it
  looks only when the table has doubled since the last sweep. Test:
  `a_sweep_forgets_the_dead_and_keeps_the_living` (64 forked children).
- **fixed** (new): hand-rolled `str` functions: `starts_with` and then a
  slice at the key's length (`hyclone-auth/src/procfs.rs`) is
  `strip_prefix`; a loop walking back to a character boundary
  (`hyclone-kernel/src/port.rs` `truncate_name`) is
  `str::floor_char_boundary`.
- **fine**: every other index or slice is bounded by a check just before
  it (FFI section index, `thread_info` name copy, heap chunk copy). The
  connection lifecycle pairs are structural: `handle` always ends with
  `disconnect`.

### Pass 5 — 2026-12-09

New categories: panicking time arithmetic, `pub` fields that break an
invariant, iterator chains collected only to be iterated again.

- **fixed** (new): `Teams::thread_mut` handed out `&mut Thread` whose `id`
  and `team` were public; changing either would file the thread under one
  key and one team while it claimed another. They are private now, read
  through `Thread::id()`/`team()`, built by `Thread::new`; the attributes
  that do change (name, priority, suspended) stay public.
- **fixed** (new): `Registry::sweep` collected the dead PIDs into a `Vec`
  and then removed them in a second loop; `HashMap::retain` does both in
  one pass.
- **fine**: time: guest timeouts go through `checked_add` (overflow means
  wait forever) and `saturating_duration_since`; nothing can panic. `pub`
  fields elsewhere are reports (`Header`, `PortInfo`, `MessageInfo`,
  `ThreadInfo`, `Entry`) or read-only through `&`. The `/proc` stat fields
  are collected because they are read by position.

### Pass 6 — 2026-12-09

New categories: `&mut` access from containers, integer division by an
outside value, blocking without a timeout, discarded `Result`s, string
errors in the server.

- **fixed** (new): `ServerError::Runtime(String)` flattened every start-up
  failure into text: the `io::Error` behind a failure was lost as a
  source, and a security refusal (wrong owner or mode, a symlink, a
  non-socket in the way) could not be told from an I/O error. Now
  `ServerError::Io { action, path, source }` and
  `ServerError::Refused { path, reason: Refusal }`. The security suite's
  refusals still pass (it checks exit status, not text).
- **fine**: `IdTable` hands out no `&mut`; its id search is bounded by the
  objects held. Divisions: by the header's chunk size (checked non-zero)
  or `.max(1)`. Blocking: a connection thread waits on its socket without
  a timeout, which is how a guest idles between calls, and the connection
  bound caps them; kernel waits use the guest's own timeout. `let _ =`:
  best-effort cleanup of the shared-memory directory and test teardown.

### Pass 7 — 2026-12-09

New categories: tests that stop at the first failure; the remaining
panicking standard calls (UTF-8 conversion, `parse`).

- **fixed** (new): the C++ parity test (`hyclone-convert/tests/parity.rs`,
  over 400 cases) stopped at the first mismatch, hiding the rest; it now
  collects every mismatch and fails once, listing them all with both
  results.
- **fine**: every `parse` is `.ok()`-chained or defaulted; names are shown
  with `from_utf8_lossy`; FFI paths are bytes (pass 1). The other test
  loops (truncations, byte flips) assert a property of each input, where
  stopping at the first failure is enough.

### Pass 8 — 2026-12-09

New categories: golden comparisons that print two whole texts on failure;
large enum variants.

- **fixed** (new): the reader's golden test compared its 202-line dump
  with the C++ reader's through `assert_eq!`, which on failure prints both
  texts in full. `assert_same_lines` (in `hpkg/tests/reader.rs`) now names
  the first differing line, shows both versions of it, and both line
  counts; two `should_panic` tests check the report.
- **fine**: large enum variants are `clippy::large_enum_variant`, which the
  `-D warnings` gate already enforces; nothing outside the generated
  bindings allows it.

### Pass 9 — 2026-12-09

New category: `clippy::pedantic` as a scan (344 warnings; not adopted as a
gate). 265 are long literals without separators, almost all in generated
code: style. The lossy casts were read one by one.

- **fixed** (new): a port's capacity, checked to 1..=4096 when made, was
  kept as `i32` and cast to `usize` at each use; it is stored as `usize`
  now, so the type carries the check, and converted back only for
  `get_port_info`.
- **fixed** (new): `hpkg`'s `IntValue::as_i64` reinterprets bits with
  `as`; `cast_signed()` says the wrap is meant.
- **fixed** (new): `getsockopt` lengths were `size_of::<T>() as
  socklen_t` at each call; two constants with compile-time assertions
  now, and the returned length is compared without a cast.
- **fine**: `Port::wait` takes `self` only to tie the guard's lifetime;
  `_storage` in the FFI is a field kept only to own bytes, as its
  underscore says. Doc backticks, `format!` collection, similar names:
  style, left.

### Pass 10 — 2026-12-09

New category: making a scan a gate. Pass 9 left the lossy-cast lints clean
outside tests; this pass makes them stay clean.

- **fixed** (new): `clippy::cast_possible_truncation`, `cast_sign_loss` and
  `cast_possible_wrap` are `deny` in `[workspace.lints.clippy]`, so the
  `-D warnings` gate refuses a new lossy `as`. The tests had eleven such
  casts (tag bytes built by hand, lengths, PIDs, codes); they use
  `try_from(…).unwrap()` now, which fails loudly in a test, and
  `hpkg/tests/hostile.rs` encodes tags through one `tag_byte` helper. The
  two compile-time-checked `socklen_t` constants carry an
  `#[allow(…, reason = …)]` naming the assert that proves them.
- With `--keep-going`, every crate and target passes the gate.

### Pass 11 — 2026-12-09

New category: exemptions without a stated reason.

- **fixed** (new): `clippy::allow_attributes_without_reason` is `deny` for
  the workspace; every hand-written `#[allow]` now says why (the
  generated-bindings wrappers, `status_t`'s C name, the Linux constants'
  missing docs). bindgen's own `allow`s inside `generated.rs` are covered
  by the generated module's exemption, so regenerating stays clean
  (`xtask/run.sh bindgen --check`: up to date).
- **fixed** (new): CI ran clippy without `--keep-going`, so a failing crate
  hid the warnings of the crates after it; it keeps going now.

### Pass 12 — 2026-12-09

New categories: the side workspaces (`xtask`, `fuzz`) under the gate;
`#[allow]` versus `#[expect]`; a test harness that does less than it says.

- **fixed** (new): the fuzz target read raw data only from the TOC's top
  level and its direct children, though its README says it feeds every
  attribute: data nested deeper (files inside directories, their extended
  attributes, most of a real package) never reached `read_raw` under
  fuzzing. It walks every attribute at every depth now, and also runs
  `validate_toc`, which the C++ front end relies on. Checked: built with
  nightly and `cargo-fuzz`, 201 465 runs in 3 minutes from the test
  package, no crash (coverage 1005, 414 MB RSS).
- **fixed** (new): exemptions whose lint is sure to fire are `#[expect]`
  now (the two `socklen_t` constants, `status_t`, the Linux constants'
  docs), so they fail the gate once they are no longer needed. The
  generated-bindings wrappers stay `allow`: what bindgen emits varies.
- **fine**: `xtask` passes clippy with `-D warnings` and the workspace's
  cast, `unsafe` and reason lints (it has none of those constructs). The
  fuzz target has no casts, `unsafe` or exemptions.

### Pass 13 — 2026-12-09

New categories: parsing fused with I/O (untestable parsers); parsers of
input a process controls.

- **fixed** (new): `hyclone-auth`'s `/proc` readers parsed inside the
  function that reads the file, so the parse that decides whether a
  process is the caller's child (`parent`, used by `attach_child`) had no
  test: a process chooses its own name, `)` and spaces included. The
  parsing is now `parent_from_stat` and `ids_from_status`, pure functions
  with tests: a name shaped like `x) S 1 ) S 7` still yields the real
  parent, and a `Uid:` inside the name line is not taken for the real
  one. `rsplit_once(')')` replaces a slice at an index.
- **fine**: `hyclone-proto` decodes fixed-size arrays; every bit pattern
  is a request (the id is checked by `ServercallId::from_raw`), so there
  is nothing to fuzz. `thread_info` already separates parsing
  (`fill_from_stat`, tested) from reading.

### Pass 14 — 2026-12-09

New categories: error loops that spin (an error handled by `continue`
with nothing to make the next try different); handles adopted from the
environment without checking what they are.

- **fixed** (new): `Server::serve` met every `accept` error with
  `continue`. Out of descriptors (`EMFILE`), accept fails at once, so the
  server spun at full CPU until one was freed; with an unusable listener
  it spun forever. Errors are classified now (`sys::accept_failure`):
  interrupted or aborted connections retry, exhaustion waits 50 ms, and an
  unusable socket ends `serve` with a message.
- **fixed** (new): socket activation took fd 3 as a listener on the word
  of two environment variables. It now checks that fd 3 is a listening
  Unix stream socket (`SO_DOMAIN`, `SO_TYPE`, `SO_ACCEPTCONN`, as
  `sd_is_socket_unix` does) and otherwise makes its own socket; the
  variable check is a pure function (`activation_wanted`). Tests for all
  three, and the security suite passes.
- **fine**: the runtime directory's owner/mode decision is one comparison
  the security suite covers end to end.

### Pass 15 — 2026-12-09

New category: lock and resource ordering across two kinds of resource (a
mutex and a worker slot), not just two mutexes.

- **fixed** (new, a deadlock): `Workers::blocking` gives the call's slot
  back, runs the wait, then takes a slot again; the port and semaphore
  waits returned their state lock still held, so a woken waiter waited for
  a slot *holding the lock*, while a call holding the slot could be
  waiting for that lock. With one slot: A waits on a semaphore, B (with
  the slot) releases it and then reads its count: neither goes on.
  `Port::wait` and `Semaphore::acquire` now release the lock inside the
  wait, take the slot back first, then lock anew and check again in a
  loop. Test `a_waiter_does_not_hold_the_lock_while_it_waits_for_a_slot`
  deadlocked (5 s timeout) before the fix and passes after.
- The C++ server has the same shape (`server_worker_run_wait`, which this
  was ported from); recorded in `docs/goals/specs/C3-parity-quirks.md`
  for the C++ side.
- **fine**: the connection read loop ends on every error; the wait loops
  handle spurious wake-ups and recompute the time left each round.

### Pass 16 — 2026-12-10

New categories: locks held across calls that can block (guards passed into
or out of closures, temporaries in conditions and scrutinees); two locks
guarding state that always changes together. Checked independently by a
review subagent from the code alone.

- **fixed** (new): `Registry` kept the table size for the next sweep in a
  second mutex, taken only under the process table's; one `Table` under
  one lock now, so the registry has no nested locks at all.
- **fine** (independent audit): no lock-order deadlock in the workspace.
  The only nestings left are a port's or semaphore's state lock briefly
  around `Workers::give` (which never waits), and none in reverse. No
  server lock (`teams`, `connections`, the registry) is held while
  another is taken, nor across `/proc` reads, `pidfd_open` or
  `process_vm_writev`. The pass-15 fix holds: no state lock is held while
  waiting for a worker slot. The FFI package handle's lock is held across
  disk reads, which is inherent (the reader's position is the shared
  state). `sweep` makes O(n) non-blocking `pidfd_send_signal` calls under
  the lock, only when the table has doubled.
- **verified**: the pass-13 claim that the kernel escapes a process name
  in `/proc/<pid>/status` was checked on this kernel: a process named
  `x\nUid:\t0…` shows one real `Uid:` line (the newline escaped as
  `\n`), while `/proc/<pid>/stat` keeps the raw newline inside the
  parentheses, as `parent_from_stat` expects.

### Pass 17 — 2026-12-11

New category: comments that claim how Linux or the system behaves. A
subagent listed every such claim with what depends on it; the strongest
were then checked here against the system's sources and the running
kernel.

- **fixed** (new, a bug): the heap reader always expected a chunk-size
  table, but the system writes none for an uncompressed heap
  (`PackageFileHeapWriter.cpp`, and its reader:
  `PackageFileHeapReader.cpp:64-78`): a valid uncompressed package of more
  than one 64 KiB chunk had its last data bytes taken for a table and was
  refused. Uncompressed heaps now need stored size = uncompressed size and
  are read in 64 KiB chunks (as the system does, whatever the header says,
  which also keeps the count bounded by the file without a table). Tests:
  a three-chunk package reads (it fails on the old reader, checked in a
  worktree), and a short stored size is refused. The tests only used one
  chunk before, which is why nothing caught it.
- **fixed** (new): with `LISTEN_FDS` above 1, descriptors 4 and up stayed
  open across `exec`, so they would reach processes the server starts;
  every passed descriptor is close-on-exec now, as `sd_listen_fds` does.
- **open** O5, O6, O7 above.
- **checked and true** (by the subagent's probes or sources): a pidfd
  stays "alive" until its process is reaped, so a PID cannot be reused
  under a held pidfd (a zombie counts as alive); `SO_PEERPIDFD` is 77 and
  older kernels answer `ENOPROTOOPT`; `/proc/<pid>/task/<tid>` exists only
  for a thread of that process; binding under umask 077 gives a 0700
  socket; a directory listed through `/proc/self/fd` is the opened one
  after a rename; the hpkg header, tag encoding, attribute ids, section
  placement and entry types match the system's headers; ports' queue
  limits and 31-byte names match the system's kernel. `O_NOFOLLOW` covers
  only the final component (the runtime directory's parent is followed, as
  intended).
- To C3 (the C++ server's behaviour, not the system's): a relative timeout
  at or below 0 is `B_WOULD_BLOCK` in the system's kernel
  (`port.cpp:1356`), not `B_TIMED_OUT`; a closed, empty port fails at once
  there (`port.cpp:1347`).

### Pass 18 — 2026-12-11

Resolved O6; new category: forward compatibility of the file format.

- **fixed** O6: the reader now refuses what the system's refuses, both
  checked in the system's sources first: bytes after a string table's
  terminating NUL (`ReaderImplBase.cpp:1017-1023`), and a signed integer
  where the format defines an unsigned one (every integer attribute is
  `UINT` in `PackageAttributes.h`: 15 of 56 ids; `ReaderImplBase.cpp:1206`).
  Two tests, each failing on the old reader (checked in a worktree) and
  passing now; all 31 real packages still read.
- **open** O8 (new): the reverse divergence: the reader refuses attribute
  ids from a newer minor version of the format, which the system skips.

### Pass 19 — 2026-12-11

Resolved O8; new category: needless `pub` (rustc's `unreachable_pub`).

- **fixed** O8: as the system's reader does, an attribute id the reader
  does not know is refused only when the package's minor format version
  is not newer than the one it knows (`FORMAT_MINOR_VERSION`, 1, the
  system's `B_HPKG_MINOR_VERSION`); in a newer-minor package it is read
  and skipped with its children. Value decoding is its own function so an
  attribute can be stepped over without knowing its id. Tests: the
  unknown attribute is refused at minor version 1, and skipped (its child
  with it) at 2, the entry around it read.
- **fixed** (new): `MAX_QUEUE_LENGTH` was `pub` in a private module and
  re-exported nowhere; `pub(crate)` now. It is not a copy of a binding:
  the C side defines it in the C++ server's own `port.h`.
  `unreachable_pub` finds nothing else in the workspace.

### Pass 20 — 2026-12-11

Resolved O7; new category: values written twice, in a C header and by
hand in Rust, with nothing checking that they agree.

- **fixed** O7: `hyclone-convert/src/linux.rs` has arm64's own values for
  the three open flags arm64 numbers differently (`O_DIRECT` 0x10000,
  `O_DIRECTORY` 0x4000, `O_NOFOLLOW` 0x8000, from the vendored `libc`
  crate's `gnu/b64/aarch64`); with the x86_64 table, a guest's
  directory-open flag would have become `O_DIRECT` on arm64. The crate
  checks for `aarch64-unknown-none`; `tests/linux_values.rs` compares the
  values with `libc` wherever the tests run, so on arm64 when A1 runs them.
- **fixed** (new): the FFI's result kinds, section numbers and the
  `hyclone_hpkg_attribute` struct were written in Rust and in
  `include/hyclone_server_ffi.h`, and only a comment said they must match;
  a layout drift would corrupt memory in the C++ front end. `xtask
  bindgen` now also generates `hyclone-server-ffi/src/c_header.rs` from the
  header (covered by `bindgen --check`), and the crate asserts at compile
  time that every constant, the struct's size, alignment and each field's
  offset match. Checked by mutation: changing `KIND_RAW_HEAP` or a field's
  type fails the build.
- **fine**: the other hand-written constants mirror the frozen file format
  (checked against the system's headers in pass 17) or are Rust-only
  tuning (`MIN_SWEEP`, `CONNECTION_STACK`).

### Pass 21 — 2026-12-11

O5 stays open (it needs the loader to report thread stacks). New category:
function signatures written twice across the C boundary.

- **fixed** (new): the five exported functions' signatures were written in
  the header and again in Rust, unchecked. `xtask bindgen` now also writes
  `hyclone-server-ffi/src/c_functions.rs`, the header's prototypes with
  its handle and attribute types standing for the crate's; a function that
  is only type-checked, never called, requires each `extern "C" fn` to
  coerce to its prototype's exact pointer type. Checked by mutation:
  returning `i64` from `hyclone_hpkg_heap_size` (the header says
  `uint64_t`) fails the build. With pass 20, everything the header
  declares is now checked against the Rust side.
- **fine**: `improper_ctypes` fires on the generated prototypes because
  `HpkgHandle` is not `repr(C)`; it is opaque to C by design (only
  pointers cross), so the lint is allowed there with that reason.

### Pass 22 — 2026-12-11

New categories: the rest of the definitions shared with the C++ code;
declared dependencies a crate never uses.

- **fixed** (new): the protocol's wire words are fixed 64-bit integers in
  Rust and `intptr_t` in the C++ loader; they agree only where pointers
  are 64 bits. HyClone supports only such hosts, but nothing said so: a
  32-bit build would have compiled and spoken a different protocol.
  `hyclone-proto` now asserts a 64-bit `usize` at compile time.
- **fine**: the servercall table is generated from the C++ header itself
  (`hyclone-proto/build.rs` reads `servercall_defs.h`), so it cannot
  drift; the argument count is checked against the binding;
  `ThreadInfo`'s layout is asserted field by field against bindgen's
  `haiku_thread_info`; the FFI header is checked since passes 20 and 21.
  Every declared dependency is used in its crate.

### Pass 23 — 2026-12-12

New categories: arithmetic on guest-supplied servercall arguments;
integer-to-pointer casts (strict provenance); hash maps keyed by values a
guest chooses.

- **fixed** (new): the remote-memory calls turned a guest address into a
  pointer with `address as *mut c_void`, a pointer claiming to point into
  this process. The address is never dereferenced here (only the kernel
  uses it, in another process), so it is
  `std::ptr::without_provenance_mut(address)` now, and the tests take an
  address with `.addr()`. Not gated: the provenance lints
  (`fuzzy_provenance_casts`, `lossy_provenance_casts`) are unstable.
- **fine**: guest arguments are converted with `try_from` (pass 2 and
  later); the remote calls do no arithmetic, and the kernel refuses a
  range that wraps or is not mapped. Every `HashMap` uses the standard
  SipHash hasher, and its keys are PIDs and TIDs from the kernel or
  connection numbers the server assigns, none chosen by a guest.

### Pass 24 — 2026-12-12

New categories: `Drop` doing fallible work; a seed corpus for the fuzzer.

- **fixed** (new): fuzzing started from whatever corpus was at hand; the
  hostile-input tests' packages, which encode every edge case found so
  far, never reached it. `write_fuzz_seeds` (in `hpkg/tests/hostile.rs`)
  writes them as seeds when `HPKG_FUZZ_SEEDS` names a directory (six
  packages, from a valid one-entry package to the three-chunk uncompressed
  one and the pass-2 crash input), and does nothing in an ordinary test
  run; `fuzz/README.md` seeds the corpus with them, the real test package
  and the past crash inputs before each run. Built from the tests, so the
  seeds cannot go stale.
- **fine**: the three `Drop` impls (worker slots, connection places) are
  infallible counter and slot updates; `GivenUp` blocks for a slot by
  design (pass 15), and with `panic = "abort"` no `Drop` runs while
  unwinding.

### Pass 25 — 2026-12-12

New category: behaviour tested only in pieces, never end to end (socket
activation, changed in passes 14 and 17).

- **fixed** (new): `hyclone-server/tests/activation.rs` starts the server
  as systemd does: a listening socket as fd 3, `LISTEN_PID` (through a
  `sh -c '… exec'` wrapper, so it is the server's own pid) and
  `LISTEN_FDS=1`; the server must answer on that socket and create no
  `server.sock` of its own. Passes.
- Found while writing it: `dup2(fd, 3)` does nothing when `fd` already is
  3, not even clear close-on-exec, so the descriptor closed at `exec` and
  the first version of the test saw no server. The test clears the flag
  directly in that case. No other Rust code calls `dup2`; monika's
  `dup2(fd, fd)` case was handled in S2.

### Pass 26 — 2026-12-12

New categories: `clippy::nursery` with the `indexing_slicing` and
`arithmetic_side_effects` restriction lints, as a scan of the crates that
handle untrusted input (`hpkg`, the server, auth, kernel; 357 warnings);
`execve` under a held pidfd. Nothing to fix; both logged so they are not
tried again.

- **fine**: outside the generated bindings (147 index and 102 arithmetic
  warnings there), every index, slice and operation is guarded: the heap
  reader's sums (pass 2); in `iterator.rs`, `tag - 1` follows the
  `tag == 0` check, `depth + 1` is capped by `MAX_DEPTH`, both offset
  increments follow a bound check, and `shift += 7` sits under
  `shift >= 64`; the semaphore, worker and connection counters are
  bounded by their checks and limits; `thread_info` slices after an ASCII
  `)`; `hyclone-proto` indexes its table with a valid enum. The
  "significant drop" warnings are short `self.lock().field` reads or a
  guard kept over in-memory work only (pass 16's audit).
- **accepted** (with reason): `execve` keeps the PID and the pidfd, so if
  one guest thread is in a servercall that writes to a guest address
  (`get_thread_info`) while another thread `exec`s, the write lands in the
  new program at the old address. Only the process's own user can do it,
  to its own process: no privilege is crossed, and the C++ server does
  the same. Revisit with R2c, which ports `exec`: the server could drop
  the team's pending writes when it learns of an `exec`.

### Pass 27 — 2026-12-12

New category: integer ids of different kinds sharing one type.

- **fixed** (new): team and thread ids were both `i32`, and
  `Teams::add_thread(team, id)` took one of each, so swapping them
  compiled. `TeamId` and `ThreadId` (`hyclone-kernel/src/team.rs`) are
  distinct newtypes now; the server wraps the kernel's pid and tid at the
  boundary and unwraps them for `/proc` and the guest struct.
- **fixed** (new, found while converting): `add_thread` put the id into
  the team's thread set *before* checking whether the thread was already
  known, so a repeated id under another team was refused but still filed
  there: one thread in two teams, and removing the second team would have
  taken the first team's thread with it. It checks first now. Test
  `a_refused_thread_is_not_filed_under_a_second_team`.

### Pass 28 — 2026-12-12

New category: dead code that still costs an `unsafe` block.

- **fixed** (new): `RuntimeDir::open_log`, its `LOG` file name and
  `sys::create_file` (`hyclone-server-core`) had no caller since the
  server logs to standard error (the journal, in foreground mode). The
  helper held one `unsafe` block around `openat`; removing the three
  leaves one `unsafe` block fewer to audit. Gates and the security suite
  pass unchanged.

### Pass 29 — 2026-12-13

Scope: the merged R2b (areas) and R2c (images, teams, threads), scanned by
a subagent against the reference skill's maps (`cpp-rust-pattern-map`,
`advanced-pattern-map`, `concurrency-porting`, `ffi-and-unsafe-boundaries`,
`performance-traps`) and this tracker's categories, each finding re-read
in the code. New category: **ordering lost when one C++ function is split
across lock scopes.**

- **fixed** (new category, a bug): `fork` let the child go
  (`unlock_fork`, inside `forked_locked`, under the teams lock) before its
  shared files were copied (`finish_fork`, after the lock). `Process::Fork`
  unlocks last; the child's loader opens `shm/<area>` as soon as it runs,
  so it could find no file (and keep sharing a private area with its
  parent) or one still being copied. `unlock_forked` now runs after the
  copies. The unit test checks the child is still locked after
  `forked_locked`.
- **fixed** (pass 14's category, handles adopted unchecked): `share_area`
  with a descriptor held whatever `pidfd_getfd` copied: a socket, a pipe,
  a pidfd. Held, a guest's own server socket would keep its connection
  from seeing the guest die. Only a regular file is accepted now (test in
  `a_descriptor_shares_an_area`, which fails without the check).
- **fixed** (allocation sized by a guest): `get_team_info` read the target
  team's whole `/proc/<pid>/maps` into memory and kept every library path.
  The listing is streamed now, capped at 2²⁰ lines, and paths are kept as
  hashes.
- **fixed** (permissions): any team could take another team's app-load
  notice, making the real parent's `B_WAIT_TILL_LOADED` spawn time out.
  Only the poster's parent (or the poster) collects it now (test
  `only_the_parent_takes_a_notification`).
- **fixed** (pass 5's category, public fields that hold an invariant):
  `Team::{id, threads, incarnation}` were `pub` while `Teams::team_mut`
  hands out `&mut Team`; changing them would mis-file the team or defeat
  the stale-disconnect fix. Private with getters now.
- **fixed** (pass 20's category, written twice): `team_calls::handles`
  repeated the 24 calls of `team_calls::dispatch`'s `match`. Removed;
  `dispatch` returns `Option` as `ipc` and `area` do.
- **fixed** (pass 17's category, comments that claim behaviour): the
  `Orphans` doc said dropping it under the teams lock is safe; it now
  unlinks possibly large files, so callers must drop it unlocked (all do).
  The SAFETY comment on `sched_setscheduler` said a foreign tid only makes
  the call fail; a same-user tid succeeds (the tid check is HARDENING R2c).
- **open** O6, O7, O8 (above).
- **fine**: no panics from guest input (every slice bounded), no lossy
  casts, no index loops, no lock across a wait (pass 15 holds), the
  documented lock order (teams → areas, areas never with objects), `Plain`
  layouts asserted field by field, the other new `unsafe` blocks' SAFETY
  comments, `unwrap` in tests only.

### Pass 30 — 2026-12-14

Scope: R2e's second half (`hpkgvfs`, `hyclone-vfs/src/packages.rs`, the
`ioctl` and `get_extended_team_info` calls, `kmessage.rs`), read against
the reference skill's maps (`cpp-rust-pattern-map`, `concurrency-porting`,
`performance-traps`, `ffi-and-unsafe-boundaries`) and this tracker's
categories while porting. New category: **shared-pointer trees with
upward state** (`shared_ptr` children, `weak_ptr` parents, flags that
climb the parents).

- **fine** (new category): the C++ `Entry` tree's `UnsetUpdateFlag`
  climbs weak parent pointers. Ported as an owned tree whose operations
  return "taken off disk" up the recursion; no `Rc<RefCell>`, no `Weak`.
- **fixed while porting** (C++ bug carried by the design): the C++ entry
  dropped a file's data once written, so a candidate that became active
  again was written empty. Nodes hold heap coordinates, not data, and are
  read from the package's installed copy when needed (test
  `the_newest_file_wins_whatever_the_order`, which failed on the first
  version that released contents).
- **fine** (allocation sized by input, from the next-categories list):
  package data copied in 1 MiB pieces, attributes 16 MiB, `ioctl`
  buffers 1 MiB, listings 2²⁰ names, entries 2²⁰ per package; the
  message of `get_extended_team_info` is a few hundred bytes from a
  64-byte name.
- **fine** (lock held across I/O): extraction holds no lock; a `busy`
  flag (an `AtomicBool` and a guard that clears it on drop) replaces the
  C++ mutex held across the whole extraction.
- **fine** (panics on input, lossy casts): checked arithmetic on every
  guest offset (`ioctl`), `get` slicing, `try_from` for widths; the only
  `debug_assert`s check constants.
- **fine** (excessive cloning): names are cloned once per node as map
  keys and per path component while writing; contents are never cloned.
- **noted, not fixed** (recursion bounded by input): the tree recursion is
  bounded by `hpkg`'s nesting limit (256), the clean-ups by 1024 levels
  with two descriptors a level; deeper attribute trees stop at the
  descriptor limit instead of failing loudly.
- **found in the C++ server by the differential harness** (not Rust
  findings, recorded in ARCHITECTURE.md §22b.4): uninitialised heap bytes
  in `KMessage` padding sent to guests; no extracted attributes; a crash
  mounting packagefs on a directory not named `system`.

### Pass 31 — 2026-12-18

Scope: the kernel objects' wait and wake-up protocols (`Port`,
`Semaphore`, `Workers`, `ThreadEvents`, `TeamEvents`), checked with loom
(HARDENING.md tooling item 7) rather than read: 14 models in
`hyclone-kernel/src/models.rs`, every interleaving up to 3 preemptions.
New category: **teardown that drops state a waiter still needs** (a
`remove` or `delete` that clears what a woken waiter has not yet taken).

- **fixed** (new category, a bug loom found on its first run): a reply
  to a server request could be lost when the thread went away. The
  interleaving: the requester waits for its answer with the lock
  released; the guest thread answers (`answer_request` stores the reply
  and wakes the requester); before the requester runs again, the thread
  is unregistered (`ThreadEvents::remove` set `gone` and dropped the
  request with its answer); the requester then found no request and
  returned `B_BAD_THREAD_ID`. The C++ requester holds a future that the
  reply has already set, so it gets the reply. `remove` now withdraws only
  an unanswered request, and `request` returns an answer it finds before
  looking at `gone`. Model `an_answer_survives_the_threads_removal`
  failed before the fix (`Err(B_BAD_THREAD_ID)`, expected `Ok(42)`), as
  did `requests_take_turns_and_removal_ends_them`; both pass after.
- **fine** (pass 15's rule, now proved for every interleaving within the
  bound rather than one schedule): on one worker slot, every waiter
  (semaphore, port read and write, mail, `block_thread`, requests, fork
  and exec waits) gives its slot back and takes it again without the
  object's lock. Checked that the model can fail: with the old shape put
  back in `Semaphore::acquire` (the slot retaken while the lock is held),
  `a_semaphore_waiter_gives_its_slot_back_and_retakes_it_unlocked`
  deadlocks.
- **fine** (lost wake-ups): `Port::message_info` passes the wake-up on
  after looking; without that `notify_one`, the model
  `a_port_looker_passes_the_wake_up_to_a_reader` deadlocks (checked).
  `Semaphore::release` wakes everyone; `block`/`unblock` check the guest's
  word under the thread's lock, so an unblock before the wait is not lost.
- **fine** (deletion): `delete_sem`, `delete_port`, `close_port`, thread
  and team removal wake every waiter, which fail with the "bad id"
  status.
- **noted** (what loom cannot check here): timed waits (loom's
  `wait_timeout` never times out; `Instant` is the real clock), spurious
  wake-ups, and anything above the kernel objects (registries, sockets).
  A failing model aborts the test binary (the panic happens inside loom's
  scheduler), so the models after it do not run; fix it and run again.

### Pass 32 — 2026-12-19

Scope: R2f while porting (`messaging.rs`, `notify.rs`, `node_monitor.rs`,
`debug.rs`, `hyclone-kernel` `Ring` and `Deliveries`), read against the
reference skill's maps (`cpp-rust-pattern-map`, `concurrency-porting`,
`ffi-and-unsafe-boundaries`, `performance-traps`) and passes 15, 29 and
31. New category: **memory shared with an untrusted process** (a mapping
another process writes while the server reads it).

- **fine** (new category): the messaging areas are mapped and accessed
  only through bounds-checked atomic word operations (`SharedMapping`);
  no reference to their bytes is made, and every value read from them is
  re-checked before it is used as an offset (`Ring`, a hostile-header
  unit test and socket test).
- **fixed while porting** (C++ virtual listeners with raw pointers and
  `dynamic_cast` ownership checks): listeners are plain records owned by
  their registries; the C++ `default_listener` deletes its listener only
  if a `dynamic_cast` succeeds.
- **fixed while porting** (pass 15's rule, lock across a wait): the C++
  `SendMessage` waits for the registrar's benaphore holding the messaging
  lock, inside the notifying call; here only the delivery thread waits,
  holding nothing of the server's.
- **fixed while porting** (pass 29's category, ordering across lock
  scopes): events collected under the teams lock are delivered when their
  `Notices` drop, after the locks, in the order the C++ disconnect
  announces them (team, then thread).
- **fine** (pass 31's category, teardown dropping what a waiter needs):
  closing the delivery queue wakes and ends the delivery thread; a push
  racing the close is delivered or dropped (loom models).
- **found in the C++ server** (recorded in ARCHITECTURE.md §23.4):
  notifications walked twice, team and thread swapped, an inotify parse
  stepping two headers, host watches removed with the first listener, a
  `THREAD_DELETED` message built and dropped.
- **noted, not fixed**: a thread blocked in a call when its process dies
  keeps its server thread until the call's object wakes it (HARDENING.md
  R2f D item).

### Pass 33 — 2026-12-19

Scope: R2g (`users.rs`, `ids.rs`, the binary's start-up) and every log
call of the server crates (`hyclone-server-core`, `hyclone-server`,
`hyclone-vfs`, `hyclone-auth`, `hyclone-kernel`), read against the
reference skill's `performance-traps` and `concurrency-porting` maps. New
category: **unbounded logging** (a log line a guest, a loop or a
persistent condition can repeat without bound; guest bytes printed
without a bound; start-up replaying earlier state). Generated code tends
to log every event and every failure; a guest calling in a loop then
fills the disk.

- **fixed** (new category, `debug.rs`): `debug_output` wrote up to 4096
  bytes per call; monika's stubs write the same two lines at every
  generic syscall, so every guest `bash` added lines (one G1 run: 1.7 MB
  with the C++ server). Now `Repeats` (once per run, a summary a minute),
  a `RateLimit`, and at most 1 KiB shown, escaped.
- **fixed** (new category): refused claims, rejected peers, exec waits
  and the 23 packagefs messages (a guest can mount a packagefs or change
  activations in a loop) through limiters; package and entry names shown
  at most 256 bytes, escaped (they were printed whole).
- **fixed** (new category, persistent condition): a server out of places
  or threads logged each rejected attempt; now a `Condition`, logged when
  it appears and when it clears (unit test: 10 000 observations, one
  line).
- **fixed** (new category, replay): every start listed each installed
  package again ("Preinstalled", "Keeping"); now a count.
- **fine**: the reaper, delivery and inotify threads and the accept loop
  log nothing per pass (the accept loop's one line ends it).
- **fine** (same category, how logs and state reach the disk): no
  `fsync`/`fdatasync`/`O_SYNC`/`sync_*` anywhere in the server crates;
  logs go to the standard error stream (journald batches them), detached
  or not; the server keeps no log file (`server.log` removed,
  2026-12-20).
- **fixed** (same category, rewriting identical state): every start
  rewrote `passwd` and `group`, the network files and `libroot.so`
  (about 2.5 MB), recreated the root links, and chmod'ed `boot/system`
  and each packagefs root; each is now compared first or changed only if
  needed (restart test: nothing's inode or times change). A first unit
  test missed the chmod of a read-only `boot/system` (its prefix had a
  writable one); `tests/guest/restart.sh` now compares every entry of a
  real prefix across restarts.
- **fixed while porting** (C++ parse exceptions): the user map's parsers
  skip what they cannot parse; the C++ `std::stoi` threw and ended the
  server.
- **fixed while porting** (lossy integer conversions): guest ids are
  compared as the C++ `int`s with `cast_signed`, never `as`.
- **noted, not fixed**: the C++ server's logging (every debug output
  line, a line per connection), gone with it at R3.

### Pass 34 — 2026-12-21

Scope: every diagnostic the guest syscall layer (monika, C++) writes,
under the project's logging rule (the common S item of HARDENING.md): 45
call sites. Category: **unbounded logging** (pass 33), first applied to
the C++ that runs inside every guest.

- **fixed:** 38 `trace()` warnings (unsupported flags, ioctls, rlimits,
  socket options and levels, signals and signal flags, seek types, the
  snooze time base) printed on every call that reached them; a program
  looping over one writes without bound. The `SI_TKILL` case did: 23 MB
  in 40 s (C3, 9f2d980). Each now uses `trace_once` (linux_debug.h): the
  first time a call site is reached in a process, never again.
- **fixed:** six other writers on per-call paths: the
  `_moni_generic_syscall` stub (two lines a call, seen repeating in
  server logs), the two disk-device stubs, the syslog-daemon stub, the
  unsupported socket family (two sites, to the server's debug output) and
  "Unknown ioctl: <n>" (printf). Each is wrapped in `ONCE(…)`.
- **fine:** `panic()` and `_kern_loading_app_failed` (once per process by
  nature); the generated stubs for unimplemented syscalls (already once
  each); the fatal stubs (the program ends); the guest's own
  `debug_output` text (the program's deliberate output, rate-limited by
  the server since R2g).
- The mechanism: an atomic exchange on a static flag per call site, safe
  in signal handlers, with no lock or allocation. Checked: the guest tree
  builds, and the kernel suite stays at 43 of 52.



Added 2026-12-13, run in the checks image
(`tools/airos-objects/Containerfile.checks`, on top of the build image,
offline like every build). Each tool's origin was checked before it was
added, so that nothing in the chain is a look-alike or a hijacked package:

1. **crates.io owners** (`/api/v1/crates/<name>/owners`) are the project's
   known maintainers or its organisation's publishing team.
2. **The repository** the crate names exists under that organisation on
   GitHub, is active and not archived, and its `Cargo.toml` publishes
   exactly that crate name (the crates.io `repository` field is
   self-declared, so it is checked from the other side).
3. **Pinned versions**, installed with `cargo install --locked` (the
   tool's own lock file; every crate checked against the crates.io index
   checksums) or, for toolchains, by rustup from `static.rust-lang.org`
   (SHA-256 checked against the release manifest).

| Tool | What for | Source and owner checked | Pin |
|---|---|---|---|
| Miri | undefined behaviour in `unsafe` code, on the pure crates | `rust-lang/miri`, the Rust project; rustup component | `nightly-2026-12-12` |
| ThreadSanitizer | data races in the server's socket tests | rustc itself (`-Zsanitizer=thread`), with `rust-src` | same nightly |
| cargo-deny | known vulnerabilities (RustSec), licences, crate sources, wildcards | `EmbarkStudios/cargo-deny`; crates.io owner `embark-studios` | 0.22.3 |
| RustSec advisory database | what cargo-deny checks against | `rustsec/advisory-db`, the Rust Secure Code working group (`cargo-audit` owners include `github:rustsec:working-group`) | commit `9af89d8` (2026-12-11) |
| cargo-fuzz / libfuzzer-sys | fuzzing (already in `fuzz/`) | `rust-fuzz/cargo-fuzz`, `rust-fuzz/libfuzzer`; owners include `github:rust-fuzz:publishers` | as vendored |
| loom | model checking of the kernel objects' locking | `tokio-rs/loom`; owners `carllerche`, `github:tokio-rs:core`. Its dependencies: `tracing`, `tracing-subscriber` (`github:tokio-rs:publish-tracing`), `cfg-if` (`rust-lang-owner`), `scoped-tls` (`alexcrichton`), `generator` (`Xudong-Huang`, its author; ~98 M downloads) | 0.7.3, a test-only dependency under `cfg(loom)`, vendored (below) |

loom's whole dependency tree, as the lock file resolved it on 2026-12-18
(26 crates, all vendored in `vendor/`, used only by the `--cfg loom` test
build), with each crate's crates.io owners:

- tokio-rs: `loom` 0.7.3 (`carllerche`, `github:tokio-rs:core`; published
  by Darksonn), `tracing` 0.1.45, `tracing-core` 0.1.37, `tracing-log`
  0.2.0, `tracing-subscriber` 0.3.24 (`hawkw`, `davidbarsky`,
  `carllerche`, `github:tokio-rs:publish-tracing`), `valuable` 0.1.1
  (`carllerche`, `hawkw`, `github:tokio-rs:core`), and `tracing`'s
  author's `matchers` 0.2.0 and `sharded-slab` 0.1.7 (`hawkw`).
- The Rust project (`rust-lang-owner`): `cfg-if` 1.0.5, `lazy_static`
  1.5.1, `log` 0.4.35, `regex-automata` 0.4.19, `regex-syntax` 0.8.12.
- Their authors: `aho-corasick` 1.1.5 and `memchr` 2.8.4 (`BurntSushi`),
  `generator` 0.8.17 (`Xudong-Huang`), `once_cell` 1.21.4 (`matklad`,
  `vorner`), `pin-project-lite` 0.2.19 (`taiki-e`), `scoped-tls` 1.0.1
  (`alexcrichton`), `thread_local` 1.1.10 (`Amanieu`), `windows-sys`
  0.61.2 and `windows-link` 0.2.1 / 0.101.0 (`kennykerr`, the Windows
  crates' author; never compiled here).
- `nu-ansi-term` 0.50.3: the Nushell project (`sophiajt`, `sholderbach`,
  `github:nushell:publishing`).
- `smallvec` 1.16.6: the Servo project's crate (`SimonSapin`, `Ms2ger`,
  `github:servo:cargo-publish`) with a newer owner, `alejandro-vaz`.
  Checked: the 1.16 releases were published by `jdm` (Servo's lead) until
  1.16.3, then by `alejandro-vaz`; the repository was transferred from
  `servo/rust-smallvec` to a `smallvec` organisation (GitHub redirects the
  old name), and 1.16.6 was published from it by trusted publishing. A
  hand-over, not a look-alike.

`cargo vendor --locked` ran in a networked copy of the repository without
`.cargo/`; only the 26 new directories and the lock file were copied back,
and the existing ten vendored crates were compared and are unchanged.

`cargo-audit` (`rustsec/rustsec`) was checked too, and left out: cargo-deny
covers the same advisory check, and one tool is less to trust.

Run with `tools/run-checks.sh deny|miri|tsan|loom|all`. Status on 2026-12-13:

- **cargo-deny:** runs. Its first run found **RUSTSEC-2026-0344**: the
  zstd decoder `ruzstd` 0.8.3, which `hpkg` uses on untrusted packages,
  could be made to allocate gigabytes by an input under 128 KB. Upgraded
  to 0.9.1 (the same author; no new dependencies). The 62 packages at
  hand (prefix and system packages, zlib and zstd) give dumps identical
  to 0.8.3's, which were identical to the C++ reader's. Now: advisories,
  bans, licences and sources all pass.
- **Miri:** first run clean (2026-12-13): no undefined behaviour and no
  data race in `haiku-abi` (3 tests), `hyclone-convert` (3, including the
  400-case fixture) and `hyclone-kernel` (41). Two kernel tests that fill
  a limit of thousands of entries are skipped under Miri only
  (`cfg_attr(miri, ignore)`): they test counting, not memory, and take
  over ten minutes interpreted. The server crates are not run under Miri:
  their tests use `process_vm_readv`, pidfds and sockets, which it cannot
  execute; ThreadSanitizer covers them.
- **ThreadSanitizer:** first run clean (2026-12-14): no data race in the
  server's 73 tests (`hyclone-server-core`: unit tests, areas, ports and
  semaphores, requests, teams, file systems). Two things the run needs,
  both in `tools/run-checks.sh`: the dev profile's `panic = "abort"` is set
  back to `unwind` for it (`-Zbuild-std` cannot build the library
  otherwise), and the container gets a copy of the default seccomp profile
  that also allows `personality(ADDR_NO_RANDOMIZE)`, which ThreadSanitizer
  uses to turn off address randomisation for itself; nothing else is
  allowed beyond the default. One request test waited in a channel
  `recv()`, a raw futex wait where ThreadSanitizer never delivers the
  held-back request signal; it waits in short sleeps now.
- **Fuzzing the new code** (2026-12-18, 10 minutes each, offline in the
  checks image): `hpkgvfs_tree` ran 462 195 inputs and `package_activation`
  127 114 045, with no crash, no out-of-memory, and no package that made
  extraction name anything but a single path component. The fuzz
  workspace now has a lock file, which pins `libfuzzer-sys` and its
  dependencies (owners checked like the tools above).
- **loom** (2026-12-18): 14 models of the kernel objects, all passing
  within 3 preemptions (under 3 s for all 14, in the checks image); with
  `LOOM_MAX_PREEMPTIONS=5` they pass too, in 7 minutes. The first run
  found the lost reply of pass 31. cargo-deny passes with loom's crates
  (advisories, bans, licences, sources); offline it cannot check them for
  yanked releases (16 `index-failure` warnings: the cached index has no
  entry for them until a networked `cargo` run fetches one).
- **Fuzz target for the servercall dispatcher** (2026-12-18): `servercalls`
  (fuzz/README.md), over simulated guests that exist only in `cfg(test)`
  and `cfg(fuzzing)` builds. First run, 10 minutes, offline in the checks
  image as an unprivileged container user: 572 282 inputs (about 950 a
  second; each sets up a scratch prefix), 7 427 edges, no crash, no
  out-of-memory, no hang, nothing left behind. No new crate.

### Pass 35 — 2026-12-21

Scope: the interruptible waits, `interrupt_call`, `kill_thread` and
`wait_for_objects` (ARCHITECTURE.md §25), checked against the
concurrency, FFI and pattern references of the cpp-to-rust checklist and
passes 15, 31 and 33. Categories: **lock held across a wait**, **lost
wake-up**, **wrong waiter woken**, **async-signal safety**, **unbounded
allocation from guest input**.

- **fine:** every new wait re-checks its predicate in a loop under the
  object's lock, gives its worker slot back, and retakes the slot with
  the lock released (pass 15). `Calls` and `Selection` are leaf locks;
  the interrupter and a reporting object wake with the leaf released.
  Six loom models cover the interleavings.
- **fine:** tickets: an interruption names its call; a stale one is
  dropped, an early one waits for its call (pass 31's lesson on answers
  meant for an earlier request).
- **fine:** `Arc<dyn Wake>` instead of `Arc<Mutex<…>>` everywhere: the
  call holds a reference to the one object it waits on, cleared by a
  guard when the wait ends.
- **fine:** the loader's interrupt and kill paths use only system calls
  and an atomic; `pthread_exit` from the kill handler is the one call
  that is not async-signal-safe, as `loader_exit_thread` already does it.
- **fine:** `wait_for_objects` bounds the count before allocating (4096
  entries, 1024 copied descriptors); guest bytes are parsed with
  `as_chunks`, no `unsafe` outside `sys.rs` (eventfd, poll, with SAFETY
  comments). No new log call.
- **recorded:** a guest handler making a servercall while its thread is
  blocked in one shares the connection (§25, What is left).

## Tools considered

- **Anneal** (`google/anneal`, Apache-2.0, alpha 0.2.0, checked
  2026-12-09): a formal verifier for Rust in Lean 4, aimed at `unsafe`
  code. Not usable on this workspace yet: its Profile v1 verifies only a
  pointer-free scalar subset without returning calls, whole crates only
  with no dependencies, and it refuses a workspace with
  `rust-toolchain.toml` or a `.cargo/config.toml` that redirects sources
  (both here: the pinned toolchain and the vendored crates). It is built
  with Nix and needs proofs and specifications written in Lean. Revisit
  when it supports pointers and dependencies; the first candidate would be
  `hyclone-auth`'s `Plain`/`RemotePtr` code, the main `unsafe` surface.

- **googletest-rust** (`google/googletest-rust`, Apache-2.0, pre-1.0,
  checked 2026-12-09): a test assertion library (matchers, non-fatal
  `expect_that!`), not a checker. Its main gain here, reporting every
  failure in one run, was done in pass 7 with plain Rust; adopting it
  would vendor its proc-macro crate, `regex` (with `regex-syntax`,
  `regex-automata`, `aho-corasick`, `memchr`), `num-traits` and
  `rustversion` for tests alone. Not adopted.

## Next categories

Try at least one of these each pass; move it to the log when done.

- Port and semaphore ids as newtypes too (`IdTable` hands out `i32`), when
  R2a wires them into servercalls.
- Allocation sized by a guest's arguments (servercalls), now that `hpkg`
  is done.
- Blocking without a timeout (socket reads, condition variables).
- Logging: `eprintln!` instead of a structured log (operability parity).
  Its bounds are pass 33's; a structured log would keep them.
- Panicking standard calls beyond `thread::spawn` and time arithmetic:
  `Vec` growth that can abort, `String::from_utf8` unwraps, integer
  division by a guest value.
- Resources whose lifetime is tied to a process the server does not own
  (ports and semaphores of a dead team, once R2a ports them).
- `&mut` access handed out by other containers (`IdTable`, the server's
  connection map): can a caller break what the container keeps?
- Tests that only exercise the smallest case (one chunk, one entry, one
  thread): pass 17's bug hid behind one. Look for others.
- When R2a writes `PortInfo`, `SemaphoreInfo` and message info into guest
  memory, give each the field-by-field layout asserts `ThreadInfo` has.
- End-to-end tests for the other paths covered only in pieces: the
  connection limit through the real binary, the runtime directory's
  refusals (the security suite covers these from the C++ side's tests).
