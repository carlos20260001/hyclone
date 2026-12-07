#!/bin/bash
# Exports the guest objects HyClone links against from a finished system
# build into a directory of their own, with a manifest.
#
# usage: export-objects.sh <system source> <buildtools source> <build dir> <export dir>
#
# Replaces copy_objects.sh, which cloned and built the system tree on demand
# and copied the objects into HyClone's own source tree. The layout of the
# export directory mirrors the paths copy_objects.sh used, relative to the
# HyClone source root, so CMake finds each file under
# ${HYCLONE_HAIKU_OBJECTS}/<the same relative path>.
#
# MANIFEST records the source and buildtools commits and the sha256 of every
# exported file; CMake refuses an export whose files do not match it.

set -euo pipefail
shopt -s globstar nullglob

SRC=$(realpath "$1")
BUILDTOOLS=$(realpath "$2")
BUILD=$(realpath "$3")
EXPORT=$(realpath -m "$4")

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
refuse_output "$EXPORT"
ARCH=${HYCLONE_ARCH:-x86_64}
case $ARCH in
    arm64) UNIX_ARCH=aarch64 ;;
    *) UNIX_ARCH=$ARCH ;;
esac

REL=$BUILD/objects/haiku/$ARCH/release/system
RUNTIME_LOADER=$REL/runtime_loader
LIBROOT=$REL/libroot
GLUE=$REL/glue
SYSLIBS=$(echo "$BUILD"/build_packages/gcc_syslibs-*"$ARCH")/lib
SYSLIBS_DEVEL=$(echo "$BUILD"/build_packages/gcc_syslibs_devel*"$ARCH")/develop/lib
GLUE_GCC=$(echo "$BUILD/cross-tools-$ARCH"/lib64/gcc/"$UNIX_ARCH"-unknown-haiku/*)
if [ ! -f "$GLUE_GCC/crtbeginS.o" ]; then
    GLUE_GCC=$(echo "$BUILD/cross-tools-$ARCH"/lib/gcc/"$UNIX_ARCH"-unknown-haiku/*)
fi

rm -rf "$EXPORT"
mkdir -p "$EXPORT"

# put <destination dir relative to the export> <files...>
put() {
    local dest=$EXPORT/$1
    shift
    if [ $# -eq 0 ]; then
        echo "export-objects: nothing matched for $dest" >&2
        exit 1
    fi
    mkdir -p "$dest"
    cp -p "$@" "$dest/"
}

put runtime_loader "$RUNTIME_LOADER/arch/$ARCH"/*.a
put runtime_loader "$RUNTIME_LOADER"/*.a
put runtime_loader "$RUNTIME_LOADER"/*.o
put runtime_loader "$SYSLIBS_DEVEL"/*-kernel.a
put libroot/posix "$LIBROOT"/posix/posix*.o
put libroot/posix "$LIBROOT"/posix/**/posix*.o
put libroot/posix/signal "$LIBROOT"/posix/signal/*.o
put libroot/posix/stdlib "$LIBROOT"/posix/stdlib/*.o
put "libroot/os/arch/$ARCH" "$LIBROOT/os/arch/$ARCH"/*.o
put libroot/os "$LIBROOT"/os/*.o
put libroot "$LIBROOT/libroot_init.o"
put libroot "$SYSLIBS_DEVEL"/*.a
put libroot "$SYSLIBS/libgcc_s.so.1"
put libroot "$GLUE/init_term_dyn.o"
put libroot "$GLUE/arch/$ARCH/crti.o" "$GLUE/arch/$ARCH/crtn.o"
put libroot "$GLUE_GCC/crtbeginS.o" "$GLUE_GCC/crtendS.o"
put libhyclonefs/haiku_include/fs_shell "$SRC"/src/tools/fs_shell/*.h
put libhyclonefs/haiku_include/private/fs_shell "$SRC"/headers/private/fs_shell/*.h
put monika/dispatcher "$REL/kernel/syscalls.o"

{
    echo "format 1"
    echo "arch $ARCH"
    echo "source $(git -C "$SRC" rev-parse HEAD)"
    echo "buildtools $(git -C "$BUILDTOOLS" rev-parse HEAD)"
    echo "compiler $("$BUILD/cross-tools-$ARCH/bin/$UNIX_ARCH-unknown-haiku-gcc" -dumpfullversion)"
    cd "$EXPORT"
    find . -type f ! -name MANIFEST ! -name MANIFEST.tmp -printf '%P\n' | LC_ALL=C sort | while read -r f; do
        echo "file $(sha256sum "$f" | cut -d' ' -f1) $f"
    done
} >"$EXPORT/MANIFEST.tmp"
mv "$EXPORT/MANIFEST.tmp" "$EXPORT/MANIFEST"

echo "export-objects: $(grep -c '^file ' "$EXPORT/MANIFEST") files in $EXPORT"
