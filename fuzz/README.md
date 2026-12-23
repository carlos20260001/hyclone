# Fuzzing

`cargo-fuzz` targets for the Rust crates (docs/rust/ARCHITECTURE.md §8). They
need a nightly toolchain and `cargo install cargo-fuzz` (both in the checks
image, tools/airos-objects/Containerfile.checks), and fetch `libfuzzer-sys`
from crates.io, pinned by `fuzz/Cargo.lock`, so they live outside the
vendored workspace.
Cargo reads configuration from the current directory, so run them from a copy
of the repository without `.cargo/`, or with `--config` overriding the vendored
source.

| Target | What it feeds |
|---|---|
| `hpkg_package` | Arbitrary bytes to `hpkg::Package::from_reader`, then every attribute, raw value and TOC entry |
| `hpkgvfs_tree` | Two packages merged into one `hpkgvfs` tree, walked, one removed, the rest written to a disk stand-in that fails on any name that is not a single path component |
| `package_activation` | A guest's `CHANGE_ACTIVATION` request (package ioctl) to the server's parser: every accepted name must come from inside the request |
| `loader_elf` | Arbitrary bytes to the loader's ELF checks (`hyclone_loader_core::elf`): whether a file is a guest executable, its loadable segments, the image layout; nothing may panic |
| `servercalls` | Sequences of servercalls (ports, semaphores, areas, images, teams, threads, requests, file systems, messaging, notifications, node monitoring, debugger calls) through the server's dispatcher, from three simulated guest processes whose memory is a byte vector; once every connection ends, nothing may be left behind |

Seed the corpus first, from the repository root: the real test package,
the past crash inputs, and the hand-built packages of the hostile-input
tests (written by their `write_fuzz_seeds` test, so they match the tests as
they are now):

```sh
mkdir -p fuzz/corpus/hpkg_package
cp crates/hpkg/tests/fixtures/*.hpkg crates/hpkg/tests/fixtures/fuzz/* fuzz/corpus/hpkg_package/
HPKG_FUZZ_SEEDS=$PWD/fuzz/corpus/hpkg_package cargo test -p hpkg --test hostile write_fuzz_seeds
```

Then, from a copy without `.cargo/` (see above):

```sh
cargo +nightly fuzz run hpkg_package corpus/hpkg_package -- -max_total_time=600
```

## `servercalls`

The target drives `hyclone_server_core::fuzzing::Servercalls`, which
exists only in fuzz builds (`cfg(fuzzing)`, which cargo-fuzz sets) and the
crate's own tests; its documentation (`crates/hyclone-server-core/src/
driver.rs`) gives the input encoding and the calls it leaves out. The
server binary refuses to build with `cfg(fuzzing)`. Its seeds are written
by a test, from the repository root:

```sh
mkdir -p fuzz/corpus/servercalls
SERVERCALLS_FUZZ_SEEDS=$PWD/fuzz/corpus/servercalls \
    cargo test -p hyclone-server-core --lib write_fuzz_seeds
```

Each input gets a server with the standard volumes of a scratch prefix in
`$TMPDIR`, whose `/SystemRoot` is the host's `/`, and guests may mount any
host directory and change files' modes, times and attributes, as in the
server. So run the built target as a user that can write nothing that
matters: in the checks image, a container user other than yours
(rootless podman maps it to a subordinate id, so your mounted files are
read-only to it), with a private `/tmp`, no network, and only a
world-writable work directory holding the corpus:

```sh
cargo +nightly fuzz build servercalls        # from the copy, as above
mkdir -p work/corpus work/artifacts && cp fuzz/corpus/servercalls/* work/corpus/
chmod 0777 work work/corpus work/artifacts
podman run --rm --network=none --user 1000:1000 \
    --tmpfs /tmp:rw,size=512m,mode=1777 \
    -v <target dir>/x86_64-unknown-linux-gnu/release/servercalls:/fuzz/servercalls:ro \
    -v $PWD/work:/work localhost/hyclone-checks-env:latest \
    sh -c 'cd /work && /fuzz/servercalls corpus -max_total_time=600 -timeout=10 \
        -rss_limit_mb=2048 -malloc_limit_mb=256 -max_len=8192 \
        -artifact_prefix=artifacts/ -close_fd_mask=2'
```

`-close_fd_mask=2` silences the server's log (a line per refused claim
and per prefix set up); run a crash input again without it to see the
panic.

Runs (10 minutes each, the setting above): 2026-12-18, 572 282 inputs,
no crash, leak or hang; 2026-12-19 with R2f's calls and seeds
(`messaging`, `nodes`, `debugger`), 587 498 inputs (978 a second),
coverage 9356 edges, 3284 corpus entries, no crash, leak or hang.

## `loader_elf`

Seeds: a minimal guest image (one `_gSharedObjectHaikuVersion` object
symbol, as `elf.rs`'s test builds it) and the first 64 KiB of
runtime_loader and of a host program. Run as the others, with
`-max_len=65536`. First run, 2026-12-23, 10 minutes: 33 615 539 inputs,
no crash, leak or timeout.
