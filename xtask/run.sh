#!/bin/sh
# Runs xtask (docs/rust/ARCHITECTURE.md §5.7): ./xtask/run.sh bindgen|fixtures [--check]
#
# xtask fetches its own dependencies (bindgen) with . The repository's
# .cargo/config.toml restricts every build to the vendored crates, and Cargo
# reads configuration from the current directory, so this script starts Cargo
# from outside the repository. The toolchain is still the pinned one.
set -eu
repo=$(cd "$(dirname "$0")/.." && pwd)
toolchain=$(sed -n 's/^channel = "\(.*\)"/\1/p' "$repo/rust-toolchain.toml")
cd /
RUSTUP_TOOLCHAIN=$toolchain exec cargo run --quiet --locked \
    --manifest-path "$repo/xtask/Cargo.toml" -- "$@"
