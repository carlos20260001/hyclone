# Fuzzing

`cargo-fuzz` targets for the Rust crates (docs/rust/ARCHITECTURE.md §8). They
need a nightly toolchain and `cargo install cargo-fuzz`, and fetch
`libfuzzer-sys` from crates.io, so they live outside the vendored workspace.
Cargo reads configuration from the current directory, so run them from a copy
of the repository without `.cargo/`, or with `--config` overriding the vendored
source.

| Target | What it feeds |
|---|---|
| `hpkg_package` | Arbitrary bytes to `hpkg::Package::from_reader`, then every attribute, raw value and TOC entry |

```sh
cargo +nightly fuzz run hpkg_package corpus/ -- -max_total_time=600
```

A useful seed corpus is any set of real `.hpkg` files, for example
`crates/hpkg/tests/fixtures/tipster-1.1.1-1-x86_64.hpkg`.
