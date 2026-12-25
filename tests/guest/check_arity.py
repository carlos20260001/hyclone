#!/usr/bin/env python3
# Checks that every syscall monika implements takes as many arguments as the
# system's syscall table says (docs/goals/specs/S1-enosys-and-arity.md).
#
# usage: python3 -I check_arity.py <syscall_table.txt> <exceptions file> <monika source dir>
#
# syscall_table.txt is written by monika/dispatcher/gensyscalls: one line per
# syscall, "<name without _kern_> <argument count>". The sources are scanned
# for _moni_<name>(...) definitions (every .cpp file under the directory,
# subdirectories included): a definition starts at the beginning of a line
# and its parameter list is followed by "{".
#
# A mismatch fails, unless the exceptions file lists it as
# "<name> <table count> <monika count>  # reason". An exception that no longer
# mismatches fails too, so the list can only shrink. Checking no syscall at
# all (an empty table, the wrong directory, a changed definition style) fails,
# and so does a name defined twice.

import os
import re
import sys

DEFINITION = re.compile(r"^[A-Za-z_][\w \t\*]*?\b_moni_(\w+)\s*\(", re.MULTILINE)


def parameter_count(text, open_paren):
    """The number of parameters in the list starting at text[open_paren],
    and the index after its closing parenthesis."""
    depth = 0
    commas = 0
    start = open_paren + 1
    for i in range(open_paren, len(text)):
        c = text[i]
        if c == "(":
            depth += 1
        elif c == ")":
            depth -= 1
            if depth == 0:
                inner = text[start:i].strip()
                count = 0 if inner in ("", "void") else commas + 1
                return count, i + 1
        elif c == "," and depth == 1:
            commas += 1
    raise ValueError("unbalanced parentheses")


def definitions(source_dir):
    found = {}
    paths = []
    for directory, subdirectories, files in os.walk(source_dir):
        subdirectories.sort()
        paths += [os.path.join(directory, name) for name in files if name.endswith(".cpp")]
    for path in sorted(paths):
        name = os.path.relpath(path, source_dir)
        with open(path, encoding="utf-8", errors="replace") as f:
            text = f.read()
        for match in DEFINITION.finditer(text):
            count, end = parameter_count(text, match.end() - 1)
            rest = text[end:].lstrip()
            if rest.startswith("{"):
                where = f"{name}:{text.count(chr(10), 0, match.start()) + 1}"
                found.setdefault(match.group(1), []).append((count, where))
    return found


def main():
    if len(sys.argv) != 4:
        print(__doc__ or "usage: check_arity.py <table> <exceptions> <monika source dir>", file=sys.stderr)
        return 2
    table_path, exceptions_path, source_dir = sys.argv[1:]

    table = {}
    with open(table_path) as f:
        for line in f:
            if line.strip():
                name, count = line.split()
                table[name] = int(count)

    exceptions = {}
    with open(exceptions_path) as f:
        for line in f:
            line = line.split("#", 1)[0].strip()
            if line:
                name, expected, actual = line.split()
                exceptions[name] = (int(expected), int(actual))

    found = definitions(source_dir)
    failures = 0
    # Two definitions of one name: only one of them could be checked.
    for name, places in sorted(found.items()):
        if len(places) > 1:
            print(f"FAIL: {name} is defined {len(places)} times ({', '.join(w for _, w in places)})")
            failures += 1
    implemented = {name: places[0] for name, places in found.items()}
    checked = 0
    for name, (count, where) in sorted(implemented.items()):
        if name not in table:
            continue  # a helper, or a syscall this system no longer has
        checked += 1
        expected = table[name]
        if count == expected:
            if name in exceptions:
                print(f"FAIL: {name} now matches ({count}); remove it from the exceptions")
                failures += 1
            continue
        if exceptions.get(name) == (expected, count):
            print(f"known: {name} takes {count} arguments, the system passes {expected} ({where})")
            continue
        print(f"FAIL: {name} takes {count} arguments, the system passes {expected} ({where})")
        failures += 1

    for name in sorted(set(exceptions) - set(implemented)):
        print(f"FAIL: exception for {name}, which monika does not implement")
        failures += 1

    if checked == 0:
        print(f"FAIL: no implemented syscall found in {source_dir} matches {table_path}")
        failures += 1

    print(f"{checked} implemented syscalls checked, {failures} failure(s)")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
