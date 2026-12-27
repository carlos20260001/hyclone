# Rust port of the HyClone fork: architecture

- **Status:** R0 done (§12); R1 done except `hpkgvfs`, which moved to R2
  (§13); R2 under way (§14–16): `hyclone-auth`, the first `hyclone-kernel`
  objects, and a first Rust `hyclone_server` that passes the phase 1
  security suite. Crates that exist: `haiku-abi`, `hyclone-proto`,
  `hyclone-convert`, `hpkg`, `hyclone-auth`, `hyclone-kernel`,
  `hyclone-server-core`, `hyclone-server`, `hyclone-server-ffi`, and the
  `xtask` and `fuzz` workspaces. Every other crate named here is still a
  proposal.
- **Branch:** `koan` of `carlos20260001/hyclone`, at `29f5351` (2026-11-28).
- **Date:** 2026-12-06.
- **Scope:** the host-side programs (`hyclone_server`, `haiku_loader`), the
  package libraries (`libhpkg`, `hpkgvfs`), the guest syscall layer (`monika`)
  and the tools. The objects HyClone links from the system build (libroot
  objects, `runtime_loader` objects, `syscalls.o`) stay C/C++; they are not
  HyClone's code.

Facts are marked **Verified** (read in the fork or in Koan's tree on
2026-12-06) or **Unverified** (reasoning, to be checked by a test).

## 1. Goals and non-goals

Goals:

1. Memory safety where HyClone handles untrusted input: the server reads and
   writes other processes' memory on their behalf, and parses `.hpkg` files a
   user can download from any repository.
2. Encode the phase 1 security fixes in types, so a later change cannot undo
   them by accident. Example: a guest address can only be dereferenced through
   an authenticated process handle (§5.3).
3. One source of truth for the wire protocol and the guest ABI. Today the C
   headers in `shared_headers/` (4473 lines, 60 files) are copied by hand into
   three programs, and syscall arity drift is invisible (PLAN.md §2.1).
4. Port gradually. Every step leaves a working HyClone, and the existing tests
   (security, rootfs, objects, guest `bash`) judge every step.

Non-goals:

- No change to the wire protocol or the guest ABI during the port. A Rust
  server must serve a C++ loader and a C++ monika, and the reverse.
- No new runtime dependency for users: no Rust runtime and no shared Rust
  libraries are installed. `.rlib` files are build intermediates only.
- No async runtime (tokio). The server's model is blocking calls on worker
  threads; it stays that way (§4.3).

## 2. What runs where

HyClone code runs in four contexts with different rules. The crate layout
follows them.

| Context | Today | Process | Rules for Rust |
|---|---|---|---|
| **Server** | `hyclone_server` (C++, 16 900 lines) | Its own daemon, one per user | `std`, threads, panics abort the process; systemd restarts it |
| **Loader, host side** | `haiku_loader` (C++, 6052 lines) | The guest's own process: the loader maps `runtime_loader` and guest images into itself, then jumps into guest code | `std` allowed, but the process is shared with guest code (§6.1) |
| **Guest syscall layer** | `monika` (C++, 8463 lines), linked into the guest `libroot.so` and `runtime_loader` | Inside guest code | `#![no_std]`, no allocator, no TLS, no unwinding, raw syscalls only (§6.2) |
| **Tools** | `tools/hyclone-rootfs` (Python), test programs | Ordinary processes | `std` |

**Verified** facts behind this table:

- monika is built with `-fno-stack-protector -fno-exceptions
  -fvisibility=hidden -fPIC` and linked `-nodefaultlibs -nostartfiles`
  (`monika/CMakeLists.txt`). It reaches Linux through raw syscalls
  (`linux_syscall.S`, `LINUX_SYSCALL*` macros).
- monika reaches the loader through two function-pointer tables in the
  extended commpage: `hostcalls` (72 function pointers, 576 bytes; an earlier
  version of this document said 43) at `COMMPAGE_SIZE`, and
  `servercalls` right after it (`shared_headers/extended_commpage.h:124-136`).
- Guest TLS is the loader's glibc `thread_local` storage
  (`haiku_loader/loader_tls.cpp`); nothing in the fork calls `arch_prctl`.
  Guest threads are `pthread_create` threads
  (`loader_spawn_thread.cpp:108`).
- The wire protocol has 119 servercalls (`shared_headers/servercall_defs.h`),
  each a fixed 7-word request (id plus 6 arguments) and a 1-word reply.

## 3. Workspace layout

One Cargo workspace at the root of the fork, next to the CMake project:

```
hyclone/
├── Cargo.toml              workspace: members, shared deps, lints, profiles
├── Cargo.lock
├── rust-toolchain.toml     pinned toolchain (§7.1)
├── rustfmt.toml            as Koan's yserver and smithay-koan
├── clippy.toml
├── .cargo/config.toml      vendored sources, offline builds (§7.2)
├── vendor/                 `cargo vendor` output
├── xtask/                  developer tasks: bindings, ABI checks, test runs
└── crates/
    ├── haiku-abi/          guest ABI types and constants            no_std  rlib
    ├── hyclone-proto/      servercall/hostcall tables, wire format  no_std  rlib
    ├── hyclone-convert/    errno, fcntl, signal, socket, ioctl maps no_std  rlib
    ├── hyclone-sys/        raw Linux syscalls for no_std code       no_std  rlib
    ├── hpkg/               .hpkg reader                             std     rlib
    ├── hpkgvfs/            package tree for packagefs               std     rlib
    ├── hyclone-auth/       peers, pidfds, remote memory             std     rlib
    ├── hyclone-kernel/     teams, threads, ports, sems, areas       std     rlib
    ├── hyclone-vfs/        VFS, file systems, node monitoring       std     rlib
    ├── hyclone-server-core/ System, dispatch, transport             std     rlib
    ├── hyclone-server/     the server                               std     bin
    ├── hyclone-loader-core/ ELF loading, commpage, vchroot, client  std     rlib
    ├── haiku-loader/       the loader                               std     bin
    ├── monika-core/        syscall implementations                  no_std  rlib
    ├── monika/             guest syscall layer                      no_std  staticlib
    ├── hyclone-server-ffi/ transitional C ABI for the C++ server    std     staticlib
    ├── hyclone-loader-ffi/ transitional C ABI for the C++ loader    std     staticlib
    └── hyclone-rootfs/     package installer (optional port)        std     rlib + bin
```

### 3.1 Libraries are `.rlib`; only leaves are anything else

Every library crate is an `rlib`, Rust's own library format:

```toml
[lib]
crate-type = ["rlib"]   # explicit, although it is Cargo's default for libraries
```

Only **leaf** crates produce artifacts that leave Cargo:

| Leaf crate | `crate-type` | Artifact | Consumer |
|---|---|---|---|
| `hyclone-server` | bin | `hyclone_server` | installed, systemd user unit |
| `haiku-loader` | bin | `haiku_loader` | installed |
| `monika` | `staticlib` | `libmonika.a` | CMake links it into the guest `libroot.so` and `runtime_loader`, as it links the C++ `monika` today |
| `hyclone-server-ffi` | `staticlib` | `libhyclone_server_ffi.a` | the C++ server, while it still exists |
| `hyclone-loader-ffi` | `staticlib` | `libhyclone_loader_ffi.a` | the C++ loader, while it still exists |
| `hyclone-rootfs` | bin | `hyclone-rootfs` | installed, replacing the Python tool if ported |

Why this split:

- **One copy of `std` and `core` per final link.** Each `staticlib` bundles
  its own copy of the Rust standard library. Two Rust `staticlib`s in one C
  link give duplicate symbols. So each C/C++ link target gets **exactly one**
  Rust `staticlib`, a facade crate that depends on the `rlib`s it needs and
  re-exports their C functions. That is the reason for the `-ffi` crates.
- **Rust-to-Rust links stay in Rust.** Between `rlib`s, generics,
  inlining across crates and LTO work, and nothing has to go through a C ABI.
- **`.rlib` is not a stable format.** It is tied to the exact compiler. The
  whole workspace is built by one pinned toolchain (§7.1). No `.rlib` is ever
  installed, packaged in a `.deb`, or reused across builds of different
  compilers.
- **No `dylib` or `cdylib`.** Nothing needs a Rust shared library, and Rust
  has no stable dynamic ABI.

### 3.2 Dependency graph

| Crate | Depends on (workspace crates only) |
|---|---|
| `haiku-abi` | — |
| `hyclone-proto` | `haiku-abi` |
| `hyclone-convert` | `haiku-abi` |
| `hyclone-sys` | `haiku-abi` |
| `hpkg` | — |
| `hpkgvfs` | `hpkg` |
| `hyclone-auth` | `haiku-abi`, `hyclone-proto` |
| `hyclone-kernel` | `haiku-abi`, `hyclone-proto`, `hyclone-auth` |
| `hyclone-vfs` | `haiku-abi`, `hyclone-convert`, `hyclone-kernel`, `hpkgvfs` |
| `hyclone-server-core` | `hyclone-proto`, `hyclone-convert`, `hyclone-auth`, `hyclone-kernel`, `hyclone-vfs` |
| `hyclone-server` (bin) | `hyclone-server-core` |
| `hyclone-loader-core` | `haiku-abi`, `hyclone-proto`, `hyclone-convert` |
| `haiku-loader` (bin) | `hyclone-loader-core` |
| `monika-core` | `haiku-abi`, `hyclone-proto`, `hyclone-convert`, `hyclone-sys` |
| `monika` (staticlib) | `monika-core` |
| `hyclone-server-ffi` (staticlib) | whatever the C++ server still calls: `hpkg`, `hpkgvfs`, later `hyclone-auth` |
| `hyclone-loader-ffi` (staticlib) | whatever the C++ loader still calls |
| `hyclone-rootfs` | — |

Rules the graph enforces:

- The `no_std` crates (`haiku-abi`, `hyclone-proto`, `hyclone-convert`,
  `hyclone-sys`, `monika-core`) never depend on a `std` crate. CI builds them
  for a `no_std` check (§8).
- Nothing in the guest path depends on server or loader crates.
- The server never depends on loader crates, and the loader never on server
  crates. They share only `hyclone-proto` and `haiku-abi`, which is the
  protocol.
- `hpkg` and `hpkgvfs` know nothing about HyClone: they read packages and
  could be published on their own.

## 4. The crates

### 4.1 Foundation (`no_std` rlibs)

| Crate | Replaces | Contents |
|---|---|---|
| `haiku-abi` | `shared_headers/haiku_*.h`, `BeDefs.h`, the `arch/` headers | `#[repr(C)]` structs (`haiku_stat`, `haiku_team_info`, `haiku_thread_info`, `haiku_port_info`, …), constants, error codes as a `Status` newtype. Generated once from the C headers with bindgen by `xtask bindgen`, then **checked in**: no clang at build time. Each struct gets compile-time size and offset assertions, and a C++ test compiled against the same headers prints `sizeof`/`offsetof` for `xtask abi-check` to compare |
| `hyclone-proto` | `servercalls.h`, `servercall_defs.h`, `extended_commpage.h`, `requests.h` | The servercall table as one `macro_rules!` list (name, id, argument types), the 7-word request and 1-word reply encoding, the `hostcalls`/`servercalls` commpage layouts, and the request (`SIGREQUEST`) protocol |
| `hyclone-convert` | `monika/linux/*_conversion.*`, `errno_conversion.*`, `*_values.h` | Pure tables between guest and Linux values: errno, open flags, signals, socket options, ioctls. Shared by monika and the server, so the two can never disagree |
| `hyclone-sys` | `linux_syscall.S`, `LINUX_SYSCALL*` | `syscall0`…`syscall6` in inline `asm!`, typed wrappers for the calls monika uses, and the signal-restorer trampoline. No libc |

**Source of truth for the protocol during the port.** While any C++ program
still speaks the protocol, `servercall_defs.h` stays the source of truth.
`hyclone-proto`'s build script parses its `HYCLONE_SERVERCALLn(name, types…)`
lines and generates the Rust table. A test fails if the generated table and
the header disagree in count, order or arity. When the last C++ consumer is
gone, the direction flips: the Rust list becomes the source and the header is
deleted.

### 4.2 Packages (`std` rlibs)

| Crate | Replaces | Notes |
|---|---|---|
| `hpkg` | `libhpkg` (2954 lines without the vendored `magic_enum.hpp`) | Reads the package header, heap (zlib and zstd chunks), TOC and package attributes. Uses the `flate2` and `zstd` crates instead of system zlib and zstd. All length and offset arithmetic is checked: packages are untrusted input |
| `hpkgvfs` | `hpkgvfs_analyze/src/lib` (part of its 1864 lines) | Builds the merged package tree that packagefs serves |

**Parity test:** run the C++ and Rust readers over every package in a pinned
prefix (the 30 base packages plus the two built system packages) and compare
the full listing: paths, types, sizes, permissions, attributes. Then fuzz
`hpkg` with `cargo fuzz` (the libFuzzer harness PLAN.md F6 asks for).

### 4.3 Server (`std` rlibs and one bin)

| Crate | Replaces | Contents |
|---|---|---|
| `hyclone-auth` | `server_peer.*`, `sys/linux/server_peer.cpp`, the `server_*_process_memory`, `server_kill_process` and fd-acquiring functions | Peer credentials (`SO_PEERCRED`, `SO_PEERPIDFD`), the pidfd registry, and `RemoteMem` (§5.3) |
| `hyclone-kernel` | `process.*`, `thread.*`, `port.*`, `hsemaphore.*`, `area.*`, `image.*`, `kmessage.*`, `server_messaging.*`, the notification services | The emulated kernel objects and their registries |
| `hyclone-vfs` | `server_vfs.*`, `server_filesystem.*`, `fs/*`, `server_nodemonitor.*`, `sys/linux/server_inotify.cpp`, `server_usermap.*` | VFS, the six file systems (bindfs, devfs, hostfs, packagefs, rootfs, systemfs), node monitoring, user map |
| `hyclone-server-core` | `system.*`, `server_dispatch.cpp`, `server_workers.*`, `sys/linux/server_main.cpp`, `server_runtime.cpp`, `server_memory.*` | `System`, the dispatcher (generated from `hyclone-proto`), the accept/poll loop, socket activation, the runtime directory, shared memory |
| `hyclone-server` | `main.cpp` | Argument parsing, logging setup, `main` |

Concurrency stays as today: one poll thread accepts and reads requests, a
worker pool runs blocking calls. In Rust: `rustix` for the syscalls (pidfds,
`SO_PEERCRED`, `process_vm_readv`/`writev` through `libc`), `std::thread`,
`parking_lot` or `std::sync` locks. Lock order is written down in
`hyclone-kernel`'s docs and checked in debug builds.

### 4.4 Loader (`std` rlib and one bin)

`hyclone-loader-core` replaces `haiku_loader/*` and `sys/linux/*`: ELF loading
of `runtime_loader`, the reserved address ranges, commpage setup (filling the
`hostcalls` and `servercalls` tables with `extern "C"` functions),
vchroot, fork and exec handling, the per-thread server connection
(`PR_SET_PTRACER` included) and the request handler. `haiku-loader` is `main`.

### 4.5 Guest syscall layer (`no_std`)

- `monika-core` (rlib) holds the implementations, one module per current file:
  `io`, `fcntl`, `mman`, `signal`, `socket`, `threading`, `time`, `userid`, …
  Every function is `extern "C"` with the `_moni_` name and the exact C
  signature.
- `monika` (staticlib) is the leaf. It adds the dispatcher, the panic
  handler (call `hostcalls->at_exit(1)` after `debug_output`), and nothing
  else.
- **The dispatcher becomes typed.** Today `gensyscalls` reads the guest
  kernel's `syscalls.o` at build time and generates a fatal stub for every
  syscall monika lacks, without checking argument counts. The Rust version:
  1. `tools/airos-objects/export-objects.sh` also writes `syscalls.txt` (name,
     argument count and sizes) into the object export, covered by its
     `MANIFEST`.
  2. `monika`'s build script reads it and generates the dispatch table.
  3. A syscall monika implements with a different arity **fails the build**.
     A missing one becomes an `ENOSYS` stub that logs once (PLAN.md §2.1),
     except for a short deny-list that stays fatal.

### 4.6 Transitional FFI facades

While C++ and Rust coexist, `hyclone-server-ffi` and `hyclone-loader-ffi` are
the only places with `#[unsafe(no_mangle)] extern "C"` functions for C++ to
call (boundaries B5 and B6, §5.5; data rules in §5.6, header checks in §5.7). Each has a hand-written header under `include/` (no cbindgen, matching
smithay-koan's `include/` headers). Each shrinks as its program moves to Rust,
and is deleted with the last C++ file.

## 5. Interfaces and safety rules

### 5.1 `unsafe` policy

- Workspace lints: `unsafe_op_in_unsafe_fn = "deny"`,
  `clippy::undocumented_unsafe_blocks = "deny"`: every `unsafe` block carries
  a `// SAFETY:` comment.
- `#![forbid(unsafe_code)]` in `hpkg`, `hpkgvfs`, `hyclone-convert`,
  `hyclone-proto`, `hyclone-kernel`, `hyclone-vfs` and `hyclone-rootfs`.
- `unsafe` is allowed only in `haiku-abi` (layout assertions), `hyclone-sys`,
  `hyclone-auth`, `hyclone-loader-core`, `monika-core`, `monika`, the
  `-ffi` crates, and the `sys` module of `hyclone-server-core` (the
  `*at()` file calls, `umask`, adopting a socket-activation descriptor, and
  the `Plain` marker for `ThreadInfo`).

### 5.2 Errors

`thiserror` for library errors, as in yserver and smithay-koan. At the
protocol edge every error turns into a guest `Status` (`haiku-abi`); the
mapping lives in one function per crate, tested.

### 5.3 Remote memory goes through the process handle

The phase 1 fix (F2) holds only if every read or write of a client's memory
goes through an authenticated, live process. The C++ code does that with a
registry check in each function. In Rust it is a type:

```rust
/// An address inside a client process. It cannot be dereferenced here.
#[derive(Clone, Copy)]
pub struct RemotePtr<T> { addr: usize, _t: PhantomData<T> }

/// Obtained only from an authenticated connection (SO_PEERCRED + pidfd).
pub struct ProcessHandle { pidfd: OwnedFd, pid: Pid /* … */ }

impl ProcessHandle {
    pub fn read<T: FromBytes>(&self, p: RemotePtr<T>) -> Result<T, RemoteError>;
    pub fn write<T: IntoBytes>(&self, p: RemotePtr<T>, v: &T) -> Result<(), RemoteError>;
}
```

- Servercall arguments that are guest pointers decode to `RemotePtr<T>`, never
  to a raw pointer or a `usize` the server could misuse.
- `ProcessHandle` has no public constructor. `hyclone-auth` creates it from a
  peer it authenticated, or from a verified child (`fork`).
- `FromBytes`/`IntoBytes` come from `zerocopy`, so only plain-data types
  cross the boundary.

### 5.4 Compatibility tests between Rust and C++

During the port each program has two implementations. CI runs the same test
suites against both combinations that matter:

| Server | Loader and monika | Suites |
|---|---|---|
| C++ | C++ | today's baseline |
| Rust | C++ | security (23 checks), guest `bash` smoke test, guest syscall suite |
| Rust | Rust | all of the above |

A port step is done when its row passes with no change to the tests.

### 5.5 FFI boundaries

Every place where Rust meets code compiled from another language, in one
table. "Direction" is who calls whom.

| # | Boundary | Direction | Defined by | Lives in | Stays after R5? |
|---|---|---|---|---|---|
| B1 | System libroot objects → monika: the `_kern_*` syscall entry points | C → Rust | The system tree's `syscalls.h` (the export's `syscalls.txt`, §4.5) | `monika` (generated dispatcher, exports `_kern_*`) → `monika-core` (`_moni_*`) | Yes |
| B2 | monika → loader: the `hostcalls` and `servercalls` tables in the extended commpage | Rust (or C++) → function pointers filled by the loader | `extended_commpage.h` (72 hostcalls), `servercall_defs.h` (119 servercalls); `hyclone-proto` once flipped | `hyclone-proto` (the table types), `hyclone-loader-core` (fills them), `monika-core` (calls them) | Yes, both sides Rust |
| B3 | Loader → `runtime_loader`: `dlopen` of HyClone's `runtime_loader`, then a call to its `runtime_loader` symbol (`loader_runtime.cpp:30-38`, **Verified**) | Rust → C | The system tree's `runtime_loader` entry signature | `hyclone-loader-core` | Yes |
| B4 | Host system libraries: glibc through the `libc` and `rustix` crates; `flate2` and `zstd` bring their own C code | Rust → C | Those crates | `hyclone-auth`, `hyclone-server-core`, `hyclone-loader-core`, `hpkg` | Yes |
| B5 | C++ server → Rust (`hpkg`, later `hyclone-auth`) | C++ → Rust | Hand-written `include/hyclone_server_ffi.h` | `hyclone-server-ffi` | No (removed in R5) |
| B6 | C++ loader → Rust | C++ → Rust | Hand-written `include/hyclone_loader_ffi.h` | `hyclone-loader-ffi` | No (removed in R5) |
| B7 | C++ monika ↔ Rust conversion tables, if R4 is split | C++ → Rust | — | Not planned: monika moves whole (R4) | — |

There is no FFI between the server and the loader or monika: they talk over
the socket, through `hyclone-proto`'s wire format.

Rules per boundary:

- **B1** functions keep the exact system signatures: same argument count,
  widths and return type (`status_t` is `int32`, sizes `int64`). The
  generated dispatcher is the only code that touches the raw argument block;
  `_moni_*` functions get typed arguments.
- **B2** tables are `#[repr(C)]` structs of `Option<unsafe extern "C" fn(...)>`
  in `hyclone-proto`. The loader fills them once, then the commpage is
  remapped read-only (as `mprotect(commpage, …, PROT_READ)` does today). An
  unset entry is a bug the loader's own test catches, not a runtime check.
- **B3** is one `unsafe` function in `hyclone-loader-core::runtime`, the only
  place that calls into system code directly.
- **B4** goes through `rustix` wherever it covers the call, and through
  `libc` only where it does not (`process_vm_readv`/`writev`). No crate other
  than those listed in §5.1 calls `libc` directly.
- **B5 and B6** exist only during the port; each function in them is a thin
  wrapper around a safe Rust function in an `rlib`, with no logic of its own.

### 5.6 Rules for data crossing a boundary

**Calling convention and types.** Every boundary function is
`extern "C"` (the System V x86_64 ABI, aarch64 AAPCS later). Arguments use
fixed-width types from `core::ffi` and `haiku-abi` (`i32`, `i64`, `usize`,
`c_int`), never `bool` from C++ without a check (B2's `bool` returns become
`u8` compared with 0), never Rust enums: a value from C is checked into an
enum on the Rust side.

**Ownership.** The rule is "who allocates, frees":

| Case | Rule |
|---|---|
| Buffer passed by C for Rust to read or fill | Borrowed for the call only; Rust turns `(ptr, len)` into a slice after checking `ptr` is not null when `len > 0`, and never keeps it |
| Object created by Rust and handed to C (for example the `idmap_*` handles in B2, or an `hpkg` package in B5) | An opaque pointer from `Box::into_raw`; C gets a matching `*_destroy` function that calls `Box::from_raw`. C never frees it with `free()` |
| Object created by C and handed to Rust | Rust wraps it in a type whose `Drop` calls the C destroy function, or borrows it for the call only |
| Strings from C | `*const c_char` read with `CStr::from_ptr` after a null check, then length-limited (`PATH_MAX`, `B_OS_NAME_LENGTH`) |
| Strings to C | A caller-provided buffer and size, filled and NUL-terminated by Rust, as the guest ABI does today; Rust never returns a pointer to a temporary `CString` |
| Flattened argument blocks (`exec`, `spawn` in B2) | Parsed by one function in `hyclone-proto` with every offset and count checked against the block size |

**Errors.** A boundary function returns a status, never panics and never
sets errno for the other side:

- Guest-facing functions (B1, B2) return guest `status_t` values from
  `haiku-abi`. Linux `errno` values are converted with `hyclone-convert`,
  in one place per crate.
- Rust functions behind B5/B6 return `i32` status codes from one shared enum
  in the facade header; the C++ caller maps them as it maps its own errors
  today.
- glibc's `errno` (B4) is read by `rustix`/`libc` and turned into `io::Error`
  immediately; it never leaks to guest code, whose errno belongs to the guest
  libroot.

**Panics.** `panic = "abort"` everywhere (§6.3), so no unwind ever crosses a
boundary. Code behind B1 and B2 must not panic on bad input from the guest:
lints `clippy::unwrap_used`, `clippy::expect_used`, `clippy::indexing_slicing`
and `clippy::arithmetic_side_effects` are `deny` in `monika-core`,
`hyclone-proto` and `hyclone-loader-core`.

**Threads and signals.** B1 and B2 functions run on guest threads, and a
guest can call a syscall from inside its own signal handler. Today the
loader's hostcall locks are `std::mutex` and condition variables
(`loader_mutex.cpp`, **Verified**), which are not async-signal-safe either.
The Rust port keeps the same semantics with `std::sync` and adds nothing
less safe. It does record the gap: which hostcalls a guest signal handler
can reach, and whether any of them takes a lock, needs a test before R3
(**Unverified**).

### 5.7 Bindings: what is generated, by what, and how drift is caught

| Binding | Source of truth | Generator | When it runs | Checked in? | Drift check |
|---|---|---|---|---|---|
| `haiku-abi` types and constants | `shared_headers/*.h` | `bindgen` in `xtask bindgen` (pinned version, an allowlist of types and constants, with bindgen's own layout tests kept) | By hand, after a header change or a pin bump | Yes, as `src/generated.rs`; the build needs no clang | `xtask bindgen --check` regenerates into a temporary file and fails if it differs (CI); `xtask abi-check` compares sizes and offsets with a C++ program compiled against the same headers |
| `hyclone-proto` servercall table | `servercall_defs.h` until R5, then the Rust list | `hyclone-proto`'s `build.rs` (a small parser for the `HYCLONE_SERVERCALLn` lines, no bindgen) | Every build | No (generated into `OUT_DIR`) | A unit test compares the count, order and arity with the header; after R5 an `xtask proto-header` generates a C header for any remaining C reader |
| `hyclone-proto` commpage layout (`hostcalls`, offsets) | `extended_commpage.h` until R5 | `bindgen` in `xtask bindgen` (part of the `haiku-abi` run) | By hand | Yes | `xtask abi-check`: offsets of each table entry and `EXTENDED_COMMPAGE_*` values |
| monika dispatcher | The export's `syscalls.txt` (from the pinned system tree) | `monika`'s `build.rs` | Every guest build | No | The build fails on an arity mismatch (§4.5); the export's `MANIFEST` covers `syscalls.txt` |
| Facade headers (B5, B6) | The Rust facade functions | Hand-written (no cbindgen: two small, short-lived headers, as smithay-koan does) | When a facade function changes | Yes, `include/*.h` | A C++ test in `tests/ffi/` includes each header and calls every function with the declared types, compiled with `-Werror`; `xtask ffi-check` compares the header's prototypes with the `extern "C"` items in the facade crate |
| libc and syscalls | glibc, Linux | `libc` and `rustix` crates | — | Vendored | Their own tests |

Pins: `bindgen` is a dependency of `xtask` only, pinned in `Cargo.lock` and
vendored. The clang it needs is the build image's
(`localhost/airos-haiku-master_build`); the version used is recorded in a
comment at the top of each generated file.

## 6. Constraints specific to HyClone

### 6.1 Rust `std` in a process shared with guest code (loader)

The loader process runs guest code on its own threads. Three behaviours of a
Rust `std` binary matter here (**Unverified** in this context; each needs a
test before the loader port starts):

1. **`SIGPIPE`.** At startup, a Rust binary sets `SIGPIPE` to ignored. An
   ignored signal stays ignored across `execve`, so every guest program the
   loader execs would inherit it, and pipelines such as `yes | head` would
   change behaviour. The loader must restore `SIG_DFL` before running guest
   code: `#[unix_sigpipe = "sig_dfl"]` once stable, or an explicit
   `signal(SIGPIPE, SIG_DFL)` at the top of `main`.
2. **Stack-overflow handlers.** `std` installs `SIGSEGV` and `SIGBUS`
   handlers and alternate stacks on its own threads. Guest programs install
   their own handlers through monika. The loader must check that guest
   handlers replace `std`'s cleanly, and that guest threads (created by
   `pthread_create` in the loader) work as before.
3. **Signal handlers in Rust.** The `SIGREQUEST` handler
   (`loader_requests.cpp`) runs on guest threads at any point. Only
   async-signal-safe operations are allowed in it: no allocation, no locks,
   no `std::io`.

### 6.2 `no_std` guest code (monika)

- `panic = "abort"`, and the panic handler never unwinds into guest code.
- No allocator (`alloc` is not linked). Buffers come from the caller or the
  stack, as in the C++ code, which uses `alloca`.
- No `#[thread_local]`: guest TLS belongs to the loader's glibc
  (`loader_tls.cpp`).
- Memory functions (`memcpy`, `memset`, …) are emitted by `core` as calls.
  Inside the guest `libroot.so` they resolve to libroot's own implementations,
  as for the C++ monika today (**Unverified**; check the link map).
- Exported symbols: only `_moni_*` and the dispatcher entry. `#[unsafe(no_mangle)]`
  functions are exported from a Rust `staticlib` by default, so the libroot
  link keeps using its version script (`libroot/libroot_versions`) to hide
  everything else. Check with `nm -D` on the linked `libroot.so`.
- The Rust code is compiled position-independent (the default for
  `x86_64-unknown-linux-gnu` static libraries, **Unverified** for our
  profile), so it can go into a shared object.
- Stack protector: Rust emits none unless asked, which matches monika's
  `-fno-stack-protector`.

### 6.3 Panic strategy is workspace-wide

`panic` is set per profile, for every crate in the build. Because the
`no_std` crates are shared with monika, the whole workspace uses
`panic = "abort"`. For the server this means a bug ends the process; systemd
restarts it, and clients reconnect. That is safer than unwinding through
locks shared with worker threads.

### 6.4 Security: guest root checks give parity, not a boundary

The server checks a guest's effective user where the kernel does. `mount`,
`unmount`, the guest's `chroot` and `setgroups` need the guest's root
(`fs/vfs.cpp:_user_mount`, `_user_unmount`, `_user_change_root`,
`usergroup.cpp:_user_setgroups`). Id changes follow
`usergroup.cpp:common_setresuid` and `common_setresgid`. These checks give
programs the behaviour they expect. Alone they protect nothing.

Through servercalls, a team that dropped its ids cannot take them back:

- `setreuid` and `setregid` allow only its real, effective and saved ids
  (`ids.rs`);
- a child it starts with `load_image` gets its ids, even if the team
  ends before the child connects: the loader names the child to the
  server right after spawning it (`name_spawned_child`, `lineage.rs`);
- connecting again after its last connection ended does not start it
  over (`lineage.rs`);
- the loader's root and working directory, set without `respectChroot`,
  are accepted only while a team started by the host starts
  (`fs_calls.rs`, `change_root`).

These rules cover servercalls only. Guest code can go around them in
several known ways:

- **Exec of host binaries.** The loader's `test_executable` hook lets a
  guest exec a host program. A guest can also exec the host loader with
  its own `--root`, and the child starts as a process started by the host.
- **Raw double forks.** Guest code can fork twice with raw system calls
  and let the middle process end. The grandchild is reparented, nobody
  names it to the server, and it starts as a process started by the host,
  with the guest's root. The same holds for any process guest code starts
  without the loader's `load_image` and whose parent ended before it
  connected.
- **Raw Linux system calls from guest code.** Guest code can make them
  directly, past monika and the server. It can open host files, start
  processes, and change the host ids within what the host user may do.

So the boundary between guests and the host is the host user. Every guest
team runs as the same host user and can do what that user can.
`/SystemRoot` shows the host's whole tree to guests. A guest can reach host
files without any servercall. This stays so until the shared-folder design
replaces `/SystemRoot` and confines guests.

## 7. Build integration

### 7.1 Toolchain

- `rust-toolchain.toml` pins an **exact** version, `1.99.1`: the version in
  Koan's build image (**Verified**: `cargo 1.99.1`, `rustc 1.99.1` in
  `localhost/airos-haiku-master_build` and on the host). Koan's own
  workspaces pin `channel = "stable"`, which fits a project that always
  builds with the latest image, but `.rlib` files are tied to the exact
  compiler, and the fork's builds are meant to be reproducible (PLAN.md F5).
- Edition 2024, `resolver = "3"`, as yserver and smithay-koan.
- `rustfmt.toml` as Koan's (`unstable_features = true`,
  `imports_granularity = "Crate"`); formatting with `cargo +nightly fmt`.

### 7.2 Offline, vendored builds

The fork's build must not reach the network (F5). Unlike smithay-koan (whose
crates are not vendored yet), the workspace vendors everything:

- `cargo vendor vendor/` with the output committed, and
  `.cargo/config.toml` replacing crates.io with the `vendor` directory.
- Every Cargo call in CMake and CI uses `--locked --offline`.
- A CI job builds with `--network=none` to prove it.
- Dependency policy: few, mainstream crates (`rustix`, `libc`, `zerocopy`,
  `thiserror`, `log`, `flate2`, `zstd`, `sha2`, and `bindgen` only inside
  `xtask`). Each new dependency needs a line in `docs/rust/DEPENDENCIES.md`
  saying why.

### 7.3 CMake drives Cargo

As smithay-koan does in Koan (**Verified**: `src/add-ons/smithay-koan/
CMakeLists.txt`): one `add_custom_target` runs Cargo with `CARGO_HOME` and
`CARGO_TARGET_DIR` inside the CMake build tree, and an `IMPORTED` target
wraps each leaf artifact.

```cmake
option(HYCLONE_RUST_HPKG    "Use the Rust hpkg reader"      OFF)
option(HYCLONE_RUST_SERVER  "Build the server from Rust"    OFF)
option(HYCLONE_RUST_LOADER  "Build the loader from Rust"    OFF)
option(HYCLONE_RUST_MONIKA  "Build monika from Rust"        OFF)
```

- Each option switches one program between its C++ and Rust implementation.
  Defaults stay `OFF` until that program's row in §5.4 passes, then flip to
  `ON`, and the C++ code is removed one release later.
- `HYCLONE_BUILD_GUEST=OFF` still builds without guest objects. `monika`'s
  build script needs `syscalls.txt` from the object export, so it is built
  only when the guest is.
- Cargo's profile follows `CMAKE_BUILD_TYPE` (Debug → `dev`, otherwise
  `release`), as in smithay-koan.

## 8. Quality gates

What CI runs, in addition to today's tests:

- `cargo +nightly fmt -- --check`
- `cargo clippy --workspace --all-targets --locked --offline -- -D warnings`
- `cargo test --workspace --locked --offline`
- `cargo build -p haiku-abi -p hyclone-proto -p hyclone-convert -p hyclone-sys
  -p monika-core --target x86_64-unknown-none` to prove the `no_std` crates
  stay `no_std` (**Unverified**: whether `hyclone-sys`'s Linux syscalls
  compile cleanly for that target needs a `cfg`).
- `xtask abi-check`: every `haiku-abi` struct's size and field offsets equal
  the C headers'.
- `xtask proto-check`: the generated servercall table equals
  `servercall_defs.h`.
- `xtask bindgen --check`: regenerating the checked-in bindings changes
  nothing (§5.7).
- `xtask ffi-check` and the C++ tests in `tests/ffi/`: the facade headers
  match the Rust functions (§5.7).
- `cargo fuzz` on `hpkg` and on the servercall decoder, time-boxed.

## 9. Port order

| Phase | Work | Depends on | Estimate (Unverified) | Done when |
|---|---|---|---|---|
| R0 | Workspace, toolchain pin, vendoring, CMake glue, CI gates; `haiku-abi`, `hyclone-proto`, `hyclone-convert` with their checks | — | 1–2 weeks | All gates green; no behaviour change |
| R1 | `hpkg` and `hpkgvfs`; the C++ server calls them through `hyclone-server-ffi` (`HYCLONE_RUST_HPKG`) | R0 | 2–3 weeks | Parity test on all prefix packages; fuzzing runs; guest `bash` passes |
| R2 | The server in Rust: `hyclone-auth`, `hyclone-kernel`, `hyclone-vfs`, `hyclone-server-core`, `hyclone-server` (`HYCLONE_RUST_SERVER`) | R1 | 8–12 weeks | §5.4 row "Rust / C++" passes, including all 23 security checks |
| R3 | The loader in Rust (`HYCLONE_RUST_LOADER`), after the §6.1 tests | R2 | 4–6 weeks | §5.4 row "Rust / Rust" passes for the loader; `SIGPIPE` and signal tests pass |
| R4 | monika in Rust, with the typed dispatcher (`HYCLONE_RUST_MONIKA`) | R0, `syscalls.txt` in the export | 6–10 weeks | Guest syscall suite passes; build fails on arity drift |
| R5 | Remove the C++ code, the FFI facades and `servercall_defs.h`; flip the protocol's source of truth to Rust | R2–R4 | 1 week | No C++ left outside the guest objects |

**Why the server goes as one piece (R2) rather than file by file:**
`System` holds one lock over every registry and calls across all of them.
Moving it piecewise would put that lock on both sides of an FFI boundary.
The protocol is the clean seam instead: a Rust server can replace the C++
server whole, because `hyclone-proto` keeps the wire format identical, and
the C++ loader and monika keep working against it.

**Why monika is last:** it is the riskiest (freestanding, inside guest
processes), it benefits most from the typed dispatcher, and the PLAN.md §2.1
syscall catch-up can continue in C++ meanwhile and be ported with it.

## 10. Risks

| Risk | Impact | Mitigation |
|---|---|---|
| The server rewrite (R2) drifts in behaviour from the C++ server in ways the tests do not cover | Guest apps break | Port the guest syscall suite (PLAN.md §2.1) before R2; record servercall traces from the C++ server and replay them against the Rust one |
| `std` behaviour in the shared loader process (§6.1) | Subtle guest bugs (pipes, signals) | Tests first; if needed, the loader core can run with `std` but without `std`'s runtime setup (`#![no_main]` with a C `main`) |
| Rust in monika pulls in symbols that clash with the guest libroot | Link errors or wrong symbol resolution | Version script; `nm` checks in CI; R4 starts with a spike linking one function |
| Vendored dependencies grow the repository | Larger clones | Few crates; review each (§7.2) |
| Upstream HyClone becomes active again | Merging upstream C++ changes gets harder after R2 | Upstream is inactive (last maintainer change 2025-05-12); accepted |
| arm64 | The `no_std` syscall layer and `asm!` are per-architecture | Keep architecture code in `hyclone-sys::arch::{x86_64, aarch64}` from R0 |

## 11. Open decisions

1. **Port the server whole (R2) or file by file?** Recommended: whole, behind
   `HYCLONE_RUST_SERVER` (§9).
2. **Port monika at all?** It is freestanding C++ with few dependencies.
   Recommended: yes, for the typed dispatcher, but after the server and the
   loader, and only if R2 and R3 went well.
3. **Toolchain pin:** exact `1.99.1` (recommended, reproducible) or `stable`
   as Koan's workspaces.
4. **Vendoring:** commit `vendor/` (recommended, offline builds) or fetch with
   `--locked` as smithay-koan does today.
5. **Port `tools/hyclone-rootfs` to Rust?** Optional. A Rust binary removes
   the Python dependency from the installed package; the Python tool and its
   17 tests already work.
6. **Where the workspace lives:** at the fork's root (recommended: one
   `Cargo.toml` next to `CMakeLists.txt`) or under `rust/`.

## 12. Phase R0 as implemented

R0 is done (2026-12-06). Where the implementation settled a question or
corrected this document:

- **Decisions taken** (§11): exact toolchain pin `1.99.1`; `vendor/`
  committed; the workspace at the fork's root. Decisions 1, 2 and 5 are still
  open.
- **`xtask` is its own workspace** with its own `Cargo.lock`, run through
  `xtask/run.sh`. The repository's `.cargo/config.toml` restricts every build
  to `vendor/`, and Cargo reads configuration from the current directory, so
  the script starts Cargo outside the repository. bindgen's dependency tree
  therefore never enters the vendored, offline build. `vendor/` holds only
  `libc` (a test dependency).
- **Error constants come from the C++ compiler, not bindgen.** The
  `B_*`/`HAIKU_POSIX_*` values in `haiku_errors.h` go through `INT_MIN` and
  function-like macros (`B_TO_POSIX_ERROR`), which bindgen's macro parser
  cannot evaluate, and its clang fallback did not work with these C++
  headers. `xtask bindgen` compiles a small C++ program that prints each value
  into `crates/haiku-abi/src/errors.rs`, with a `static_assert` that each is
  an `int`. bindgen keeps the types, the commpage layout and the simple
  constants (`src/generated.rs`); it skips `haiku_errors.h`.
- **Host-dependent aliases are not bound.** `HAIKU_O_RWMASK`,
  `HAIKU_O_NDELAY` and `HAIKU_O_NOCACHE` expand to the *host's* `O_ACCMODE`,
  `O_NONBLOCK` and `O_DIRECT` in any C++ file that includes `<fcntl.h>`
  first.
- **`hyclone-convert` needs no C library.** It carries its own Linux values
  (`src/linux.rs`); a test compares each one with `libc` on the build machine.
  It ports what the C++ code implements: errno (`LinuxToB`), open flags in
  both directions, and `lseek` whence. `FcntlBToLinux` is declared but never
  defined in the C++ code, so there was nothing to port.
- **Parity with the C++ code, quirks included.** `tests/parity.rs` checks 455
  cases against the output of the C++ functions. Two quirks are kept on
  purpose and documented in the code: guest bit `0x4000` maps to `O_DIRECT`,
  and Linux `O_DIRECT` also sets it (the `HAIKU_O_NOCACHE` alias above); and
  a flag is set when *any* of its Linux bits is, so `O_DSYNC` alone also sets
  the guest's `O_SYNC` and `O_RSYNC`. Fixing either is a change to both
  implementations.
- **`hyclone-proto`** parses `servercall_defs.h` in its build script, fails
  the build on a line it does not understand or an argument count that does
  not match, and is checked against a fixture printed by the C++ compiler
  (119 calls, names, ids and argument types).
- **`xtask abi-check`** (§5.7, §8) is not a separate command yet. bindgen's
  layout assertions are compile-time checks of the same sizes and offsets
  clang computes for the C++ code, which covers it for now.
- **Build and CI:** `-DHYCLONE_BUILD_RUST=ON` (default `OFF` until a program
  uses Rust) builds the workspace from CMake and adds a `rust` test to ctest.
  The `rust` CI job runs formatting, clippy with `-D warnings`, the tests, a
  build of the three `no_std` crates for `x86_64-unknown-none`, and both
  `xtask` checks. That job has not run on GitHub yet.

## 13. Phase R1, first step: the package reader

Done (2026-12-07): `hpkg`, the `hyclone-server-ffi` facade and
`HYCLONE_RUST_HPKG`. `hpkgvfs` moved to R2 (see the end of this section).

- **What it reads:** the header, the chunked heap (raw, zlib or zstd chunks,
  decompressed on demand and kept), both string tables, the package
  attributes and the TOC, as `Attribute` trees, and the TOC as a tree of
  `Entry`s (name, kind, permissions, owner, modification time, data, link
  target, extended attributes).
- **Parity:** `tests/hpkg/parity.sh` compares a canonical dump of every
  attribute (ids, types, values, and the length and FNV-1a hash of every raw
  value, read through the heap) from the C++ reader
  (`xtask/cpp/hpkg_dump.cpp`) and the Rust one (`examples/hpkg-dump.rs`). On
  2026-12-07 the two were identical on 33 packages: the C++ reader's test
  package, the 30 packages of the verified base prefix, and the two system
  packages built from `12ad0480dc` (4 zlib, 29 zstd; `haiku.hpkg` alone is
  101 731 dump lines). The `guest` CI job repeats this on its prefix; the
  test package's C++ dump is a checked-in fixture for every CI run.
- **Hardening:** every offset, length, count, string index and LEB128 value
  from a file is checked; nesting is limited to 256 levels; the heap is
  limited to `i32::MAX` bytes and chunks to 16 MiB; a chunk must decompress
  to exactly its declared size. Tests cover every truncation of a real
  package, about 26 000 byte flips, and hand-built hostile packages.
- **Entry names** are checked (`validate_entry_name`): empty names, `.`,
  `..`, and names containing `/` or NUL are refused. This closes, for the
  Rust side, the possible path traversal the design review found in the C++
  `Entry::WriteToDisk`, which joins TOC names to host paths unchecked.
  Symbolic link targets are kept as they are: a link may point anywhere, and
  following it is the VFS's business.
- **Differences from the C++ reader, all on invalid or unusual input:** the
  C++ reader cannot read packages with an uncompressed heap (it throws on
  every chunk), and it indexes the string table without a bounds check, so a
  crafted string index reads out of bounds. The Rust reader reads the first
  and refuses the second.
- **Decompression** uses `miniz_oxide` and `ruzstd`, pure-Rust crates, instead
  of `flate2` and `zstd` (§7.2, `DEPENDENCIES.md`).
- **Fuzzing:** `fuzz/` holds a `cargo-fuzz` target, `hpkg_package`, in its
  own workspace like `xtask`. The first 10-minute run (about 720 000 inputs,
  seeded with the test package and three real packages) found one bug: an
  88-byte header claiming a ~2 GiB heap in 1-byte chunks made the reader
  allocate a 4 GB chunk-size table before checking the file. The heap's
  claimed size is now checked against the file's real size before anything
  is sized from it, and range reads grow their buffer instead of reserving
  the claimed length. Inputs the fuzzer finds are kept in
  `crates/hpkg/tests/fixtures/fuzz/` and replayed by every test run.
- **The server can read packages with Rust** (`-DHYCLONE_RUST_HPKG=ON`,
  default `OFF`). `hyclone-server-ffi` exposes the reader to C
  (`include/hyclone_server_ffi.h`); `libhpkg/src/HpkgFileExtractorRust.cpp`
  is then built instead of `HpkgFileExtractor.cpp` and rebuilds `libhpkg`'s
  attribute objects from a flat, depth-first list, with a `HeapReader` that
  calls back into Rust. `hpkgvfs` and `packagefs` are unchanged. Through this
  path the server also refuses TOC entry names that could escape their
  directory. Attribute iterators are not available in this mode; nothing in
  the server uses them.
- **Verified** (2026-12-07): the host side builds and links with the Rust
  reader, and the security, rootfs, objects and Rust suites pass. End to end,
  a C++-reader server and a Rust-reader server each extracted a fresh prefix
  of the 30 base packages and booted `bash`, with no fatal stubs and no
  refused package. The two extracted trees have the same 11 257 entries
  (paths, types, modes, link targets) and identical contents, except
  `boot/system/lib/libroot.so`: each server copies in its own build's
  libroot, and each copy matches its own build. The `guest` CI job repeats
  this check on every push.
- **`hpkgvfs` moves to R2.** It builds the merged package tree `packagefs`
  works on, and `packagefs.cpp` uses its `Entry` objects throughout (merging,
  writable files, removal, writing to disk with extended attributes). Exposing
  a Rust tree to that C++ code through FFI would be a large, short-lived
  interface; porting it together with the VFS in R2 avoids it. Replacing the
  reader underneath it, as above, already puts every byte read from a package
  file through Rust. While reading it: `hpkgvfs` converts package times with
  `time * 1000 + nanos / 1000000` and then treats the result as seconds
  (`GetTimeFromAttribute`); the R2 port should fix that.

## 14. Phase R2, first step: `hyclone-auth`

Started 2026-12-07 with the security core of the server, ported from the
fork's phase 1 fixes (`server_peer.cpp`, the process-memory functions of
`server_native.cpp`):

- `Peer::of` authenticates a Unix socket's peer from `SO_PEERCRED` and
  `SO_PEERPIDFD` (falling back to `pidfd_open` before Linux 6.5) and refuses
  another user; `Peer::owns_thread` checks a claimed TID, and
  `Peer::thread` takes a `ThreadHandle` on it (its thread pidfd), which
  the server's thread table keeps for the thread's life
  (architecture-thread-end-fix.md).
- `Registry` holds processes through pidfds: `attach` for an authenticated
  peer, `attach_child` only for a verified child of a held process (a `fork`
  servercall names its child), with the same "a live PID is the same
  process" rule and stale-entry replacement as the C++ code; `ids` reads real
  and effective ids from the kernel.
- `RemotePtr<T>` and `ProcessHandle` are §5.3 as designed: a guest address
  can only be read or written through a handle the registry hands out, which
  checks that its process is alive, and only for `Plain` types (integers and
  arrays of them for now; `haiku-abi` structs get `Plain` when the server
  needs them). `zerocopy`, which §5.3 named, is not used: a small sealed
  trait is enough and adds no dependency.
- Tests run against real processes: this process authenticated through a
  socket pair, a forked child (written and read through `RemotePtr`, and
  checked to see the write), a non-child, an unauthenticated parent, a child
  that has exited, and an unmapped address. Not testable without root or a
  second user: refusal of another user's peer (covered by the C++ security
  suite, variant C in a VM).

## 15. Phase R2, second step: the first kernel objects

`hyclone-kernel` (2026-12-07) holds the kernel objects the server emulates.
So far:

- `Port` (`port.cpp`): a bounded message queue with codes, sender
  information, capacity checks (1–4096), names cut to 31 bytes, timeouts,
  close and delete.
- `Semaphore` (`hsemaphore.cpp`): a counting semaphore with timed and
  untimed acquisition, release, and delete.
- `Workers` (`server_workers.h`): the C++ server runs every call on its own
  thread but at most one per CPU at a time, and a call that blocks on a
  kernel object hands its slot back while it waits. Blocking port and
  semaphore calls take the pool explicitly.
- `IdTable`: id allocation for the registries.
- `Timeout`: guest timeouts as the C++ server reads them (0: do not wait;
  `B_INFINITE_TIMEOUT`: forever; negative: wait for no time, which reports a
  timeout rather than "would block").
- `haiku-abi` now also binds `haiku_port_info`, `haiku_port_message_info`
  and `haiku_sem_info`.

13 tests cover the status codes guests see, waking blocked readers, writers
and acquirers, deletion while waiting, and a one-slot worker pool in which a
blocked reader must hand its slot back for the writer it waits for to run.
30 repeated runs of the kernel and auth tests had no failure.

**C++ behaviour kept for parity**, so the Rust server is a drop-in
replacement. Each is a candidate fix, to be made in both servers or after
the switch (all three fixed by C3 in the Rust server; see "C3: ports,
semaphores and waits as the system's kernel" at the end):

- A read on a *closed*, empty port waits for its timeout instead of failing
  at once: the C++ reader only checks for deletion.
- `get_sem_count` never reports waiting threads as a negative count: the C++
  count never goes below zero.
- Releasing a semaphore wakes every waiter; whichever can take its units
  first does (no FIFO hand-off).

**Deliberate difference:** ids. The C++ `IdMap` starts at 0 and hands out the
lowest freed id again at once, so a guest still holding a deleted port's id
can reach the next port that takes it. `IdTable` starts at 1 and counts up,
reusing an id only after wrapping around, which is closer to the system the
guests come from. Guests cannot rely on particular id values, so this is
not expected to be visible; it needs checking against the guest test suite
when the Rust server first runs.

## 16. Phase R2, third step: a first Rust server

On 2026-12-08 the unchanged phase 1 security suite
(`tests/security/run_security_tests.sh` with its C++ attacker,
`peer_auth_test`) passed all 23 checks against the Rust `hyclone_server`.
That covers the runtime directory's refusals, no capabilities, an
owner-only socket, refused fake PIDs and TIDs, an untouched victim, `fork`
naming a non-child, and surviving hostile clients. ctest runs it as
`security_rust` when the Rust workspace is built, and the `rust` CI job
runs it on every push.

- `hyclone-kernel` gained `Teams`: teams (guest processes, by Linux pid) and
  their threads (by Linux tid).
- `hyclone-server-core` holds the runtime directory (the C++ server's checks:
  owner, mode 0700, no symlinks, `shm/` emptied without following links, a
  stale socket replaced, anything else refused, socket activation), the
  accept loop (every peer authenticated by `hyclone-auth`; one thread per
  connection, each call under a `Workers` slot), and the dispatcher over
  `hyclone-proto`.
- Calls ported: `connect` (claims checked against the kernel, ids from the
  kernel, stale entries dropped), `disconnect` (also when a client just goes
  away), `request_ack` (the claim check; no request can be pending yet),
  `get_server_pid`, `fork` (only a real child of the caller), and
  `get_thread_info` (from `/proc/<tid>/stat`, written through `RemotePtr`).
  Every other call returns `ENOSYS`, as the C++ dispatcher does for unknown
  ids.
- `hyclone-server` is the binary. Only `--foreground` is supported, which
  is how the systemd unit and the tests run it. Detaching and starting
  `launch_daemon` are not ported. (Both ported in R2g, §24.)
- `haiku-abi` now binds `haiku_thread_info`; the server writes it as a
  `#[repr(C)]` mirror whose size and every field offset are asserted equal
  at compile time.

**Differences from the C++ server:**

- `get_thread_info` reports real CPU times. The C++ code computes
  `utime * (uint64_t)(clockTicks / 1e6)`, which truncates the ratio to 0, so
  it always reports 0. Kept for parity: the priority comes from Linux's
  `rt_priority`, so a normal thread reports 0, not 10.
- The user map is minimal: the server's own user and group are the guest's 0,
  other ids pass through. The C++ server builds a full map from
  `/etc/passwd` and `/etc/group` (`server_usermap.cpp`); not ported yet.
  (Ported in R2g, §24.1.)

**Not done:** a guest program cannot run on the Rust server yet. Ports,
semaphores, areas, images, the VFS, requests and the other ~110 calls still
return `ENOSYS`, and `launch_daemon` is not started. Next: the port and
semaphore servercalls over the `hyclone-kernel` objects, then areas,
images and the VFS (with `hpkgvfs`), until the guest `bash` test passes on
the Rust server.


## 17. Review against a C++-to-Rust porting checklist (2026-12-09)

The port was checked against the anti-pattern, FFI, concurrency and
performance lists of a third-party porting skill (`RealAdarsh/cpp-to-rust-skill`,
cloned at the repository root for reference and git-ignored).

Already in line, kept as is: no `Rc`/`RefCell`; no `&String`/`&Vec`/`&PathBuf`
parameters; typed errors (`thiserror`), never strings; no `unwrap`/`expect`
outside tests and build scripts; `#![forbid(unsafe_code)]` in the pure
crates and `clippy::undocumented_unsafe_blocks = "deny"` elsewhere;
`panic = "abort"`; toolchain pinned and dependencies vendored. Each
`Mutex` guards state that threads really share (kernel ports and semaphores
with their condition variables, the peer registry, the server's teams and
connections, the handle the C++ server holds); none stands in for an
ownership design.

Changed:

- `hpkg`: `toc_entries()` built a temporary attribute tree and then copied
  every name, string and inline datum out of it. Entries are now built by
  consuming the tree (bytes moved, not copied), after `validate_toc()`, a
  borrowing walk that makes every check and is the one place the rules
  live. `read_raw()` returns `Cow`: inline data is borrowed. Checked: the
  entries of all 31 test packages are identical before and after.
- `hyclone-server-ffi`: every entry point runs inside a `catch_unwind`
  guard, so no panic can unwind into C++ even in a build that unwinds (the
  release and dev profiles abort). The TOC is parsed once, not twice, and
  its bytes are moved into the section storage. Paths are bytes
  (`OsStr`), not required to be UTF-8. Checked: a fresh prefix extracted
  with the C++ reader and with the Rust reader is identical.
- `hyclone-server-core`: no lock is held while another is taken (the
  teams lock was held across a registry call in `connect`); an unused
  `Context` field was removed instead of being silenced; the reply address
  and thread id use checked conversions instead of `as`.

Not done (they need work beyond a review): benchmarks with Criterion in
release mode, Miri on the `unsafe` code, and `cargo-audit`/`cargo-deny` in
CI.

## 18. Phase R2a: ports and semaphores in the Rust server

On 2026-12-12 the Rust server (`hyclone-server-core/src/ipc.rs`) began
answering the 20 port and semaphore servercalls of `port.cpp` and
`hsemaphore.cpp`, over the `hyclone-kernel` objects (§15).

- **Registries:** one `Objects` mutex in `Server` holds the port table, a
  name index (`find_port`) and the semaphore table. Lock order: teams →
  objects → an object's own state. No registry lock is held across a wait:
  a call clones the object's `Arc` out and waits on the object alone, with
  its worker slot given back.
- **Ownership:** each object records its team. When a team goes (its last
  connection, a dead process found by the registry sweep, a PID reused),
  its objects are deleted and their waiters woken with a bad-id error, as
  the C++ disconnect does. An object registered while its team is being
  removed is found by a second look after registration.
- **Guest memory:** names and buffers through `ProcessHandle`; the info
  structures through `PortInfoAbi` / `MessageInfoAbi`, whose layout is
  checked at compile time against `haiku-abi`. Arguments are cut as C++
  receives them (`int`: the low 32 bits).
- **Names are bytes** in `hyclone-kernel` now (they were `String`, cut at
  a character boundary): a guest name need not be UTF-8, and the C++
  `strncpy` cuts at byte 31 and at the first NUL.
- **Absolute timeouts** (`B_ABSOLUTE_TIMEOUT` on `acquire_sem_etc`) are
  read on `CLOCK_MONOTONIC`, the clock of the guest's `system_time()`.

Tests: 11 socket-level tests (`tests/ipc.rs`, this test process as the
authenticated guest) for every call and its errors, blocking and wake-ups
across connections, a one-worker-slot server that must not wedge, the team
walk, and a team's objects going with it; 4
unit tests; 1 kernel test for absolute timeouts. The security suite passes
against the Rust server.

**Differences from the C++ server**, all deliberate, each closer to the
system the guests come from:

- Guest lengths are bounded before allocating. A name is read only as far
  as an object keeps it (31 bytes): a longer `find_port` name matches
  nothing without being read, and a bad address past byte 31 goes unseen.
  A message above 256 KiB (`PORT_MAX_MESSAGE_SIZE`) is `B_BAD_VALUE`; the
  C++ server allocates whatever the guest names.
- A semaphore count above `INT32_MAX` is `B_BAD_VALUE` (the C++ server
  makes it negative, which then *adds* units on acquire), and so is a
  `release_sem_etc` count of 0 (accepted by the C++ server).
- `get_next_port_info` reports a team's last port. The C++ server stops
  when the cookie is not below the last id, and the cookie it hands back
  is `id + 1`: with ports 5 and 6 it reports 5 only.
- Deleting one of two ports with the same name leaves the other findable;
  the C++ name map drops the name.
- Every id taken (2³¹ live objects) fails the create instead of looping.
- A negative relative timeout on `acquire_sem_etc` fails at once with
  `B_TIMED_OUT`, as it does on ports. The C++ server never answers that
  call (observed with the differential harness: no reply in 5 s, and the
  calling thread stays blocked).

**Kept for parity:** any team may delete any port or give it away
(`set_port_owner` has no permission check); only the owner may delete a
semaphore; message sender ids are 0. (Until C3 also: the flags the C++
server refuses, `B_CAN_INTERRUPT` on `acquire_sem_etc` and `B_RELEASE_ALL`
on `release_sem_etc`, were refused, and ports ignored
`B_ABSOLUTE_TIMEOUT`; C3 follows the system's kernel there.)

**Differential harness** (`crates/hyclone-server/tests/differential.rs`):
one request sequence of 79 steps, every call with its error cases plus
wake-ups across connections, runs against the Rust server and, when
`HYCLONE_CXX_SERVER` names a built C++ server, against it too. Objects are
named by creation in the transcript, since the two servers number them
differently. On 2026-12-12, 72 steps gave the same result and the other 7
are exactly the differences listed above. Since R2b and R2c the server
start, the guest connection, the transcript and the comparison live in
`tests/harness/mod.rs`, shared by the three differential test binaries
(one per step), which run their servers one at a time (`PR_SET_PTRACER`
names one tracer per process).

**Not done yet:** the security and deadlock phases in
docs/rust/HARDENING.md.

## 19. Phase R2b: areas

On 2026-12-12 the Rust server began answering the 13 area and memory
servercalls of `area.cpp` (`register_area`, `share_area`,
`get_shared_area_path`, `transfer_area`, `get_area_info`,
`get_next_area_info`, `unregister_area`, `set_area_protection`,
`resize_area`, `area_for`, `unmap_memory`, `set_memory_protection`,
`set_memory_lock`) and the shared files of `server_memory.cpp`.

- **What the server does:** a guest maps memory itself and registers the
  range; the server keeps records (`hyclone_kernel::Areas`: by id, by
  team, and the files behind shared areas, counted by device and inode).
  A cloneable area is shared through a file the server creates in
  `<runtime dir>/shm/`, named after the area (`O_CREAT|O_EXCL|O_NOFOLLOW`
  on the directory's descriptor); the guest maps it by the path the server
  writes back, and a clone maps the same path (`get_shared_area_path`).
  An area mapped from the guest's own file is shared with its descriptor,
  which the server copies with `pidfd_getfd` and holds. No descriptor is
  passed to a client: the protocol passes paths, as the C++ server does.
- **Registry and locks:** `Server::areas` is the third registry. Order:
  teams → areas; the areas lock is never held with the objects lock, nor
  across guest memory I/O, file creation, copy or removal. A call that
  creates an area registers it under the teams lock, so a team being
  removed cannot miss it. No area call blocks (none gives its worker slot
  back).
- **Ownership:** a team's areas go with it (`Server::remove_team_locked`);
  a file goes with its last area, removed or closed after the locks are
  released (`area::Released`). `fork` records the child's copies of the
  parent's areas under the teams lock and copies the shared, privately
  mapped areas' files after it.
- **ABI:** `haiku-abi` binds `haiku_area_info`; the server reads and
  writes it as `AreaInfoAbi`, with its two padding gaps as fields, layout
  asserted at compile time.

Tests: 11 socket-level tests (`tests/areas.rs`: every call and its errors,
a shared file mapped twice and seen from both mappings, a descriptor-backed
share, a clone holding the file, a team's areas and files going with it, a
forked child's copies), 12 kernel unit tests (splits, limits, reference
counts, fork copies) and 1 unit test for the sparse copy. The security
suite passes.

**Differences from the C++ server**, all deliberate:

- Bounds before anything is created: at most 65536 areas per team (the
  host's `vm.max_map_count` is about 65530), 2²⁰ in total, and 4096 held
  guest descriptors; beyond them `B_NO_MEMORY`, before anything changes. A
  range whose end does not fit in an address is `B_BAD_VALUE`.
- `set_memory_protection` over part of an area (its head, middle or tail)
  keeps the area whole and gives its pages their own protections, as the
  system's `vm/vm.cpp:_user_set_memory_protection`
  (`allocate_area_page_protections`, which clears the area's own access
  bits); a range with a page in no area is `B_NO_MEMORY` before anything
  changes. The C++ server split the area and its loop stopped one piece
  short and dropped it. The per-page protections are runs of pages,
  bounded at 65536 runs per team and 2²⁰ in total (`B_NO_MEMORY` beyond);
  cuts, resizes and fork copies keep them (`cut_area`, `vm_resize_area`,
  `vm_copy_area`). The guest applies them to its pages (`mprotect`) only
  after the server accepted the call; where the guest maps an area again
  (sharing an existing area, the loader after `fork`), the pages get the
  host protections they had back.
- Protections are stored as `vm/vm.cpp:fix_protection` makes them (the
  kernel's read and write access along with the user's), and a shared
  file mapping is `B_SHARED_AREA` (`_vm_map_file`); a caller running as
  root sees them, others the `B_USER_AREA_FLAGS` only
  (`_user_get_area_info`). `set_area_protection` refuses other bits than
  the user's and `B_CLONEABLE_AREA` (`B_BAD_VALUE`) and drops the
  per-page protections.
- The walk (`get_next_area_info`) is the kernel's: the area at or above
  the cookie, the cookie then its base + 1 (`-1` when that does not fit),
  `B_ENTRY_NOT_FOUND` at the end with the cookie left as it was, and
  `B_BAD_TEAM_ID` for an unknown team (`vm/vm.cpp:_get_next_area_info`).
- `share_area` only shares the caller's own areas (the C++ server lets a
  team point another team's area at a fresh, empty file). Sharing an area
  that already has a file releases the old file's reference (the C++
  server leaks it).
- `get_shared_area_path` of another team's area needs `B_CLONEABLE_AREA`,
  else `B_NOT_ALLOWED` whether it is shared or not, as the system's
  `vm_clone_area` (C3). A team's own area need not be cloneable: the guest
  library shares one that is not shared yet (`B_BAD_VALUE` here), keeping
  its contents, then clones it; it makes the cross-team check itself too,
  with `B_NOT_ALLOWED` (it returned `B_BAD_VALUE` for any area that was not
  cloneable before C3).
- A guest's descriptor is copied with `pidfd_getfd`, not reopened through
  `/proc/<pid>/fd`: no `open` of a device or FIFO in the server and no
  reused-PID window. Only a regular file is accepted (antipattern pass
  29): the C++ server refuses a socket but reopens and holds a pipe. Writability, which decides as in the C++ server, is
  asked with `faccessat` on the copy.
- A forked child is let go (`wait_for_fork_unlock`) only after its
  shared files are copied, as `Process::Fork` unlocks last (antipattern
  pass 29; the R2b port had let it go first).
- A forked child's file copy keeps the source's holes (a large sparse area
  costs nothing to copy) and is created with `O_EXCL` (the C++ server
  truncates whatever has the name). The copy runs with no lock held.
- A stored area name always ends in NUL.
- `transfer_area` checks its arguments as the C++ server does; since
  R2d the transfer itself is a request to the target thread (§21, which
  lists how its answer differs).
- `transfer_area` refuses an address it cannot read (`B_BAD_ADDRESS`).
  The C++ server tests the `size_t` its read returns as a boolean, and a
  failed read returns -1, so it never refuses the address and goes on to
  signal the target thread (found by the differential harness).

**Kept for parity:** `get_area_info` and `get_next_area_info` describe any
team's areas; sharing by path twice fails with `B_NO_MEMORY` (the file is
already there); a file-backed area's path query is `B_ENTRY_NOT_FOUND`; a
forked child's copies of areas that were not privately mapped are
unshared; `set_memory_lock` sets the lock of every overlapping area whole.

**Differential harness** (`crates/hyclone-server/tests/differential_areas.rs`,
on the shared `tests/harness/mod.rs` of §18): three sequences, 127 steps:
records (registration, description, `area_for`, resizing, protection,
locks, the walk by address, splits by `set_memory_protection` and
`unmap_memory`, calls from another thread of the team), shared files
(a new file, its path from another thread, sharing twice, short and bad
buffers, a file shared by descriptor, read-only files, a pipe and a
socket, a clone holding
the file until its last area goes, `transfer_area`'s checks), and a team
leaving (its areas and files go) and `fork` (a real child gets copies:
the privately mapped shared area gets its own file with the parent's
data, the others are unshared). Area ids are named by order of creation,
pieces of a split are not named (the servers make different numbers of
them), and a shared path is written as `<shm>/` and the area it is named
after. On 2026-12-13 (with pass 29 merged), 120 of 127 steps gave the
same result; the other 7 are the differences above: a range whose end
does not fit (`register_area`, `resize_area`), the dropped piece of
`set_memory_protection` (head, middle, tail), a pipe shared by
descriptor, and `transfer_area`'s bad address. (The fork ordering of
pass 29 does not show at this level: both servers let the child go after
the copies.) A `transfer_area` that passes its checks is not sent: both
servers would signal this test process for the request, which it does
not answer; requests are compared in `tests/requests.rs` (§21).

**Not done yet:** S4's guest area tests (S4 has not started); the
messaging area's
memory (`MemoryService::AcquireMemory`, used by `server_messaging.cpp`,
R2f); areas across `exec` (R2c).


## 20. Phase R2c: images, teams and threads

On 2026-12-12 the Rust server (`hyclone-server-core/src/image.rs`,
`team_calls.rs`) began answering the image calls and the remaining team
and thread calls of `image.cpp`, `process.cpp`, `thread.cpp`,
`system.cpp` and `server_apploadnotification.cpp`: `register_image`,
`get_image_info`, `get_next_image_info`, `unregister_image`,
`image_relocated`, `notify_loading_app`, `wait_for_app_load`, `exec`,
`wait_for_fork_unlock`, `register_team_info`, `get_team_info`,
`get_next_team_info`, `register_thread_info`, `get_next_thread_info`,
`rename_thread`, `set_thread_priority`, `suspend_thread`, `resume_thread`,
`wait_for_resume`, `register_user_thread`, `block_thread`,
`unblock_thread`, `send_data` and `receive_data`. They reach the server
through one delegating arm in `dispatch.rs`.

- **Records:** a team's images and the information it registered live in
  its `Team` (`hyclone-kernel`), a thread's registered name, stack,
  semaphore and `user_thread` address in its `Thread`, all under the
  teams lock. They go with the team; image ids are the team's own (from
  1), so a forked child keeps its parent's.
- **Waits:** each thread and team has an events object
  (`ThreadEvents`, `TeamEvents`) with its own mutex, a leaf after the
  teams lock. A call clones it out, drops the teams lock and waits with
  its worker slot given back. Removing a thread or team marks its events
  gone, which ends every wait on them: no waiter is left behind by a dead
  team. `block_thread`/`unblock_thread` read and write the guest's
  `wait_status` word under the target thread's events lock, as the C++
  server and the system's kernel do.
- **Identity:** the caller's team and thread are its connection's, taken
  from the kernel at `connect`; `register_team_info` and
  `register_thread_info` must name the caller. `fork` copies the parent's
  images and team information into the child and releases its
  `wait_for_fork_unlock`.
- **exec:** `exec(true)` marks the team. A `connect` of a marked team waits
  (no lock, slot given back) for the old image to end. When the old
  image's last thread goes, the team stays for the new image; its ports,
  semaphores and images go, and the mark clears. `exec(false)` (a failed
  attempt) clears it too.
- `haiku-abi` now binds `haiku_image_info`, `haiku_extended_image_info`,
  `haiku_team_info` and `user_thread`; each mirror's layout is asserted
  at compile time.

Tests: 10 socket-level tests (`tests/teams.rs`) for every call and its
errors, wake-ups across connections, one-worker-slot servers for
`wait_for_resume`, `receive_data`, a full `send_data`, `block_thread`,
`wait_for_app_load` and a `connect` during `exec`, the exec hand-off, and
images leaving with their team; unit tests for team removal waking every
kind of waiter, the exec and fork hand-offs, `/proc` parsing and the ABI
round trip; 5 kernel tests for the events. The security suite passes.

**Differences from the C++ server**, all deliberate:

- Image ids start at 1 and are not reused until they wrap; a team holds
  at most 16 384 images (`B_NO_MEMORY` beyond). So `get_next_image_info`
  lists a team's images in the order they were registered; the C++ server
  hands a new image the lowest freed id, and lists it before older ones. `get_image_info` and
  `unregister_image` of an unknown id are `B_ENTRY_NOT_FOUND`, as in the
  kernel's `image.cpp`, and `image_relocated` of one is `B_BAD_VALUE` (the
  C++ server indexes its table unchecked). `get_next_image_info`'s cookie
  is an index, as in `image.cpp:_get_next_image_info`.
- `get_image_info` finds only the caller's own images. The kernel's
  `image.cpp:_get_image_info` looks the id up in the global `sImageTable`
  with no team check, so a team can read another team's image. Here
  image ids are per team, and another team's id is `B_ENTRY_NOT_FOUND`.
  This is more restrictive, and matching the kernel would need global
  image ids, a design decision. On a failure the server writes zeros
  where the kernel copies an uninitialised buffer, so nothing leaks.
- `notify_loading_app` passes the failure on to the waiter (the C++
  server always reports `B_OK`). A notification expires after 3 s without
  a polling thread.
- Only the poster's parent, or the poster itself, takes an app-load
  notice (antipattern pass 29); the C++ server gives it to any team that
  waits, so a third team could make the parent's `B_WAIT_TILL_LOADED`
  spawn time out.
- `send_data` refuses a buffer above 64 KiB (the system's
  `THREAD_MAX_MESSAGE_SIZE`) with `B_NO_MEMORY`, before reading it.
- `suspend_thread` on the caller really suspends it, so the following
  `wait_for_resume` waits for `resume_thread`, as the loader's debugger
  support expects; the C++ server only changed the reported state.
- Waits end with `B_BAD_THREAD_ID`/`B_BAD_TEAM_ID` when their thread or
  team goes (the C++ `block_thread` kept waiting).
- `get_team_info` reports the server's own thread and image counts
  (`/proc` when 0); the C++ server's counts are reset to 0 by
  `register_team_info`.
- `get_thread_info` reports the stack the thread registered; `/proc` (the
  main thread's start, and 0) only without one (antipattern O5).
- `get_team_info` and `get_next_team_info` write the system's current
  `team_info` (160 bytes) with its R1 fields (`team.cpp:fill_team_info`):
  the real ids from the server's table; the name of the program's file
  (the leaf of its `B_APP_IMAGE`'s path, as `Team::SetName(path)`; empty
  until that image registers); a start time set once when the team is
  filed (its process's start, moved onto the monotonic clock to
  clock-tick precision, as `Team::Create` sets `start_time` once, and
  kept when the same process connects again); the Linux parent when that
  is a filed team, otherwise the system team (in the kernel a parent is
  always a team: `team_remove_team` moves orphans to the kernel team);
  and the process group and session (`/proc/<pid>/stat`). monika copies only the
  size the caller passed (any size up to 160, `_user_get_team_info`). The
  C++ server leaves the R1 fields as the loader registered them (0).
- A team's `team_info` name is empty from its connect until its program
  image registers, and between an `exec` and the new image's
  registration; the kernel's is set from the path at `load_image` and
  `exec_team` and is never empty. The server does not know the guest
  program's path before then: `/proc/<pid>/exe` is the loader, and the
  arguments (argv[0]) may name something else. The team's own code does
  not run in that window (the loader registers the image before the
  program starts), but another team's `get_team_info` can see the empty
  name.
- monika's getppid reports the Linux parent, while `team_info.parent`
  reports the system team for a parent that is not a team. The kernel's
  getppid (`team.cpp:_user_process_info`, `PARENT_ID`, `_getppid`) reports
  `team->parent`, the same contract; it is not changed yet, since a
  getppid naming the server's process would send a child's
  `kill(getppid(), …)` to the server.
- The system team (`B_SYSTEM_TEAM`) is the server's own process: it is
  named `kernel_team`, has root's real ids and no parent (-1), as the
  kernel team (`team.cpp:team_init`), but its group, session and start
  time are the server process's (the start computed once), where the
  kernel's come from `team_init` at boot.
- `get_image_info` and `get_next_image_info` take any size up to
  `image_info`'s and write only that many bytes
  (`image.cpp:_user_get_image_info`, `_user_get_next_image_info`); the C++
  server refuses any size but the full one.
- A `connect` waiting for an `exec` goes on after 10 s and clears the
  mark (the C++ server waits forever).

**Kept for parity:** any team may rename, resume or unblock any thread
and set its priority; only the calling thread may suspend itself
(`ENOSYS` otherwise); `set_thread_priority` falls back to `SCHED_OTHER`
without the right to real-time scheduling; `wait_for_app_load` waits 3 s,
then `ESRCH`.

**Not ported:** `get_extended_team_info` (needs the team's working
directory and its stat from the VFS, R2e; it stays `ENOSYS`) and the team
and thread notifications (R2f). `wait_for_team`, `wait_for_thread` and
`spawn` are not servercalls: the loader does them on Linux (`waitpid`,
thread joins, `fork` + `exec`), so nothing in the server changes;
`kill_team` and `kill_thread` have no servercall in either server
(SYSCALL-INVENTORY.md, S3).

**Differential harness** (`crates/hyclone-server/tests/differential_teams.rs`,
on the shared `tests/harness/mod.rs` of §18): four sequences, 129 steps:
images (registration, sizes, bad addresses, the walk and its cookie,
unregistering, `image_relocated`, and `wait_for_app_load` woken from
another thread, after a failure, with nothing pending, and by another
team: a child process), team and
thread information (registration for the caller only, `get_team_info` of
the current, own, system and unknown team, the team walk, the thread
walk, renames of the caller and of another thread, priorities), the
blocking calls across connections (`suspend_thread`/`wait_for_resume`/
`resume_thread`, a thread registered suspended, `send_data` to a waiting
receiver and to a full mailbox, `receive_data` with bad buffers or no
room, `block_thread` with timeouts and woken by `unblock_thread`), and
the hand-offs (`exec(false)`, a `connect` waiting during `exec` and then
finding the team without the old image's images and ports but with its
information; a child process, this test binary run again, that connects
and waits in `wait_for_fork_unlock` until its parent's `fork` call; a
team no fork made waits for ever in both). Image ids are named by
order of registration, threads by role; counts and states the host
decides are left out. On 2026-12-13 (with pass 29 merged), 119 of 129
steps gave the same result; the other 10 are the differences above:
`unregister_image` and `image_relocated` of an unregistered id, the walk
after an id was freed, `notify_loading_app`'s failure, the app-load
notice another team waited for (two steps: that team's wait, and the
poster's), the registered stack, `suspend_thread`
on the caller (two steps: the wait, and the `resume_thread` that finds
the C++ thread gone), and the oversized `send_data`.

## 21. Phase R2d: requests

On 2026-12-13 the Rust server (`hyclone-server-core/src/requests.rs`)
began sending requests to guest threads, as the C++ server's
`Thread::SendRequest` and `server_requests.cpp` do, and serving the
client's side of them: `request_ack`, `request_read` and `request_reply`.
`transfer_area` (`area.rs`) is the first requester.

- **Protocol** (the C++ one, unchanged, so the C++ loader's
  `loader_requests.cpp` answers unchanged): the server files the request
  with the target thread and sends that thread `SIGREQUEST`
  (`SIGRTMIN + 3`); the handler opens a new connection,
  `request_ack(pid, tid)` naming itself (reply: the request's size),
  `request_read(address)` (the server writes the request's bytes),
  makes servercalls as that thread on the same connection, and
  `request_reply(result)`, which the requester's call receives.
- **State:** the pending request lives in the thread's events
  (`hyclone_kernel::ThreadEvents`, beside its mailbox and block state):
  one at a time, each with a ticket. A connection that acknowledged a
  request records its ticket in the server's `Requests` table (its own
  leaf lock), so only it can read and answer it, and a handler that comes
  after its request timed out cannot answer a later one.
- **Signals:** sent through the handle the target's record in the
  thread table keeps (`hyclone_kernel::HostThread`), never by tid: the
  thread pidfd (`pidfd_open(tid, PIDFD_THREAD)`, Linux 6.9) that the
  claim check of the thread's `connect` took, while the thread was
  checked to be one of the peer's and not ended, then
  `pidfd_send_signal(…, PIDFD_SIGNAL_THREAD)`. A thread whose pidfd is
  readable has ended: the table no longer finds it (`B_BAD_THREAD_ID`, as
  `signal.cpp:send_signal_to_thread_id`), and a later thread that reuses
  its tid is never reached through its record. Older kernels keep the
  tid, checked against the peer's pidfd at each use, then `tgkill`.
- **Waits:** the requester waits on the events with no lock held and its
  worker slot given back, so the handler is served even on a one-slot
  server, including when the target is blocked in a servercall of its
  own, or in the very call that sent the request (the signal interrupts
  it; `SA_RESTART` resumes it). Every wait ends at the request timeout
  (`REQUEST_TIMEOUT`, 10 s; `Server::with_request_timeout`), when the
  target thread or its team goes, or when the connection that acknowledged
  the request ends without answering.

Tests: 9 socket-level tests (`tests/requests.rs`) whose process answers
the signal as the loader does, from a signal handler, with system calls
only: a thread answering the request its own call sent (the tightest
cycle) and a thread answering while blocked in `receive_data`, both on a
one-slot server; the protocol by hand (claims of another process or
thread, an established connection acknowledging, reads and replies before
an acknowledgement, a bad address, a second answer, a late
acknowledgement, the signal reaching only its thread); bad answers; the
timeout with the slot free meanwhile; a handler disconnecting without an
answer; the target thread's end; a target process killed mid-wait; and,
with `HYCLONE_CXX_SERVER`, the same handler against the C++ server. Kernel
unit tests for the request state (turns, tickets, timeouts, removal) and
an auth test for thread signals. The security suite passes.

**Differences from the C++ server**, all deliberate:

- Every wait for a client has a timeout (10 s; then `B_TIMED_OUT`, and the
  request is withdrawn). The C++ server waits forever, holding the
  target's request lock, so a guest that blocks or ignores `SIGREQUEST`
  wedged every later requester of that thread.
- A request ends when its thread or team goes (`B_BAD_THREAD_ID`), or
  when the connection that acknowledged it closes without an answer
  (`B_ERROR`).
- `request_read` and `request_reply` are served only on the connection
  that acknowledged the request; the C++ server serves them on any
  connection of the thread, the primary one included. `request_ack` on a
  connection that already speaks for a thread is `B_NOT_ALLOWED` (the C++
  server turned it into a secondary connection, so the thread's primary
  connection would no longer end its thread).
- The signal reaches the thread through a thread pidfd, never a bare tid
  (the C++ server checks that the process is held, then calls `tgkill`).
- `transfer_area`: a positive answer must be an area of the target's
  team; the server writes that area's address into the caller's
  `*address` and returns its id. The C++ server tests `status != B_OK`
  on the area id it gets back, so it returns the id at once and never
  writes the address (and its later lookup would take any team's area).

**Waiting on later steps:** `install_team_debugger` (`server_debug.cpp`),
the other requester, comes with the debugger calls (R2f) and will use
`requests::send` as `transfer_area` does. monika's `_moni_transfer_area`
treats any status other than `B_OK` as failure, so after a successful
transfer it keeps its source area (both servers return the new id); a
fix belongs to monika (R4) or a deliberate change of the reply. The run
with the C++ loader itself comes with the switch tests (R2g).

(SYSCALL-INVENTORY.md, S3). The differential harness is still to be
written, as for R2a.


## 22. Phase R2e: the file systems

R2e (docs/goals/specs/R2e-vfs.md) ports the C++ server's file-system
layer: `server_vfs.cpp`, `server_filesystem.cpp`, the per-process
descriptor, working-directory and root records of `process.cpp`,
`entry_ref.cpp`, `fs/*` and `hpkgvfs_analyze/src/lib`.

### 22.1 The C++ structure, and the plan

**How it works (verified in the C++ code).** Guests do their own file I/O
on *host* paths. The server keeps the guest's tree and translates:
`vchroot_expandat` turns a guest path into the host path the guest then
opens; `register_fd` and friends record the guest path behind each
descriptor, the working directory and the `chroot` root, so later relative
paths can be resolved; `read_stat`/`write_stat`/`transform_dirent` give the
VFS's device and inode numbers; packagefs volumes are *extracted* to the
host (`hpkgvfs` merges the packages' trees and writes them out) and their
attributes emulated as files. The server itself touches host files for
stat changes, attributes, extraction and prefix set-up.

| C++ | Rust |
|---|---|
| `VfsService` (mount table, `_DoWork` resolution loop, entry refs) | `hyclone-vfs`: `Vfs`, `VfsPath`, `refs` |
| `HostfsDevice` and its subclasses rootfs, devfs, systemfs, ramfs | `hyclone-vfs::host::HostTree` behind a mount, with what it hides |
| `BindfsDevice` | a bind mount, crossed by the resolution loop |
| `PackagefsDevice`, `hpkgvfs::{Entry, Package}` | a packagefs mount; the crate `hpkgvfs` (pure tree merging over `hpkg`) and the extraction writer in `hyclone-vfs` |
| `Process::{_fds, _cwd, _root, ReadDirFd}` | a per-team I/O context in `hyclone-server-core`; `Vfs::lookup` |
| `server_hserver_call_*` for files, attributes, mounts, entry refs | `hyclone-server-core::fs_calls`, one delegating dispatch arm |

**Slices**, each with its tests and its own commit:

1. `hyclone-vfs`: paths, mounts, descriptor-based resolution, rootfs,
   devfs, systemfs, bindfs, ramfs, stat reading and writing, the standard
   prefix set-up.
2. The servercalls: descriptors, working directory and root, path
   translation, stat, entry refs, `fs_info`, devices, mounts, dirents;
   per-team clean-up; socket tests.
3. `hpkgvfs` and packagefs: the merged tree, extraction through `*at()`
   calls, emulated attributes and their calls, the package ioctls.
4. Docs: HARDENING.md, REMOVAL.md, the spec's status.

### 22.2 Slice 1: `hyclone-vfs`

- **Paths** are bytes (`VfsPath`): absolute, lexically normal, at most
  4096 bytes. A normal path has no `..`, so joining its components under a
  host root cannot leave it.
- **Resolution** (`Vfs::resolve`): the longest mounted prefix decides the
  mount; a bind mount rewrites the path; a host tree is walked from the
  descriptor of its root, one `openat2` per component with
  `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS` and
  `O_PATH|O_NOFOLLOW`. A symlink stops the walk; the VFS reads it and goes
  on with the target as a VFS path (absolute targets from the caller's
  root, as the C++ server). The node found is changed through its own
  descriptor (`/proc/self/fd/N` for `chmod`, `truncate`, `utimensat`;
  `AT_EMPTY_PATH` for `fchownat`; a symlink's times by name in its
  directory with `AT_SYMLINK_NOFOLLOW`), never by its name again.
- **Locks** (written in the crate documentation before the code): the
  mount table (`RwLock`) and the entry refs (`Mutex`), never held together,
  across host or guest I/O, or while a server lock is taken.

**Differences from the C++ server**, all deliberate:

- At most 40 symlinks and bind mounts per resolution (`B_LINK_LIMIT`); the
  C++ loop has no bound, so a symlink cycle hangs a worker and a bind of a
  directory into itself overflows the stack.
- `..` stops at the caller's `chroot` root (as on the system); the C++
  `ReadDirFd` resolves `..` before clamping, so `/../x` in a chroot leaves
  it. Symlinks inside the chroot can still lead out of it, as in the C++
  server: the vchroot is not a security boundary (the guest runs as the
  user), only the prefix is the server's.
- The server never follows a magic link: the C++ `server_read_stat` used
  `stat` (following) for `/proc/<pid>/fd/*`.
- Entry refs are bounded (64 MiB of paths, oldest forgotten first).
- Device ids count up and are not reused; mounting on a mount point in use
  is `B_BUSY` (the C++ server replaced the entry and kept the old device
  listed); unmounting `/` is `B_BUSY`.
- `bindfs` with the argument `source` and nothing after it is
  `B_BAD_VALUE` (the C++ `substr` throws and the server aborts).
- A symlink's mode cannot be set (`ENOTSUP`, as `lchmod` on Linux); the
  size of anything but a regular file is refused instead of following a
  symlink with `truncate`.
- With no home directory for user 0 in the prefix's `passwd`, the home is
  `/boot/home` (the C++ server does not start).

Tests: 10 tests over a temporary prefix (`hyclone-vfs/tests/resolution.rs`)
— absolute and relative symlinks that would leave the prefix, a symlinked
directory pointing outside, a final symlink to a host file whose mode,
size and times must stay untouched, `/dev/fd` and `/proc/self/root`
(magic links), symlink and bind cycles, hidden names, `..` after symlinks
and in a chroot, mounts and unmounts — and 7 unit tests (paths, the inode
hash bit for bit, the user map, entry ref eviction).

### 22.3 Slice 2: the servercalls

`hyclone-server-core/src/fs_calls.rs` answers `read_fs_info`,
`next_device`, `mount`, `unmount`, `read_stat`, `write_stat`,
`transform_dirent`, `register_fd`, `register_fd1`,
`register_parent_dir_fd`, `register_dup_fd`, `unregister_fd`, `setcwd`,
`getcwd`, `change_root`, `get_root`, `normalize_path`, `vchroot_expandat`,
`register_entry_ref`, `register_entry_ref_child` and `get_entry_ref`,
through one delegating dispatch arm. The server binary mounts the standard
volumes of `$HPREFIX` (or `~/.hprefix`); without a prefix these calls are
`ENOSYS`.

- **I/O contexts:** each team's root, working directory and descriptor
  paths (`Server::io`), created under the teams lock, removed with the team
  (`remove_team_locked`), copied to a forked child (`fork`), kept across
  `exec` as in the C++ server. Order: teams → io, a leaf; never held across
  guest memory, the VFS or a wait. No call blocks.
- **ABI:** `StatAbi` and `FsInfoAbi` mirror `haiku_stat` and
  `haiku_fs_info` with their padding as fields, every offset asserted
  against `haiku-abi`; the dirent header's offsets are written out (bindgen
  cannot bind its flexible array).
- **Bounds:** paths, names and mount arguments at most 4096 bytes
  (`B_NAME_TOO_LONG`, checked before reading), a stat at most 128 bytes, a
  dirent 27–512 bytes (`B_BAD_VALUE`), 65 536 descriptors per team
  (`B_NO_MEMORY`).

**Differences from the C++ server**, all deliberate: `vchroot_expandat` of
a hidden name or an unmounted path writes nothing (the C++ server writes
the VFS path as the host path); `transform_dirent` writes back at most the
size the guest gave, and hashes a bind mount's inode as `read_stat` does;
the unchecked sizes above; `setcwd`/`change_root` without `respectChroot`
store the path normalized; with no prefix the server still starts.

Tests: 7 socket-level tests (`tests/vfs.rs`) over a temporary prefix —
translation and stat, symlink and `..` escapes (absolute, relative, a
magic link through `/SystemRoot/proc/self/root`, a cycle) with a host file
that must stay untouched, descriptors, `fchdir`, `chroot`, entry refs and
dirents, devices and a bind mount through `mount`/`unmount`, hostile
lengths and addresses, a team's context going with it — and a unit test
for the fork copy and removal. The security suite passes.

### 22.4 Slice 3a: emulated attributes

`get_attr_path`, `register_attr_fd`, `stat_attr`, `read_attr`,
`write_attr` and `remove_attr` (`hyclone-vfs/src/attrs.rs`). On packagefs
volumes an attribute is the file `.hyclone.pkgfsattrs/f<a>/f<b>/a<name>`
of the volume's host root, its type the 4-byte file `t<name>`, and a
listing of an attribute directory shows attribute names
(`transform_dirent`). Other volumes have no attributes (`B_UNSUPPORTED`,
as the C++ defaults); bind mounts pass them on. The set-up makes each
packagefs volume's `.hyclone.pkgfsattrs`, `.hpkgvfsPackages` and
`packages` directories, as the C++ constructor.

**Kept for parity:** the C++ name encoding, whose `switch` falls through
so `_` is stored as `_u_` (and lists as `__`), so attributes the C++
server wrote are found; the root's attributes under `f.`; the type left
as the guest passed it when no type file exists.

**Differences**, deliberate: attributes are at most 16 MiB
(`B_NO_MEMORY`, checked before reading the guest's buffer); a write at a
position writes there (the C++ stream in append mode always wrote at the
end); `read_attr` writes back the bytes read, not the whole buffer; every
attribute file is reached and created through descriptors with no
symlink followed.

Tests: one socket test (write, read at an offset, stat, the stored file
and its host path, a listing showing names, removal, the size bound, and
no attributes off packagefs) and a unit test for the encoding.

### 22.5 What remained after the first half

Everything listed here then is done in §22b — `hpkgvfs` and extraction,
the package `ioctl`s, packagefs `mount` and its clean-up, `ramfs` at run
time, `get_extended_team_info`, the differential harness and the
extracted-tree comparison — except node monitoring (R2f) and the fuzz
target for these calls (§22b.7).

## 22b. Phase R2e, second half: packages

### 22b.1 `hpkgvfs`: the merged tree

A new crate, `crates/hpkgvfs` (no I/O, no `unsafe`), ports
`hpkgvfs_analyze/src/lib` (`Entry`, `Package`). A `Tree` starts with the
volume's own directories (`non-packaged`, `settings`, `cache`,
`packages`, `var`: shine-through; `.hpkgvfsPackages`). `PackageInfo::tree`
turns a package into its own tree — its table of contents (`hpkg::Entry`,
names already checked), the copy of the package file in
`.hpkgvfsPackages`, `package-links/<name>-<version>/` with `.self` and one
link per requirement, write permission for its global writable files —
and `Tree::merge` adds it: directories merge, files with one name are
candidates ordered by precedence (newer modification time; for two
directories, more attributes), the first on disk. `remove_package` takes
a package's nodes out and remembers the changed names and removed
directories. `Tree::write` decides, node by node as the C++
`WriteToDisk`, what to write through a `Disk` trait, and reads contents
through a `Source` trait.

The C++ entries are `shared_ptr`s with weak parent pointers, and "this
node is no longer on disk" climbs the parents (`UnsetUpdateFlag`). Here a
node owns its children, and every operation returns whether it took a
node off disk; the caller then takes itself off disk. A file holds where
its data is in its package (heap offsets), never the data.

### 22b.2 Extraction

`hyclone-vfs/src/packages.rs` implements `Disk` with `*at()` calls on
`O_PATH` descriptors below the volume root (`openat2` with no symlink
followed, `O_EXCL` creation, `AT_SYMLINK_NOFOLLOW` times) and `Source`
over `hpkg` (data copied in 1 MiB pieces; another package's data read
from its installed copy). A volume's extraction, as the C++
`PackagefsDevice` constructor: read the installed copies (files only),
remove what is no longer in `packages/`, extract again what is newer
there, extract what is new — in name order —, then copy the server's
`libroot.so` over the extracted one and remove the attribute directories
of nodes that are gone. Attributes go into the emulation of §22.4. The
standard volumes are extracted at start-up, after every volume is
mounted (so links in `packages/` resolve in the whole tree). A volume has
a `busy` flag instead of a lock held across the extraction.

### 22b.3 The package `ioctl`s, `mount`, `ramfs`, team information

- `ioctl` (buffer at most 1 MiB, read whole, written back whole on
  success): `GET_VOLUME_INFO` (mount type, the root scope's and
  `packages`' nodes), `GET_PACKAGE_INFOS` (each installed package's node
  in `packages/`, or its installed copy's; names after the infos, with
  their guest addresses), `CHANGE_ACTIVATION` (activate, deactivate,
  reactivate); anything else, or another volume, `B_BAD_VALUE`. Layouts
  written out with their x86-64 offsets (`fs/packagefs.h` is a server
  header, not in `haiku-abi`).
- `mount` of `packagefs` (`type system|home|custom`): the mount point's
  host directory becomes a volume, gets its state directories and
  extracts its `packages/`; unmounting it removes what it extracted and
  its state directories (`Cleanup`).
- The binary gives the VFS the runtime directory's `ramfs/` (checked and
  emptied like `shm/`), so `launch_daemon`'s `/var/shared_memory` mount
  works, and `<install>/lib/libroot.so`.
- `get_extended_team_info`: a flat message (`kmessage.rs`, the C++
  `KMessage` layout) with the id, name (from the registered arguments, as
  `Process::GetName`), process group and session (`/proc`), ids, and the
  working directory's node, remembered as an entry ref.

### 22b.4 Differences from the C++ server, all deliberate

- **Times** (C1): files have the package's times. The C++ code multiplied
  seconds by 1000, and its writer passed the whole time in nanoseconds as
  `tv_nsec`, so `utimensat` failed and every file had its extraction time.
- **Attributes are extracted.** The C++ server writes none (observed:
  none after extracting a package whose entries have 30, none for the 30
  system packages; the attributes in a C++ prefix are those guests wrote).
  Rust writes 61 260 attribute files for the system packages.
- **Precedence on disk**: a newer package's file replaces an older one on
  disk; the C++ `AddChild` recorded no change, so the first extracted
  stayed. Packages are processed in name order (the C++ order is the
  directory's).
- **Never written empty**: a file that must be written again is read from
  its package's installed copy; the C++ code had dropped its data and
  wrote an empty file, and rewrote installed packages' writable files at
  every start.
- **No set-id files**: set-user-id and set-group-id are cleared on files
  (the C++ writer lost them through its `lchown`, so the trees agree).
  Owners are not set (the C++ writer looked the package's user names up
  in the host's database).
- **No crash on bad input**: duplicate names in a package, writable-file
  paths that are not there, a package that cannot be read, a non-directory
  where a directory goes — skipped or replaced, and logged; each is an
  uncaught exception in the C++ code. A packagefs mounted on a directory
  not named `system` (or a home volume with packages) works; the C++
  `Merge` throws for a root of another name and the server ends.
- **Links are not followed**: a link where a package directory goes is
  replaced (the C++ `create_directories` followed it); a dangling link
  keeps its attributes in the clean-up.
- **`ioctl`**: bounded buffer; a short `CHANGE_ACTIVATION` request is
  `B_BAD_VALUE` (the C++ server read past it); the item names in the
  request are not rewritten to server addresses before the buffer goes
  back; packages listed in name order; a volume busy with another change
  is `B_BUSY` (the C++ server waited).
- **Standard volumes are not wiped on unmount** (the C++ `Unmount` calls
  `Cleanup` for any packagefs, removing the extracted system).
- **`get_extended_team_info`** sends zeroed padding (the C++ one sends
  uninitialised heap bytes).

### 22b.5 Tests and results

- `hpkgvfs/tests/tree.rs` (8): an in-memory disk; precedence in both
  orders and removal of the newer package, removal of files and emptied
  directories, writable files in shine-through directories surviving
  removal, a restart that rewrites nothing, duplicates, times, versions.
- `hyclone-vfs/tests/extraction.rs` (7): the tipster fixture extracted
  and checked against the package (names, types, modes, sizes, contents,
  link targets, modification times, attributes and their types); restart,
  update by a newer package file, removal (files, copy, links,
  attributes); links in the prefix that must not be followed; the ioctls'
  VFS side; activation changes; a packagefs mounted and unmounted; and,
  with `HYCLONE_CXX_SERVER`, the same tree as the C++ server's.
- The whole system (the 30 packages of a fresh prefix, 11 305 entries)
  extracted by both servers (`hyclone-deps/r2e-extract-compare.sh`):
  identical contents; the listings differ only in `libroot.so`, the
  attribute directory, and set-up files outside extraction
  (`etc/passwd` and `etc/group` from the C++ user map, §16;
  `etc/shadow`'s mode and the home volume's state directories, §22.2) —
  and, before the set-id fix, `bin/passwd` and `bin/su`. Rust 6 s, C++
  306 s; no time in the future.
- `hyclone-server/tests/differential_fs.rs` (3 sequences, the harness of
  §18–§20): volumes, stats, translation and the ioctls (29 of 29 steps
  the same); a `ramfs` and a `packagefs` mounted, read, changed and
  unmounted (22 of 22); `get_extended_team_info` (7 of 8: its raw bytes,
  for the padding).
- Unit tests: the activation request parser with hostile counts and
  pointers, the message layout, team names.

### 22b.6 Locks

Written in `packages.rs` before the code: no lock is held while
extracting; the VFS's mount table is read only to find mounts (and, for
`unmount`, the mount to clean up, released before the clean-up); the
volume's `busy` flag orders extractions. Per-team state: none added.

### 22b.7 What remains

- A fuzz target for the file-system calls, the `ioctl` parser first
  (HARDENING.md R2e).
- Node monitoring for mounts and extracted files (R2f).
- The open S and D items of HARDENING.md R2e (`systemfs` grants, any team
  unmounting, a worker held by a long extraction, a stress test, an
  audit).

## 23. Phase R2f: messaging, notifications, node monitoring, debugger

On 2026-12-19 the Rust server began answering the last service calls of
the C++ server: `register_messaging_service`,
`unregister_messaging_service` (`messaging.rs`), `start_watching_system`,
`stop_watching_system` and the team and thread events (`notify.rs`),
`start_watching`, `stop_watching`, `stop_notifying` and the mount
announcements (`node_monitor.rs`), `debug_output`,
`install_default_debugger`, `install_team_debugger` and `register_nub`
(`debug.rs`). App-load notifications were ported with R2c (`image.rs`).

### 23.1 How a notification travels

As on the system: every notification goes to the registrar through the
*messaging areas*, and the registrar sends it on to each target's port.

- The registrar registers with two semaphores of its own. The server makes
  a pool of four cloneable areas of the kernel team (16 KiB each, files in
  `shm/`, as `MessagingArea::Create`), maps them, and returns the first;
  the registrar clones it. The command ring of `MessagingArea` is
  `hyclone_kernel::Ring`, pure and tested over byte vectors: every header
  field is the registrar's to change, so each is checked, and a bad header
  counts as a full area. Word access to the mapping is atomic
  (`sys::SharedMapping`), the benaphore's counter included.
- Events are collected where they happen, often under the teams lock
  (`notify::Notices`, also carried by a removed team's `Orphans`), and
  delivered when dropped, after the locks: matched against the listeners
  (a leaf lock), then pushed onto the service's queue
  (`hyclone_kernel::Deliveries`, bounded per target and in total), which
  never waits.
- One delivery thread per registered service writes the queue into the
  ring. Only it waits for the registrar (on the lock semaphore when the
  registrar holds an area's benaphore), with no server lock held.
- Team events: added at `connect` (a new team) and `fork`, removed when a
  team goes (any path: last disconnect, sweep, reaper), exec when the old
  image ends. Thread events: added at `connect`, removed at a primary
  disconnect and with a removed team's threads, renamed by
  `rename_thread`.

### 23.2 Node monitoring

Listeners by node, volume, or (-1, -1) for mounts, each its team's, at
most 4096 a team. A new listener of a node takes a host watch: the VFS
resolves the node's entry ref to an `O_PATH` descriptor (`Vfs::open_node`,
no symlink followed) and inotify watches it through `/proc/self/fd`;
watches are counted per node. One inotify thread reads events, asks the
VFS for a created entry's node (and records its entry ref) or for a
removed entry's last known ref (`Vfs::take_ref_at`, a new index of the
refs by path, bounded with them), and announces `B_ENTRY_CREATED` or
`B_ENTRY_REMOVED` (moves are a removal and a creation, as in the C++
server). `mount` and `unmount` announce after the VFS call returns. The
lock order is written in `node_monitor`'s documentation before the code:
no lock of the node monitor is held across a VFS call, and the inotify
thread never takes a VFS lock while holding its own, so the G1 deadlock
cannot recur.

### 23.3 The debugger calls

`install_team_debugger` is a request (R2d) to the target team's main
thread, whose loader makes the nub port and thread and calls
`register_nub`; the server records who debugs whom (`debug.rs`, a leaf),
hands the team's write lock to the debugger, and, when the debugged team
goes, writes `B_DEBUGGER_MESSAGE_TEAM_DELETED` to the debugger port
(without waiting) and deletes the nub port. A serving server now also
looks for dead guests every second (`Server::reap_dead`, over
`Registry::sweep_now`): a team whose thread was blocked in a call when its
process was killed (a debuggee stopped on its nub port) would otherwise
stay until that call returned, and its debugger never be told.

### 23.4 Differences from the C++ server, all deliberate

- **Notifications**: each sent once (the C++ `NotifyLocked` walks its
  listeners twice); a thread event names the thread as the thread and its
  team as the team (the C++ server swaps them, so a team's thread
  listener heard nothing: seen in the differential harness); listeners
  are their team's, bounded at 4096 a team.
- **Listener ports**: `start_watching_system` accepts a port id that
  does not exist, as `system_info.cpp:StartListening` does (only a
  negative id is refused). A listener keeps the port it named, not just
  the id: one on a port that did not exist, or that was deleted, hears
  nothing, even when a port created later is given that id (in the
  kernel the registrar would deliver to that later port).
- **Delivery** is asynchronous through the bounded queue and one thread;
  the C++ server writes in the notifying call, holding the service's
  lock, waiting there for the registrar's benaphore. The area pool is
  fixed (four); the C++ server creates areas without bound. A discarded
  area's next-area id is -1 (C++: 0, a valid id there).
- **Node monitor**: per-team listeners bounded at 4096 (C++: checked only
  when a node is first watched); host watches counted per node (C++: one
  per listener, all of a node's removed with the first listener that
  went); watched through a descriptor, never a path; every inotify event
  of a read parsed (the C++ loop stepped over two headers per event).
- **Debugger**: the debugger port must be the caller's own, no team
  debugs itself, another user's team needs the guest's root (C++: any
  port, any team); a second debugger is refused at once by a reservation;
  `register_nub` hands over only the caller's own semaphore; the
  debugger's message is written without waiting and with zeroed padding
  (C++: waits for the write lock and port room for ever, in the
  disconnect); a debugger going frees its teams; `debug_output` reads at
  most 4096 bytes. The C++ server builds a `THREAD_DELETED` message and
  drops it; the Rust server builds none (only the loader knows whether
  the debugger asked for thread events).
- **Registration** made while the team is being removed fails and leaves
  nothing behind.

### 23.5 Tests and results

- Kernel: the ring (wrap-around, linking, reuse of a discarded area, the
  pool bound, hostile headers), the queue's bounds; loom models
  `a_delivery_wakes_the_thread_and_the_close_ends_it` and
  `closing_ends_the_delivery_threads_wait` (16 models pass).
- Server unit tests: messaging over mapped files (a message landing, the
  counter released, the delivery thread waiting for a held benaphore, the
  service ending with its team), listeners, inotify event parsing, the
  debugger records (either side going, the write lock hand-off).
- Socket tests (`tests/notifications.rs`): thread events reaching the
  registrar once each, registration and its team, a registrar corrupting
  its area, entries created and removed on the host, a watched symlink,
  mounts, the per-team bound, `debug_output`; `tests/debugger.rs`
  (no harness): the debuggee a second process answering the install
  request on a one-slot server, then killed while stopped.
- Fuzz: `servercalls` with the new seeds (`messaging`, `nodes`,
  `debugger`) and teardown checks for every R2f record; first 10-minute
  run in fuzz/README.md's setting clean (HARDENING.md R2f).
- Differential harness (`hyclone-server/tests/differential_messaging.rs`):
  three sequences, 32 steps; 30 the same, the 2 others the swapped and
  doubled notifications above.

### 23.6 What remains

- G1 on the Rust server (the registrar starting) comes with the switch
  tests (R2g), which run guest programs on it.
- The open items of HARDENING.md R2f.
- Not servercalls in either server, so not ported: `remove_team_debugger`,
  `wait_for_debugger`, `debug_thread`, breakpoints (SYSCALL-INVENTORY.md,
  S3).

## 24. Phase R2g: the Rust server becomes `hyclone_server`

R2g (docs/goals/specs/R2g-rust-server-switch.md) ports what only the C++
server still did, wires the Rust server into the CMake build, and runs
the guest end-to-end tests on it.

### 24.1 What was ported

- **The user map** (`server_usermap.cpp`, `sys/linux/server_usermap.cpp`):
  `hyclone-vfs/src/users.rs`. `HostDb` reads the host's `/etc/passwd`
  and `/etc/group` (1 MiB each at most); `UserMap::of_host` maps the
  server's own user and group to the guest's 0 and every other host user
  and group, in id order, from 2000 up (`MIN_HOST_UID`, `MIN_HOST_GID`);
  names below 1000 get `host-`. An unknown host id passes through; an
  unknown guest id has no host id, so `write_stat` leaves the host's
  owner alone (-1), as the C++ `server_write_stat` does (§16's minimal
  map passed guest ids through to `chown`). `UserMap` is cheap to clone
  (shared tables); the server and the VFS hold the same one.
- **The prefix's `boot/system/etc/passwd` and `group`**
  (`write_user_files`, before the volumes are mounted, as in the C++
  server, so the home directory comes from the new `passwd`): the guest's
  user 0 takes the host user's name, the guest's own entries below 2000
  stay, entries in the host range stay only if a host user of that name
  exists (ids updated), and the other host users are added. P1's spec
  asks for these files (`id -un` prints a name in a fresh prefix: done,
  on both servers). Written through descriptors; a symlink in their
  place is replaced, never followed.
- **The calls that answered `ENOSYS`** (`hyclone-server-core/src/ids.rs`):
  `uid_for`, `gid_for`, `hostuid_for`, `hostgid_for`, `getuid`,
  `getgid`, `setreuid`, `setregid`, `getgroups`, `setgroups`,
  `get_safemode_option`, `set_scheduler_mode`, `get_scheduler_mode`, and
  `shutdown` (`Server::shutdown`, which exits only when the binary
  allowed it with `with_shutdown`; a test server refuses it). Before this
  a guest's `id` printed `uid=2147512329` (the `ENOSYS` status). A team
  now has its supplementary groups (`Team::groups`, copied on `fork`).
- **Detaching**: without `--foreground` the binary calls `daemon(0, 1)`
  before its socket exists and before any thread starts (clients name
  the serving pid as their tracer), with standard input and output on
  `/dev/null`. Its standard error stream is kept: the server logs there
  only (the journal under systemd) and keeps no log file (owner's
  decision, 2026-12-20; the C++ server wrote `server.log` in the runtime
  directory).
  A socket passed by systemd is taken before detaching, so socket
  activation works with and without `--foreground`; the C++ server
  compared `LISTEN_PID` after its `daemon` and so ignored the socket.
- **`launch_daemon`**: started through the `haiku_loader` next to the
  binary, after the prefix is set up and just before the server accepts
  (the C++ server forked it before its poll loop). A thread waits for it
  and logs how it ended (the C++ server left a zombie). Not started
  without a prefix.

**Differences from the C++ server**, all deliberate (most in `users.rs`'s
documentation): unparsable lines skipped (the C++ `stoi` throws and the
server ends); the owner is 0 even when the host's `passwd` lacks it (the
C++ code then mapped the first user, usually the host's `root`, to 0);
duplicate host ids get one guest id and never take 0 from the owner;
added entries in id order (C++: hash-map order); group members without
a trailing comma; a group line with no member field has no members (C++:
its id became a member); the added root group's member is the owner's
user name (C++: its group name); `get_safemode_option` reads the buffer
size from its size pointer (C++: from the buffer), and option names are
at most 256 bytes and values 4096; `setgroups` takes at most 65 536
groups (C++: any count); the host files unreadable means the minimal map
and a log line (C++: no start).

### 24.1a The source of truth (project rule, 2026-12-20)

From now on, what the Rust server should do is decided by the system's
own kernel sources (`hyclone-deps/airos/src/system/kernel/…`, and the
userland sources where a server's behaviour is concerned), plus tests of
what userland programs observe. The C++ HyClone server is one more
implementation to compare with, no longer the oracle. Where the Rust
server differs from the C++ one, the difference stands if the system's
source agrees; cite the file and function. The differential harnesses
stay as comparisons, and a difference they show is decided against the
system's source. C3 (docs/goals/specs/C3-parity-quirks.md) applies the
rule to the quirks copied for parity.

### 24.1b Node locks (C3)

`_kern_lock_node`/`_kern_unlock_node` (`BNode::Lock`) are two servercalls,
`lock_node` and `unlock_node`, appended after `get_server_pid` (ids 119
and 120), since a lock must be seen by every team. As
`fs/vfs.cpp:common_lock_node`: the node behind the descriptor (the host's
device and inode, read from a `pidfd_getfd` copy) is locked once,
`B_BUSY` for any second lock, `B_BAD_VALUE` to unlock it from another
descriptor, `B_FILE_ERROR` for a bad descriptor; and as `get_new_fd`, a
new descriptor for a locked node is refused: `register_fd`/`register_fd1`
answer `B_BUSY` and monika closes the descriptor it opened. The locks live
in the team's `IoContext` under the io lock (teams → io, no host I/O while
held); a team's locks go with the descriptor (`unregister_fd`) or the
team. The check on `register_fd` costs nothing while no node is locked.
Where it differs from the kernel, which binds the lock to the open file
description: here it is bound to the team's descriptor number, so a `dup`
cannot unlock it, closing the locking number releases it while a
duplicate is open, a forked child does not hold it, and a descriptor
closed by `exec` (`O_CLOEXEC`) keeps it until the team goes. The C++
server answers both calls with `ENOSYS`.

### 24.2 Bounded logging

Required of every step from R2g on (HARDENING.md, common S item;
ANTIPATTERNS.md pass 33). `hyclone-kernel/src/log.rs`:

- `RateLimit`: a burst, then at most N messages per window; what it drops
  is counted (saturating) and reported by the next message it lets
  through. Every message a guest can trigger per call goes through one:
  debug output, refused claims, rejected peers, exec waits, packagefs.
- `Repeats`: a message already written in this run (4096 remembered, by
  hash) is counted, with one summary line a minute. Debug output goes
  through it: monika's stubs report the same missing call at every call.
- `Condition`: a persistent condition logged when it appears and when it
  clears, never in between (connections turned away for lack of places
  or threads).
- `shown`: at most N bytes of guest-controlled bytes, non-printable ones
  escaped (debug output 1 KiB, package and entry names 256 bytes).
- Start-up no longer replays an earlier run: installed packages left as
  they are become a count, not a line each.

### 24.3 The build option

`HYCLONE_RUST_SERVER` (CMake, off by default): cargo builds
`hyclone-server` offline from `vendor/` into the build tree (release, or
dev for a Debug build), and `install` puts it at `bin/hyclone_server`.
The C++ server is still built either way; ctest's `security` tests the
installed server and, with the option on, `security_cxx` the C++ one.
CI's host job builds and tests the option; the guest job runs bash, G1
and the security suite with it.

### 24.4 End-to-end results (2026-12-19)

Run in the build image over copies of `prefix-fresh` (the 30 packages of
the pinned release), build dirs configured as README.md says, both
settings built and installed:

- **Guest `bash`** (`echo; id; id -un; whoami; ls -ld /boot/home; touch;
  roster`): the same output from both servers —
  `uid=0(<user>) gid=0(<user>) groups=0(<user>)`, the user's name, files
  owned by it, and the roster of the system servers.
- **G1** (`tests/guest/system_servers.sh`, 60 s, in a private network
  namespace): `0 failure(s)` on the Rust server: debug_server,
  mount_server, SystemLogger and package_daemon in the roster at 10 s and
  60 s (the registrar answering, so R2f's messaging works), app_server
  up on the remote screen (640 × 480) and listening after 60 s, no
  unimplemented syscall, no fatal stub. The C++ server: the same, plus
  `Launching x-vnd.haiku-media_server failed: Bad file descriptor`.
- **Security suite** (`run_security_tests.sh` with the installed Rust
  server and the C++ `peer_auth_test`): ALL SECURITY TESTS PASSED (23).
  ctest passes in both build dirs.
- **Prefix comparison** (both installed servers set up `prefix-fresh`,
  without `haiku_loader` beside them so `launch_daemon` writes nothing):
  11 313 entries each; the listings differ in 8 lines: `etc/group`'s size
  (two trailing commas fewer) and `etc/shadow`'s mode (0600, §22.2); the
  contents only in the order of `passwd` and `group` and those commas
  (every name has the same ids from both); each `libroot.so` is its own
  build's. C++ 22 s, Rust 3 s.
- **Soak** (21 minutes, HARDENING.md R2g): 9 227 guest `bash` runs with
  the system servers and app_server up, 0 failures, 0 stalls, no growth
  in threads, descriptors or memory; the log grew 46 bytes a minute.
- **Differential harnesses** (`HYCLONE_CXX_SERVER` set to the C++
  server): all pass.

### 24.4a Restarts write nothing (2026-12-20)

A review found that a restart with nothing changed rewrote 10 entries
under `boot/system`: `lib/libroot.so`, `etc/passwd`, `etc/group`, the
three network files, the directories holding them, and `cache/tmp`. All
but `cache/tmp` were the server's own writes, and that run's binary was
built before 6462506 (which compares before writing): its `replace_file`
unlinked and recreated each file, and the new file often got the freed
inode number, so it looked rewritten in place. With 6462506, two entries
still changed: the change time of `boot/system`, which the set-up
chmod'ed to make the packagefs state directories even when they existed
(the system package makes it 0551), and that of mcp_server's settings
directory. The first is fixed (7725f9d); the second is the system's
own behaviour (`src/servers/mcp/MCPServer.cpp`, `SettingsPath`, chmods it
at every start).

The unit test of 6462506 did not catch it because its `boot/system` was
writable (no system package in its prefix), so no chmod ran; it now
makes it read-only first and fails without the fix. It also never set
a `libroot.so` (no `with_libroot`).

First boot processing (package_daemon) runs once, as on the system: it
runs when `packages/administrative` is missing or the flag file left by
the installer exists (`src/servers/package/Volume.cpp`,
`Volume::InitPackages`), and the prefix keeps the directory it creates,
so the second start logs no first-boot line. Its writes to
`etc/passwd`, `etc/group` and the settings happen on the first start only.

`tests/guest/restart.sh` (CI's guest job runs it with the Rust server):
a first start, then two more on the same prefix; every entry's inode,
modification and change time in nanoseconds, size and type after the
second start must equal those after the third, except where the system
itself writes at every start: `cache/tmp` (launch_daemon empties it,
`src/servers/launch/InitTemporaryDirectoryJob.cpp`), `var/log`
(syslog_daemon appends and rotates at 1 MB,
`src/servers/syslog_daemon/syslog_output.cpp`), and the change time of
mcp_server's settings directory. Before 7725f9d it printed
`FAIL: 2 of 83707 entries changed on a restart with nothing changed`;
now `restart: 83707 entries, none changed`.

### 24.5 Bugs found end to end

None in the calls already ported: guest `bash`, G1 and the security suite
passed on the first run once the ported calls above existed. Found and
fixed on the way, each with a test: the `ENOSYS` id calls (`tests/ids.rs`);
the reactivation check of `hyclone-vfs/tests/extraction.rs`, which failed
about one run in three because the new file could reuse the old file's
inode number (the old file is now held open); unbounded debug output
(§24.2: one G1 run wrote 1.7 MB of log with the C++ server, 125 KB with
the Rust one before `Repeats`).

### 24.6 What remains

- The R1 → R2 flip (HARDENING.md R2g, REMOVAL.md): see the spec.
- The C++ server's own unbounded logging (it writes every debug output
  line and a line per connection), gone with it at R3.

## C3: ports, semaphores and waits as the system's kernel

C3 part A (2026-12-20) made the IPC waits behave as the system's kernel
sources say (§24.1a), measured by the kernel-behaviour suite
(docs/tests/kernel-behaviour.md). The deliberate differences from the C++
server this removes or adds, each with its kernel citation:

- **Ports** (`port.cpp`): a read, `port_buffer_size` or
  `get_port_message_info` on a closed, empty port fails at once with
  `B_BAD_PORT_ID`, and `close_port` wakes the readers waiting on it
  (`read_port_etc`, `_get_port_message_info_etc`, `close_port`). Closing a
  closed port succeeds, and a closed port reports capacity 0
  (`close_port`, `fill_port_info`). A relative timeout at or below 0 does
  not wait (`B_WOULD_BLOCK`), and `B_ABSOLUTE_TIMEOUT` is honoured.
- **Semaphores** (`sem.cpp`): waiters queue in arrival order and are
  served in order; a waiter that wants more than is free holds up the
  ones behind it (`switch_sem_etc`, `release_sem_etc`); a wait that ends
  without its units lets the next waiters through
  (`remove_thread_from_sem`); `get_sem_count` reports minus what the
  waiters ask for. `B_RELEASE_ALL` and `B_RELEASE_IF_WAITING_ONLY` work;
  `B_CAN_INTERRUPT` and other acquire flags are accepted (the server
  cannot see a guest's signals, so a blocked acquire is not interrupted);
  a relative timeout at or below 0 is `B_WOULD_BLOCK`.
- `release_sem_etc` matches the kernel exactly, including that it hands
  out only the units of that call: one unit free, a waiter for 2 then a
  waiter for 1, a release of 2: the waiter for 1 waits for the next
  release, and a newcomer does not take the free unit ahead of it.
- **In the guest syscall layer** (monika, C++): `select()` returned the
  ready count with the write and error sets copied from the read set;
  `_kern_unblock_threads` loops over the `unblock_thread` servercall
  (`thread.cpp:_user_unblock_threads`); `_kern_mutex_sem_acquire` and
  `_kern_mutex_sem_release` (unnamed POSIX semaphores) wait on a host
  futex on the `sem_t` value, with the value protocol of
  `locks/user_mutex.cpp`.

Not done in C3, done since (§25, branch `kernel-gaps`):
`_kern_wait_for_objects`, `_kern_kill_thread`, and a caught signal
interrupting a call blocked in the server.


## §25. Interruptible waits and wait_for_objects

Branch `kernel-gaps` (2026-12-21). The kernel sources decide (§24.1a);
each behaviour cites its file and function under `src/system/kernel/`.

### What the kernel does

- Every semaphore, port and `block_thread` wait of a userland call is
  interruptible: `_user_acquire_sem_etc`, `_user_read_port_etc`,
  `_user_write_port_etc`, `_user_port_buffer_size_etc`,
  `_user_block_thread` and `_user_wait_for_objects` add `B_CAN_INTERRUPT`.
  `send_data` and `receive_data` are `B_KILL_CAN_INTERRUPT`: only a kill
  ends them (`_user_send_data`, `_user_receive_data`). A suspended thread
  wakes for `SIGKILLTHR` (`signal.cpp:send_signal_to_thread_locked`).
- An interrupted wait returns `B_INTERRUPTED`; `handle_signals` restarts
  the call when the handler has `SA_RESTART` (with the timeout kept
  absolute, `syscall_restart_handle_timeout_pre`), and an ignored signal
  does not interrupt. `_user_block_thread` leaves `wait_status` armed on
  an interruption. An interrupted semaphore waiter gives its place up
  (`sem.cpp:remove_thread_from_sem`).
- `kill_thread` sends `SIGKILLTHR` (`thread.cpp:thread_kill_thread`) after
  `thread_send_signal`'s checks (id at or below 0: `B_BAD_VALUE`; unknown:
  `B_BAD_THREAD_ID`; `thread_check_permissions`: `B_NOT_ALLOWED`). The
  signal cannot be caught, ignored or blocked (`BLOCKABLE_SIGNALS`); on the
  main thread it ends the team.

### The mechanism: the thread tells the server

The guest thread takes the signal on the host, where its servercall is a
blocking read of the reply. Three designs were possible (the brief's): a
request from the guest's signal path, an interrupt servercall on a second
connection, or the server watching the thread's signal state. The server
cannot see which handler ran or whether it has `SA_RESTART`; the host
kernel already decides that exactly: a handler without `SA_RESTART` makes
the read fail with `EINTR` after the handler ran, one with `SA_RESTART`
restarts the read, an ignored signal does nothing. So the loader acts on
`EINTR`: it sends `interrupt_call(pid, tid, call, kill)` on a connection
of its own (the primary connection is busy with the call, and the server
reads it only after the call) and reads the reply on. The restart cases
need no code at all.

- **Tickets.** Both sides number a connection's calls: the client counts
  the requests it sends, the server the requests it reads
  (`hyclone_kernel::Calls`, created at `connect`, call 1, and filed with
  the thread). An interruption names its call, so a late one (the call
  ended) is dropped and never reaches a later call, and an early one (the
  server has not read the call yet) ends the call's first interruptible
  wait. A request handler that borrows the thread's connection swaps the
  socket and the count together (`loader_hserver_use_socket`).
- **The waits.** `hyclone_kernel::Wait` carries the worker pool and, for
  an interruptible wait, the call and what may interrupt it
  (`Interruptible::BySignal`, `ByKill`). A waiter names its object to its
  call (`Wait::watch`, an `Arc<dyn Wake>`) and checks for an interruption
  under its object's lock before each wait; `Calls::interrupt` records the
  interruption under the call's lock (a leaf), releases it, then wakes the
  object (`Wake::wake` takes the object's lock). No wake-up can fall
  between the check and the wait, no lock is held across a wait, and the
  worker slot is given back as before. A plain `&Workers` converts into a
  wait nothing interrupts, so the server's own waits (requests, `exec`,
  the fork unlock) are unchanged.
- **Identity.** `interrupt_call` is checked as `connect` is: the pid must
  be the peer's and the tid one of its threads; it can only interrupt the
  caller's own process's calls.
- **Kill.** `kill_thread` signals the target with the loader's
  `SIGKILLTHR` (`SIGRTMIN + 0`) through its pidfd. The loader's handler
  sends `interrupt_call` for a kill, closes the thread's connection (the
  server sees the thread gone, as on any thread exit) and calls
  `pthread_exit`; on the main thread it re-raises the signal with the
  default action, ending the team with `SIGKILLTHR`. The interrupt path is
  async-signal-safe (socket, connect, read, write, close, an atomic);
  `pthread_exit` unwinds as `loader_exit_thread` does. monika refuses
  `sigaction` for `SIGKILLTHR` and keeps it out of every mask.

Modelled in loom (`models.rs`): an interruption before, during or after
a semaphore wait; an interruption racing a release (no unit lost); a late
interruption against the next call; a port reader leaving the message;
block, unblock and interruption agreeing on `wait_status`; a selection
wait against a release and an interruption.

- **A guest that dies** without telling the server (SIGKILL, a crash):
  removing its team (the reaper's sweep, connect's sweep, the last
  disconnect) closes the calls of each of the team's connections
  (`Calls::close`, collected under the teams lock and run when the team's
  orphans are dropped, after the locks are released). Every
  interruptible wait, running or to come, then ends as killed and lets go
  of its slot and of the copies of the guest's descriptors. The waits
  nothing interrupts end with the team (fork unlock, exec) or at their
  timeout (requests).

### wait_for_objects

`wait_for_objects(infos, count, flags, timeout)` follows
`events/wait_for_objects.cpp:common_wait_for_objects`. A
`hyclone_kernel::Selection` (the kernel's `select_sync`) is filed with
each semaphore, port and thread (`select_sem`, `select_port`,
`select_thread`), which report what is true at once and every change
after (`release_sem_etc`, `remove_thread_from_sem`, port write and read,
`close_port` and `delete_port` with `B_EVENT_INVALID`, thread exit), under
their own locks with the selection's lock a leaf. Events are collected,
as in the kernel. File descriptors are the guest's: the server copies
each through the pidfd (as `lock_node`) and polls the copies with an
`eventfd` that the selection rings on each report and on an interruption,
so one wait covers both kinds; a descriptor closed meanwhile does not end
the wait (`fs/fd.cpp:deselect_select_infos`). `B_EVENT_INVALID`,
`B_EVENT_ERROR` and `B_EVENT_DISCONNECTED` are always selected; an object
that cannot be selected is `B_EVENT_INVALID` and the call returns without
waiting; results are written back only on success. Bounds (a server's,
not the kernel's): 4096 entries, 1024 descriptors, `B_BAD_VALUE` beyond.

### What is left

- Signal restart for `snooze` and pipe reads and writes is in monika and
  the host (R4): `nanosleep` is never restarted by `SA_RESTART`, a pipe
  read without `SA_RESTART` is retried, and a writer on a full host pipe
  waits for a page, not for its bytes (`syscall_restart_test`).
- `wait_for_thread` on a thread of the same team waits in the loader
  (`pthread_join`), which a signal does not interrupt.
- Done (2026-12-23): a guest handler that makes a servercall while its
  thread is blocked in one makes it on a secondary connection of the
  thread (`connect_secondary`; `interrupt_call` names the connection's
  level), as request handlers have one (docs/rust/LOADER.md §3.1b).
- The C++ server answers `ENOSYS` to `interrupt_call`, `kill_thread`,
  `wait_for_objects`, `connect_secondary`, `remove_team_debugger` and
  `write_debugger_area`.
