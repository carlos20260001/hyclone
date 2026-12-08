# V2: warn before the package pin expires

- **Status:** not started.
- **Needs:** nothing.

## Goal

Learn that the pinned release is about to disappear before CI fails on it.

## Current state (verified)

air/OS deletes update releases after about two weeks (on 2026-12-08 the
oldest left was from 2026-11-30). The manifest pinned in
`tools/airos-objects/pins.env` points every package at such releases; when
they go, the prefix download fails with 404s. Re-pinning is manual
(`pins.env` says how).

## Design

- A scheduled workflow (daily) and an `xtask pin-check` command: for every
  URL in the pinned manifest, a `HEAD` request; report missing ones, and the
  age of the newest release they come from.
- Warn (an issue, or a failing scheduled job) when the pin is older than ten
  days or any URL is gone.
- `xtask repin` automates the re-pin: download the newest `update.json`,
  check the base set is in it, write the manifest and its sha256, update
  `pins.env`. A person still reviews and commits.
- Decision D6 (ask air/OS to sign `update.json` and keep releases longer)
  would remove most of this.

## Done when

The scheduled check runs and has warned once in a test, and `xtask repin`
produced a re-pin that passed CI.
