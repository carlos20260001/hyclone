# R2e: VFS, `hpkgvfs`, `packagefs`

- **Status:** ported, open items left (2026-12-14). Done: `hyclone-vfs`
  (resolution, rootfs, devfs, systemfs, bindfs, ramfs, stat, entry refs,
  emulated attributes), the file-system servercalls (ARCHITECTURE.md §22),
  and `hpkgvfs`, extraction, the package ioctls, packagefs `mount` and
  clean-up, `ramfs` at run time, `get_extended_team_info`, the
  differential harness and the extracted-tree comparison (§22b). Left: a
  fuzz target for these calls and HARDENING.md R2e's open items; node
  monitoring is R2f's.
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

The first half holds: the 30 system packages extract to the same
contents and listing, apart from the documented differences (§22b.4,
§22b.5). S4's file tests run against the whole server with the guest
end-to-end tests (R2g).
