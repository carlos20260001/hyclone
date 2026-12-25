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
#
# A start counts as ready when the new server has printed its "listening in"
# line, not when a socket exists: the previous server's socket stays in the
# runtime directory after it is stopped, so it would make every start after
# the first look ready at once. A server that exits before it is ready, or
# that is not still running when it is stopped (its status must be 143, the
# TERM sent here), fails the test.
#
# On any FAIL the evidence is kept in $RESTART_FAILURES/<run>/ (default
# $TMPDIR/restart-failures; <run> is the start time and the script's pid),
# and the FAIL line names it: every server-N.log (each cut at 256 KiB), the
# start that failed, the server's exit status, `ls -la` of the runtime
# directory and, for a changed prefix, the comparison. Nothing is kept when
# the test passes.
set -u

install=$1
prefix=$2
wait=${WAIT:-15}

work=$(mktemp -d "${TMPDIR:-/tmp}/hcrestart.XXXXXX") || exit 1
chmod 700 "$work"
export HYCLONE_RUNTIME_DIR=$work/h HPREFIX=$prefix HPATH=/boot/system/bin
loader=$install/bin/haiku_loader
evidence_root=${RESTART_FAILURES:-${TMPDIR:-/tmp}/restart-failures}
evidence_cap=262144
server=
current=0
server_status=none

# stop: ends the server with TERM and records its exit status (143 when it
# was still running), then the guest processes it started.
stop() {
    if [ -n "$server" ]; then
        kill "$server" 2>/dev/null
        server_status=0
        wait "$server" 2>/dev/null || server_status=$?
        server=
    fi
    pkill -f "^$loader " 2>/dev/null
    sleep 1
    pkill -9 -f "^$loader " 2>/dev/null
    sleep 1
}

# fail <message>: keeps the evidence, prints the message with its place, and
# ends the test.
fail() {
    [ -n "$server" ] && stop
    dir=$evidence_root/$(date +%Y%m%d-%H%M%S)-$$
    if mkdir -p "$dir"; then
        for log in "$work"/server-*.log; do
            [ -f "$log" ] && head -c "$evidence_cap" "$log" > "$dir/$(basename "$log")"
        done
        {
            echo "failure: $1"
            echo "start: $current"
            echo "server exit status: $server_status"
        } > "$dir/failure.txt"
        ls -la "$work/h" "$work/h/shm" "$work/h/ramfs" > "$dir/runtime-dir.txt" 2>&1
        [ -f "$work/diff" ] && head -c "$evidence_cap" "$work/diff" > "$dir/prefix-diff.txt"
        echo "FAIL: $1 (start $current; evidence: $dir)"
    else
        echo "FAIL: $1 (start $current; evidence not kept: cannot create $dir)"
    fi
    exit 1
}

start() {
    current=$1
    server_status=none
    log=$work/server-$1.log
    "$install/bin/hyclone_server" --foreground > "$log" 2>&1 &
    server=$!
    i=0
    while ! grep -q "listening in" "$log" && [ $i -lt 3000 ]; do
        if ! kill -0 "$server" 2>/dev/null; then
            server_status=0
            wait "$server" || server_status=$?
            server=
            fail "the server exited before it was ready (status $server_status)"
        fi
        sleep 0.1
        i=$((i + 1))
    done
    grep -q "listening in" "$log" || fail "no server (not ready in 300 s)"
    [ -S "$work/h/server.sock" ] || fail "the server is ready but $work/h/server.sock is not a socket"
    sleep "$wait"
    stop
    [ "$server_status" = 143 ] || fail "the server was not running when it was stopped (status $server_status, not 143)"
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
echo "$changed of $entries entries changed on a restart with nothing changed:"
# Each changed entry: inode, mtime, ctime, size and type after the second
# start, then after the third.
grep '^[<>]' "$work/diff" | sort -k7 -s | awk '{print "    " $1 " " $2 " " $3 " " $4 " " $5 " " $6 " " $7}' | head -80
grep -a "First boot\|irst boot" "$work/server-3.log" | sed 's/.*_kern_debug_output: //' | head -5
fail "$changed of $entries entries changed on a restart with nothing changed"
