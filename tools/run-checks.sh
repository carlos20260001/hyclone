#!/bin/sh
# Runs the analysis tools of docs/rust/ANTIPATTERNS.md ("Tools in use") in
# the checks image (tools/airos-objects/Containerfile.checks), offline:
#
#   tools/run-checks.sh deny|miri|tsan|all
#
# DEPS (default ../hyclone-deps) holds the cargo home and the target
# directories; each check gets its own target directory.
set -eu
repo=$(cd "$(dirname "$0")/.." && pwd)
deps=${DEPS:-$(cd "$repo/.." && pwd)/hyclone-deps}
image=${CHECKS_IMAGE:-localhost/hyclone-checks-env:latest}
which=${1:-all}

run() { # run <target dir name> <commands>
    mkdir -p "$deps/$1" "$deps/cargo-home"
    podman run --rm --network=none --userns=keep-id \
        -v "$repo":/src:Z -v "$deps/cargo-home":/cargo-home:Z \
        -v "$deps/$1":/target:Z \
        -e CARGO_HOME=/cargo-home -e CARGO_TARGET_DIR=/target -e TMPDIR=/tmp \
        "$image" sh -ec "cd /src && $2"
}

# Known vulnerabilities (RustSec, the image's pinned database), licences,
# crate sources and wildcards, as deny.toml sets them.
deny() {
    run rust-target-deny 'cargo deny --offline check'
}

# Undefined behaviour in the crates whose tests make no system calls Miri
# cannot run (process_vm_readv, pidfds, sockets are the server's).
miri() {
    run rust-target-miri 'cargo +"$HYCLONE_NIGHTLY" miri test \
        -p hyclone-kernel -p hyclone-convert -p haiku-abi'
}

# Data races in the server's socket tests. -Zbuild-std rebuilds the
# standard library with the sanitizer; its sources come from the image's
# /opt/std-vendor, merged with the workspace's vendor/ for this run.
tsan() {
    run rust-target-tsan 'rm -rf /tmp/vendor-all && mkdir /tmp/vendor-all \
        && cp -r vendor/. /opt/std-vendor/. /tmp/vendor-all/ \
        && RUSTFLAGS="-Zsanitizer=thread" RUSTDOCFLAGS="-Zsanitizer=thread" \
           TSAN_OPTIONS="halt_on_error=1 second_deadlock_stack=1" \
           cargo +"$HYCLONE_NIGHTLY" test -Zbuild-std \
               --config "source.vendored-sources.directory=\"/tmp/vendor-all\"" \
               --target x86_64-unknown-linux-gnu -p hyclone-server-core'
}

case $which in
deny | miri | tsan) "$which" ;;
all) deny && miri && tsan ;;
*) echo "usage: $0 deny|miri|tsan|all" >&2; exit 2 ;;
esac
