#!/bin/sh
# The system's own userland kernel tests, run as guest programs against one
# installed server, each compared with the kernel's behaviour
# (docs/tests/kernel-behaviour.md says where each expectation comes from).
#
# usage: kernel_behaviour.sh <install dir> <prefix> [test ...]
#
# <prefix> is used as it is (a copy, when it must stay untouched): the test
# binaries are copied to boot/home/kernel-tests in it, and the tests write in
# its /tmp. The binaries come from KTESTS/bin (built by tests/guest/kernel/
# build.sh); when one is missing and SYSTEM_SRC and SYSTEM_BUILD name the
# pinned system tree and its build tree, build.sh runs first.
#
# Prints one line per test: test, expected (the kernel's behaviour), observed,
# PASS/FAIL/TIMEOUT/MISSING. MISSING is a failure where the server logged a
# stub or unimplemented call during the test (the calls are named). Exits 1
# when any result is not PASS.
#
# Output is bounded: each test's output is captured through a pseudo-terminal
# (so a killed test keeps what it printed) and only its first 64 KiB are kept,
# with a count of the bytes dropped; the server log is cut at 16 MiB. SHOW=1
# prints each test's captured output.
#
# A row that does not pass keeps its evidence in
# $KB_FAILURES/<run>/<n>-<test>/ (KB_FAILURES defaults to
# $TMPDIR/kb-failures; <run> is the start time and the script's pid; <n> the
# row's number), and its line names the directory: the test's output
# (output.txt), the server log written during the row (server.log), and the
# row's status and line (row.txt). Each file is cut at 256 KiB, and at most 64
# rows are kept per run; passing rows write nothing. Everything else is
# written in a temporary directory (on tmpfs where available), which is
# deleted at the end.
set -u

install=$1
prefix=$2
shift 2
here=$(dirname "$(realpath "$0")")
ktests=${KTESTS:-$here/../../kernel-tests}
cap=65536
evidence_root=${KB_FAILURES:-${TMPDIR:-/tmp}/kb-failures}/$(date +%Y%m%d-%H%M%S)-$$
evidence_cap=262144
evidence_rows=64

if [ -n "${SYSTEM_SRC:-}" ] && [ -n "${SYSTEM_BUILD:-}" ]; then
    sh "$here/kernel/build.sh" "$SYSTEM_SRC" "$SYSTEM_BUILD" "$ktests" || exit 1
fi

if [ -d /dev/shm ] && [ -w /dev/shm ]; then scratch=/dev/shm; else scratch=${TMPDIR:-/tmp}; fi
work=$(mktemp -d "$scratch/kbeh.XXXXXX") || exit 1
chmod 700 "$work"
export HYCLONE_RUNTIME_DIR=$work/h HPREFIX=$prefix HPATH=/boot/system/bin
loader=$install/bin/haiku_loader
B=/boot/home/kernel-tests

cleanup() {
    [ -n "${server:-}" ] && kill "$server" 2>/dev/null
    pkill -f "^$loader " 2>/dev/null
    sleep 1
    pkill -9 -f "^$loader " 2>/dev/null
    rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

mkdir -p "$prefix/boot/home/kernel-tests" "$prefix/tmp" || exit 1
for name in liblinebuf.so $(awk '!/^#/ && NF { print $1 }' "$here/kernel/tests.list"); do
    [ -f "$ktests/bin/$name" ] || { echo "missing $ktests/bin/$name (build with tests/guest/kernel/build.sh)"; exit 1; }
    cp "$ktests/bin/$name" "$prefix/boot/home/kernel-tests/" || exit 1
done

# The server, its log bounded: a reader that keeps the first 16 MiB and
# drains the rest, so the server never blocks or gets SIGPIPE. dd writes
# each read as it comes (head would hold it in a buffer), so the log a row
# sees ends where the server is.
mkfifo "$work/server.fifo"
{ dd bs=65536 count=16777216 iflag=count_bytes status=none > "$work/server.log"; cat > /dev/null; } < "$work/server.fifo" &
"$install/bin/hyclone_server" --foreground > "$work/server.fifo" 2>&1 &
server=$!
# The first start on a fresh prefix extracts every package before it listens.
i=0
while [ ! -S "$work/h/server.sock" ] && [ $i -lt 3000 ]; do sleep 0.1; i=$((i + 1)); done
[ -S "$work/h/server.sock" ] || { tail -c 4096 "$work/server.log"; echo "FAIL: no server"; exit 1; }
# Let launch_daemon and the first boot processing settle: the tests that
# measure time or CPU use should not compete with them.
sleep "${SETTLE:-15}"

# --- the cases -----------------------------------------------------------
#
# define <test> sets: cmd (a guest bash command; $B is the binaries'
# directory, the current directory is /tmp), t (timeout in seconds), input
# (null: no input; open: an input that stays open and empty), forever (1 when
# the kernel's behaviour is to block until killed), ends (how the kernel
# ends the test, from the test's own code: "exit N", the default "exit 0";
# "fault", SIGSEGV or a stop for the debugger, only where the kernel source
# says the test faults; "killed", for forever) and expect (the kernel's
# behaviour in a few words). A command of several programs makes its status
# the one that matters (`wait $pid`, not a bare `wait`, which returns 0)
# and prints the others' as "[kb-part <name> <status>]" lines for its check.
# check_<test> then decides from $out (the output, carriage returns removed)
# and $rc (the guest exit status, empty when the test did not exit) whether
# the observed behaviour is the kernel's; it sets why when it is not. The
# harness then judges the end against ends for every test: the exit status,
# a signal, a kill at the timeout, a stop for the debugger.

has() { grep -Eq -- "$1" "$out"; }
hasnt() { ! grep -Eq -- "$1" "$out"; }
count() { grep -Ec -- "$1" "$out"; }
# before <a> <b>: the first line matching a comes before the first matching b
before() {
    KA=$1 KB=$2 awk 'BEGIN { a = ENVIRON["KA"]; b = ENVIRON["KB"] }
        $0 ~ a && !x { x = NR } $0 ~ b && !y { y = NR }
        END { exit !(x && y && x < y) }' "$out"
}
# after <a> <b>: a line matching b comes after the first line matching a
after() {
    KA=$1 KB=$2 awk 'BEGIN { a = ENVIRON["KA"]; b = ENVIRON["KB"] }
        $0 ~ a && !x { x = NR; next } x && $0 ~ b { y = 1 }
        END { exit !y }' "$out"
}
need() { # need <description> <command...>: fails the check with a reason
    d=${1:-"$2 $3 failed"}; shift
    "$@" && return 0
    why="${why:+$why; }$d"
    return 1
}
rc_is() { [ "$rc" = "$1" ]; }
# -1 printed with %ld from an int32 argument shows as 4294967295.
M1='(-1|4294967295)'
ECHILD='No child process'

define() {
    cmd="$B/$1" t=20 input=null forever=0 expect="exit 0" ends="exit 0"
    case $1 in
    advisory_locking_test)
        # Every invocation returns 0: do_lock reports a refused lock and goes
        # on (advisory_locking_test.cpp:100-137).
        cmd="rm -f /tmp/axels-lock-test; (sleep 3 | $B/$1 exclusive 0 100 wait) & p=\$!; sleep 1; $B/$1 shared 50 10; echo \"[kb-part shared \$?]\"; $B/$1 exclusive 200 10; echo \"[kb-part exclusive \$?]\"; wait \$p"
        expect="overlapping F_SETLK: EACCES" ;;
    durable_write)
        cmd="$B/$1 /tmp dw 100000 && $B/$1 --check /tmp dw 100000"
        expect="file written, renamed, read back" ;;
    fibo_exec|fibo_fork|fibo_load_image)
        cmd="$B/$1 8" t=90 expect="prints 21" ;;
    fifo_poll_test)
        expect="1 2 3, then POLLHUP only: ends" ;;
    fp_excepts_test)
        expect="SIGFPE FPE_FLTINV, FPE_FLTOVF" ;;
    illegal_instruction_test)
        expect="SIGILL ILL_ILLOPC" ;;
    lock_node_test)
        # The first returns 0 after its lock; the second's open fails and it
        # returns 1 (lock_node_test.cpp:16-34).
        cmd=": > /tmp/ln; (sleep 3 | $B/$1 /tmp/ln) & p=\$!; sleep 1; echo | $B/$1 /tmp/ln; echo \"[kb-part second \$?]\"; wait \$p"
        expect="second open: B_BUSY" ;;
    null_poll_test)
        expect="POLLOUT on /dev/null" ;;
    pipe_fd_table_full_test)
        t=90 expect="EMFILE, no hang; FIFO ENXIO" ;;
    port_close_test_1)
        expect="queued messages read, then B_BAD_PORT_ID" ;;
    port_close_test_2)
        expect="queued messages read, then B_BAD_PORT_ID" ;;
    port_delete_test)
        expect="all calls B_BAD_PORT_ID" ;;
    port_multi_read_test)
        expect="20 readers, one message each" ;;
    port_wakeup_test_1)
        expect="blocked write wakes on read" ;;
    port_wakeup_test_2)
        expect="blocked read wakes on write" ;;
    port_wakeup_test_3)
        expect="blocked buffer_size wakes on write" ;;
    port_wakeup_test_4|port_wakeup_test_6|port_wakeup_test_8)
        expect="blocked call: B_BAD_PORT_ID on close" ;;
    port_wakeup_test_5|port_wakeup_test_7|port_wakeup_test_9)
        expect="blocked call: B_BAD_PORT_ID on delete" ;;
    profiler_detach_test)
        t=60 expect="PASS" ;;
    select_check)
        input=open expect="tty fds: write only, 3" ;;
    select_close_test)
        input=open t=6 forever=1 expect="close does not wake select" ;;
    sem_acquire_test1)
        t=15 expect="kill wakes thread2, not thread3" ;;
    sigint_bug113_test)
        expect="exec reset: no handler, no flags" ;;
    signal_fpu_test)
        cmd="$B/$1 1" t=40 expect="PASSED" ;;
    signal_suspend_resume_test)
        cmd="$B/$1 3 4" t=40 expect="PASSED" ;;
    sigsuspend_test)
        t=10 expect="handler, then return" ;;
    syscall_restart_test)
        t=60 expect="27 cases ok" ;;
    user_block_thread_test)
        t=60 expect="PASS, 0 failures" ;;
    wait_for_objects_test)
        input=open t=9 forever=1 expect="events in order, then waits" ;;
    wait_test_1)
        expect="4 x ECHILD" ;;
    wait_test_2|wait_test_4)
        expect="child 1 once, then ECHILD" ;;
    wait_test_2_group|wait_test_4_group)
        cmd="$B/${1%_group} group" expect="ECHILD only" ;;
    wait_test_3)
        # The shell stays until the orphan has printed: when it ends, the
        # terminal hangs up and its processes get SIGHUP.
        cmd="$B/$1; s=\$?; sleep 3; (exit \$s)" expect="child 1 once, ECHILD; orphan's parent 1" ;;
    cow_bug113_test)
        expect="parent's page unchanged" ;;
    madvise_dontneed_test)
        expect="all checks passed" ;;
    mmap_cut_tests|mmap_fixed_test|mmap_invalid_tests|mmap_read_self_test|resize_area_tests)
        expect="exit 0" ;;
    mmap_resize_test)
        ends=fault expect="SIGSEGV (or debugger) past the file's end" ;;
    set_area_protection_test1)
        ends=fault expect="child: B_NOT_ALLOWED; parent faults" ;;
    transfer_area_test)
        # Receiver and sender both return 0 (transfer_area_test.cpp:84).
        cmd="$B/$1 & p=\$!; sleep 2; $B/$1 hello; echo \"[kb-part sender \$?]\"; wait \$p"
        expect="receiver reads the area" ;;
    unreserve_area_tests)
        expect="UNRESERVE_PASS" ;;
    *) return 1 ;;
    esac
    [ "$forever" = 1 ] && ends=killed
    return 0
}

# part <name> <status>: the "[kb-part ...]" line of one program of the
# command says it exited with that status.
part() { need "$1 exited $(sed -n "s/^\[kb-part $1 \(.*\)\]$/\1/p" "$out" | head -1), not $2" has "^\[kb-part $1 $2\]$"; }

# How the test ended, in words: kill at the timeout, a stop for the
# debugger, a signal (128 + its number), an exit status, or none.
describe_end() {
    if [ "$killed" = 1 ]; then echo "killed at ${t}s"
    elif [ "$stopped" = 1 ]; then echo "stopped (fault handed to the debugger)"
    elif [ -z "$rc" ]; then echo "no exit status (run status $status)"
    elif [ "$rc" -gt 128 ] 2>/dev/null; then echo "signal $((rc - 128)) (exit $rc)"
    else echo "exit $rc"
    fi
}

# Judges the end against ends: a crash or a stop for the debugger fails the
# test unless the kernel source says it faults.
judge_end() {
    case $ends in
    killed)
        need "not blocked until killed: $(describe_end)" [ "$killed" = 1 ]
        need "stopped for the debugger" [ "$stopped" = 0 ] ;;
    fault)
        need "no fault: $(describe_end)" [ "$rc" = 139 -o "$stopped" = 1 ] ;;
    "exit "*)
        need "$(describe_end), not ${ends}" [ "$killed" = 0 -a "$stopped" = 0 -a "$rc" = "${ends#exit }" ] ;;
    *)
        need "unknown end '$ends'" false ;;
    esac
}

check_advisory_locking_test() {
    part shared 0 && part exclusive 0
    need "overlapping shared lock not refused with EACCES" has "ERROR: shared lock 50:10 failed: Permission denied"
    need "disjoint lock refused" hasnt "ERROR: exclusive lock 200"
    need "first lock refused" hasnt "ERROR: exclusive lock 0:100"
}
check_durable_write() {
    need "no 'wrote'" has "^wrote /tmp/dw"
    need "check failed" has "size 100000 \(expected 100000\), 0 wrong bytes" && need "exit $rc" rc_is 0
}
check_fibo() { need "no 21" has "^21$" && need "exit $rc" rc_is 0; }
check_fibo_exec() { check_fibo; }
check_fibo_fork() { check_fibo; }
check_fibo_load_image() { check_fibo; }
check_fifo_poll_test() {
    need "lines 1 2 3 not read" has "^output: 1" && need "no 2" has "^output: 2" && need "no 3" has "^output: 3"
    need "did not end (exit $rc)" rc_is 0
}
# All three cases run: an assert that fails aborts (SIGABRT), and the x86_64
# feenableexcept returns the previous mask, never -1
# (libroot/posix/arch/x86_64/fenv.c:115-129), so neither skip of
# fp_excepts.c (FE_INVALID, line 41; FE_OVERFLOW, line 80) is the kernel's.
check_fp_excepts_test() {
    need "$(grep -m1 "not supported" "$out")" hasnt "not supported"
    need "exit $rc" rc_is 0
}
check_illegal_instruction_test() { need "$(grep -m1 "undefined instruction" "$out")" has "^passed"; }
check_lock_node_test() {
    # fs/vfs.cpp:get_new_fd refuses a new descriptor for a locked node, so
    # the second process's BNode::SetTo (open) fails with B_BUSY before it
    # reaches common_lock_node.
    need "second open not refused with B_BUSY" has 'could not open "/tmp/ln": .*busy'
    part second 1
    need "first lock failed" has "press <enter>"
}
check_null_poll_test() { need "exit $rc" rc_is 0; }
check_pipe_fd_table_full_test() {
    need "$(grep -m1 "^FAIL" "$out")" hasnt "^FAIL" && need "exit $rc" rc_is 0
}
# The queued messages, then B_BAD_PORT_ID (port.cpp: read_port_etc and
# _get_port_message_info_etc refuse a closed port only once it is empty;
# writev_port_etc refuses it at once).
port_close_common() {
    need "writes" [ "$(count "write port result .*\(No error\)")" -eq 2 ]
    need "close" has "close port result .*\(No error\)"
    need "write after close not B_BAD_PORT_ID" has "write port result .*\(Bad port ID\)"
    need "first queued size not 10" has "port_buffer_size 10 "
    need "first message not read" has "read port code 1234, size 10 "
    need "second queued size not 20" has "port_buffer_size 20 "
    need "second message not read" has "read port code 5678, size 20 "
}
check_port_close_test_1() {
    port_close_common
    need "empty closed port: port_buffer_size not B_BAD_PORT_ID" before "should fail now" "port_buffer_size .*\(Bad port ID\)"
    need "exit $rc" rc_is 0
}
check_port_close_test_2() {
    port_close_common
    need "empty closed port: read_port not B_BAD_PORT_ID" before "should fail now" "read port code .*\(Bad port ID\)"
    need "exit $rc" rc_is 0
}
check_port_delete_test() {
    need "write after delete" has "write port result .*\(Bad port ID\)"
    need "port_buffer_size after delete" has "port_buffer_size .*\(Bad port ID\)"
    need "read after delete" has "read port code .*\(Bad port ID\)"
    need "exit $rc" rc_is 0
}
check_port_multi_read_test() {
    need "$(count "read port result \(code 42\)") of 20 reads" [ "$(count "read port result \(code 42\)")" -eq 20 ]
    need "exit $rc" rc_is 0
}
check_port_wakeup_test_1() {
    need "write did not stay blocked until the read" after "^read port\.\.\." "write port result .*\(No error\)$"
    need "the blocked write returned before the read" [ "$(sed -n '1,/^read port\.\.\./p' "$out" | grep -c "write port result")" -eq 1 ]
    need "two writes" [ "$(count "write port result .*\(No error\)")" -eq 2 ]
    need "read" has "read port code 1234, size 10 " && need "exit $rc" rc_is 0
}
check_port_wakeup_test_2() {
    need "read did not stay blocked until the write" before "^write port\.\.\." "read port code 5678, size 20 "
    need "exit $rc" rc_is 0
}
check_port_wakeup_test_3() {
    need "port_buffer_size did not stay blocked until the write" before "^write port\.\.\." "port_buffer_size size 20 "
    need "exit $rc" rc_is 0
}
blocked_bad_port() { # <action line> <result pattern>
    need "blocked call not woken with B_BAD_PORT_ID after '$1'" before "^$1" "$2.*\(Bad port ID\)"
    need "exit $rc" rc_is 0
}
check_port_wakeup_test_4() { blocked_bad_port "close port\.\.\." "write port result"; }
check_port_wakeup_test_5() { blocked_bad_port "delete port\.\.\." "write port result"; }
check_port_wakeup_test_6() { blocked_bad_port "close port\.\.\." "read port code"; }
check_port_wakeup_test_7() { blocked_bad_port "delete port\.\.\." "read port code"; }
check_port_wakeup_test_8() { blocked_bad_port "close port\.\.\." "port_buffer_size size"; }
check_port_wakeup_test_9() { blocked_bad_port "delete port\.\.\." "port_buffer_size size"; }
check_profiler_detach_test() {
    need "$(grep -m1 "^FAIL" "$out")" has "^PASS: profiler_detach" && need "exit $rc" rc_is 0
}
check_select_check() {
    need "$(grep -m1 "^select()" "$out")" has "^select\(\): 3$"
    need "fd states" [ "$(count "^fd [012]:  w $")" -eq 3 ]
}
# select_close_test.cpp: close() of a selected fd does not wake select(),
# which waits on fd 0 (open and empty) until the kill.
check_select_close_test() {
    need "fd not closed" has "^fd [0-9]+ closed"
    need "select returned: $(grep -m1 "^select()" "$out")" hasnt "^select\(\)"
}
check_sem_acquire_test1() {
    need "thread2 not woken by the kill" has "^thread2: acquire_sem_etc\(\) returned: No error"
    need "thread3 woken" hasnt "^thread3: acquire_sem_etc\(\) returned"
    need "$(grep -m1 "sem count" "$out")" has "^sem count: (-4|4294967292)$"
    need "exit $rc" rc_is 0
}
check_sigint_bug113_test() {
    need "a handler survived exec" hasnt "^  SIG[A-Z0-9]+: +0x"
    need "flags survived exec" [ "$(count "^  SIG[A-Z0-9]+: +SIG_(DFL|IGN) \(\)$")" -eq 22 ]
    need "exit $rc" rc_is 0
}
check_signal_fpu_test() { need "$(grep -m1 FAILED "$out")" has "^PASSED$" && need "exit $rc" rc_is 0; }
check_signal_suspend_resume_test() {
    need "$(grep -m1 "handshakes\|did not" "$out")" has "handshakes, .* waits: PASSED$" && need "exit $rc" rc_is 0
}
check_sigsuspend_test() {
    need "handler not run inside sigsuspend" before "^before sigsuspend" "^inside handler"
    need "did not return" before "^inside handler" "^after sigsuspend" && need "exit $rc" rc_is 0
}
check_syscall_restart_test() {
    need "$(grep -m1 "failed" "$out")" hasnt "failed"
    need "$(count ": ok$") of 27 ok" [ "$(count ": ok$")" -eq 27 ]
}
check_user_block_thread_test() {
    need "$(grep "^FAIL" "$out" | head -2 | tr '\n' ' ')" has "^PASS: 0 failure" && need "exit $rc" rc_is 0
}
# wait_for_objects_test.cpp, under events/wait_for_objects.cpp:
# _user_wait_for_objects (each wait times out after 10 s, past t=9): port 2
# is writable at once; then, a second apart, semaphore 1, semaphore 2, port
# 1's message (4 bytes), port 2 writable again once the notifier read it,
# and the notifier's end; then the wait blocks until the kill. fd 0 (open,
# empty) is never readable, and no wait fails.
check_wait_for_objects_test() {
    need "port 2 write events" [ "$(count "^write_port\(.*\): No error")" -eq 2 ]
    need "semaphore events" [ "$(count "^acquire_sem\(.*\): No error")" -eq 2 ]
    need "port 1 read event" has "^read_port\(.*\): 4$"
    need "thread end event" has "^thread .* quit"
    need "a wait failed: $(grep -m1 "^wait_for_objects(): [^0-9]" "$out")" hasnt "^wait_for_objects\(\): [^0-9]"
    need "fd 0 reported readable" hasnt "^read\(0\)"
    s1=$(sed -n 's/^semaphore 1: //p' "$out")
    s2=$(sed -n 's/^semaphore 2: //p' "$out")
    need "events out of order" awk -v s1="acquire_sem($s1): No error" -v s2="acquire_sem($s2): No error" '
        $0 ~ /^write_port\(.*\): No error/ { w++; if (w == 1) n = n "w"; else n = n "W" }
        $0 == s1 { n = n "1" } $0 == s2 { n = n "2" }
        $0 ~ /^read_port\(.*\): 4$/ { n = n "r" } $0 ~ /^thread .* quit/ { n = n "q" }
        END { exit n != "w12rWq" }' "$out"
}
check_wait_test_1() {
    need "$(count "returned $M1 \($ECHILD") of 4 ECHILD" [ "$(count "returned $M1 \($ECHILD")" -eq 4 ]
}
wait_once() { # <pattern of the call>
    need "child 1 (status 1) not reaped first" before "$1 returned [0-9]+ .*child status 1$" "$1 returned $M1 \($ECHILD"
    need "$(count "$1 returned") results, not 2" [ "$(count "$1 returned")" -eq 2 ]
}
check_wait_test_2() { wait_once "wait\(\)"; }
check_wait_test_4() { wait_once "wait\(\)"; }
check_wait_test_2_group() {
    need "not one ECHILD result" [ "$(count "returned")" -eq 1 ] && need "not ECHILD" has "returned $M1 \($ECHILD"
}
check_wait_test_4_group() { check_wait_test_2_group; }
check_wait_test_3() {
    wait_once "waitpid\(\)"
    need "orphan's parent not the kernel team (1)" has "^child 2 2\. parent id = 1$"
}
# vm/vm.cpp:vm_copy_area: the child's store goes to its own copy, so it
# writes and prints the new value, and the parent's page keeps the old one.
check_cow_bug113_test() {
    need "the child's store did not complete" has 'child: after change: globalVar: "Argh!"'
    need "$(grep -m1 "test FAILED\|after exit" "$out")" has "^test OK"
}
check_madvise_dontneed_test() {
    need "$(grep -m1 "^FAILED" "$out")" has "^all checks passed" && need "exit $rc" rc_is 0
}
exit0() { need "exit $rc: $(grep -m1 "failed\|unexpectedly\|wrong" "$out")" rc_is 0; }
check_mmap_cut_tests() { exit0; }
check_mmap_fixed_test() { exit0; }
check_mmap_invalid_tests() { exit0; }
check_mmap_read_self_test() { exit0; }
check_resize_area_tests() { exit0; }
check_mmap_resize_test() {
    need "touched past the end" hasnt "Shouldn't get here"
    # vm_page_fault: SIGSEGV, unless a debugger (debug_server) takes the
    # fault first (user_debug_exception_occurred).
    need "exit $rc, not SIGSEGV (139) or stopped for the debugger" eval '[ "$rc" = 139 ] || grep -q "Stopped .*mmap_resize_test" "$out"'
}
# vm/vm.cpp:vm_clone_area: a team clones any of its own areas, but another
# team's only when it is B_CLONEABLE_AREA. The test's areas are not, so the
# forked child's clone of the parent's area fails with B_NOT_ALLOWED and it
# exits (set_area_protection_test1.cpp:36-41, exit(1); the test's own
# expected values assume an older kernel), before it prints what the areas
# contain (lines 119-122). The parent's set_area_protection calls succeed
# (no "parent: Error" line, lines 130-137), but areas[3] is the area of
# test_function (line 59), the program's text, which holds main too: setting
# it to B_READ_AREA | B_WRITE_AREA drops B_EXECUTE_AREA (vm.cpp:
# fix_protection adds only kernel bits; runtime_loader maps the text
# REGION_PRIVATE_MAP, images.cpp:389-391, which gets no protection_max,
# vm.cpp:vm_map_cache), and on
# x86_64 the pages become no-execute (X86PagingMethod64Bit.cpp: no
# B_EXECUTE_AREA, X86_64_PTE_NOT_EXECUTABLE). The parent's next instruction
# fetch in main faults (vm_page_fault): SIGSEGV, or the team stops when a
# debugger (debug_server) takes the fault, as in mmap_resize_test. It never
# reaches wait_for_thread or its return 0 (lines 141-144).
# The guest output names no fault address, so this check cannot tell that
# fault from one on areas 0-2; the loader checks (tests/guest/programs/
# loader.c, check_set_area_protection_on_data_areas) run the same steps on
# areas 0-2 alone and must not fault.
check_set_area_protection_test1() {
    need "own-team clone failed" hasnt "Failed to clone area area2clone"
    need "parent lines" [ "$(count "^parent: areas\[[0-9]\]")" -eq 4 ]
    need "child lines" [ "$(count "^child: areas\[[0-9]\]")" -eq 4 ]
    need "child's clone not refused with B_NOT_ALLOWED" has "Failed to clone area child:area1: Operation not allowed"
    need "child went on after its refused clone" hasnt "^child: area\[[0-9]\] contains"
    need "a parent set_area_protection failed" hasnt "^parent: Error"
    need "exit $rc: the parent did not fault on its own text (SIGSEGV, 139, or stopped for the debugger)" \
        eval '[ "$rc" = 139 ] || grep -q "Stopped .*set_area_protection_test1" "$out"'
}
check_transfer_area_test() {
    part sender 0
    need "area not received" has "contents: Oh my god - it's working! \(hello\)"
}
check_unreserve_area_tests() { need "$(grep -m1 UNRESERVE_FAIL "$out")" has "^UNRESERVE_PASS"; }

# --- running -------------------------------------------------------------

# The loader processes of the tests: a test binary, or the bash that runs
# it (the system servers, including those launch_daemon starts during a
# test, never match).
test_pids() { pgrep -f "^$loader .*($B/|bash -c cd /tmp; )"; }

# keep_evidence: copies a failing row's output and its part of the server log
# into its own directory under $evidence_root, each cut at $evidence_cap, and
# prints "; evidence: <dir>" (or why nothing was kept). At most
# $evidence_rows rows per run.
keep_evidence() {
    # Run in a command substitution: the rows kept are counted on disk.
    kept=$(ls "$evidence_root" 2>/dev/null | wc -l)
    if [ "$kept" -ge "$evidence_rows" ]; then
        echo "; evidence: not kept (over $evidence_rows rows)"
        return
    fi
    dir=$evidence_root/$total-$name
    if ! mkdir -p "$dir"; then
        echo "; evidence: cannot create $dir"
        return
    fi
    head -c "$evidence_cap" "$out" > "$dir/output.txt"
    tail -c +"$((log_start + 1))" "$work/server.log" | head -c "$evidence_cap" > "$dir/server.log"
    {
        echo "test: $name"
        echo "command: $cmd"
        echo "status: $status, exit: ${rc:-none}, elapsed: ${elapsed}s, output bytes dropped: $dropped"
        echo "expected: $expect"
        echo "observed: $observed"
        echo "result: $result"
    } | head -c "$evidence_cap" > "$dir/row.txt"
    echo "; evidence: $dir"
}

run_case() { # <test>
    name=$1
    define "$name" || { echo "unknown test $name"; return 2; }
    out=$work/out
    rm -f "$out" "$out.raw" "$out.dropped"
    log_start=$(wc -c < "$work/server.log")
    cat > "$work/run.sh" <<EOF
exec "$loader" /boot/system/bin/bash -c 'cd /tmp; $cmd; echo "[kb-exit \$?]"'
EOF
    start=$(date +%s)
    if [ "$input" = open ]; then
        (sleep $((t + 2)) | timeout -k 3 "$t" script -qfec "sh $work/run.sh" /dev/null 2>&1; echo $? > "$work/status") \
            | { head -c $cap > "$out.raw"; wc -c > "$out.dropped"; }
    else
        (timeout -k 3 "$t" script -qfec "sh $work/run.sh" /dev/null < /dev/null 2>&1; echo $? > "$work/status") \
            | { head -c $cap > "$out.raw"; wc -c > "$out.dropped"; }
    fi
    status=$(cat "$work/status")
    elapsed=$(($(date +%s) - start))
    # Children the test left (an orphan that still prints, as in
    # wait_test_3) get a few seconds, then are killed.
    i=0
    while [ -n "$(test_pids)" ] && [ $i -lt 30 ]; do sleep 0.2; i=$((i + 1)); done
    leftover=$(test_pids)
    [ -n "$leftover" ] && kill -9 $leftover 2>/dev/null
    tr -d '\r' < "$out.raw" > "$out"
    dropped=$(cat "$out.dropped")
    rc=$(sed -n 's/^\[kb-exit \([0-9]*\)\]$/\1/p' "$out" | tail -1)
    # Stubs the server logged during the test; those the system servers hit
    # all the time are not the test's. (The unimplemented syscalls the C++
    # server also logs are taken from the guest's output below: the log can
    # show them late, during the next test.)
    calls=$(tail -c +"$((log_start + 1))" "$work/server.log" \
        | grep -a -o -E "stub: _?[a-z][a-z_]+" \
        | grep -v -E "_moni_generic_syscall|_kern_register_syslog_daemon" \
        | sed 's/.* //' | sort -u | tr '\n' ' ')
    # The loader reports the syscalls it does not implement in the guest's
    # own output.
    calls="$calls$(grep -a -o -E "unimplemented syscall _?[a-z][a-z_]+|Unimplemented nub thread operation: [0-9]+" "$out.raw" \
        | sed 's/^unimplemented syscall //; s/^Unimplemented nub thread operation: /debug nub message /' | sort -u | tr '\n' ' ')"
    why=""
    stopped=0
    # bash reports a job that stopped: a fault handed to the debugger
    # (debug_server) instead of a signal.
    grep -q "Stopped .*$B/" "$out" && stopped=1
    killed=0
    { [ "$status" = 124 ] || [ "$status" = 137 ]; } && [ -z "$rc" ] && killed=1
    # A check fails when any of its conditions set a reason, and so does an
    # end other than the kernel's.
    "check_$name"
    judge_end
    observed=$(describe_end)
    if [ -z "$why" ]; then
        result=PASS
        [ "$forever" = 1 ] && observed="blocked (killed at ${t}s)"
    else
        if [ "$killed" = 1 ] || [ -z "$rc" ]; then
            if [ "$forever" = 1 ]; then result=FAIL; else result=TIMEOUT; fi
        else
            result=FAIL
        fi
        observed="$observed; $why"
        [ -n "$calls" ] && { result=MISSING; observed="$observed; calls: $calls"; }
    fi
    [ "$dropped" -gt 0 ] && observed="$observed; $dropped bytes of output dropped"
    [ -n "$leftover" ] && observed="$observed; killed leftover processes"
    note=""
    [ "$result" != PASS ] && note=$(keep_evidence)
    printf '%-28s | %-40s | %s%s | %s\n' "$name" "$expect" "$(echo "$observed" | cut -c1-160)" "$note" "$result"
    if [ "${SHOW:-}" = 1 ]; then
        sed 's/^/    /' "$out"
        [ "$dropped" -gt 0 ] && echo "    ($dropped bytes dropped)"
    fi
    [ "$result" = PASS ]
}

if [ $# -eq 0 ]; then
    set -- $(awk '!/^#/ && NF { print $1 }' "$here/kernel/tests.list") wait_test_2_group wait_test_4_group
fi
printf '%-28s | %-40s | %s | %s\n' test expected observed result
failures=0 total=0
for name in "$@"; do
    total=$((total + 1))
    run_case "$name" || failures=$((failures + 1))
done
# KEEP_LOG=<file> keeps the (bounded) server log.
[ -n "${KEEP_LOG:-}" ] && cp "$work/server.log" "$KEEP_LOG"
if ! kill -0 "$server" 2>/dev/null; then
    echo "hyclone_server exited during the run"
    failures=$((failures + 1))
fi
echo "$((total - failures)) of $total as the kernel behaves"
[ $failures -eq 0 ]
