# Dependencies of the Rust workspace

Every crate the workspace or `xtask` uses, and why (docs/rust/ARCHITECTURE.md
§7.2). Add a line here in the same change that adds a dependency.

## Workspace (vendored in `vendor/`, offline builds)

| Crate | Version | Used by | Why |
|---|---|---|---|
| `libc` | 0.2.191 | `hyclone-convert` tests only | Checks the hand-written Linux values in `hyclone-convert/src/linux.rs` against the C library's |

## `xtask` (its own lock file, fetched with `--locked`, not vendored)

| Crate | Version | Why |
|---|---|---|
| `bindgen` | 0.72 (with its dependencies, see `xtask/Cargo.lock`) | Generates `crates/haiku-abi/src/generated.rs` from `shared_headers/`. Needs libclang at run time (19 in the build image) |
