#!/bin/sh
# G1 (docs/goals/specs/G1-system-servers.md): the system servers start under
# HyClone and keep running.
#
# usage: system_servers.sh <install dir> <prefix>
#
# Starts hyclone_server (which starts launch_daemon) on <prefix>, then for
# DURATION seconds (default 60) checks that registrar and the other services
# launch_daemon starts are in the roster. Then starts app_server with a
# remote screen target and checks that it stays up and listens.
#
# app_server's remote screen listens on TCP 10901 on every interface, without
# authentication, so that part runs only inside a private network namespace:
# this script re-runs itself under "unshare --net" (as the user, or through
# "sudo -n" and setpriv), and skips app_server if neither works.
set -u

install=$1
prefix=$2
duration=${DURATION:-60}

if [ "${HYCLONE_IN_NETNS:-}" = "" ]; then
    export HYCLONE_IN_NETNS=no
    if unshare --user --map-current-user --net true 2>/dev/null; then
        HYCLONE_IN_NETNS=yes exec unshare --user --map-current-user --net sh "$0" "$@"
    elif sudo -n unshare --net true 2>/dev/null && command -v setpriv >/dev/null; then
        exec sudo -n --preserve-env=DURATION unshare --net \
            setpriv --reuid="$(id -u)" --regid="$(id -g)" --init-groups \
            env HYCLONE_IN_NETNS=yes HOME="$HOME" PATH="$PATH" sh "$0" "$@"
    fi
fi

failures=0
fail() { echo "FAIL: $*"; failures=$((failures + 1)); }

work=$(mktemp -d "${TMPDIR:-/tmp}/hcg1.XXXXXX") || exit 1
chmod 700 "$work"
export HYCLONE_RUNTIME_DIR=$work/h HPREFIX=$prefix HPATH=/boot/system/bin
if [ "$HYCLONE_IN_NETNS" = yes ]; then
    ip link set lo up 2>/dev/null
    # The whole session uses the remote screen. A client that asks app_server
    # for a desktop without it gets one with no screen, and app_server then
    # crashes in the system's own code (~Desktop leaves the font generation
    # pointer dangling; see the G1 spec).
    export TARGET_SCREEN=10901
fi
loader=$install/bin/haiku_loader

guest() {
    # Output through a file: guest children can keep a pipe open.
    timeout "${2:-30}" "$loader" /boot/system/bin/bash -c "$1" > "$work/guest.out" 2>&1 < /dev/null
    status=$?
    cat "$work/guest.out"
    return $status
}

cleanup() {
    [ -n "${server:-}" ] && kill "$server" 2>/dev/null
    pkill -f "^$loader " 2>/dev/null
    sleep 1
    pkill -9 -f "^$loader " 2>/dev/null
    rm -rf "$work"
}
trap cleanup EXIT

"$install/bin/hyclone_server" --foreground > "$work/server.log" 2>&1 &
server=$!
# The first start on a fresh prefix extracts every package before it listens.
for i in $(seq 1800); do [ -S "$work/h/server.sock" ] && break; sleep 0.1; done
[ -S "$work/h/server.sock" ] || { cat "$work/server.log"; echo "FAIL: no server"; exit 1; }

# The services launch_daemon starts from boot/system/data/launch/system that
# work under HyClone, by signature. registrar is not in its own roster:
# "roster" answering at all shows it runs.
expected="debug_server package_daemon SystemLogger mount_server"

check_roster() {
    roster=$(guest roster) || { fail "roster at $1 (registrar): $(echo "$roster" | tail -1)"; return; }
    for name in $expected; do
        echo "$roster" | grep -qi "x-vnd\.haiku-$name)" || fail "$name not in the roster at $1"
    done
}

sleep 10
check_roster "10 s"
elapsed=10
while [ $elapsed -lt "$duration" ]; do
    sleep 10
    elapsed=$((elapsed + 10))
done
check_roster "${elapsed} s"
echo "roster after ${elapsed} s:"
echo "$roster" | sed 's/^/    /'

if [ "$HYCLONE_IN_NETNS" = yes ]; then
    timeout $((duration + 150)) "$loader" /boot/system/servers/app_server \
        > "$work/app_server.log" 2>&1 < /dev/null &
    app_server=$!
    # A client: app_server makes a desktop on the remote screen when one asks
    # (the first start scans every font first, so allow time).
    sleep 10
    mode=$(guest screenmode 120)
    echo "screenmode: $mode"
    echo "$mode" | grep -q "Resolution: 640 480" || fail "screenmode does not report the remote screen (640 x 480)"
    sleep "$duration"
    if kill -0 "$app_server" 2>/dev/null; then
        # 10901 is 2A95; state 0A is LISTEN.
        awk 'NR > 1 && $4 == "0A" { print $2 }' /proc/net/tcp /proc/net/tcp6 2>/dev/null \
            | grep -qi ':2A95$' || fail "app_server does not listen on 10901"
        echo "app_server up after ${duration} s"
    else
        wait "$app_server"
        fail "app_server exited ($?) within ${duration} s: $(tail -3 "$work/app_server.log")"
    fi
else
    echo "SKIP: app_server (no private network namespace available)"
fi

if grep -a -q "fatal stub" "$work/server.log"; then
    fail "a fatal stub was hit"
fi
grep -a "Launching .* failed" "$work/server.log" | sed 's/.*_kern_debug_output: /launch_daemon: /' | sort -u
if grep -a -q "Launching x-vnd.haiku-registrar failed\|Launching init" "$work/server.log"; then
    fail "launch_daemon could not start registrar or its init jobs"
fi
echo "unimplemented syscalls seen:"
grep -a -o "unimplemented syscall _kern_[a-z_]*" "$work/server.log" | sort | uniq -c | sed 's/^/    /'

if ! kill -0 "$server" 2>/dev/null; then
    wait "$server"
    fail "hyclone_server exited during the run (status $?)"
fi
# KEEP_LOG=<file> keeps the whole server log.
[ -n "${KEEP_LOG:-}" ] && cp "$work/server.log" "$KEEP_LOG"
if [ $failures -ne 0 ]; then
    echo "--- end of the server log:"
    grep -av "^\(Preinstalled\|Keeping\|Installing\) package" "$work/server.log" | tail -40
fi
echo "$failures failure(s)"
[ $failures -eq 0 ]
