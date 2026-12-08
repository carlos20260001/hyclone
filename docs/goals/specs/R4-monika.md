# R4: monika in Rust

- **Status:** not started.
- **Needs:** R3, S1–S3; decision D9.

## Goal

The guest syscall layer in Rust (`monika-core`, `monika`; ARCHITECTURE.md
§4.5, §6.2): `no_std`, no allocator, no TLS, `panic = "abort"`, linked as
the one Rust static library into the guest `libroot.so` and
`runtime_loader`.

## Design

- The dispatcher generated from the guest-object export's syscall table,
  with S1's argument-count check built in (a mismatch fails the build).
- A spike first: link one `_moni_` function from Rust into `libroot.so` and
  check symbols (`nm -D`), relocation model, and `memcpy` resolution.

## Done when

S4 passes with the Rust monika.
