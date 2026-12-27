#!/bin/sh
# Runs the analysis tools of docs/rust/ANTIPATTERNS.md ("Tools in use") in
# the checks image (tools/airos-objects/Containerfile.checks), offline:
#
#   tools/run-checks.sh fmt|deny|miri|tsan|loom|stack|all
#
# DEPS (default ../hyclone-deps) holds the cargo home and the target
# directories; each check gets its own target directory.
set -eu
repo=$(cd "$(dirname "$0")/.." && pwd)
deps=${DEPS:-$(cd "$repo/.." && pwd)/hyclone-deps}
image=${CHECKS_IMAGE:-localhost/hyclone-checks-env:latest}
which=${1:-all}

run() { # run <target dir name> <commands>; PODMAN_EXTRA adds options
    mkdir -p "$deps/$1" "$deps/cargo-home"
    # shellcheck disable=SC2086 # PODMAN_EXTRA is a list of options.
    podman run --rm --network=none --userns=keep-id ${PODMAN_EXTRA:-} \
        -v "$repo":/src:Z -v "$deps/cargo-home":/cargo-home:Z \
        -v "$deps/$1":/target:Z \
        -e CARGO_HOME=/cargo-home -e CARGO_TARGET_DIR=/target -e TMPDIR=/tmp \
        "$image" sh -ec "cd /src && $2"
}

# Formatting as CI checks it: rustfmt.toml uses unstable options
# (imports_granularity), which only a nightly rustfmt applies; a stable
# `cargo fmt --check` ignores them and passes code CI rejects.
fmt() {
    run rust-target-fmt 'cargo +"$HYCLONE_NIGHTLY" fmt --all -- --check \
        && (cd xtask && cargo +"$HYCLONE_NIGHTLY" fmt -- --check)'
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
        -p hyclone-kernel -p hyclone-convert -p haiku-abi -p hyclone-loader-core'
}

# Data races in the server's socket tests. -Zbuild-std rebuilds the
# standard library with the sanitizer; its sources come from the image's
# /opt/std-vendor, merged with the workspace's vendor/ for this run. The
# dev profile's panic = "abort" is set back to "unwind" here: tests unwind
# anyway, and -Zbuild-std cannot build the library with the mixed
# strategies.
#
# The default seccomp profile refuses personality(ADDR_NO_RANDOMIZE); the
# runs that need it get a copy of the default profile with exactly that
# value allowed, nothing else, written to $deps/seccomp-tsan.json.
no_randomize_profile() {
    profile="$deps/seccomp-tsan.json"
    python3 -I - "${SECCOMP_DEFAULT:-/usr/share/containers/seccomp.json}" "$profile" <<'PY'
import json, sys
profile = json.load(open(sys.argv[1]))
profile["syscalls"].append({
    "names": ["personality"],
    "action": "SCMP_ACT_ALLOW",
    "args": [{"index": 0, "value": 0x0040000, "op": "SCMP_CMP_EQ"}],
})
json.dump(profile, open(sys.argv[2], "w"))
PY
}

tsan() {
    # ThreadSanitizer needs a memory layout that full address randomisation
    # does not give: it turns randomisation off for itself with
    # personality(ADDR_NO_RANDOMIZE) and re-executes.
    no_randomize_profile
    PODMAN_EXTRA="--security-opt seccomp=$profile" run rust-target-tsan 'rm -rf /tmp/vendor-all && mkdir /tmp/vendor-all \
        && cp -r vendor/. /opt/std-vendor/. /tmp/vendor-all/ \
        && RUSTFLAGS="-Zsanitizer=thread" RUSTDOCFLAGS="-Zsanitizer=thread" \
           TSAN_OPTIONS="halt_on_error=1 second_deadlock_stack=1" \
           cargo +"$HYCLONE_NIGHTLY" test -Zbuild-std \
               --config "source.vendored-sources.directory=\"/tmp/vendor-all\"" \
               --config "profile.dev.panic=\"unwind\"" \
               --target x86_64-unknown-linux-gnu -p hyclone-server-core'
}

# Model checking of the kernel objects' locking (hyclone-kernel's models
# module): every interleaving of each model, up to LOOM_MAX_PREEMPTIONS
# preemptions (the models' default is 3). Only the models run: the crate's
# other unit tests use real threads and time, which loom's types refuse
# outside a model.
loom() {
    PODMAN_EXTRA="${LOOM_MAX_PREEMPTIONS:+-e LOOM_MAX_PREEMPTIONS=$LOOM_MAX_PREEMPTIONS}" \
        run rust-target-loom 'RUSTFLAGS="--cfg loom" \
        cargo test --release -p hyclone-kernel --lib models::'
}

# A port message from the top of the main thread's stack, in a child run
# with setarch -R, whose stack ends above the system's USER_TOP
# (hyclone-server-core tests/ipc.rs). The gates' default profile refuses
# the personality change, so the test fails there; this is where it runs.
stack() {
    no_randomize_profile
    PODMAN_EXTRA="--security-opt seccomp=$profile" run rust-target-stack \
        'cargo test -p hyclone-server-core --test ipc -- --exact a_port_message_can_come_from_the_main_stack'
}

case $which in
fmt | deny | miri | tsan | loom | stack) "$which" ;;
all) fmt && deny && miri && tsan && loom && stack ;;
*) echo "usage: $0 fmt|deny|miri|tsan|loom|stack|all" >&2; exit 2 ;;
esac
