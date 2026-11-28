#!/bin/sh
# Tests for cmake/HyCloneObjects.cmake (fork fix F5: hermetic builds).
# usage: test_verify_objects.sh
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
WORK=$(mktemp -d "${TMPDIR:-/tmp}/hcobj.XXXXXX") || exit 2
trap 'rm -rf "$WORK"' EXIT
FAILURES=0
COMMIT=12ad0480dc0458635b69e1b02ac7157a7e072537

# make_export <dir>: a small, valid export.
make_export() {
    mkdir -p "$1/libroot/os" "$1/monika/dispatcher"
    echo crt >"$1/libroot/crti.o"
    echo area >"$1/libroot/os/area.o"
    echo sys >"$1/monika/dispatcher/syscalls.o"
    {
        echo "format 1"; echo "arch x86_64"; echo "source $COMMIT"
        (cd "$1" && find . -type f ! -name MANIFEST -printf '%P\n' | LC_ALL=C sort | while read -r f; do
            echo "file $(sha256sum "$f" | cut -d' ' -f1) $f"; done)
    } >"$1/MANIFEST"
}

# expect <0|1> <description> <dir> [arch] [commit]
expect() {
    want=$1; what=$2; dir=$3; arch=${4:-x86_64}; commit=${5:-}
    if cmake -DDIR="$dir" -DARCH="$arch" -DEXPECT="$commit" -P "$HERE/verify.cmake" >"$WORK/out" 2>&1; then got=0; else got=1; fi
    if [ "$got" = "$want" ]; then echo "PASS: $what"; else echo "FAIL: $what"; sed 's/^/    /' "$WORK/out"; FAILURES=$((FAILURES + 1)); fi
}

make_export "$WORK/good"
expect 0 "a valid export is accepted" "$WORK/good"
expect 0 "a valid export with the expected commit is accepted" "$WORK/good" x86_64 $COMMIT

make_export "$WORK/flip"; echo changed >"$WORK/flip/libroot/os/area.o"
expect 1 "a changed object is refused" "$WORK/flip"

make_export "$WORK/missing"; rm "$WORK/missing/libroot/crti.o"
expect 1 "a missing object is refused" "$WORK/missing"

make_export "$WORK/extra"; echo planted >"$WORK/extra/libroot/evil.o"
expect 1 "an object not in the manifest is refused" "$WORK/extra"

make_export "$WORK/arch"
expect 1 "an export for another architecture is refused" "$WORK/arch" arm64

make_export "$WORK/commit"
expect 1 "an export from another commit is refused" "$WORK/commit" x86_64 2359314e3b0d86008b8ec00d23af8037de66fa54

make_export "$WORK/escape"; echo "file $(printf x | sha256sum | cut -d' ' -f1) ../outside.o" >>"$WORK/escape/MANIFEST"
expect 1 "a manifest path that leaves the export is refused" "$WORK/escape"

mkdir -p "$WORK/none"
expect 1 "a directory without a manifest is refused" "$WORK/none"

[ $FAILURES -eq 0 ] && { echo "ALL PASSED"; exit 0; }
echo "$FAILURES FAILED"; exit 1
