# Dependencies of the Rust workspace

Every crate the workspace or `xtask` uses, and why (docs/rust/ARCHITECTURE.md
§7.2). Add a line here in the same change that adds a dependency. The AI-agent
skills the work follows (not code dependencies) are pinned in
[../SKILLS.md](../SKILLS.md).

## Workspace (vendored in `vendor/`, offline builds)

| Crate | Version | Used by | Why |
|---|---|---|---|
| `libc` | 0.2.191 | `hyclone-auth`; `hyclone-convert` tests | The system calls behind peer authentication and remote memory (`getsockopt`, `process_vm_readv`/`writev`, the pidfd syscalls); and a check of the hand-written Linux values in `hyclone-convert/src/linux.rs` against the C library's |
| `miniz_oxide` | 0.8.9 | `hpkg` | zlib decompression of heap chunks, in Rust. Chosen over `flate2`, which the architecture document named: no C code to vendor and compile, and memory-safe on untrusted packages |
| `ruzstd` | 0.8.3 | `hpkg` | zstd decompression of heap chunks, in Rust. Chosen over the `zstd` crate (C `libzstd`) for the same reasons |
| `thiserror` | 2.0.21 | `hpkg`, `hyclone-auth` | Error types, as in Koan's yserver and smithay-koan. Brings `proc-macro2`, `quote`, `syn` and `unicode-ident` (build time only) |
| `adler2` | (via `miniz_oxide`) | `hpkg` | Adler-32 checksums of zlib streams |

## `xtask` (its own lock file, fetched with `--locked`, not vendored)

| Crate | Version | Why |
|---|---|---|
| `bindgen` | 0.72 (with its dependencies, see `xtask/Cargo.lock`) | Generates `crates/haiku-abi/src/generated.rs` from `shared_headers/`. Needs libclang at run time (19 in the build image) |

## Fuzzing (`fuzz/`, its own workspace, not vendored)

| Crate | Version | Why |
|---|---|---|
| `libfuzzer-sys` | 0.4 | The libFuzzer harness `cargo fuzz` builds the targets with |
