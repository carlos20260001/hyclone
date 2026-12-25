#!/bin/sh
# Checks the Rust package reader against golden dumps of real packages.
#
# The goldens (crates/hpkg/tests/fixtures/dumps/<package file>.dump.deflate)
# are the canonical dumps (crates/hpkg/tests/common/mod.rs) that libhpkg,
# the independent C++ reader, printed through xtask/cpp/hpkg_dump.cpp,
# compressed with raw deflate. When recorded, libhpkg's dumps agreed line
# for line with the Rust reader's. dumps/packages.sha256 names the exact
# package file each golden was recorded from. crates/hpkg/tests/fixtures/
# PINNED.sha256 pins every golden (`xtask fixtures --check`).
#
# Every package given (or found in the directories given) must have a
# golden for exactly that file (same sha256), and the Rust reader's dump
# must equal it; a difference prints the differing lines of both sides. A
# package without a golden, another file under a golden's name, or a
# package the reader fails on is a failure. No package at all is a failure.
#
# usage: parity.sh <Rust hpkg-dump> <file or directory>...
#        parity.sh --record <libhpkg dumper> <Rust hpkg-dump> <file or directory>...
#
# --record writes the goldens instead of checking: the dumps are libhpkg's,
# and the Rust tool only compresses them. It was run once, on 2026-12-25,
# with libhpkg's dumper built as xtask builds it (without
# HpkgFileExtractorRust.cpp), on crates/hpkg/tests/fixtures/
# tipster-1.1.1-1-x86_64.hpkg and the 30 packages that
# tools/manifests/x86_64-20261208-1138.json selects with
# tools/rootfs-select.json (the CI prefix). Recording with the Rust reader,
# whose output the goldens check, would compare it with itself.
set -u
record=0
if [ "${1:-}" = --record ]; then record=1; shift; fi
if [ $record -eq 1 ]; then
    [ $# -ge 3 ] || { echo "usage: parity.sh --record <libhpkg dumper> <Rust hpkg-dump> <file or directory>..." >&2; exit 2; }
    dumper=$1
    shift
fi
if [ $# -lt 2 ]; then
    echo "usage: parity.sh <Rust hpkg-dump> <file or directory>..." >&2
    exit 2
fi
tool=$1
shift
goldens=$(cd "$(dirname "$0")/../.." && pwd)/crates/hpkg/tests/fixtures/dumps
list=$goldens/packages.sha256
work=$(mktemp -d "${TMPDIR:-/tmp}/hpkgparity.XXXXXX") || exit 2
trap 'rm -rf "$work"' EXIT

for arg in "$@"; do
    if [ -d "$arg" ]; then find "$arg" -maxdepth 1 -name '*.hpkg' | sort; else echo "$arg"; fi
done >"$work/list"
same=0 different=0 unreadable=0 missing=0
: >"$work/recorded"
while read -r package; do
    name=$(basename "$package")
    sum=$(sha256sum <"$package" | cut -d' ' -f1)
    golden=$goldens/$name.dump.deflate
    if [ $record -eq 1 ]; then
        if "$dumper" "$package" >"$work/dump" 2>"$work/err" \
            && "$tool" --deflate <"$work/dump" >"$golden"; then
            echo "$sum  $name" >>"$work/recorded"
            echo "recorded: $name ($(wc -l <"$work/dump") lines)"
            same=$((same + 1))
        else
            echo "UNREADABLE: $name"
            sed 's/^/    /' "$work/err" | head -3
            unreadable=$((unreadable + 1))
        fi
        continue
    fi
    recorded=$(awk -v n="$name" '$2 == n { print $1 }' "$list")
    if [ -z "$recorded" ] || [ ! -f "$golden" ]; then
        echo "NO GOLDEN: $name"
        missing=$((missing + 1))
        continue
    fi
    if [ "$recorded" != "$sum" ]; then
        echo "NOT THE RECORDED PACKAGE: $name"
        echo "    recorded sha256 $recorded"
        echo "    given    sha256 $sum"
        missing=$((missing + 1))
        continue
    fi
    "$tool" --check "$golden" "$package" >"$work/out" 2>"$work/err"
    case $? in
        0)
            echo "same: $name"
            same=$((same + 1))
            ;;
        1)
            echo "DIFFERENT: $name"
            cat "$work/out"
            different=$((different + 1))
            ;;
        *)
            echo "UNREADABLE: $name"
            sed 's/^/    /' "$work/err" | head -3
            unreadable=$((unreadable + 1))
            ;;
    esac
done <"$work/list"
if [ $record -eq 1 ]; then
    LC_ALL=C sort -k2 "$work/recorded" >"$list"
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
