# R2g: guest `bash` on the Rust server

- **Status:** not started.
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
