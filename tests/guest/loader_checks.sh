#!/bin/sh
# The Rust loader's guest checks (tests/guest/programs/loader.c).
#
# usage: loader_checks.sh <system tree> <system build dir> <install dir> <prefix>
#
# Builds the program with the guest cross-toolchain as
# tests/guest/kernel/build.sh builds the kernel tests, copies it into the
# prefix, starts the installed server on it and runs the program under the
# installed haiku_loader. Prints the program's output; exits as it does.
set -eu
SRC=$(realpath "$1")
BUILD=$(realpath "$2")
INSTALL=$(realpath "$3")
PREFIX=$(realpath "$4")
ARCH=${HYCLONE_ARCH:-x86_64}
HERE=$(dirname "$(realpath "$0")")
CROSS=$BUILD/cross-tools-$ARCH/bin/$ARCH-unknown-haiku
REL=$BUILD/objects/haiku/$ARCH/release
H=$SRC/headers
work=$(mktemp -d "${TMPDIR:-/tmp}/lchecks.XXXXXX")
trap 'kill "${server:-0}" 2>/dev/null || true; rm -rf "$work"' EXIT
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
"$INSTALL/bin/hyclone_server" --foreground > "$work/server.log" 2>&1 &
server=$!
for i in $(seq 300); do [ -S "$HYCLONE_RUNTIME_DIR/server.sock" ] && break; sleep 0.1; done
timeout 120 "$INSTALL/bin/haiku_loader" /boot/home/loader_checks
