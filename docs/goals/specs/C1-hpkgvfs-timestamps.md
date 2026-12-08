# C1: package timestamps

- **Status:** not started.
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
