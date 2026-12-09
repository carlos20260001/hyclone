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

## Open findings

| Id | Finding | Where | Plan |
|---|---|---|---|
| O1 | `Status` is a type alias for `i32`, so `Err(B_OK)` compiles and any integer passes as an error | `hyclone-kernel/src/lib.rs:32`, every `Result<_, Status>` | A `#[repr(transparent)]` newtype over a non-zero `i32` (`NonZeroI32`: `B_OK` cannot be an error), constants for the codes, `From` for the wire word; one crate at a time |
| O2 | Primitive obsession: guest and host values (errno, open flags, seek modes) are all `i32`, so a Linux value passed where a guest one is expected compiles | `hyclone-convert/src/lib.rs` | Newtypes `GuestErrno`/`LinuxErrno` and so on; the parity test converts at its edge. Do it when the first syscall handler uses these (R2e) |
| O3 | Stringly error detail: `hpkg::Error::Invalid(&'static str)` carries about 30 different messages; callers cannot tell the cases apart | `hpkg/src/error.rs` and its users | Only if a caller needs to tell them apart; the messages are for people. Revisit when hpkgvfs (R2e) handles errors |
| O4 | One OS thread per connection, without a bound (the C++ server's design, ported as is); `Workers` bounds the calls running, not the threads | `hyclone-server-core/src/server.rs` `serve` | The server is per user, so only the user can exhaust it. Bound connections, or move to an event loop, when R2 has more calls |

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

## Next categories

Try at least one of these each pass; move it to the log when done.

- Integer newtypes for ids: team, thread, port and semaphore ids are all
  `i32` (related to O1/O2).
- Arithmetic on untrusted input from the *guest* (servercall arguments,
  remote memory); `hpkg` was done in pass 2.
- Slicing and indexing on untrusted input (`[a..b]` panics).
- Allocation sized by a guest's arguments (servercalls), now that `hpkg`
  is done.
- Atomics: is every `Ordering::Relaxed` right?
- Blocking without a timeout (socket reads, condition variables).
- Logging: `eprintln!` instead of a structured log (operability parity).
- `Clone` derived on handle-like types that should not be duplicated.
- `pub` fields that let callers break an invariant.
- Iterator chains collected into a `Vec` only to be iterated again.
- Large enum variants (`Raw::Inline(Vec)` is fine; check the others).
- `Drop` impls that do fallible work and swallow errors.
