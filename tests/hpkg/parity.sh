#!/bin/sh
# Compares the C++ and Rust package readers on every .hpkg file given (or in
# the directories given): both must print the same canonical dump
# (crates/hpkg/tests/common/mod.rs, xtask/cpp/hpkg_dump.cpp). A package
# both fail to read is a failure too: the readers agree, but the package
# was not compared. No package at all is a failure.
#
# usage: parity.sh <C++ hpkg_dump> <Rust hpkg-dump> <file or directory>...
set -u
cpp=$1 rust=$2
shift 2
work=$(mktemp -d "${TMPDIR:-/tmp}/hpkgparity.XXXXXX") || exit 2
trap 'rm -rf "$work"' EXIT
same=0 different=0 both_fail=0
for arg in "$@"; do
    if [ -d "$arg" ]; then find "$arg" -maxdepth 1 -name '*.hpkg' | sort; else echo "$arg"; fi
done >"$work/list"
while read -r package; do
    "$cpp" "$package" >"$work/cpp" 2>"$work/cpp.err"; c=$?
    "$rust" "$package" >"$work/rust" 2>"$work/rust.err"; r=$?
    name=$(basename "$package")
    if [ $c -ne 0 ] && [ $r -ne 0 ]; then
        echo "BOTH FAIL: $name"; both_fail=$((both_fail + 1))
    elif [ $c -eq 0 ] && [ $r -eq 0 ] && cmp -s "$work/cpp" "$work/rust"; then
        echo "same: $name ($(wc -l <"$work/rust") lines)"; same=$((same + 1))
    else
        echo "DIFFERENT: $name (C++ exit $c, Rust exit $r)"
        sed 's/^/    C++: /' "$work/cpp.err" | head -3
        sed 's/^/    Rust: /' "$work/rust.err" | head -3
        diff "$work/cpp" "$work/rust" | head -10 | sed 's/^/    /'
        different=$((different + 1))
    fi
done <"$work/list"
echo "$same same, $different different, $both_fail failing in both"
if [ $((same + different + both_fail)) -eq 0 ]; then
    echo "FAIL: no package to compare" >&2
    exit 1
fi
[ $different -eq 0 ] && [ $both_fail -eq 0 ]
