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
