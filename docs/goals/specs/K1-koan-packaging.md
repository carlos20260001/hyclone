# K1: Koan packaging

- **Status:** not started.
- **Needs:** P2; decisions D7, D10.

## Goal

Koan builds HyClone in its own pipeline and ships it as Debian packages.

## Design (PLAN.md §2.3)

- In Koan (`airos-haiku-master`): `VOS_WITH_HYCLONE` (default `OFF`), the
  fork as a pinned submodule under `3rdparty/hyclone/`, the guest objects
  built by `tools/airos-objects` in the Koan build container and cached by
  their pins, passed through `docker-compose.yml` and `docker/build.sh` as
  `VOS_WITH_WLROOTS` is.
- Packages (Debian names cannot contain `_`):
  - `hyclone`: `hyclone_server`, `haiku_loader`, the guest libraries,
    `/usr/bin/hyclone` (`run`, `shell`), `hyclone.socket` and
    `hyclone.service` user units; no capabilities, no setuid.
  - `hyclone-rootfs-airos`: `hyclone-rootfs`, the pinned manifest, the
    selection; its `postinst` downloads nothing.
  - `hyclone-hpkg-helper` (K2): the helper, its polkit action, the
    `_hyclone` system user.
- A lintian-style check fails the build on any file with
  `security.capability`.

## Tests

A Koan image built with `VOS_WITH_HYCLONE=ON` boots in QEMU; a new user runs
`hyclone shell` and gets `bash`.

## Done when

The packages install on a Koan image and the QEMU test passes.
