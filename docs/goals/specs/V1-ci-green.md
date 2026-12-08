# V1: CI green end to end

- **Status:** ongoing.
- **Needs:** nothing.

## Goal

Every job of `.github/workflows/build.yml` passes on `koan`, including the
steps no run has completed yet.

## Current state (2026-12-08)

- `host` and `rust` passed on GitHub before; the `rust` job broke at
  `05eae30` and was fixed at `1d6f705`.
- `guest` has never passed. First the export-path bug (fixed at `44af26a`),
  then the pinned release disappeared (re-pinned at `9dd5ea5`). Never run to
  completion on GitHub: the prefix fill, the `bash` test, the C++/Rust
  package-reader comparison, the Rust-reader server run and tree comparison.

## Design

Watch each run; fix what fails in the step's own code. Known weak spots:

- The guest job builds the cross-toolchain when its cache is cold; the
  cache key is the pins plus the scripts' hash.
- The tree comparison assumes the only differing file is `libroot.so`;
  timestamps or generated ids would also differ if the server writes any.

## Done when

One run of `9dd5ea5` or later passes all three jobs, and the README has a
status badge for the fork's workflow.
