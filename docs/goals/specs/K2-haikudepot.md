# K2: HaikuDepot `.hpkg` source

- **Status:** not started.
- **Needs:** K1; decision D5.

## Goal

HaikuDepot installs and removes guest packages, beside Debian ones, without
dpkg ever touching the HyClone root.

## Design (PLAN.md §3.1)

- A second package source in Koan's HaikuDepot, "HyClone".
- System scope: `vos-hpkg-helper`, run by `pkexec` under
  `org.vitruvian.hpkg.modify` (`auth_admin`), drops to `_hyclone` and runs
  `pkgman` in a private HyClone instance on `/var/lib/hyclone/system`. Root
  never runs HyClone.
- User scope: `pkgman` as the user, through the user's own server.
- Helper contract as `vos-apt-helper`'s: fixed verbs, names matched against
  a strict pattern, at most 256, no paths or URLs from the caller,
  repositories only from a root-owned allowlist.

## Tests

Install and remove in both scopes; `dpkg -S /var/lib/hyclone` is empty; the
helper refuses bad names, paths, too many arguments, and calls not made
through `pkexec`.

## Done when

A guest package installs from HaikuDepot and runs.
