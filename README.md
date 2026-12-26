<img src="assets/icon/hyclone.svg" width="96" alt="">

# PlanetDepot-Runtime

[![Build](https://github.com/carlos20260001/hyclone/actions/workflows/build.yml/badge.svg)](https://github.com/carlos20260001/hyclone/actions/workflows/build.yml)
&nbsp;[VitruvianOS Discourse](https://discourse.v-os.dev/)

PlanetDepot-Runtime (a fork of [HyClone](https://github.com/trungnt2910/hyclone)) is a runtime environment for [Haiku](https://github.com/haiku/haiku) applications. It is the runtime that lets Koan and Vitruvian run software from airOS, RenkuOS and Haiku.

PlanetDepot-Runtime currently targets and supports Linux, but should be, with some modifications, portable to any ELF-based SysV OSes (including Haiku itself).

Currently, PlanetDepot-Runtime only supports x86_64.

The binaries, crates and paths keep the `hyclone` name (`hyclone_server`,
`crates/hyclone-*`); only the project name has changed.

## Goals

1. **Cross-OS HPKG compatibility:** Enable applications and packages built for Haiku, RenkuOS and air/OS to run across compatible environments, leveraging VitruvianOS's Linux-based distributions and compatibility runtime infrastructure.

2. **AI-assisted code quality:** AI-generated code must be independently reviewed by subagents and verified against official documentation, upstream implementations, static analysis and actual tests. Bugs are fixed by finding and proving their cause first, never by trial and error ([docs/bug-fixing.md](docs/bug-fixing.md)).

3. **Rust memory safety:** Prefer safe Rust wherever practical, minimize `unsafe`, isolate unavoidable low-level operations and document their safety invariants.

## Build instructions

This fork builds hermetically from pinned inputs, listed in
`tools/airos-objects/pins.env`: the system tree the guest objects come from, the
toolchain (buildtools) commit, and the release manifest the prefix is filled
from. Nothing is fetched or built behind your back, and nothing is written into
the source tree.

### 1. Building the guest objects

HyClone links against precompiled objects from a system build (libroot,
runtime_loader, the syscall table). Build them once, in the container from
`tools/airos-objects/Containerfile`:

```
podman build -t hyclone-objects-env -f tools/airos-objects/Containerfile tools/airos-objects
. tools/airos-objects/pins.env
git clone $SOURCE_REPO system && git -C system checkout --detach $SOURCE_COMMIT
git clone $BUILDTOOLS_REPO buildtools && git -C buildtools checkout --detach $BUILDTOOLS_COMMIT
podman run --rm --userns=keep-id -v $PWD:$PWD -w $PWD hyclone-objects-env \
    $PWD/tools/airos-objects/build-objects.sh system buildtools generated.x86_64 objects
```

This builds the cross-toolchain (about an hour), then the needed objects, and
exports them into `objects/` with a `MANIFEST` that records both commits and the
sha256 of every file.

### 2. Building HyClone

Building HyClone requires a C++20 compiler (GCC 11 or newer), CMake 3.24 or
newer, and the Rust toolchain named in `rust-toolchain.toml`.

```
sudo apt install -y cmake ninja-build libgmp-dev libmpfr-dev zlib1g-dev libzstd-dev
. tools/airos-objects/pins.env
cmake -S . -B build -G Ninja -DCMAKE_BUILD_TYPE=RelWithDebInfo \
    -DHYCLONE_HAIKU_OBJECTS=$PWD/objects -DHYCLONE_EXPECTED_SOURCE_COMMIT=$SOURCE_COMMIT
ninja -C build
```

CMake checks every object against the export's `MANIFEST` and refuses a changed,
missing or extra file, or an export built from another commit.

The Rust implementations are installed by default, so every build needs
the Rust toolchain of `rust-toolchain.toml`; cargo builds them offline from
`vendor/` inside the build directory:

- `hyclone_server` is the Rust server (`crates/hyclone-server`);
  `-DHYCLONE_RUST_SERVER=OFF` installs the C++ one. The C++ server is still
  built, and ctest tests both (`security`, `security_cxx`).
- The C++ server, where it is used, reads packages with the Rust reader
  (`crates/hpkg`); `-DHYCLONE_RUST_HPKG=OFF` keeps libhpkg's parser.
- `haiku_loader` is the Rust loader (`crates/haiku-loader`,
  docs/rust/LOADER.md), built by `cmake/RustLoader.cmake` in guest builds
  only. The C++ loader was deleted in 9de2449.

To build only the host side (`hyclone_server`, `libhpkg` and the tests), which
needs no guest objects, configure with `-DHYCLONE_BUILD_GUEST=OFF`, then run the
tests with `TMPDIR=/tmp ctest --test-dir build`.

Installing no longer gives `hyclone_server` file capabilities (`setcap`): those
applied to every user on the machine and made a local root escalation possible.
The server runs as an ordinary process of the user who starts it.

### Runtime directory

The server keeps its socket and shared memory in a per-user runtime
directory, `/run/user/<uid>/hyclone` (the tmpfs that systemd-logind creates for
each user), never under `$HPREFIX`. Set `HYCLONE_RUNTIME_DIR` to an absolute
path to use another directory. The server refuses to start if the directory is
a symlink, belongs to another user, or is not mode 0700, and it accepts
connections only from processes of its own user, identified by the kernel
(`SO_PEERCRED` and a pidfd) rather than by what clients claim.

The server logs to its standard error stream only (under systemd, the
journal), also when it detaches; it keeps no log file. Every line a guest can cause is rate-limited. When it runs
in a container, give the container's log a size limit (for example
`--log-opt max-size=10m` with Docker's `json-file` driver, which has none
by default).

### Running HyClone

Applications need a prefix with the system packages. `tools/hyclone-rootfs`
fills it from the pinned release manifest. It checks the manifest's own sha256
before reading it, downloads over HTTPS only, and checks every package's size
and sha256 before moving it into place:

```
. tools/airos-objects/pins.env
export HPREFIX=~/.hprefix
python3 -I tools/hyclone-rootfs install --prefix "$HPREFIX" \
    --manifest $MANIFEST --manifest-sha256 $(cut -d' ' -f1 $MANIFEST.sha256) \
    --select tools/rootfs-select.json
```

`tools/rootfs-select.json` lists the base set: enough for `bash` and the
command-line tools. It also lists packages that only make sense with a real
kernel or hardware (drivers, firmware); selecting one of those is an error. Use
`list` instead of `install` to see what would be installed. `--local NAME=PATH`
installs a locally built package instead of the manifest's.

The release's own system package can be a little newer than the commit the
guest objects come from. To make them match exactly, build the system
packages from the same tree and build directory as the objects, then install
them with `--local`:

```
. tools/airos-objects/pins.env
podman run --rm --userns=keep-id -v $PWD:$PWD -w $PWD -e SOURCE_REVISION=$SOURCE_REVISION \
    hyclone-objects-env \
    $PWD/tools/airos-objects/build-system-packages.sh system buildtools generated.x86_64 system-packages
python3 -I tools/hyclone-rootfs install ... \
    --local haiku=system-packages/haiku.hpkg \
    --local haiku_datatranslators=system-packages/haiku_datatranslators.hpkg
```

This is a much larger build than the objects alone (most of the system).

Now, assuming that you're at `$CMAKE_INSTALL_PREFIX`, run:

```
cd bin

# This will be appended to $PATH by haiku_loader
export HPATH=/boot/system/bin:/boot/system/non-packaged/bin
./haiku_loader bash --login
```

### Installing applications

HyClone supports Haiku's default package manager, `pkgman`.

First, you'll have to configure Haiku default sources:

```
pkgman add-repo https://eu.hpkg.haiku-os.org/haiku/master/x86_64/current
pkgman add-repo https://eu.hpkg.haiku-os.org/haikuports/master/x86_64/current
```

Then, to install additional packages to a HyClone prefix, simply do what you would do on Haiku:

```
pkgman install -y <package name>
```

You can also update your HyClone environment using `pkgman`:

```
pkgman full-sync
```

### Running GUI apps

HyClone can run Haiku's `app_server`. If for any reason `app_server` is not launched by default, you can launch it by running the following command from a HyClone shell:

```
/boot/system/servers/app_server &
```

Then, you can open a remote desktop session by following this [guide](https://discuss.haiku-os.org/t/instruction-of-using-haiku-remote-desktop/9442) as if you were working on a real Haiku machine.

### Demo

Screenshots of the runtime and of the PlanetDepot front end will be added
here.

### Notes

- Many apps might not work on HyClone as this project is still in its early stages. You might run into errors or missing syscalls ("stubs"). If you encounter any of these, please let me know by opening an issue.
- The host's root is mounted on HyClone as `/SystemRoot`. When translating calls from Haiku to the host system, HyClone maps the Haiku root to `$HPREFIX`, and when translating the results, HyClone appends `/SystemRoot` to the host's root.

## Community

PlanetDepot-Runtime is a fork of [HyClone](https://github.com/trungnt2910/hyclone)
by Trung Nguyen, under the MIT licence ([LICENSE.md](LICENSE.md)). This
repository is not affiliated with the original HyClone project.

Consider this my gift to all future Linux distributions built on VitruvianOS. May it help others build upon this work and take the ecosystem further.
