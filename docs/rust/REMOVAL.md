# Removing the C and C++ code, file by file

The port replaces C and C++ in slices (ARCHITECTURE.md §9), so the old code
goes in slices too: a file is deleted when, and only when, its Rust
replacement has passed the gates below. Nothing is removed in one sweep at
the end. R5 ([spec](../goals/specs/R5-remove-cpp.md)) is the last of these
removals, not a separate project.

This file is the plan and the tracker: the rules, then one row per group of
files with its current state. Update the row in the same commit that moves a
group to its next state.

## States

Every C/C++ file (or group of files that only make sense together) is in
one state:

| State | Meaning |
|---|---|
| **C** | Only the C/C++ implementation exists. |
| **R0** | A Rust implementation exists and is tested on its own, but nothing in the product uses it. |
| **R1** | The product can use the Rust implementation, behind a build option or switch that is **off** by default. |
| **R2** | The Rust implementation is the **default**; the C/C++ one is still built and can be switched back on. |
| **R3** | The C/C++ files are deleted. |

A group moves one state at a time, each move its own commit (or PR), and
each guarded by a gate.

## Gates

### C → R0 (a replacement exists)

- The Rust code covers everything the C/C++ files do for their callers (or
  the row says what it leaves out, and why that is no loss).
- Unit tests, and a **differential test** against the C/C++ implementation
  on the same inputs: output compared byte for byte or field by field (as
  `hpkg`'s 33-package parity, `hyclone-convert`'s 400-case fixture).
- Parsers of untrusted input are fuzzed (`fuzz/`), with the hostile-input
  seeds (`write_fuzz_seeds`).
- The antipattern gates pass (docs/rust/ANTIPATTERNS.md): every `unsafe`
  documented, no lossy casts, no panics on input.
- The step's security (S) and deadlock (D) phases are closed, or each open
  item is recorded as accepted ([HARDENING.md](HARDENING.md)).

### R0 → R1 (wired in, off by default)

- A build option or runtime switch selects the Rust code (as
  `HYCLONE_RUST_HPKG`, `HYCLONE_RUST_SERVER`), and CI builds and tests
  **both** settings.
- Where the boundary is C ABI, it is checked at compile time against the C
  header (constants, layout and signatures, as `hyclone-server-ffi` since
  antipattern passes 20 and 21).
- The end-to-end tests pass with the switch on: guest `bash`, the
  `system_servers.sh` test (G1), the security suite for anything the server
  does, and the prefix comparison for anything that writes files (the same
  tree with either implementation).

### R1 → R2 (Rust by default)

- CI has run both settings green for at least two weeks of pushes, or ten
  runs, whichever is longer.
- No open finding in ANTIPATTERNS.md or a C3 parity quirk is about this
  group, or each is recorded as accepted.
- The switch is flipped in its own commit, which says how to switch back.

### R2 → R3 (delete)

- One release (or four weeks) on the default with no switch-back needed.
- **Nothing else needs the files**: no other C/C++ file includes or calls
  them (`grep`, and the build without them), no test or tool compiles them.
- **The differential tests are frozen first**: wherever a Rust test compares
  against output the C/C++ code produces at test time, that output is saved
  as a golden fixture (as `hpkg/tests/fixtures/tipster.dump`) before the
  C/C++ goes, so the comparison keeps its meaning. The `xtask` dumpers that
  compile the C/C++ code (`xtask/cpp/`) are removed in the same commit.

### Known breaks of the C++ fallbacks (accepted)

The project owner keeps the C++ loader and server building only; they no
longer get parity work (2026-12-23). Known breaks of the fallback
(`-DHYCLONE_RUST_LOADER=OFF`, `-DHYCLONE_RUST_SERVER=OFF`), recorded as
accepted:

- **C++ loader with today's monika, reservations** (R3 rest, 2026-12-23):
  monika follows the kernel's reservation model (docs/rust/LOADER.md §5
  item 12), which the C++ loader's table (`loader_reservedrange.cpp`) does
  not keep. Among the effects: `_moni_set_memory_protection` refuses with
  `ENOMEM` any range that collides with a reservation, and under the C++
  loader an area created inside a reservation stays inside it (as one of
  its "mappings"), so `mprotect` of such an area fails; unreserving and
  resizing behave as neither model.
- **C++ loader, signal handlers' calls**: the C++ loader leaves the
  `signal_handler_enter`/`signal_handler_leave` hostcalls null, so a guest
  handler's servercall during a servercall shares the primary connection,
  as before.
- **C++ server**: `connect_secondary`, `remove_team_debugger` and
  `write_debugger_area` answer `ENOSYS` (as `interrupt_call`,
  `kill_thread` and `wait_for_objects` before them).

## The removal commit

One commit per group, containing:

1. The deleted `.c`/`.cpp`/`.h` files.
2. Their `CMakeLists.txt` entries, and the build option or switch with its
   fallback code (both settings collapse to the Rust one).
3. The FFI facade, if this group was its last user (and its `extern "C"`
   functions, header, and the `xtask bindgen` generation for them).
4. Golden fixtures for the frozen differential tests, and the `xtask` C++
   dumpers removed.
5. The docs: this file's row (state R3, with the commit), ARCHITECTURE.md's
   record, GOALS.md if a step completes, and any spec naming the files.
6. CI and the local gates green: `cargo fmt --check`, clippy with `-D
   warnings`, `cargo test --workspace`, ctest, the guest end-to-end tests.

## What stays until the end

Some C/C++ must outlive its own replacement, because other C/C++ still
depends on it:

- **`shared_headers/`**: the guest-facing ABI headers. monika and the loader
  (C++) include them, and `xtask bindgen` generates `haiku-abi` from them.
  They stay while any C/C++ is built (R4), then become `haiku-abi`'s own
  source of truth or are replaced by Rust definitions checked against the
  system's headers.
- **`servercall_defs.h`**: the protocol's numbering. While any C++ speaks
  the protocol, `hyclone-proto` generates its table from this header; at
  the end (R5) the direction flips and the Rust table becomes the source.
- **`tests/security/peer_auth_test.cpp`**: a test client, not product code;
  it tests whichever server runs. Rewritten in Rust (D3,
  `tests/security/peer-auth-test`) with the same nine checks, each shown
  red on a mutated server; the C++ file is deleted. D3 also ported the
  2000-round close/reconnect check. The discontinued C++ server fails it
  (1 to 3 of 2000 rounds, 5 of 6 runs): it names a connection by its
  socket number and runs a closed connection's disconnect after the next
  accept may have reused that number. So the ctest `security_cxx` was
  removed in D3; the C++ server itself goes in D2. The Rust server, which
  numbers connections from a counter, passes it.
- **The guest objects** (built from the system's own sources) are not
  HyClone's C++ and are never removed by this plan.

## The files

State as of 2026-12-19. Lines are `.c`/`.cpp` only.

Since R2g the whole server is selectable with `HYCLONE_RUST_SERVER`
(CMake, off): every server row below is reachable through it. The rows
it moves to R1 are those whose C→R0 gate had passed or that have no
separate replacement (kernel objects, peer authentication, the rest of
the server); the rows still at **C** keep their open C→R0 items, which
the switch does not close.

| Group | Files | Lines | Rust replacement | State | Next gate | Milestone |
|---|---|---|---|---|---|---|
| Package reader | `libhpkg/src/{AttributeIterator,HpkStringTable}.cpp`, `Heap/*`, `Compat/ByteSource.cpp`, `Model/{Attribute,AttributeId}.cpp` and their headers | ~1100 | `crates/hpkg` (parity on 33 packages, fuzzed) through `hyclone-server-ffi` | **R2** (`HYCLONE_RUST_HPKG`, on by default since 2026-12-23 by the owner's decision) | R1→R2: CI green on both settings; then C2 flips the default | C2 |
| Package extraction front end | `libhpkg/src/HpkgFileExtractor.cpp`, `FileHelper.cpp`, `Helpers/StringHelpers.cpp`, `Model/{FileAttributesValues,PkgUrl,PkgVersion}.cpp` | ~500 | `HpkgFileExtractorRust.cpp` (the C++ side of the FFI) for the extractor; the Rust server needs none of the rest (`hpkgvfs` reads `hpkg` directly, §22b) | **C** (with an R1 twin) | Removed with the reader (R3) for the parser parts; the rest with the C++ server (R2g), its only user | C2, R2g |
| FFI facade | `libhpkg/src/HpkgFileExtractorRust.cpp`, `crates/hyclone-server-ffi` | ~200 | — (it *is* the bridge) | bridge | Deleted when no C++ calls the Rust reader: with the C++ server (R2g) | R2g |
| Value conversions | `monika/linux/errno_conversion.cpp`, `fcntl_conversion.cpp` (+ headers) | ~300 | `crates/hyclone-convert` (400-case parity fixture) | **R0** (monika cannot call Rust yet) | R0→R1: needs monika in Rust or a `no_std` C ABI shim | R4 |
| Kernel objects | `hyclone_server/port.cpp`, `hsemaphore.cpp`, `server_workers.cpp`, `id_map.h`, `image.cpp`, `thread.cpp`, `server_apploadnotification.cpp`, `server_requests.cpp`, `server_requests.h`, the thread/team records and calls in `process.cpp` (not `get_extended_team_info`, R2e) | ~3550 | `crates/hyclone-kernel`, `hyclone-server-core` (`requests.rs`) | **R2** (`HYCLONE_RUST_SERVER`, on by default since 2026-12-23 by the owner's decision, before the ten CI runs; R2g: guest bash, G1, the security suite and the prefix comparison pass with it, ARCHITECTURE.md §24) | R1→R2: CI green on both settings for ten runs; the open HARDENING items of R2a–R2d recorded as accepted or closed | R2a, R2g |
| Peer authentication, runtime dir | `hyclone_server/sys/linux/{server_peer,server_runtime}.cpp`, parts of `server_main.cpp`, `process.cpp` | ~800 | `crates/hyclone-auth`, `hyclone-server-core` (security suite passes) | **R1** (`HYCLONE_RUST_SERVER`, off; security suite 23/23 with the Rust server installed, R2g) | R1→R2 with the whole server | R2g |
| Areas and shared memory | `hyclone_server/area.cpp`, `server_memory.cpp`, `sys/linux/server_memory.cpp`, the area parts of `process.cpp` and `system.cpp` | ~1200 | `hyclone-kernel` (`Areas`), `hyclone-server-core` (`area.rs`) | **R0** (the Rust server serves the area calls since R2b, `transfer_area` since R2d) | C→R0 gate: the differential harness passed (2026-12-13); the R2b items of HARDENING.md remain; `server_memory.cpp` also serves messaging (R2f) | R2b, R2d, R2f |
| VFS and file systems | `hyclone_server/server_vfs.cpp`, `server_filesystem.cpp`, `entry_ref.cpp`, `fs/{rootfs,hostfs,devfs,systemfs,bindfs,ramfs}.cpp`, `sys/linux/server_filesystem.cpp`, the stat functions of `sys/linux/server_native.cpp`, the descriptor/cwd/root calls and `get_extended_team_info` of `process.cpp` | ~2400 | `crates/hyclone-vfs`, `hyclone-server-core` (`fs_calls.rs`) | **C** (Rust twin complete, R2e; differential harness passes, §22b) | C→R0: the fuzz target and the open S/D items of HARDENING.md R2e | R2e |
| packagefs | `hyclone_server/fs/packagefs.cpp` | ~940 | `hyclone-vfs` (`attrs.rs`, `packages.rs`), `hyclone-server-core` (`ioctl`) | **C** (Rust twin complete: extraction, ioctls, `mount`, clean-up; extracted-tree comparison and differential harness pass, §22b) | C→R0: a fuzz target for the `ioctl` parser and HARDENING.md R2e's open items | R2e |
| Messaging and notifications | `hyclone_server/server_messaging.cpp`, `server_notifications.cpp`, `server_notificationimpl.cpp`, `server_systemnotification.cpp` (+ headers), `associateddata.cpp`, the notification calls of `system.cpp` | ~1700 | `hyclone-kernel` (`Ring`, `Deliveries`), `hyclone-server-core` (`messaging.rs`, `notify.rs`) | **C** (Rust twin complete, R2f; differential harness: 12 of 14 steps the same, the two others deliberate, §23; the registrar starts on the Rust server, G1 passes, R2g) | C→R0: the open S/D items of HARDENING.md R2f | R2f |
| Node monitor | `hyclone_server/server_nodemonitor.cpp`, `sys/linux/server_inotify.cpp`, `io_context.cpp` (+ headers), the monitor parts of `fs/hostfs.cpp` | ~1100 | `hyclone-server-core` (`node_monitor.rs`), `hyclone-vfs` (refs by path, `open_node`) | **C** (Rust twin complete, R2f; differential harness 12 of 12) | As above | R2f |
| Debugger calls | `hyclone_server/server_debug.cpp` (+ header), the debugger parts of `system.cpp` (disconnect) and `process.cpp` | ~300 | `hyclone-server-core` (`debug.rs`) | **C** (Rust twin complete, R2f; differential harness 6 of 6; a debuggee process test) | As above | R2f |
| Rest of the server | `hyclone_server/**` not listed above (user map, `main.cpp`, `server_dispatch.cpp`, `shutdown.cpp`, `server_prefix.cpp`, …) | ~2300 | `hyclone-vfs` (`users.rs`), `hyclone-server-core` (`ids.rs`, `runtime.rs`), `hyclone-server` (detaching, `launch_daemon`) | **R1** (`HYCLONE_RUST_SERVER`, off; R2g, ARCHITECTURE.md §24) | R1→R2: CI green on both settings for ten runs, then the flip in its own commit | R2g |
| `hpkgvfs_analyze` | `hpkgvfs_analyze/**` | ~1700 | `crates/hpkgvfs` (the library, `src/lib`); the `hpkgvfs_analyze` tool itself (a debugging front end) is not ported | **C** (library replaced and tested against the C++ server's extraction, §22b) | C→R0 with packagefs; the tool goes with the library (no other user) | R2e |
| Loader | `haiku_loader/**` | ~5200 | `crates/hyclone-loader-core`, `crates/haiku-loader` (docs/rust/LOADER.md) | **R2** (`HYCLONE_RUST_LOADER`, on by default since 2026-12-23 by the owner's decision, before the ten CI runs; guest bash on both servers, G1, the security suite, the restart test and the kernel-behaviour suite pass with it, LOADER.md §6) | R1→R2: CI green on both settings for ten runs; HARDENING.md R3's open items closed or accepted | R3 |
| monika | `monika/**` (and its `.S` files) | ~7700 | R4 | **C** | R4 | R4 |
| `xtask` C++ dumpers | `xtask/cpp/*` | ~160 | — (test tools) | tool | Removed with the code they dump, after its goldens are frozen | with each group |

When a step completes a group's move, change its **State** and **Next gate**
here in the same commit.
