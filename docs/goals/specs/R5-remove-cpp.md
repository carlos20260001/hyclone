# R5: remove the C++ code

- **Status:** not started.
- **Needs:** R2g, R3, R4.

## Goal

No C++ left outside the guest objects: remove the C++ server, loader,
monika, `libhpkg`, `hpkgvfs`, the FFI facades and `servercall_defs.h`, and
make the Rust `hyclone-proto` table the protocol's source of truth.

## Done when

The build has no C++ targets of its own and every suite passes.
