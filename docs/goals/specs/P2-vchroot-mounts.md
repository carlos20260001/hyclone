# P2: read-only system root and per-user home

- **Status:** not started.
- **Needs:** nothing; K1 needs it.

## Goal

One system root shared by all users (read-only, owned by `_hyclone`), and a
home per user, as PLAN.md §2.2 and §3.1 describe.

## Current state (verified)

HyClone maps a single prefix as `/boot` (`haiku_loader/loader_vchroot.cpp`,
`hyclone_server/server_filesystem.cpp`), writable by the user. How much code
assumes one prefix is not measured.

## Design

- A mount table: `/boot/system` → the system root (read-only),
  `/boot/home` → `$XDG_DATA_HOME/hyclone/home`, the rest → a per-user
  writable prefix. In the loader (path translation) and the server (its VFS
  and `packagefs`).
- `packagefs` for `/boot/system` reads packages from the read-only root and
  keeps its extracted tree under the per-user prefix (or a shared, root-owned
  cache: open question).
- Start with a spike measuring the single-prefix assumptions; the spec is
  rewritten from what it finds.

## Done when

Two users run `bash` against one read-only system root, each with their own
home, and neither can write the other's files or the system root.

## Risks

`packagefs` extraction is per prefix today; a shared extracted tree needs
care with permissions.
