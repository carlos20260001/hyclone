# C1: package timestamps

- **Status:** done in the Rust server (R2e, ARCHITECTURE.md §22b.4):
  extracted files carry the package's times, checked against the package
  in `hyclone-vfs/tests/extraction.rs`. The C++ server is unchanged (its
  writer also passes the whole time as `tv_nsec`, so no time is set).
- **Needs:** nothing.

## Goal

Files extracted from packages carry the modification times the package
records.

## Current state (verified)

`GetTimeFromAttribute` in `hpkgvfs_analyze/src/lib/Entry.cpp` computes
`time = time * 1000 + nanos / 1000000` and passes the result as seconds, so
every time is a thousand times too far in the future.

## Design

`file_time_type(seconds(time)) + nanoseconds(nanos)`; no millisecond step.
The Rust `hpkgvfs` (R2e) does the same from the start.

## Tests

A guest `stat` on an extracted file shows the package's `mtime` (the dump of
`hpkg-dump` gives the expected value).

## Done when

The extracted tree's times match the package dump.
