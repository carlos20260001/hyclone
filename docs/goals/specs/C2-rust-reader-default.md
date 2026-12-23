# C2: Rust package reader on by default

- **Status:** done (2026-12-23): `HYCLONE_RUST_HPKG` is on by default,
  by the owner's decision, before V1's CI tree comparison ran on GitHub.
- **Needs:** V1 (the CI tree comparison passes on GitHub).

## Goal

The server reads packages with the Rust reader by default, which removes
two C++ reader problems: the unchecked string-table index (an out-of-bounds
read on a crafted package) and TOC names joined to host paths unchecked.

## Current state (verified)

`HYCLONE_RUST_HPKG` defaulted to `OFF` until 2026-12-23. Locally, both readers extract the
same 11 257-entry tree from the base prefix (ARCHITECTURE.md §13).

## Design

Default `ON`; keep `OFF` working until R5 removes `libhpkg`'s parser. The
builds then need Cargo, which the build image has.

## Done when

The default build uses the Rust reader and CI's comparison passes.
