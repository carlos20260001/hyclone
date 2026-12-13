# R2e: VFS, `hpkgvfs`, `packagefs`

- **Status:** in progress (2026-12-13). Done: `hyclone-vfs` (resolution,
  rootfs, devfs, systemfs, bindfs, ramfs, stat, entry refs, emulated
  attributes) and the file-system servercalls (ARCHITECTURE.md §22).
  Not done: `hpkgvfs`, package extraction, the package ioctls, packagefs
  `mount` (§22.5).
- **Needs:** R2c.

## Goal

The server's file-system layer in Rust: path resolution, the six file
systems (rootfs, systemfs, bindfs, hostfs, devfs, packagefs), attributes,
and `hpkgvfs`'s merged package tree, built on the `hpkg` reader.

## Current state (verified)

C++: `server_vfs.cpp`, `server_filesystem.cpp`, `fs/*`, and
`hpkgvfs_analyze/src/lib`. `packagefs.cpp` uses `hpkgvfs` `Entry` trees
throughout (merging, writable files, removal, writing to disk with
extended attributes). Known bug: C1's timestamps.

## Design

- `hpkgvfs` as a Rust crate on `hpkg::Entry` (names already checked), with
  correct timestamps.
- `hyclone-vfs` with the file systems and the extraction to disk through
  `*at()` calls with `O_NOFOLLOW`, never joining names to paths.

## Tests

- The extracted-tree comparison (C++ vs Rust server) that CI already runs
  for the reader, now for the whole extraction.
- VFS integration tests; S4's file tests on both servers.

## Done when

A Rust-server prefix extracts to the same tree as the C++ server's (apart
from C1's corrected times), and S4's file tests pass.
