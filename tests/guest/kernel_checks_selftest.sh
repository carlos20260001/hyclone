#!/bin/sh
# The kernel suite's checks (kernel_behaviour.sh) against canned results:
# for each, a transcript of the kernel's behaviour, which must pass, and
# broken ones, which must fail. No server or guest runs.
#
# usage: kernel_checks_selftest.sh [kernel_behaviour.sh]
#
# The checks are read from the script given (default: the one next to
# this one), between its "# --- the cases" and "# --- running" lines. A
# harness without judge_end (one that did not judge how a test ended) is
# run as it was, with no end judged. Prints one line per case; exits 1 when
# any case is judged wrongly.
set -u
here=$(dirname "$(realpath "$0")")
script=${1:-$here/kernel_behaviour.sh}
B=/boot/home/kernel-tests
work=$(mktemp -d "${TMPDIR:-/tmp}/kbself.XXXXXX") || exit 1
trap 'rm -rf "$work"' EXIT
sed -n '/^# --- the cases/,/^# --- running/p' "$script" > "$work/checks.sh"
. "$work/checks.sh"
command -v judge_end > /dev/null 2>&1 || judge_end() { :; }
out=$work/out
# Each case runs at the end of a pipeline, in a subshell: it records a
# wrong judgement in a file.
: > "$work/wrong"

# case <want> <test> <rc> <run status> <label>: the transcript on stdin, as
# the harness captures it, is judged; want is pass or fail.
case_() {
    want=$1 name=$2 rc=$3 status=$4 label=$5
    cat > "$out"
    define "$name"
    why=""
    stopped=0
    grep -q "Stopped .*$B/" "$out" && stopped=1
    killed=0
    { [ "$status" = 124 ] || [ "$status" = 137 ]; } && [ -z "$rc" ] && killed=1
    "check_$name"
    judge_end
    if [ -z "$why" ]; then got=pass; else got=fail; fi
    if [ "$got" = "$want" ]; then mark=ok; else mark=WRONG; echo "$name: $label" >> "$work/wrong"; fi
    printf '%-5s %-24s %-5s %s%s\n' "$mark" "$name" "$got" "$label" "${why:+ ($why)}" | cut -c1-200
}

ok27() { i=0; while [ $i -lt 27 ]; do echo "  case $i : ok"; i=$((i + 1)); done; }

# cow_bug113_test (vm/vm.cpp:vm_copy_area): the child writes its copy.
cow_good='[1] parent: before fork(): globalVar(0x1): "/dev/null"
[2] child: after kernel read: globalVar: "/dev/null"
[2] child: after change: globalVar: "Argh!"
[1] parent: after exit child: globalVar: "/dev/null"
test OK'
echo "$cow_good" | case_ pass cow_bug113_test 0 0 "the kernel's run"
grep -v "after change" <<EOF | case_ fail cow_bug113_test 0 0 "the child faults on its store, the parent says test OK"
$cow_good
EOF

# syscall_restart_test: 27 cases, then exit 0.
ok27 | case_ pass syscall_restart_test 0 0 "27 ok, exit 0"
ok27 | case_ fail syscall_restart_test "" 137 "27 ok, then a hang killed at the timeout"

# select_close_test: blocks until killed.
printf 'select({0, 3}, NULL, NULL, NULL) ...\nfd 3 closed\n' | case_ pass select_close_test "" 124 "blocked, killed"
printf 'select({0, 3}, NULL, NULL, NULL) ...\nfd 3 closed\n' | case_ fail select_close_test 139 0 "a crash after the close"
printf 'select({0, 3}, NULL, NULL, NULL) ...\nfd 3 closed\n[1]+  Stopped                    %s/select_close_test\n' "$B" \
    | case_ fail select_close_test 129 0 "a stop for the debugger after the close"

# wait_for_objects_test: events in order, then blocked until killed.
wfo_good='semaphore 1: 11
semaphore 2: 12
port 1:      21
port 2:      22
thread:      31

wait_for_objects(): 1
write_port(22): No error

wait_for_objects(): 1
acquire_sem(11): No error

wait_for_objects(): 1
acquire_sem(12): No error

wait_for_objects(): 1
read_port(21): 4

wait_for_objects(): 1
write_port(22): No error

wait_for_objects(): 1
thread 31 quit'
echo "$wfo_good" | case_ pass wait_for_objects_test "" 124 "the kernel's order, killed"
{ echo "$wfo_good"; i=0; while [ $i -lt 50 ]; do printf '\nwait_for_objects(): Bad port ID\n'; i=$((i + 1)); done; } \
    | case_ fail wait_for_objects_test "" 124 "a stream of immediate errors"
{ echo "$wfo_good"; printf '\nwait_for_objects(): 1\nread(0): 0\n'; } \
    | case_ fail wait_for_objects_test "" 124 "fd 0 reported readable"
echo "$wfo_good" | awk '/acquire_sem\(11\)/ { held = $0; next } /acquire_sem\(12\)/ { print; print held; next } { print }' \
    | case_ fail wait_for_objects_test "" 124 "semaphores in the wrong order"
echo "$wfo_good" | case_ fail wait_for_objects_test 139 0 "the right events, then a crash"

# fp_excepts_test: all three cases.
: | case_ pass fp_excepts_test 0 0 "silent, exit 0"
echo "FE_OVERFLOW is not supported on this machine." | case_ fail fp_excepts_test 0 0 "the overflow case skipped"

# Commands of several programs: each status counts.
adv='ERROR: shared lock 50:10 failed: Permission denied'
printf '%s\n[kb-part shared 0]\n[kb-part exclusive 0]\n' "$adv" | case_ pass advisory_locking_test 0 0 "every part 0"
printf '%s\n[kb-part shared 0]\n[kb-part exclusive 139]\n' "$adv" | case_ fail advisory_locking_test 0 0 "a part crashes"
printf '%s\n[kb-part shared 0]\n[kb-part exclusive 0]\n' "$adv" | case_ fail advisory_locking_test 1 0 "the waited process fails"
ln='press <enter> to continue...
lock_node: could not open "/tmp/ln": Device/File/Resource busy'
printf '%s\n[kb-part second 1]\n' "$ln" | case_ pass lock_node_test 0 0 "second refused, first 0"
printf '%s\n[kb-part second 139]\n' "$ln" | case_ fail lock_node_test 0 0 "the second crashes"
printf 'Received Area 5\n  contents: Oh my god - it'"'"'s working! (hello)\n[kb-part sender 0]\n' \
    | case_ pass transfer_area_test 0 0 "both 0"
printf 'Received Area 5\n  contents: Oh my god - it'"'"'s working! (hello)\n[kb-part sender 1]\n' \
    | case_ fail transfer_area_test 0 0 "the sender fails"

# A row whose check reads only the output: its end is judged too.
w1='wait() returned -1 (No child process)
waitpid(-1, ...) returned -1 (No child process)
waitpid(0, ...) returned -1 (No child process)
waitpid(5, ...) returned -1 (No child process)'
echo "$w1" | case_ pass wait_test_1 0 0 "exit 0"
echo "$w1" | case_ fail wait_test_1 139 0 "the right lines, then SIGSEGV"
echo "$w1" | case_ fail wait_test_1 "" 137 "the right lines, then a hang"
printf '%s\n[1]+  Stopped                    %s/wait_test_1\n' "$w1" "$B" | case_ fail wait_test_1 129 0 "a stop for the debugger"
printf 'passed\n' | case_ fail illegal_instruction_test 1 0 "passed, then exit 1"

# set_area_protection_test1: the child refused, the parent faults on its
# own text (B_EXECUTE_AREA dropped); a clean exit is not the kernel's.
sap='parent: areas[0]: 1, 0x1 (0x00000000)
parent: areas[1]: 2, 0x2 (0x00000000)
parent: areas[2]: 3, 0x3 (0x00000000)
parent: areas[3]: 4, 0x4 (0x66c3c031)
child: areas[0]: 5, 0x1
child: areas[1]: 6, 0x2
child: areas[2]: 7, 0x3
child: areas[3]: 8, 0x4
Error: Failed to clone area child:area1: Operation not allowed'
printf '%s\n[1]+  Stopped                    %s/set_area_protection_test1\n' "$sap" "$B" \
    | case_ pass set_area_protection_test1 129 0 "the parent stopped for the debugger"
echo "$sap" | case_ fail set_area_protection_test1 0 0 "a clean exit"

# A fault only where the kernel source expects one.
printf 'touched\n[1]+  Stopped                    %s/mmap_resize_test\n' "$B" | case_ pass mmap_resize_test 129 0 "stopped for the debugger"
printf 'touched\n' | case_ fail mmap_resize_test 0 0 "no fault"

wrong=$(wc -l < "$work/wrong")
echo "$wrong case(s) judged wrongly"
[ "$wrong" -eq 0 ]
