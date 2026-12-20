#!/bin/sh
# Builds the system's own userland kernel tests (src/tests/system/kernel in
# the pinned system tree) as guest programs, for tests/guest/kernel_behaviour.sh.
#
# usage: build.sh <system source> <system build dir> <output dir>
#
# <system source> is the tree named by tools/airos-objects/pins.env
# (SOURCE_COMMIT); its test sources are compiled in place, never copied.
# <system build dir> is the build tree of tools/airos-objects/build-objects.sh
# (generated.x86_64): its cross-toolchain, glue objects, libroot.so and the
# gcc_syslibs bootstrap package. libnetwork.so (for syscall_restart_test) and
# libbe.so (for lock_node_test) are taken from it when present, else built
# with jam when JAM names jam0 (CI's object build only builds libroot.so);
# a test whose library is missing is skipped with a message.
#
# Meant to run inside the image from tools/airos-objects/Containerfile
# (localhost/hyclone-objects-env). Every output goes to <output dir>/bin;
# object files go to a temporary directory that is deleted.
set -eu

SRC=$(realpath "$1")
BUILD=$(realpath "$2")
mkdir -p "$3"
OUT=$(realpath "$3")
ARCH=${HYCLONE_ARCH:-x86_64}
HERE=$(dirname "$(realpath "$0")")

. "$HERE/../../../tools/airos-objects/pins.env"
commit=$(git -C "$SRC" rev-parse HEAD 2>/dev/null || echo unknown)
if [ "$commit" != "$SOURCE_COMMIT" ]; then
    echo "build.sh: $SRC is at $commit, pins.env names $SOURCE_COMMIT" >&2
    [ "${ALLOW_OTHER_SOURCE:-}" = 1 ] || exit 1
fi

CROSS=$BUILD/cross-tools-$ARCH/bin/$ARCH-unknown-haiku
REL=$BUILD/objects/haiku/$ARCH/release
SYSLIBS=$(echo "$BUILD"/build_packages/gcc_syslibs-*"$ARCH")/lib
TESTS=$SRC/src/tests/system/kernel
H=$SRC/headers

for f in "$CROSS-gcc" "$REL/system/libroot/libroot.so" "$REL/system/glue/start_dyn.o" \
        "$REL/system/glue/init_term_dyn.o" "$REL/system/glue/arch/$ARCH/crti.o" \
        "$REL/system/glue/arch/$ARCH/crtn.o" "$SYSLIBS/libstdc++.so"; do
    [ -e "$f" ] || { echo "build.sh: missing $f" >&2; exit 1; }
done

# Libraries jam builds on demand (not part of CI's object build).
jam_lib() { # <name> <path relative to $REL>
    [ -f "$REL/$2" ] && return 0
    [ -n "${JAM:-}" ] || return 1
    echo "== jam $1"
    (cd "$BUILD" && "$JAM" -q "$1") > /dev/null 2>&1 || return 1
    [ -f "$REL/$2" ]
}

work=$(mktemp -d "${TMPDIR:-/tmp}/kbuild.XXXXXX")
trap 'rm -rf "$work"' EXIT

# The gcc driver finds crti.o, crtbeginS.o, start_dyn.o, init_term_dyn.o,
# crtendS.o and crtn.o by -B; the libraries by -L. Links go to $work/lib
# only, so nothing else in the build tree is picked up.
mkdir -p "$work/glue" "$work/lib" "$OUT/bin"
for f in start_dyn.o init_term_dyn.o arch/$ARCH/crti.o arch/$ARCH/crtn.o; do
    ln -s "$REL/system/glue/$f" "$work/glue/"
done
ln -s "$REL/system/libroot/libroot.so" "$work/lib/"
ln -s "$SYSLIBS/libstdc++.so" "$work/lib/"
jam_lib libnetwork.so system/libnetwork/libnetwork.so \
    && ln -s "$REL/system/libnetwork/libnetwork.so" "$work/lib/"
jam_lib libbe.so kits/libbe.so && ln -s "$REL/kits/libbe.so" "$work/lib/"

# The jam include order (build/jam/HeadersRules, FStandardHeaders): glibc,
# posix, gcc, headers, the public OS headers, private; then the private
# kernel and system headers the tests' Jamfiles ask for.
os=""
for d in add-ons add-ons/file_system add-ons/graphics add-ons/input_server \
        add-ons/registrar add-ons/screen_saver add-ons/tracker app device \
        drivers game interface kernel locale media mail midi midi2 net \
        storage support translation; do
    os="$os -I$H/os/$d"
done
gccinc=$(dirname "$("$CROSS-gcc" -print-libgcc-file-name)")/include
cxxinc=$(dirname "$CROSS")/../$ARCH-unknown-haiku/include/c++/$("$CROSS-gcc" -dumpversion)
common="-nostdinc -I$H/glibc -I$H/posix -I$gccinc -I$gccinc-fixed -I$H -I$H/os $os -I$H/private \
 -I$H/private/kernel -I$H/private/libroot -I$H/private/shared -I$H/private/system \
 -I$H/private/system/arch/$ARCH -I$H/private/kernel/arch/$ARCH \
 -I$H/private/kernel/boot/platform/efi -DARCH_$ARCH \
 -O2 -fno-strict-aliasing -fno-delete-null-pointer-checks -fno-builtin-fork \
 -fno-builtin-vfork -w"
cxx="-fpermissive -I$cxxinc -I$cxxinc/$ARCH-unknown-haiku -I$cxxinc/backward"

# liblinebuf.so (this repository's own source, linebuf.c) makes standard
# output line-buffered, so that a test killed at its timeout has written what
# it printed. Every test is linked with it (a DT_NEEDED entry, found through
# the run path /boot/home/kernel-tests, where the runner puts the binaries):
# LD_PRELOAD would reach the host's dynamic loader too, through the loader
# processes' environment.
b=$OUT/bin/liblinebuf.so
if [ ! -f "$b" ] || [ "$HERE/linebuf.c" -nt "$b" ] || [ "$0" -nt "$b" ]; then
    $CROSS-gcc $common -fPIC -shared -Wl,-soname=liblinebuf.so -B"$work/glue/" -L"$work/lib" \
        -o "$b" "$HERE/linebuf.c" || { echo "FAIL liblinebuf.so"; exit 1; }
fi
ln -s "$b" "$work/lib/"
linebuf="-llinebuf -Wl,-rpath,/boot/home/kernel-tests"

# name, source (relative to src/tests/system/kernel), extra libraries:
# the runnable tests of docs/tests/kernel-behaviour.md.
built=0 skipped=0 failed=0
while read -r name source libs; do
    case $name in ''|'#'*) continue ;; esac
    s=$TESTS/$source
    b=$OUT/bin/$name
    if [ -f "$b" ] && [ "$b" -nt "$s" ] && [ "$b" -nt "$0" ] && [ "$b" -nt "$OUT/bin/liblinebuf.so" ]; then
        continue
    fi
    missing=""
    for l in $libs; do
        case $l in -l*) [ -e "$work/lib/lib${l#-l}.so" ] || missing="$missing lib${l#-l}.so" ;; esac
    done
    if [ -n "$missing" ]; then
        echo "SKIP $name: no$missing"
        skipped=$((skipped + 1))
        continue
    fi
    case $source in
        *.c) cc="$CROSS-gcc -std=gnu2x $common" ;;
        *) cc="$CROSS-g++ $cxx $common" ;;
    esac
    # The Haiku link spec makes executables shared objects started by
    # start_dyn.o; libroot is linked by the driver's default -lroot.
    if $cc -B"$work/glue/" -L"$work/lib" -o "$work/$name" "$s" $libs $linebuf \
            > "$work/$name.log" 2>&1; then
        mv "$work/$name" "$b"
        built=$((built + 1))
    else
        echo "FAIL $name:"
        head -c 4096 "$work/$name.log"
        failed=$((failed + 1))
    fi
done < "$HERE/tests.list"
echo "built $built, skipped $skipped, failed $failed; binaries in $OUT/bin"
[ $failed -eq 0 ]
