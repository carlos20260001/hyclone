#!/bin/sh
# Security regression tests for hyclone_server (fork fixes F1-F3).
#
# usage: run_security_tests.sh <hyclone_server> <peer_auth_test>
#
# peer_auth_test is the attacker client, built from
# tests/security/peer-auth-test (cargo build -p peer-auth-test).
#
# Runs unprivileged. Every server instance gets its own prefix and runtime
# directory under a fresh temporary directory; nothing outside it is touched.
# The temporary directory must have a short path (Unix socket paths are
# limited to 107 bytes), so TMPDIR should be something like /tmp.

set -u

SERVER=$1
PEER_AUTH_TEST=$2

FAILURES=0
pass() { echo "PASS: $1"; }
fail() { echo "FAIL: $1"; FAILURES=$((FAILURES + 1)); }

WORK=$(mktemp -d "${TMPDIR:-/tmp}/hcsec.XXXXXX") || exit 2
SERVER_PID=
cleanup() {
    [ -n "$SERVER_PID" ] && kill "$SERVER_PID" 2>/dev/null
    rm -rf "$WORK"
}
trap cleanup EXIT INT TERM

mkdir -p "$WORK/prefix"

# start_server <runtime dir>: starts the server in the foreground (in the
# background of this shell) and waits up to 10 s for its socket.
start_server() {
    HPREFIX="$WORK/prefix" HYCLONE_RUNTIME_DIR="$1" \
        "$SERVER" --foreground >"$WORK/server.log" 2>&1 &
    SERVER_PID=$!
    i=0
    while [ $i -lt 100 ]; do
        [ -S "$1/server.sock" ] && return 0
        kill -0 "$SERVER_PID" 2>/dev/null || return 1
        sleep 0.1
        i=$((i + 1))
    done
    return 1
}

stop_server() {
    kill "$SERVER_PID" 2>/dev/null
    wait "$SERVER_PID" 2>/dev/null
    SERVER_PID=
}

# refuses <description> <runtime dir>: the server must exit with its refusal
# status within 10 s instead of serving. Both servers refuse an unsafe
# runtime directory by returning 1 from main: the Rust one ExitCode::FAILURE
# (crates/hyclone-server/src/main.rs, main: RuntimeDir::open, prepare_shm and
# listen), the C++ one "return 1" (hyclone_server/main.cpp, main: after
# server_init_runtime_dir; hyclone_server/sys/linux/server_main.cpp,
# server_main: the socket). Any other status is a crash (134 an abort or a
# panic, 139 a segfault), a missing binary (126, 127) or the timeout (124),
# not a refusal.
REFUSAL_STATUS=1
refuses() {
    HPREFIX="$WORK/prefix" HYCLONE_RUNTIME_DIR="$2" \
        timeout 10 "$SERVER" --foreground >"$WORK/refuse.log" 2>&1
    status=$?
    if [ $status -eq $REFUSAL_STATUS ] && [ ! -S "$2/server.sock" ]; then
        pass "$1"
    else
        fail "$1 (exit status $status)"
        sed 's/^/    /' "$WORK/refuse.log" | tail -5
    fi
}

# --- F1: no capabilities ----------------------------------------------------

# A missing tool or a failing run is a failure, not a skipped check.
if ! command -v getcap >/dev/null 2>&1; then
    fail "the file capabilities cannot be checked: getcap is not installed"
elif ! filecaps=$(getcap "$SERVER" 2>"$WORK/getcap.err"); then
    fail "the file capabilities cannot be checked: getcap failed"
    sed 's/^/    /' "$WORK/getcap.err"
elif [ -z "$filecaps" ]; then
    pass "the server binary has no file capabilities"
else
    fail "the server binary has file capabilities: $filecaps"
fi

# --- F3: the runtime directory ----------------------------------------------

mkdir -m 700 "$WORK/run"
RUN="$WORK/run/hyclone"
if start_server "$RUN"; then
    pass "the server starts unprivileged with a fresh runtime directory"

    caps=$(grep -E '^Cap(Prm|Eff|Amb):' "/proc/$SERVER_PID/status" | awk '{print $2}' | sort -u)
    if [ "$caps" = "0000000000000000" ]; then
        pass "the running server has no permitted, effective or ambient capabilities"
    else
        fail "the running server has capabilities: $caps"
    fi

    [ "$(stat -c %a "$RUN")" = "700" ] \
        && pass "the runtime directory has mode 0700" \
        || fail "the runtime directory has mode $(stat -c %a "$RUN")"
    sockmode=$(stat -c %a "$RUN/server.sock")
    case $sockmode in
        [67]00) pass "the socket gives group and others no access (mode $sockmode)" ;;
        *) fail "the socket has mode $sockmode" ;;
    esac
    [ ! -e "$WORK/prefix/.hyclone.sock" ] && [ ! -e "$WORK/prefix/.hyclone.shm" ] \
        && pass "nothing runtime is created under the prefix" \
        || fail "runtime files were created under the prefix"
    grep -qs " $RUN/shm " /proc/self/mounts \
        && fail "a file system was mounted on the shm directory" \
        || pass "nothing is mounted on the shm directory"

    # --- F2: peer authentication -----------------------------------------------
    echo "--- peer_auth_test"
    if "$PEER_AUTH_TEST" "$RUN/server.sock"; then
        pass "peer authentication tests"
    else
        fail "peer authentication tests"
        sed 's/^/    server: /' "$WORK/server.log" | tail -20
    fi
    echo "---"

    kill -0 "$SERVER_PID" 2>/dev/null \
        && pass "the server survived the hostile clients" \
        || fail "the server died during the hostile clients"
    stop_server
else
    fail "the server starts unprivileged with a fresh runtime directory"
    sed 's/^/    /' "$WORK/server.log" | tail -20
fi

# A symlink as the runtime directory.
mkdir -m 700 "$WORK/run-link" "$WORK/link-target"
ln -s "$WORK/link-target" "$WORK/run-link/hyclone"
refuses "a symlinked runtime directory is refused" "$WORK/run-link/hyclone"
[ -z "$(ls -A "$WORK/link-target")" ] \
    && pass "the symlink target was not used" \
    || fail "files were created in the symlink target"

# A symlink as the shm directory. Upstream emptied whatever it pointed to.
mkdir -m 700 "$WORK/run-shm" "$WORK/run-shm/hyclone" "$WORK/shm-target"
echo keep >"$WORK/shm-target/precious"
ln -s "$WORK/shm-target" "$WORK/run-shm/hyclone/shm"
refuses "a symlinked shm directory is refused" "$WORK/run-shm/hyclone"
[ -f "$WORK/shm-target/precious" ] \
    && pass "the shm symlink target was not emptied" \
    || fail "the shm symlink target was emptied"

# A runtime directory that others can enter.
mkdir -m 700 "$WORK/run-mode"
mkdir -m 755 "$WORK/run-mode/hyclone"
refuses "a runtime directory with mode 0755 is refused" "$WORK/run-mode/hyclone"

# Something other than a socket where the socket goes.
mkdir -m 700 "$WORK/run-file" "$WORK/run-file/hyclone"
echo keep >"$WORK/run-file/hyclone/server.sock"
refuses "a non-socket file at the socket path is refused" "$WORK/run-file/hyclone"
[ "$(cat "$WORK/run-file/hyclone/server.sock" 2>/dev/null)" = keep ] \
    && pass "the file at the socket path was not removed" \
    || fail "the file at the socket path was removed"

# The binary does not call mount(2) and friends at all.
# nm's output goes to a file first, so that a failing nm is not read as
# "no mount functions".
if ! command -v nm >/dev/null 2>&1; then
    fail "the imports cannot be checked: nm is not installed"
elif ! nm -D --undefined-only "$SERVER" >"$WORK/imports" 2>"$WORK/nm.err"; then
    fail "the imports cannot be checked: nm failed"
    sed 's/^/    /' "$WORK/nm.err"
elif grep -Eq ' (mount|umount|umount2|fsopen|fsmount|move_mount)(@|$)' "$WORK/imports"; then
    fail "the server binary imports mount functions"
else
    pass "the server binary imports no mount functions"
fi

echo
if [ $FAILURES -eq 0 ]; then
    echo "ALL SECURITY TESTS PASSED"
    exit 0
fi
echo "$FAILURES SECURITY TEST(S) FAILED"
exit 1
