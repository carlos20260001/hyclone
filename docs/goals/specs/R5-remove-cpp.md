# R5: remove the C++ code

- **Status:** not started.
- **Needs:** R2g, R3, R4.

## How

Not a sweep at the end: each group of C/C++ files is removed as soon as its
Rust replacement passes the gates in
[`../../rust/REMOVAL.md`](../../rust/REMOVAL.md) (states C → R0 → R1 → R2 →
R3, one commit per move), which also tracks every group's current state.
This step is the last of those removals, plus flipping the protocol's
source of truth to `hyclone-proto`.

## Goal

No C++ left outside the guest objects: remove the C++ server, loader,
monika, `libhpkg`, `hpkgvfs`, the FFI facades and `servercall_defs.h`, and
make the Rust `hyclone-proto` table the protocol's source of truth.

## Done when

The build has no C++ targets of its own and every suite passes.
