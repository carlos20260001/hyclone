# A1: arm64

- **Status:** deferred.
- **Needs:** R4 (monika in Rust, with per-architecture `hyclone-sys`).

## Goal

HyClone on arm64 Koan.

## Current state (verified)

HyClone is x86_64 only (README; `shared_headers/arm64/` has four headers;
no arm64 code in monika or the loader). air/OS publishes arm64 update
releases.

## Design

Per-architecture syscall entry, signal frames, commpage and TLS layout in
`hyclone-sys::arch::aarch64`; guest objects built for arm64 by
`tools/airos-objects`; an arm64 CI job.

## Done when

`bash` runs on arm64.
