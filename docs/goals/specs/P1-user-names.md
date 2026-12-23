# P1: user names in the guest

- **Status:** done (R2g, ARCHITECTURE.md §24): in a fresh prefix `id`
  prints `uid=0(<user>) gid=0(<user>) groups=0(<user>)` on both servers
  (checked again 2026-12-23 on the default build).
- **Needs:** nothing.

## Goal

`id`, `whoami` and anything else that looks up the current user see a name,
not a bare number.

## Current state (verified 2026-11-28)

In a guest `bash`, `id -u` prints `0` and `id -un` prints
`id: cannot find name for user ID 0`. The server maps the host owner to
guest uid 0 (`server_usermap.cpp`) and reads
`<prefix>/boot/system/etc/passwd` and `group` (lines 138, 198), but the
air/OS prefix filled by `hyclone-rootfs` has no such files, and nothing
writes them.

## Design

- The server writes `boot/system/etc/passwd` and `group` into the prefix
  when they are missing, from its user map: the owner as uid 0 with the
  host user's name and home, other mapped users as they are. Written with
  `O_NOFOLLOW` in the server's own prefix, never over an existing file.
- The same in the Rust server (R2g owns the full user map).

## Tests

S4: `getpwuid(getuid())` returns a name; the guest `id -un` prints the host
user's name. The C++ security suite still passes.

## Done when

`id -un` prints a name in a fresh prefix.
