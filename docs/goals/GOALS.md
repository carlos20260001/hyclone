# Goals

What remains to make this HyClone fork ready for Koan next, in the order it
should be done. Each step has a spec in [`specs/`](specs/) with its goal,
current state, design, files, tests and "done when". This file is the
index; the specs are the plan.

Background: [`../hyclone/`](../hyclone/) in the Vitruvian checkout holds the
original audit and PLAN.md; [`../rust/ARCHITECTURE.md`](../rust/ARCHITECTURE.md)
is the Rust port's design and its record (§12–16).

Status on 2026-12-08: the security fixes (PLAN phase 1), the hermetic build
and verified packages (phase 2), R0, R1, and the start of R2 are done and on
`origin/koan`. `bash` runs under HyClone on an air/OS prefix. Nothing
graphical runs yet.

## The end state

1. Guest command-line programs run reliably: no syscall kills a program, and
   the common ones work (S1–S4).
2. Guest GUI programs run in a window on Koan, safely (G1–G3).
3. Koan ships HyClone as packages, and HaikuDepot installs `.hpkg` software
   into it (K1–K3).
4. The server, the loader and monika are Rust (R2a–R5).
5. CI proves all of it on every push (V1, V2).

## Order

Steps in one group can usually run in parallel; a step lists what it needs.

| # | Step | Track | Needs | Estimate | Spec |
|---|---|---|---|---|---|
| 1 | S1 Missing syscalls return `ENOSYS`; argument-count check (done) | Syscalls | — | 2–3 days | [S1](specs/S1-enosys-and-arity.md) |
| 2 | V1 CI green end to end | Verify | — | ongoing | [V1](specs/V1-ci-green.md) |
| 3 | V2 Warn before the package pin expires | Verify | — | 1 day | [V2](specs/V2-pin-freshness.md) |
| 4 | S2 Fix the eight argument mismatches S1 found (code done; behaviour tests wait for S4) | Syscalls | S1 | 2–3 days | [S2](specs/S2-abi-mismatches.md) |
| 5 | S4 Guest syscall test suite, and a struct layout check | Syscalls | S1 | 1 week | [S4](specs/S4-guest-test-suite.md) |
| 6 | S3 New syscalls (timers done; `close_range`, `get_loadavg`, `sendmsg`/`recvmsg`, `wait_for_objects`, event queues) | Syscalls | S1, S4 | 1–2 weeks | [S3](specs/S3-new-syscalls.md) |
| 7 | P1 User names in the guest (`id`, `whoami`) (`id -un` prints a name on both servers, R2g) | Prefix | — | 2–3 days | [P1](specs/P1-user-names.md) |
| 8 | C2 Rust package reader on by default (done 2026-12-23) | C++ fixes | V1 | 1 day | [C2](specs/C2-rust-reader-default.md) |
| 9 | C1 Package timestamps | C++ fixes | — | 1 day | [C1](specs/C1-hpkgvfs-timestamps.md) |
| 10 | G1 System servers start (done; app_server on the remote screen only) | GUI | S1 | 1–2 weeks | [G1](specs/G1-system-servers.md) |
| 11 | G2 Nested desktop with private networking | GUI | G1, D8 | 2–3 weeks | [G2](specs/G2-nested-desktop.md) |
| 12 | G3 GLTeapot and Tracker | GUI | G2 | 3–5 days | [G3](specs/G3-glteapot-tracker.md) |
| 13 | P2 Read-only system root and per-user home (vchroot mount table) | Prefix | — | 1–2 weeks | [P2](specs/P2-vchroot-mounts.md) |
| 14 | K1 Koan packaging (`.deb`, systemd units, `_hyclone` user) | Koan | P2, D7 | 1–2 weeks | [K1](specs/K1-koan-packaging.md) |
| 15 | K2 HaikuDepot `.hpkg` source and polkit helper | Koan | K1, D5 | 2–3 weeks | [K2](specs/K2-haikudepot.md) |
| 16 | K3 Deskbar launchers | Koan | K1 | 3–5 days | [K3](specs/K3-deskbar.md) |
| 17 | R2a Port and semaphore servercalls in the Rust server | Rust | — | 1 week | [R2a](specs/R2a-ports-semaphores.md) |
| 18 | R2b Areas and shared memory | Rust | R2a | 1–2 weeks | [R2b](specs/R2b-areas.md) |
| 19 | R2c Images and the remaining team and thread calls | Rust | R2a | 1–2 weeks | [R2c](specs/R2c-images-teams.md) |
| 20 | R2d Server-to-client requests and signals | Rust | R2c | 1 week | [R2d](specs/R2d-requests.md) |
| 21 | R2e VFS, `hpkgvfs`, `packagefs` | Rust | R2c | 3–4 weeks | [R2e](specs/R2e-vfs.md) |
| 22 | R2f Messaging, notifications, node monitoring, debugger | Rust | R2e | 2 weeks | [R2f](specs/R2f-messaging.md) |
| 23 | R2g Guest `bash` on the Rust server; `HYCLONE_RUST_SERVER` (on by default since 2026-12-23) | Rust | R2a–R2f | 1–2 weeks | [R2g](specs/R2g-rust-server-switch.md) |
| 24 | C3 The parity quirks, fixed in the Rust server | C++ fixes | R2g | 3–5 days | [C3](specs/C3-parity-quirks.md) |
| 25 | R3 The loader in Rust | Rust | R2g | 4–6 weeks | [R3](specs/R3-loader.md) |
| 26 | R4 monika in Rust | Rust | R3, S1–S3 | 6–10 weeks | [R4](specs/R4-monika.md) |
| 27 | R5 Remove the C++ code (file by file as each replacement passes its gates: [plan](../rust/REMOVAL.md)) | Rust | R2g, R3, R4 | 1 week | [R5](specs/R5-remove-cpp.md) |
| — | G4 Seamless windows (research) | GUI | G2, Nexus | 3–6 weeks spike | [G4](specs/G4-seamless-windows.md) |
| — | A1 arm64 | Platform | R4 | 4–8 weeks | [A1](specs/A1-arm64.md) |

Estimates are rough, for one engineer with an AI assistant; none is checked.

## Decisions waiting on the user

From PLAN.md and ARCHITECTURE.md. A step that needs one says so.

| Id | Question | Recommendation | Needed by |
|---|---|---|---|
| D4 | `airos_payload`: install it whole, or ask air/OS to split out its kernel parts? | Whole for now; ask for the split | K1 |
| D5 | HaikuDepot installs: per user or system-wide by default? | Per user; system-wide for administrators | K2 |
| D6 | Ask air/OS to sign `update.json` and publish the exported objects? | Yes | V2 |
| D7 | HyClone in the default Koan image, or opt-in? | Opt-in until K2 is done and the R2 server has had a security review | K1 |
| D8 | How the nested desktop's remote screen is kept off the network | A private network namespace plus a forwarder | G2 |
| D9 | Port monika to Rust at all? | Yes, after R3 | R4 |
| D10 | Port `hyclone-rootfs` from Python to Rust? | Only if the Python dependency matters for K1 | K1 |

## How a step is done

- It meets its spec's "done when", with the tests it names passing.
- The full local gates pass: `cargo +nightly fmt --check`, `cargo clippy
  --workspace --all-targets -D warnings`, `cargo test --workspace`, the
  ctest suites, and the `xtask` drift checks.
- Its spec says "Status: done" with the commit, and this table is updated.
