# Architecture: removing the C++ code that Rust replaced

Status: design (2026-12-25). Written by the procedure in
[../bug-fixing.md](../bug-fixing.md) ("When a fix needs a design"). The
detailed file table is [REMOVAL.md](REMOVAL.md); this document is the plan
that takes its rows to R3 (deleted).

## The decision

The owner discontinued the C++ versions on 2026-12-25. The Rust server,
loader and package reader have been the defaults since 2026-12-23
(`HYCLONE_RUST_SERVER`, `HYCLONE_RUST_LOADER`, `HYCLONE_RUST_HPKG`). Only
two kinds of C/C++ stay:

- **monika**, the guest-side syscall layer. It is C++ until R4 ports it.
- **The few C interfaces** between the Rust code and the C/C++ that stays
  (listed under "What stays").

REMOVAL.md's R2 → R3 gate asks for "one release (or four weeks) on the
default". The owner's decision waives it. The other two gates still hold
for every group:

1. **Nothing else needs the files.** No kept C/C++ file includes or calls
   them, no test or tool compiles them, and the build is green without
   them.
2. **Differential tests are frozen first.** No Rust test may lose its
   meaning silently (see "Freezing the comparisons").

## What goes

Lines are code lines in `.c`, `.cpp`, `.h` and `.S` files (`git ls-files`,
2026-12-25).

| Tree | Lines | Files | Replaced by | Notes |
|---|---|---|---|---|
| `hyclone_server/` | 17 096 | 87 | `crates/hyclone-server`, `hyclone-server-core`, `hyclone-kernel`, `hyclone-vfs`, `hpkgvfs`, `hyclone-auth` | Its `CMakeLists.txt` also installs the Rust server; that rule moves (D2). |
| `haiku_loader/` | 6 325 | 55 | `crates/haiku-loader`, `hyclone-loader-core` | Its `CMakeLists.txt` installs the Rust loader; that rule moves (D1). monika does not include its headers. |
| `libhpkg/` | 4 722 | 53 | `crates/hpkg` | Used by the C++ server, `hpkgvfs_analyze` and `xtask/cpp/hpkg_dump.cpp`. |
| `hpkgvfs_analyze/` | 1 864 | 7 | `crates/hpkgvfs` (the library) | The tool itself, a debugging front end, isn't ported (REMOVAL.md). |
| `xtask/cpp/hpkg_dump.cpp` | small | 1 | the frozen `hpkg` fixtures | It compiles libhpkg. |

Total: about 30 000 lines of C/C++.

Removing them also removes:
- the build options `HYCLONE_RUST_SERVER`, `HYCLONE_RUST_LOADER` and `HYCLONE_RUST_HPKG`, with their fallback code (both settings collapse to the Rust one);
- the ctest `security_cxx`;
- the CI steps that build or run the C++ server (`build-host-libhpkg`, the `nm … hyclone_hpkg_open` checks, the `HYCLONE_RUST_HPKG=ON/OFF` jobs);
- the "known breaks of the C++ fallbacks" and "known defects" sections of REMOVAL.md and LOADER.md.

## What stays

- **monika** (`monika/`, 9 547 lines) and the guest glue it builds with: `libroot/`, `runtime_loader/` and the guest objects. The guest objects are the system's own code and are never removed.
- **`shared_headers/`** (4 514 lines): the guest-facing ABI that monika and the Rust loader share (`extended_commpage.h`, `extended_signal.h`, `servercalls.h`, `servercall_defs.h`, …).
  - `xtask bindgen` generates `haiku-abi` from them.
  - `hyclone-proto` takes its servercall table from `servercall_defs.h`.
  - They stay while monika is C++. At R4 the direction flips: the Rust definitions become the source, checked against the system's headers.
- **The C interfaces kept,** the "few FFI":
  1. **Loader ↔ monika:** the commpage, hostcall and servercall tables, and the symbols the Rust loader looks up in monika by name (LOADER.md §4, `dl::call_*`). Defined in `shared_headers/`, checked by `haiku-abi`'s layout tests and the `crates/haiku-abi/tests/constants.rs` size assertions.
  2. **Server ↔ guest protocol:** `servercall_defs.h` and `hyclone-proto`, checked by the fixture `crates/hyclone-proto/tests/fixtures/servercalls.txt`.
  3. **`xtask/cpp/servercalls_table.cpp` and `convert_table.cpp`:** they compile `shared_headers/` and monika's conversion tables, not deleted code, so they stay with their fixtures.
  4. **`crates/hyclone-server-ffi`, the C-ABI bridge from C/C++ into Rust: kept** (owner, 2026-12-25). C++ monika needs a bridge of this kind to call Rust code, for example `hyclone-convert` (REMOVAL.md, "Value conversions"). Its current exports serve the package reader:
     - `hyclone_hpkg_open`, `_close`, `_attributes`, `_read_heap` and `_heap_size`;
     - their only caller today is `libhpkg/src/HpkgFileExtractorRust.cpp`; nothing in monika links it yet (checked 2026-12-25).

     D2 removes that libhpkg caller only. The crate stays: it keeps building, with its own tests and its `xtask bindgen` header check, in the default build. Its exports stay until it is repurposed as monika's bridge, which is a separate design.
- **`tests/security/peer_auth_test.cpp`:** a test client, not product code; it tests whichever server runs. Port it to a Rust test client in D3, or keep it. A decision is needed; the recommendation is to port it, so the security suite has no C++ client left.

## Freezing the comparisons (before anything is deleted)

These tests compare Rust against the C++ code at test time. Each needs a
replacement that keeps its meaning. The kernel sources are the source of
truth, not the C++ output.

| Test | Today | Frozen as |
|---|---|---|
| `crates/hyclone-server/tests/differential*.rs`, `harness/mod.rs` (`HYCLONE_CXX_SERVER`) | Rust and C++ transcripts must agree, except for the listed differences | **Golden transcripts** of the Rust server, each reviewed once against the kernel sources. The listed differences become documented kernel behaviour. A sequence where C++ was nondeterministic (`drop_and_fork`) is frozen from Rust only, with its kernel citation. |
| `crates/hyclone-server-core/tests/requests.rs` (C++ part) | the same, for requests | golden transcript |
| `crates/hyclone-vfs/tests/extraction.rs` (C++ part) | the extracted tree must equal the C++ server's with libhpkg's parser | **Golden tree manifests** (paths, types, modes, link targets, content hashes) for the CI packages, recorded once with libhpkg, as `hpkg/tests/fixtures/tipster.dump` already is |
| `tests/hpkg/parity.sh` | Rust and libhpkg dumps of the packages must agree | golden dumps, then the script is retired |
| `xtask/cpp/hpkg_dump.cpp` | generates the hpkg fixtures from libhpkg | the fixtures stay as they are; the dumper goes |

Rule: no comparison turns into "nothing to compare". Every one either
checks a golden file or is deleted with a stated reason in REMOVAL.md.

## Milestones

Same procedure as the other designs: a writer subagent per milestone in
its own worktree, a different read-only reviewer subagent, and the main
session verifying (rebuild, the verification matrix in bug-fixing.md) and
merging. No test may be weakened (see docs/bug-fixing.md rule 5).

| # | Milestone | Done when |
|---|---|---|
| D0 | **Freeze the comparisons** (the table above): golden transcripts, golden tree manifests, golden hpkg dumps, each reviewed against the kernel sources. Tests read the fixtures instead of `HYCLONE_CXX_SERVER`. | Each frozen test is shown red on a deliberately wrong Rust result (a mutation), and green on the real one. `HYCLONE_CXX_SERVER` is no longer read anywhere. The C++ code is still present. |
| D1 | **Delete the C++ loader** (`haiku_loader/`): move the Rust loader's build and install into its own CMake file, remove `HYCLONE_RUST_LOADER`, and remove the C++-loader sections of the docs. | The default build installs the Rust loader (check the marker `hyclone_loader_enter`). The loader checks, the kernel suite (≥ 49 of 52), G1, restart, guest bash and security pass. |
| D2 | **Delete the C++ server, libhpkg (including its `HpkgFileExtractorRust.cpp` caller), `hpkgvfs_analyze` and `hpkg_dump.cpp`. Keep `crates/hyclone-server-ffi`.** Move the Rust server's build and install; remove `HYCLONE_RUST_SERVER` and `HYCLONE_RUST_HPKG`; remove `security_cxx` and the CI C++ steps. The FFI crate's library keeps building in the default build. | The host-only and guest builds are green. The whole verification matrix passes, including `cargo test -p hyclone-server-ffi` and the `xtask bindgen` header check. `cargo deny` passes. |
| D3 | **`peer_auth_test.cpp`:** port it to a Rust test client (recommended), or keep it as a C++ client. The owner decides. | The security suite is unchanged in what it checks. Every check it had is still there, shown red on a server that accepts a forged peer. |
| D4 | **Docs:** REMOVAL.md rows to R3, with commits; ARCHITECTURE.md, GOALS.md (R5 progress), README (build requirements: a C++ compiler only for monika and the guest glue), and the wiki generator's inputs. | No doc names a removed file as present. |

Order: D0 first. D1 and D2 both edit the root CMakeLists.txt and CI, so
they run one after the other, D1 first because it is smaller. D3 can run
alongside D1. D4 is done within each milestone and checked at the end.

## Risks

- **Losing coverage silently.** That is why D0 comes first and every comparison is shown red on a mutation.
- **Build logic hidden in the deleted CMake files:** the install rules, ctest registration, and `HYCLONE_BUILD_GUEST`'s split. D1 and D2 move these before deleting.
- **The FFI crate without a caller.** Once libhpkg is gone, nothing calls `hyclone-server-ffi` until monika does. Keep it built and tested in the default build and in CI, so it can't rot unseen.
- **Disk and CI time** drop (no C++ server build). The guest cross-toolchain is still needed for monika.
