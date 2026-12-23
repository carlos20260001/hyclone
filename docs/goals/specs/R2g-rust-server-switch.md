# R2g: guest `bash` on the Rust server

- **Status:** default flipped (2026-12-23) by the owner's decision, before
  REMOVAL.md's ten CI runs. Opt-in done (2026-12-19, ARCHITECTURE.md §24):
  `HYCLONE_RUST_SERVER` builds and installs the Rust server; guest
  `bash`, G1, the security suite, the prefix comparison and a soak pass
  with it. The default is not flipped yet: REMOVAL.md's R1→R2 gate (CI
  green on both settings for ten runs, the open HARDENING items of
  R2a–R2f closed or accepted) is not met.
- **Needs:** R2a–R2f.

## Goal

The Rust server replaces the C++ one: `HYCLONE_RUST_SERVER` builds and
installs it as `hyclone_server`, first opt-in, then by default.

## Design

- The last pieces: starting `launch_daemon`, detaching without
  `--foreground`, the full user map (from `/etc/passwd` and `/etc/group`,
  plus P1's files).
- CI's guest job runs the `bash` test, S4, and the security suite against
  both servers, and compares extracted trees.

## Done when

The guest job passes with the Rust server, then `HYCLONE_RUST_SERVER`
defaults to `ON`.
