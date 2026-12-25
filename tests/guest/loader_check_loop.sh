#!/bin/sh
# Runs one check of tests/guest/programs/loader.c many times, optionally
# under a CPU hog, and keeps every failing run's output (docs/bug-fixing.md,
# the loop).
#
# usage: loader_check_loop.sh <system tree> <system build dir> <install dir>
#            <prefix> <check> <runs> <output dir>
#
# HOG=1 runs one busy loop per CPU alongside. Builds the program as
# loader_checks.sh does, starts one server for all runs (its log is
# <output dir>/server.log, with a marker line per run), and for each failing
# run keeps <output dir>/fail-<n>.out (the program's stdout) and
# fail-<n>.err (the loader's stderr), with fail-<n>.server (the server log
# lines written during that run). Prints one line per failing run and a
# summary.
set -eu
SRC=$(realpath "$1")
BUILD=$(realpath "$2")
INSTALL=$(realpath "$3")
PREFIX=$(realpath "$4")
CHECK=$5
RUNS=$6
OUT=$7
mkdir -p "$OUT"
OUT=$(realpath "$OUT")
ARCH=${HYCLONE_ARCH:-x86_64}
HERE=$(dirname "$(realpath "$0")")
CROSS=$BUILD/cross-tools-$ARCH/bin/$ARCH-unknown-haiku
REL=$BUILD/objects/haiku/$ARCH/release
H=$SRC/headers
work=$(mktemp -d "${TMPDIR:-/tmp}/lloop.XXXXXX")
hogs=""
trap 'kill ${hogs} "${server:-0}" 2>/dev/null || true; rm -rf "$work"' EXIT
mkdir -p "$work/glue" "$work/lib"
for f in start_dyn.o init_term_dyn.o arch/$ARCH/crti.o arch/$ARCH/crtn.o; do
    ln -s "$REL/system/glue/$f" "$work/glue/"
done
ln -s "$REL/system/libroot/libroot.so" "$work/lib/"
gccinc=$(dirname "$("$CROSS-gcc" -print-libgcc-file-name)")/include
os=""
for d in app kernel storage support; do os="$os -I$H/os/$d"; done
"$CROSS-gcc" -std=gnu2x -nostdinc -I"$H/glibc" -I"$H/posix" -I"$gccinc" -I"$gccinc-fixed" \
    -I"$H" -I"$H/os" $os -O2 -w -B"$work/glue/" -L"$work/lib" \
    -o "$work/loader_checks" "$HERE/programs/loader.c"
mkdir -p "$PREFIX/boot/home"
cp "$work/loader_checks" "$PREFIX/boot/home/loader_checks"
mkdir -m 700 "$work/run"
export HYCLONE_RUNTIME_DIR=$work/run/hyclone HPREFIX=$PREFIX HPATH=/boot/system/bin
"$INSTALL/bin/hyclone_server" --foreground > "$OUT/server.log" 2>&1 &
server=$!
for i in $(seq 300); do [ -S "$HYCLONE_RUNTIME_DIR/server.sock" ] && break; sleep 0.1; done
if [ "${HOG:-0}" = 1 ]; then
    for i in $(seq "$(nproc)"); do
        sh -c 'while :; do :; done' &
        hogs="$hogs $!"
    done
fi
failed=0
for r in $(seq "$RUNS"); do
    before=$(wc -l < "$OUT/server.log")
    status=0
    timeout 120 "$INSTALL/bin/haiku_loader" /boot/home/loader_checks "$CHECK" \
        > "$work/run.out" 2> "$work/run.err" || status=$?
    if [ "$status" != 0 ]; then
        failed=$((failed + 1))
        cp "$work/run.out" "$OUT/fail-$r.out"
        cp "$work/run.err" "$OUT/fail-$r.err"
        tail -n +"$((before + 1))" "$OUT/server.log" > "$OUT/fail-$r.server"
        echo "run $r: exit $status; $(grep -c '^ok' "$work/run.out") ok; $(tail -1 "$work/run.err")"
    fi
done
echo "$CHECK: $failed of $RUNS runs failed"
