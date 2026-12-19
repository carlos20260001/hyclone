#!/bin/sh
# Compile the icon library's real flat icon reader (FlatIconImporter,
# FlatIconFormat, LittleEndianBuffer, PathCommandQueue) against the stand-in
# headers in stubs/, inside the build image with no network, load
# hyclone.hvif with it, and compare what it read with make_hvif.py --dump.
#
# usage: run.sh [ICON_LIBRARY_DIR] [IMAGE]
set -eu
here=$(cd "$(dirname "$0")" && pwd)
icon_dir=${1:-$HOME/github/hyclone-deps/airos/src/libs/icon}
image=${2:-localhost/hyclone-objects-env}
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT

podman run --rm --network=none --userns=keep-id \
	-v "$icon_dir":/icon:ro -v "$here/..":/work:ro -v "$out":/out \
	"$image" sh -c '
		set -e
		g++ --version | head -n 1
		g++ -std=c++17 -O1 -Wall -Wno-unused-parameter -Wno-multichar \
			-I/work/cpp-check/stubs -I/icon -I/icon/flat_icon \
			/work/cpp-check/dump_hvif.cpp \
			/icon/flat_icon/FlatIconImporter.cpp \
			/icon/flat_icon/FlatIconFormat.cpp \
			/icon/flat_icon/LittleEndianBuffer.cpp \
			/icon/flat_icon/PathCommandQueue.cpp \
			-o /out/dump_hvif
		/out/dump_hvif /work/hyclone.hvif > /out/cpp.txt'
python3 -I "$here/../make_hvif.py" --dump > "$out/py.txt"
if diff -u "$out/py.txt" "$out/cpp.txt"; then
	echo "C++ importer and make_hvif.py read the same icon" \
		"($(wc -l < "$out/cpp.txt") lines)"
else
	echo "C++ importer and make_hvif.py DISAGREE" >&2
	exit 1
fi
