#!/bin/sh
# A restart with nothing changed writes nothing (R2g; HARDENING.md, the
# common bounded-logging item: state files written only on change).
#
# usage: restart.sh <install dir> <prefix>
#
# Starts hyclone_server (which starts launch_daemon and the system servers)
# on <prefix> for WAIT seconds (default 15), stops it, and does it again;
# then starts it a third time and compares every entry of the prefix after
# the second and the third start: inode, modification and change time (ns),
# size and type. Any change outside the exceptions below fails. The first
# start sets the prefix up (extraction, first boot processing), so the
# comparison is between two starts that should find nothing to do.
#
# Exceptions, each the system's own behaviour:
# - cache/tmp and everything in it: launch_daemon empties it and sets its
#   mode at every start (src/servers/launch/InitTemporaryDirectoryJob.cpp,
#   InitTemporaryDirectoryJob::Execute).
# - var/log and the logs in it: syslog_daemon appends to its log at every
#   start and rotates it at its size limit
#   (src/servers/syslog_daemon/syslog_output.cpp).
# - the change time (only) of boot/home/config/settings/mcp_server:
#   mcp_server chmods its settings directory to 0700 at every start
#   (src/servers/mcp/MCPServer.cpp, SettingsPath), and a chmod sets the
#   change time even with the same mode.
set -u

install=$1
prefix=$2
wait=${WAIT:-15}

work=$(mktemp -d "${TMPDIR:-/tmp}/hcrestart.XXXXXX") || exit 1
chmod 700 "$work"
export HYCLONE_RUNTIME_DIR=$work/h HPREFIX=$prefix HPATH=/boot/system/bin
loader=$install/bin/haiku_loader

stop() {
    kill "$server" 2>/dev/null
    wait "$server" 2>/dev/null
    pkill -f "^$loader " 2>/dev/null
    sleep 1
    pkill -9 -f "^$loader " 2>/dev/null
    sleep 1
}

start() {
    "$install/bin/hyclone_server" --foreground > "$work/server-$1.log" 2>&1 &
    server=$!
    for i in $(seq 3000); do [ -S "$work/h/server.sock" ] && break; sleep 0.1; done
    [ -S "$work/h/server.sock" ] || { cat "$work/server-$1.log"; echo "FAIL: no server"; exit 1; }
    sleep "$wait"
    stop
}

# Inode, mtime and ctime in ns, size, type, path; the exceptions left out.
snapshot() {
    (cd "$prefix" && find . \( -path ./boot/system/cache/tmp -o -path ./boot/system/var/log \) -prune \
        -o -printf '%i %T@ %C@ %s %y %P\n') \
        | awk '$6 == "boot/home/config/settings/mcp_server" { $3 = "-" } { print }' \
        | LC_ALL=C sort -k6 > "$1"
}

trap 'stop; rm -rf "$work"' EXIT
start 1
start 2
snapshot "$work/after-2"
start 3
snapshot "$work/after-3"
entries=$(wc -l < "$work/after-3")
if diff "$work/after-2" "$work/after-3" > "$work/diff"; then
    echo "restart: $entries entries, none changed"
    exit 0
fi
changed=$(grep -c '^>' "$work/diff")
echo "FAIL: $changed of $entries entries changed on a restart with nothing changed:"
# Each changed entry: inode, mtime, ctime, size and type after the second
# start, then after the third.
grep '^[<>]' "$work/diff" | sort -k7 -s | awk '{print "    " $1 " " $2 " " $3 " " $4 " " $5 " " $6 " " $7}' | head -80
grep -a "First boot\|irst boot" "$work/server-3.log" | sed 's/.*_kern_debug_output: //' | head -5
exit 1
