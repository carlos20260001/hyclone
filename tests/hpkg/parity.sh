#!/bin/sh
# Checks the Rust package reader against golden dumps of real packages.
#
# The goldens (crates/hpkg/tests/fixtures/dumps/<package file>.sums) were
# recorded once with libhpkg, the independent C++ reader, through
# xtask/cpp/hpkg_dump.cpp; when recorded, its dumps agreed line for line
# with the Rust reader's. The dump is the canonical one
# (crates/hpkg/tests/common/mod.rs). A golden holds the package's sha256
# and size, the dump's line count, and the sha256 of each block of 256
# dump lines, so a difference names the block it is in without storing
# the dumps themselves (6.6 MB for the prefix packages).
#
# Every package given (or found in the directories given) must have a
# golden for exactly that file (same sha256), and the dumper must read it
# and print a dump with the same line count and block sums. A package
# without a golden, another file under a golden's name, or a package the
# dumper fails on is a failure. No package at all is a failure.
#
# usage: parity.sh <Rust hpkg-dump> <file or directory>...
#        parity.sh --record <dumper> <file or directory>...
#
# --record writes the goldens with <dumper> instead of checking. It was run
# once, on 2026-12-25, with libhpkg's dumper, built as xtask builds it
# (without HpkgFileExtractorRust.cpp), on the test package
# crates/hpkg/tests/fixtures/tipster-1.1.1-1-x86_64.hpkg and the 30
# packages tools/manifests/x86_64-20261208-1138.json selects with
# tools/rootfs-select.json (the CI prefix). Recording with the Rust
# reader, whose output the goldens check, would compare it with itself.
set -u
record=0
if [ "${1:-}" = --record ]; then record=1; shift; fi
if [ $# -lt 2 ]; then
    echo "usage: parity.sh [--record] <dumper> <file or directory>..." >&2
    exit 2
fi
dumper=$1
shift
goldens=$(cd "$(dirname "$0")/../.." && pwd)/crates/hpkg/tests/fixtures/dumps
block=256
work=$(mktemp -d "${TMPDIR:-/tmp}/hpkgparity.XXXXXX") || exit 2
trap 'rm -rf "$work"' EXIT

# Prints the golden of package $1 whose dump is the file $2.
sums() {
    echo "package $(sha256sum <"$1" | cut -d' ' -f1) $(wc -c <"$1")"
    echo "lines $(wc -l <"$2")"
    mkdir "$work/blocks"
    split -l $block -d -a 6 "$2" "$work/blocks/"
    n=0
    for f in "$work"/blocks/*; do
        [ -e "$f" ] || continue
        echo "$((n * block + 1)) $(sha256sum <"$f" | cut -d' ' -f1)"
        n=$((n + 1))
    done
    rm -rf "$work/blocks"
}

for arg in "$@"; do
    if [ -d "$arg" ]; then find "$arg" -maxdepth 1 -name '*.hpkg' | sort; else echo "$arg"; fi
done >"$work/list"
same=0 different=0 unreadable=0 missing=0
while read -r package; do
    name=$(basename "$package")
    if ! "$dumper" "$package" >"$work/dump" 2>"$work/err"; then
        echo "UNREADABLE: $name"
        sed 's/^/    /' "$work/err" | head -3
        unreadable=$((unreadable + 1))
        continue
    fi
    sums "$package" "$work/dump" >"$work/sums"
    golden=$goldens/$name.sums
    if [ $record -eq 1 ]; then
        cp "$work/sums" "$golden"
        echo "recorded: $name ($(wc -l <"$work/dump") lines)"
        same=$((same + 1))
        continue
    fi
    if [ ! -f "$golden" ]; then
        echo "NO GOLDEN: $name"
        missing=$((missing + 1))
        continue
    fi
    if [ "$(head -1 "$golden")" != "$(head -1 "$work/sums")" ]; then
        echo "NOT THE RECORDED PACKAGE: $name"
        echo "    golden: $(head -1 "$golden")"
        echo "    given:  $(head -1 "$work/sums")"
        missing=$((missing + 1))
        continue
    fi
    if cmp -s "$golden" "$work/sums"; then
        echo "same: $name ($(wc -l <"$work/dump") lines)"
        same=$((same + 1))
        continue
    fi
    echo "DIFFERENT: $name"
    diff "$golden" "$work/sums" | head -10 | sed 's/^/    /'
    # What the dumper printed in the first block that differs.
    first=$(diff "$golden" "$work/sums" | sed -n 's/^> \([0-9][0-9]*\) .*/\1/p' | head -1)
    if [ -n "$first" ]; then
        echo "    the dump from line $first:"
        sed -n "${first},$((first + block - 1))p" "$work/dump" | head -10 | sed 's/^/      /'
    fi
    different=$((different + 1))
done <"$work/list"
if [ $record -eq 1 ]; then
    echo "$same recorded, $unreadable unreadable"
    [ $unreadable -eq 0 ] && [ $same -gt 0 ]
    exit
fi
echo "$same same, $different different, $unreadable unreadable, $missing without a golden"
if [ $((same + different + unreadable + missing)) -eq 0 ]; then
    echo "FAIL: no package to compare" >&2
    exit 1
fi
[ $different -eq 0 ] && [ $unreadable -eq 0 ] && [ $missing -eq 0 ]
