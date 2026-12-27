#!/bin/sh
# Builds the guest objects HyClone links against, from a pinned system tree
# and a pinned buildtools tree, then exports them with a manifest.
#
# usage: build-objects.sh <system source> <buildtools source> <build dir> <export dir>
#
# Meant to run inside the image from tools/airos-objects/Containerfile. The
# sources are never modified, except that jam is built inside buildtools/jam
# as the system tree's documentation prescribes. Every output goes to the build
# directory or the export directory.
#
# Network: the cross-toolchain needs none; the jam build downloads the
# bootstrap build packages (gcc_syslibs and others) named by the system tree.

set -eu

# Every path is made absolute before anything changes directory: the export
# happens after `cd "$BUILD"`.
SRC=$(realpath "$1")
BUILDTOOLS=$(realpath "$2")
mkdir -p "$3"
BUILD=$(realpath "$3")
EXPORT=$(realpath -m "$4")
ARCH=${HYCLONE_ARCH:-x86_64}
JOBS=${JOBS:-$(nproc)}

SCRIPT_DIR=$(dirname "$(realpath "$0")")

echo "== source:     $SRC ($(git -C "$SRC" rev-parse HEAD 2>/dev/null || echo 'no git'))"
echo "== buildtools: $BUILDTOOLS ($(git -C "$BUILDTOOLS" rev-parse HEAD 2>/dev/null || echo 'no git'))"
echo "== build dir:  $BUILD"
echo "== arch: $ARCH, jobs: $JOBS"

if [ ! -x "$BUILDTOOLS/jam/jam0" ]; then
    echo "== building jam"
    make -C "$BUILDTOOLS/jam" -j"$JOBS"
fi
JAM=$BUILDTOOLS/jam/jam0

cd "$BUILD"
if [ ! -f "$BUILD/build/BuildConfig" ]; then
    echo "== configure and cross-toolchain ($(date -u +%FT%TZ))"
    "$SRC/configure" --cross-tools-source "$BUILDTOOLS" \
        --build-cross-tools "$ARCH" -j"$JOBS"
fi

echo "== jam ($(date -u +%FT%TZ))"
# The glue objects (start_dyn.o, init_term_dyn.o, crti.o, crtn.o) are what
# the guest test programs link with (tests/guest/kernel/build.sh). They are
# built one by one: the glue_common.o merge target does not link (its
# init_term_dyn.o and haiku_version_glue.o define the same version symbols).
# The arch directory equals the packaging arch on x86_64, the only arch CI
# builds.
"$JAM" -q -j"$JOBS" libroot.so runtime_loader kernel_core.o "<build>fs_shell.a" \
    "<src!system!glue!$ARCH>start_dyn.o" "<src!system!glue!$ARCH>init_term_dyn.o" \
    "<src!system!glue!arch!$ARCH!$ARCH>crti.o" "<src!system!glue!arch!$ARCH!$ARCH>crtn.o"

echo "== export ($(date -u +%FT%TZ))"
"$SCRIPT_DIR/export-objects.sh" "$SRC" "$BUILDTOOLS" "$BUILD" "$EXPORT"
echo "== done ($(date -u +%FT%TZ))"
