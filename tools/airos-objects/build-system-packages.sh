#!/bin/sh
# Builds the system packages for the prefix from the same pinned tree and
# build directory as the guest objects (build-objects.sh), so the prefix's
# system package and HyClone's objects always come from one commit.
#
# usage: SOURCE_REVISION=<revision> build-system-packages.sh <system source> <buildtools source> <build dir> <output dir>
#
# Run build-objects.sh first: it configures the build directory and builds the
# cross-toolchain. The output directory receives the packages and a SHA256SUMS
# file; pass each package to hyclone-rootfs with --local NAME=PATH.

set -eu

SRC=$(realpath "$1")
BUILDTOOLS=$(realpath "$2")
BUILD=$(realpath "$3")
OUT=$(realpath -m "$4")

# refuse_output <dir>: an output directory is deleted and recreated, so it must
# not be the source or build tree, or anything inside or above them.
refuse_output() {
    for tree in "$SRC" "$BUILD"; do
        case "$1/" in
            "$tree"/*) echo "$(basename "$0"): refusing to write output inside $tree" >&2; exit 1 ;;
        esac
        case "$tree/" in
            "$1"/*) echo "$(basename "$0"): refusing to write output above $tree" >&2; exit 1 ;;
        esac
    done
    if [ "$1" = / ] || [ "$1" = "${HOME:-/}" ]; then
        echo "$(basename "$0"): refusing to use $1 as an output directory" >&2
        exit 1
    fi
}
refuse_output "$OUT"
ARCH=${HYCLONE_ARCH:-x86_64}
JOBS=${JOBS:-$(nproc)}
PACKAGES=${HYCLONE_SYSTEM_PACKAGES:-"haiku haiku_datatranslators"}
# A pinned checkout has no tags, so the revision name must be given
# (SOURCE_REVISION in pins.env).
REVISION=${SOURCE_REVISION:?set SOURCE_REVISION (see pins.env)}
JAM=$BUILDTOOLS/jam/jam0

if [ ! -f "$BUILD/build/BuildConfig" ] || [ ! -x "$JAM" ]; then
    echo "build-system-packages: run build-objects.sh first" >&2
    exit 1
fi

targets=""
for p in $PACKAGES; do
    targets="$targets $p.hpkg"
done

echo "== source: $(git -C "$SRC" rev-parse HEAD), packages:$targets ($(date -u +%FT%TZ))"
cd "$BUILD"
"$JAM" -q -j"$JOBS" -sHAIKU_REVISION="$REVISION" $targets

rm -rf "$OUT"
mkdir -p "$OUT"
for p in $PACKAGES; do
    found=$(find "$BUILD/objects/haiku/$ARCH/packaging/packages" -maxdepth 1 -name "$p.hpkg" -print -quit)
    if [ -z "$found" ]; then
        echo "build-system-packages: $p.hpkg was not built" >&2
        exit 1
    fi
    cp -p "$found" "$OUT/"
done
{
    echo "# source $(git -C "$SRC" rev-parse HEAD) ($REVISION)"
    (cd "$OUT" && sha256sum ./*.hpkg)
} >"$OUT/SHA256SUMS"
cat "$OUT/SHA256SUMS"
echo "== done ($(date -u +%FT%TZ))"
