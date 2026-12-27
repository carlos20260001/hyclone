# The PlanetDepot front end: settings, a control socket, host Deskbar entries, and no second shell

- **Status:** design, revision 1 (2026-12-27). No production code yet.
- **Relates to:**
  - `architecture-display.md` (revision 3): the window bridge, the
    clipboard and drop policy and its store (§6.3), the ` (Sandbox)` rule
    (§6.5), and milestones M1a (a real user session), M4 (confinement)
    and M5 (seamless windows);
  - ARCHITECTURE.md §6.4 (the security boundary is the host user today);
  - the goal specs K1 (Koan packaging), K2 (HaikuDepot source) and K3
    (Deskbar launchers), which this design refines;
  - the shared-folder plan (`architecture-shared-folder.md`, to be
    written), which replaces `/SystemRoot`.
- **Method:** `docs/bug-fixing.md`, "When a fix needs a design". This is a
  contract between five components (the runtime, guest launch data,
  guest stand-in programs, the host front end and the host Deskbar), so
  it is designed before any code.

Sources and how claims are marked:

- **Guest:** `src/…`, `data/…`, `build/…` and `headers/…` without a
  prefix are the system sources at `/home/carlos/github/hyclone-deps/airos`,
  commit `12ad0480dc`, the tree the guest objects come from (as in
  architecture-display.md).
- **Vitruvian:** `/home/carlos/github/Vitruvian`, commit `e5138e01f2`
  (V\OS 0.7.0 merge plus the app_server restore). That checkout has
  uncommitted user changes; only tracked files were cited, and none of the
  cited files is modified there.
- **Koan:** `/home/carlos/github/airos-haiku-master`, commit `7a80a27022`.
  Its README says Koan is a fork of air/OS with patches from VitruvianOS
  [V Koan README.md:5]. The guest tree above is air/OS itself.
- **Repo:** this repository, branch `koan` at `fdb3de3`.
- **[V file:line]**: verified in the source at that place.
- **[R file:line]**: a fact about this repository.
- **[A]**: an assumption, not checked. Each is listed in §6 with the
  milestone that must check it.
- **To verify**: a claim read but not settled, also in §6.
- Questions for the owner are in §7.

## 0. Summary

1. **One front end, one policy store.** PlanetDepot is a native host
   application (a host `BApplication`) on Koan and Vitruvian: a settings
   panel, the owner of the host Deskbar entries, a replicant gallery, and
   a small host Deskbar applet. Every policy lives in the one store of
   architecture-display.md §6.3, written by one Rust implementation. The
   panel changes policy only by running the `hyclone` command; it never
   parses or writes the store itself (§3.2).
2. **The control socket** is a second listening socket of
   `hyclone_server`, in its own `0700` subdirectory of the runtime
   directory. It is `SOCK_SEQPACKET`, with fixed-size records, a 16-byte
   header, a version handshake, an allow-list of 22 types and fixed
   limits. **No message on it changes a host security policy**, and every
   command it carries is one a guest can already perform. Its other
   content is guest-derived data, which the server sanitizes and the front
   end validates again (§3.4).
3. **Installed software** is found the way the guest's own Deskbar finds
   it: the merged menu directories named by `menu_entries`
   [V src/apps/deskbar/BarWindow.cpp:114-137; src/data/deskbar/menu_entries:1-5].
   A guest program in the sandbox does the scan and rasterizes the icons,
   so the host never parses a guest icon. The host gets names that went
   through the ` (Sandbox)` sanitizer, and pixels of a fixed size (§3.6).
4. **Host Deskbar entries are freedesktop desktop entries** in
   `$XDG_DATA_HOME/applications`. Both hosts' Deskbars already list
   those: Vitruvian in an "Installed applications" submenu
   [V Vitruvian src/apps/deskbar/DeskbarMenu.cpp:285-313], Koan inside
   Applications [V Koan src/apps/deskbar/DeskbarUtils.cpp:196-203]. The
   `Exec` line holds no guest data at all, only the front end's path and
   an opaque token. Files are written only when their bytes change.
5. **No second shell.** In the guest's user session, the Tracker and
   Deskbar jobs are amended to start two small HyClone **stand-ins**
   that keep the Tracker and Deskbar signatures, so that `BDeskbar`,
   folder opens and file panels get a safe answer instead of a missing
   peer. The real binaries are hidden from the guest by the server's
   package file system, so that they cannot be started by signature
   either (§3.5).
6. **Replicants run only in the sandbox.** One guest process, the
   **shelf host**, owns the desktop shelf and the tray shelf and runs
   every guest replicant. The host sees metadata, fixed-size thumbnails
   and, after M5, live replicant windows through the display bridge.
   Guest replicant code is never loaded into a host process (§3.7).
7. **Plainly stated:** until confinement (display M4), a guest runs as
   the host user and can reach every socket and file that user can
   (ARCHITECTURE.md §6.4). The design is built so that this gains a guest
   nothing over what it already has; it becomes a hard boundary only with
   M4 (§3.4.8).

## 1. The problem

The owner's request, lightly cleaned: a settings panel in the host's
Be-compatible GUI API; a Unix socket between the runtime and the
PlanetDepot front end on a Vitruvian or Koan host; installed guest
software detected and entered into the host's Deskbar; and the sandbox
must not duplicate Deskbar or the Tracker desktop folder. A later
addition: a host Deskbar applet or a user-run gallery, "like a current
widget library exposé", showing every replicant guest apps add.

What is wrong or missing today:

- The runtime has one socket, for guests, and no control interface
  [R crates/hyclone-server-core/src/runtime.rs:18-19, 151-175].
- The policy store of display §6.3 is designed but not built; the
  `hyclone` command is planned in K1 (`run`, `shell`) and has no
  `sandbox` subcommand yet [R docs/goals/specs/K1-koan-packaging.md:18-20;
  architecture-display.md §6.3, marked [A] there].
- Once the user session works (display M1a), the guest's launch data
  starts Tracker, with its desktop window, and Deskbar
  [V data/launch/user:6-18]. Under seamless windows they would appear on
  the host as a second desktop and a second Deskbar.
- K3 planned launchers from a scan of the guest's `apps/` and
  `preferences/` with `hyclone run <app>`
  [R docs/goals/specs/K3-deskbar.md:10-16]. The guest's own menu is
  built differently (§2.1), and both hosts already have a native entry
  mechanism (§2.6, §2.7).

## 2. What the sources promise

### 2.1 How the guest's Deskbar builds its Applications menu

- When a menu opens, Deskbar takes its navigation directory from
  `menu_entries` in the user's Deskbar settings directory if that entry
  exists, else from `menu_entries` in the system data directory
  [V src/apps/deskbar/BarWindow.cpp:114-137]. The settings directory is
  `B_USER_SETTINGS_DIRECTORY/deskbar`, and the data directory is
  `B_SYSTEM_DATA_DIRECTORY/deskbar`
  [V src/apps/deskbar/DeskbarUtils.cpp:58-60, 111-134].
- The system `menu_entries` is a file typed as a Tracker virtual
  directory [V src/data/deskbar/Jamfile:3-6;
  src/kits/tracker/MimeTypes.h:54]. It names five directories, the user's
  first: `~/config/settings/deskbar/menu`, the user's non-packaged and
  packaged `data/deskbar/menu`, then the system's non-packaged and
  packaged ones [V src/data/deskbar/menu_entries:1-5].
- Tracker reads the file as driver settings and collects every value of
  every `directory` parameter [V src/kits/tracker/VirtualDirectoryManager.cpp:259-271].
  The directories are merged into one listing
  [V src/kits/tracker/VirtualDirectoryEntryList.cpp:141 ff.]. Which of
  two same-named entries wins is **to verify** in the guest tree (Koan's
  copy says the first directory wins [V Koan
  src/kits/tracker/VirtualDirectoryEntryList.cpp:184-189]).
- The entries are symlinks. The system package makes the category
  folders (Applications, Office, Media, Developer, Utilities, Desktop
  applets, Preferences, Demos) under `data/deskbar/menu`, with links to
  `../../../../apps/<name>` and so on; other packages supply their own
  links [V build/jam/packages/Haiku:566-624].
- So "what the guest's Deskbar would list" is: the merged directories
  named by the effective `menu_entries`, their category subfolders, and
  the targets of the links in them.

### 2.2 Application identity and icons in guest files

- An application's signature is the `BEOS:APP_SIG` attribute, or
  resource 1 of the same type; its flags, supported types, version,
  icons and localized name have attributes of their own (`BEOS:APP_FLAGS`,
  `BEOS:M:`/`BEOS:L:` with `STD_ICON` bitmaps, `BEOS:ICON` vector icons,
  `SYS:NAME`) [V src/kits/storage/AppFileInfo.cpp:41-51, 53-60].
- Whether the guest Deskbar shows the link name or the localized
  `SYS:NAME` is **to verify**.
- Package activation is recorded in `administrative/activated-packages`
  of each packages directory
  [V headers/private/package/PackagesDirectoryDefs.h:12-13].
- A signature is at most `B_MIME_TYPE_LENGTH` bytes, which is
  `B_ATTR_NAME_LENGTH - 15`, with `B_ATTR_NAME_LENGTH` one less than
  `NAME_MAX` [V headers/os/storage/StorageDefs.h:16-19].

### 2.3 What starts the shell in the guest

- **The user session.** The user launch file starts app_server, then the
  `desktop` target: the Tracker service `x-vnd.Be-TRAK`
  (`/system/Tracker`, `legacy`) and the Deskbar service `x-vnd.Be-TSKB`
  (`/system/Deskbar`), both on `initial_volumes_mounted`
  [V data/launch/user:1-18]. The same target has LaunchBox (if its
  setting says so), mail_daemon, a screen reader, the user boot script,
  a System Updater check, two time jobs, a first-login job that
  `requires x-vnd.Be-TSKB`, and a job that links the Installer onto
  `~/Desktop` on read-only media [V data/launch/user:20-84]. The System
  Updater job's comment says it waits for Tracker and Deskbar itself
  [V data/launch/user:52-59].
- The packaged user launch file differs from the source tree in places
  (architecture-display.md, "Sources"). That these job names and targets
  are the same in the package is **to verify**.
- **How the session daemon reads launch data.** In user mode it reads,
  in this order: the system `data/user_launch`, the user's
  `data/launch`, the system `settings/user_launch`, then the user's
  `settings/launch` [V src/servers/launch/LaunchDaemon.cpp:512-536]. The
  directory name is `user_launch` [V LaunchDaemon.cpp:68]. Every file in
  those directories is parsed [V LaunchDaemon.cpp:1421-1475].
- **A later file amends a job by name.** `_AddJob` finds an existing job
  with the same lower-cased name and changes it
  [V LaunchDaemon.cpp:1586-1606]. A `disabled` value switches it on or
  off [V LaunchDaemon.cpp:1610-1613; SettingsParser.cpp:165], and a
  `launch` value replaces its arguments
  [V LaunchDaemon.cpp:1628-1629]. Jobs that are disabled, or whose
  constant condition fails, are dropped at initialization
  [V LaunchDaemon.cpp:1649-1683].
- **Services restart with no throttle:** a service whose team ends is
  launched again unless a shutdown is in progress, with a TODO for a
  throttle [V LaunchDaemon.cpp:575-592].
- **Starting by signature does not need launch_daemon.**
  `BRoster::Launch` resolves the application from the type or reference
  [V src/kits/app/Roster.cpp:1922, 2122, 2232] and starts it with
  `load_image` [V Roster.cpp:1964]. So a disabled Tracker job does not
  stop `be_roster->Launch` of Tracker's signature, or of a folder, whose
  preferred application is Tracker.
- **Tracker always makes the desktop.** Its application constructor
  creates the desktop window [V src/kits/tracker/Tracker.cpp:296-298]. The
  desktop window uses the private desktop look and feel
  [V src/kits/tracker/DeskWindow.cpp:211;
  headers/private/interface/WindowPrivate.h:14, 19].

### 2.4 Replicants and shelves

- **Getting on a shelf.** A shelf accepts a dropped or sent archive of
  type `B_ARCHIVED_OBJECT` through its filter
  [V src/kits/interface/Shelf.cpp:432, 487], or `AddReplicant`
  [V Shelf.cpp:954]. `_AddReplicant` checks the shelf type if one is
  enforced, asks `CanAcceptReplicantMessage`, refuses a second copy of a
  `be:load_each_time` replicant of the same class and add-on, then
  instantiates the archive [V Shelf.cpp:1259-1310]. If instantiation
  fails, the shelf keeps a zombie when zombies are allowed and shown,
  else refuses [V Shelf.cpp:1322-1328]. Instantiation is wrapped to
  catch C++ exceptions only [V Shelf.cpp:1545-1553].
- **Which code runs.** `instantiate_object` reads the archive's `class`
  and `add_on` fields [V src/kits/support/Archivable.cpp:44-45, 650-661].
  It first looks for the class's instantiation function in the images
  already loaded in the team, checking the signature
  [V Archivable.cpp:243-290]. Failing that, it asks the roster for the
  application with the `add_on` signature, loads that file into the
  calling team with `load_add_on`, and finds the class's exported
  instantiation function [V Archivable.cpp:663-716]. **The replicant's
  code therefore runs in the shelf's process:** a desktop replicant runs
  inside Tracker, a tray replicant inside Deskbar.
- **The desktop shelf** is a `BShelf` over the file `tracker_shelf` in
  Tracker's settings directory, showing zombies, created when the desktop
  window initializes [V src/kits/tracker/DeskWindow.cpp:74, 263-273]. The
  settings directory is `B_USER_SETTINGS_DIRECTORY/Tracker`
  [V src/kits/tracker/FSUtils.cpp:3040-3045].
- **Saving.** A shelf saves when it is destroyed [V Shelf.cpp:551-553].
  `Save` reopens its file with `B_ERASE_FILE` and writes the flattened
  archive of all its replicants, changed or not [V Shelf.cpp:703-724]. A
  shelf can also save to any `BDataIO` [V Shelf.cpp:906, 922].
- **Scripting.** A shelf answers the `Replicant` property: count,
  create, delete, get [V Shelf.cpp:96-115, 609-700].
- **The Deskbar tray.**
  - `BDeskbar` is a messenger to the Deskbar signature
    `application/x-vnd.Be-TSKB` [V src/kits/interface/Deskbar.cpp:39-77;
    headers/private/interface/DeskbarPrivate.h:15-16].
  - `AddItem(BView*)` archives the view and sends it as `kMsgAddView`
    (`'icon'`); `AddItem(entry_ref*)` sends the add-on's reference as
    `kMsgAddAddOn` (`'adon'`) [V Deskbar.cpp:353-372, 377-391;
    DeskbarPrivate.h:27-28].
  - Deskbar handles an archive by finding the application of its
    `add_on` signature and adding it to its own shelf
    [V src/apps/deskbar/StatusView.cpp:930-1005]. It handles an add-on
    reference by loading the file into Deskbar and calling
    `instantiate_deskbar_entry` or `instantiate_deskbar_item`
    [V StatusView.cpp:95-96, 637-700].
  - The tray shelf is named `DeskbarShelf` [V
    src/apps/deskbar/StatusViewShelf.cpp:49]. Replicants are limited to
    129 pixels wide and the tab height
    [V StatusView.cpp:150-157].
  - Add-on items persist: their paths are kept as `replicant_path` in
    the `replicants` file of Deskbar's settings directory and reloaded at
    start [V StatusView.cpp:97-98, 479-507]. Whether archived-view items
    persist across a Deskbar restart is **to verify** (no save of them
    was found).
- **Other shelves in the guest sources:** the login application's
  desktop shelf in `B_SYSTEM_SETTINGS_DIRECTORY/x-vnd.Haiku-Login/Shelf`
  [V src/apps/login/DesktopWindow.cpp:44-58], and the "shelf" screen
  saver's [V src/add-ons/screen_savers/shelf/Shelf.cpp:144, 179]. Any
  application can also own a shelf in its own windows; those replicants
  run in that application and are already shown through its windows.

### 2.5 What guest apps expect of Tracker and Deskbar

- **File panels run in the application's own process.** `BFilePanel`
  creates a `TFilePanel` window in the caller
  [V src/kits/tracker/FilePanel.cpp:61-77]. The panel messages Tracker by
  signature: it starts and stops watching Tracker settings
  [V src/kits/tracker/FilePanelPriv.cpp:278, 295, 1731, 1748] and sends
  Tracker a `B_REFS_RECEIVED` for one navigation case
  [V FilePanelPriv.cpp:1358-1370]. That the panel works when Tracker is
  absent or answers nothing is **to verify**.
- **Folder opens** go through `BRoster::Launch` of the folder reference
  (§2.3), whose preferred application is Tracker's signature
  [V headers/private/tracker/tracker_private.h:40]; the type's preferred
  application is **to verify** in the packaged MIME database.
- **Messengers by signature** ask launch_daemon, then the registrar
  [V src/kits/app/Messenger.cpp:319-341, as cited in architecture-display.md §1.1].

### 2.6 How the Vitruvian host's Deskbar takes entries

- **Menu directories.** Its `menu_entries` names three directories
  [V Vitruvian src/data/deskbar/menu_entries:1-3]. The user's Deskbar
  directory is `$h/config/settings/deskbar/menu`, `$h` being the user's
  home [V Vitruvian src/system/libroot2/fs/find_directory.cpp:150-161].
  The menu directory is chosen as on the guest, settings first
  [V Vitruvian src/apps/deskbar/BarWindow.cpp:92-108].
- **Desktop entries.** Deskbar's menu has an "Installed applications"
  submenu built from a desktop-entry scan; each application entry
  becomes a menu item, named by the entry's `Name`, that sends a launch
  message with the entry's path [V Vitruvian
  src/apps/deskbar/DeskbarMenu.cpp:285-313]. The scan reads
  `$XDG_DATA_HOME/applications` (else `~/.local/share/applications`),
  then each `$XDG_DATA_DIRS` entry's `applications`
  [V Vitruvian src/kits/app/DesktopEntryScanner.cpp:53-90].
- **Launch.** Deskbar launches the entry [V Vitruvian
  src/apps/deskbar/BarApp.cpp:823-829]. The launcher refuses terminal
  entries, splits `Exec` into words, expands field codes (`%c` becomes
  the entry's `Name`, `%k` its path, `%f`/`%u` files), and starts the
  program with `posix_spawnp`, with no shell [V Vitruvian
  src/kits/app/DesktopEntryLauncher.cpp:85-180].
- **Menu items have no icons** in that submenu (plain items with a label
  [V DeskbarMenu.cpp:299-305]).
- **Prior art in the same tree:** NetPlus adds web applications to
  Deskbar as small executable files in the user's
  `deskbar/menu/Applications`, with the icon set on the file node
  through `BNodeInfo::SetIcon`, names checked for separators and
  controls, and a legacy directory left alone if it holds anything not
  its own [V Vitruvian src/apps/netplus/DeskbarEntry.cpp:138-151,
  204-274, 299-360]. It is cited for its behaviour only.
- **Tray add-ons:** `BDeskbar::AddItem(entry_ref*)` exists
  [V Vitruvian src/kits/interface/Deskbar.cpp:376], and the tray keeps
  add-on paths in `replicants` [V Vitruvian
  src/apps/deskbar/StatusView.cpp:99-100]. `BNodeInfo::SetIcon` takes a
  bitmap or vector data [V Vitruvian src/kits/storage/NodeInfo.cpp:169, 283].

### 2.7 How the Koan host's Deskbar takes entries

- **A generated menu definition.** Koan's system `menu_entries` names one
  directory, and its comment says Deskbar writes each user a copy
  [V Koan src/data/deskbar/menu_entries:1-4]. At start, Deskbar writes
  `menu_entries` in the user's Deskbar settings directory
  [V Koan src/apps/deskbar/BarApp.cpp:336]:
  - it lists the user's real menu directories
    [V Koan src/apps/deskbar/DeskbarUtils.cpp:146-183];
  - it **mounts the freedesktop applications directories into
    "Applications"** [V DeskbarUtils.cpp:193-203];
  - it rewrites the file only if it carries Deskbar's marker line and
    its content changed; a file without the marker is the user's and is
    kept; it leaves files over 64 KiB alone [V DeskbarUtils.cpp:158-159,
    211-245].
- **Filtering.** In a mounted applications directory, Tracker shows only
  regular files or links that are desktop entries meant to be shown
  [V Koan src/kits/tracker/VirtualDirectoryEntryList.cpp:184-210]:
  `Hidden`, `NoDisplay`, `OnlyShowIn`/`NotShowIn` and `TryExec` are
  honoured [V Koan src/kits/storage/DesktopEntry.cpp:674-683, 758-796].
  The directories are `$XDG_DATA_HOME` (else `~/.local/share`) and
  `$XDG_DATA_DIRS`, each with `applications`
  [V DesktopEntry.cpp:1148-1175].
- **Launch and identity.** The roster launches desktop entries
  [V Koan src/kits/app/Roster.cpp:2158-2300]. Each application entry is
  an application of its own, with signature
  `application/x-vnd.xdg-<desktop file ID>` [V Koan PORTING.md:1182-1188].
- **Tray add-ons and icons** as on Vitruvian [V Koan
  src/kits/interface/Deskbar.cpp:376; src/apps/deskbar/StatusView.cpp:98-99;
  src/kits/storage/NodeInfo.cpp:169, 283].
- **The user's Deskbar directory** is `$h/config/settings/deskbar/menu`
  [V Koan src/system/libroot2/fs/find_directory.cpp:149-160].

### 2.8 What the repository has

- **The runtime directory** is `HYCLONE_RUNTIME_DIR` if absolute, else
  `/run/user/<uid>/hyclone` [R runtime.rs:25-33]. The server creates it
  `0700`, and refuses it if it is a symlink, another user's, or open to
  others; everything inside is reached relative to its descriptor
  [R runtime.rs:35-73]. `shm/` and `ramfs/` are checked the same way and
  emptied at start [R runtime.rs:81-123].
- **The guest socket** is `server.sock`, bound with umask `077`; a stale
  socket is replaced and any other file there is an error
  [R runtime.rs:18-19, 151-175; sys.rs:366-373]. With systemd socket
  activation, only the first passed descriptor is used and every passed
  descriptor is closed on exec [R sys.rs:424-452].
- **Peers.** Every accepted connection is authenticated by
  `Peer::of`: `SO_PEERCRED`, a check that the uid is the server's, and a
  pidfd from `SO_PEERPIDFD` (or `pidfd_open` before Linux 6.5)
  [R crates/hyclone-auth/src/peer.rs:43-122]. Ids are read from `/proc`
  and then the pidfd is checked alive [R peer.rs:148-162]. Refusals are
  rate-limited [R server.rs:316-322]. **A guest passes this check:**
  guests run as the same host user (HARDENING.md, "Who the attacker
  is").
- **The registry** holds every process the server may touch, by pidfd
  [R crates/hyclone-auth/src/registry.rs:20-76].
- **Shutdown.** A guest may end the server: `shutdown` exits the process
  when the binary allowed it, and `hyclone_server` allows it
  [R server.rs:228-251; crates/hyclone-server/src/main.rs:151-154].
- **One prefix per server.** The prefix is `$HPREFIX` or `~/.hprefix`,
  and the server starts the system launch_daemon through `haiku_loader`
  [R main.rs:44-53, 84-108]. The server rewrites the prefix's `passwd`
  and `group` at start, only when they change [R main.rs:156-165;
  docs/rust/rules/disk-wear.md].
- **Packaging (planned):** `/usr/bin/hyclone` with `run` and `shell`,
  and `hyclone.socket` and `hyclone.service` user units
  [R K1-koan-packaging.md:17-20].
- **Rules that bind this design:** bounded logging and disk wear
  (`docs/rust/rules/bounded-logging.md`, `disk-wear.md`), and
  `bound-untrusted-sizes.md`, `no-panic-on-untrusted-input.md`,
  `parse-apart-from-io.md`, `one-source-of-truth.md`,
  `teardown-and-stale-answers.md`, `newtype-ids.md`,
  `unsafe-fenced-and-documented.md`.

## 3. The design

### 3.1 The pieces, and who trusts whom

```
 host (Koan / Vitruvian)                         guest (HyClone prefix)
 ┌──────────────────────────────┐               ┌───────────────────────────────┐
 │ PlanetDepot (host app, C++)  │               │ user launch_daemon            │
 │  settings panel, gallery,    │  control      │  x-vnd.Be-TRAK → pd_tracker   │
 │  entry writer, model         │◄─ socket ───► │  x-vnd.Be-TSKB → pd_deskbar   │
 │      ▲ BMessenger            │ (seqpacket)   │      │ servercalls / port      │
 │ PlanetDepot applet (in host  │  hyclone_     │      ▼                         │
 │  Deskbar's tray; host code)  │  server       │  pd_shelf (shelf host: runs    │
 │ hyclone command (Rust):      │  (Rust)       │   every replicant, renders     │
 │  the only policy writer      │               │   icons and thumbnails)        │
 │ display bridge (display doc) │◄═ ring ══════ │  guest app_server              │
 └──────────────────────────────┘               └───────────────────────────────┘
```

- **Host, trusted:** the PlanetDepot application, its applet, the
  `hyclone` command, the display bridge, and `hyclone_server` itself.
- **Guest, hostile:** everything in the prefix, including the three
  HyClone guest programs. They are HyClone's code, but a guest can
  replace or imitate them, so their output is treated exactly like any
  guest output.
- **Data flow rule:** guest → server: hostile records, validated and
  sanitized by the server. Server → front end: records the front end
  validates again, because a fake server is possible before M4
  (§3.4.8). The front end never runs, loads, parses or follows anything
  a guest named: no guest path, no guest archive, no guest image format.

### 3.2 One policy store; what is the panel and what is the command

**The store** is the one of display §6.3: one file per prefix,
`$XDG_CONFIG_HOME/hyclone/sandbox/<prefix id>.conf`, of `key = value`
lines, written only when a value changes, through a temporary file and a
rename. This design adds keys and a prefix list. It adds no second
store.

- **One implementation:** a workspace crate `hyclone-policy` (Rust, in
  tree, no new dependencies). It owns the parser, the renderer, the
  prefix id, the keys and their defaults, and the write-on-change.
  The `hyclone` command and the display bridge link it. Nothing else
  reads or writes the files.
- **The panel never writes the store.** It runs `hyclone sandbox set …`
  with an argument vector (no shell), and reads with
  `hyclone sandbox show --porcelain`, a stable, versioned
  `key=value` output. It learns of changes made elsewhere from the host
  node monitor on the store's directory [A: the host node monitor
  reports changes in `$XDG_CONFIG_HOME` on both hosts], and re-reads.
  So the C++ side never parses the store's format, and a second parser
  cannot drift.
- **The prefix id** is defined once, in `hyclone-policy`, as display
  §6.3 already requires ("a hash of the prefix's canonical path"). The
  hash is an in-tree function chosen in F0; it needs no cryptographic
  strength, because a collision only merges two prefixes' settings of
  the same user.
- **New keys** (all per prefix):

| Key | Values | Default | Read by |
|---|---|---|---|
| `clipboard.to-guest`, `clipboard.to-host`, `drop.to-guest`, `drop.to-host` | `on`, `off`, `ask` | display §6.3 | bridge |
| `folder.to-host` | `on`, `off`, `ask` | `ask` on Koan and Vitruvian, `off` elsewhere | front end (§3.5.4) |
| `deskbar.entries` | `on`, `off` | `on` | front end |
| `deskbar.categories` | list of guest category names | all (§7 Q4) | the guest scanner, through the server |
| `shell` | `host`, `guest` | `host` (§3.5.1) | server, at session start |
| `replicants` | `on`, `off` | `on` | server, at session start |
| `label` | text, ≤ 64 characters | the prefix's last path element | front end |
| `shared-folder` | a host path | none | reserved for the shared-folder plan |

  The prefix list is `$XDG_CONFIG_HOME/hyclone/prefixes.conf`, a
  `prefix = <canonical path>` line per prefix, kept by the same crate.

**What is in the panel, and what stays a command.** Every policy has a
command, so that non-Koan, non-Vitruvian hosts can set it. The panel
shows the policies a user changes; the command also has what a user
should not do by accident.

| Function | Panel | Command |
|---|---|---|
| Clipboard and drop, per direction | yes | `hyclone sandbox clipboard …`, `drop …` (display §6.3) |
| Folder opens to the host | yes | `hyclone sandbox folder on\|off\|ask` |
| Shared folder: choose, clear | yes (host file panel) | `hyclone sandbox shared-folder <path>\|none` |
| Deskbar entries on/off, categories | yes | `hyclone sandbox deskbar …` |
| Shell mode `host`/`guest` | yes, with a restart notice | `hyclone sandbox shell host\|guest` |
| Replicants on/off | yes | `hyclone sandbox replicants on\|off` |
| Prefixes: list, add, label, choose the default | yes | `hyclone prefix list\|add\|label\|default` |
| Prefix removal | yes, with a confirmation that names the path and says it cannot be undone | `hyclone prefix remove <id>` |
| Start, stop, status of the runtime | yes | `hyclone start\|stop\|status` |
| Reset all policies of a prefix | no | `hyclone sandbox reset` |
| Package install and removal | no: HaikuDepot (K2) or `pkgman` | `pkgman` in the guest |

- **Start** is `hyclone start`: it uses the `hyclone.service` user unit
  where it is installed, else starts `hyclone_server` directly
  [A: K1 delivers the units and the command]. The front end does not
  know how the server is started; the command is the one place that
  knows.
- **Stop** is a `Stop` record on the control socket (§3.4), sent by the
  front end or by `hyclone stop`. The server then asks the guest system
  to shut down as the system does, and exits when it has, or after
  10 s ends the remaining teams through their pidfds and exits
  [A: how the server starts the guest's own shutdown is designed in F1;
  to verify against the registrar's shutdown in the guest sources].
- **One running prefix per user** follows from one server per runtime
  directory [R runtime.rs:25-33; main.rs:44-53]. Switching is stop, then
  start. Running two at once would need two runtime directories
  (§7 Q2).

### 3.3 The settings panel

A host preferences-style window of the PlanetDepot application, built
with the host's layout API (`BLayoutBuilder`, group and grid layouts),
the host's standard controls, and the host's system colours
(`ui_color`), so it follows light and dark themes. No GTK, Qt or other
toolkit; no control without a real action (Vitruvian AGENTS.md,
"Mandatory Rules" and "Window Chrome and Themes").

- **Layout:** a prefix chooser at the top (a menu field of labels, with
  "Add…" and "Remove…"), then four tabs:
  - **General:** runtime status text, Start/Stop button, shell mode,
    replicants on/off, Deskbar entries on/off and categories;
  - **Sharing:** the shared folder (a path and "Choose…" with a host
    file panel), and the folder-open policy;
  - **Clipboard and drag and drop:** the four directions, each
    on/off/ask;
  - **Applications:** the detected guest applications and packages
    (read-only list), with "Show in Deskbar" per entry.
- **Every control acts:** each change runs the command at once (as host
  preferences apps apply settings immediately), shows the result, and
  shows the command's error text if it fails. The Start/Stop button is
  disabled while a start or stop is in progress, and its label follows
  the status records.
- **Keyboard and accessibility:** every control has a label and a
  keyboard path; tab order follows the layout; controls carry
  accessible names where the host supports them [A: the host's
  accessibility API; to verify on both hosts].
- **Guest data in the panel** appears only in the Applications tab, as
  the sanitized names with ` (Sandbox)`, drawn by host controls.

### 3.4 The control socket

#### 3.4.1 Who listens, and where

- **The server listens;** the front end and `hyclone stop`/`status`
  connect. The server is the longer-lived side of a session, and the
  front end must be able to start after it, restart, or not run at all.
- **Path:** `<runtime dir>/control/control.sock`.
  - `control/` is created `0700` and checked as `shm/` is (owner, mode,
    no symlink, reached relative to the runtime directory's descriptor)
    [R runtime.rs:81-100]. It is separate from `server.sock` so that
    confinement (M4) can give guests the runtime directory's guest
    socket without this one (§3.4.8).
  - The socket is bound with umask `077`, and a stale one is replaced,
    as for `server.sock` [R runtime.rs:158-175; sys.rs:366-373].
  - It is never socket-activated: systemd's descriptors are left as they
    are [R sys.rs:424-452]. A control client therefore cannot start the
    server by connecting; starting is the command's job (§3.2).
- **Socket type:** `AF_UNIX`, `SOCK_SEQPACKET`. The kernel keeps record
  boundaries, so there is no reassembly and no partial record. The hop
  was measured at 4.5 µs p50 and 15.1 µs p99 for 64 bytes on this
  machine (display §5.1). Std has no seqpacket listener, so the socket,
  bind, listen and accept calls go into the server's fenced `sys` module
  (`rules/unsafe-fenced-and-documented.md`). `Peer::of` takes a
  `UnixStream` [R peer.rs:51]; an additive `Peer::of_fd` with the same
  checks is added to `hyclone-auth`.
- **The front end finds the directory** with the same rule as the
  server [R runtime.rs:25-33]. It checks the directory as the server
  does (owner, `0700`, not a symlink) before it connects.

#### 3.4.2 Authenticating the peer

On every accepted connection, in this order:

1. `Peer::of_fd`: `SO_PEERCRED` uid equal to the server's, and a pidfd
   [R peer.rs:43-122]. Another user is refused.
2. **Not a guest the server holds:** a peer whose pid is a live entry of
   the registry [R registry.rs:20-76] is refused. Before M4 this only
   stops a careless guest: guest code can start processes the server
   never sees (ARCHITECTURE.md §6.4).
3. **After M4: the server's own user namespace.** The peer's
   `/proc/<pid>/ns/user` must name the same namespace as the server's.
   It is read, then the pidfd is checked alive, as `Peer::ids` does
   [R peer.rs:148-162]. Confined guests are in their own namespace (display
   §6.1, M4), so they fail this check even if they reach the socket.
4. **Role and count.** The first record must be `Hello` within 2 s,
   naming the role: `frontend` or `cli`. At most one `frontend` and
   four `cli` connections at a time; one more is refused with
   `Goodbye(busy)`. A `cli` connection may only send `Status` and `Stop`.

Refusals are logged through a `RateLimit`, as guest-socket refusals are
[R server.rs:316-322].

**The front end checks the server** as well: the socket's `SO_PEERCRED`
uid must be its own. It does not try to prove that the peer is the real
`hyclone_server` (a check by executable path would be a heuristic), and
it does not need to: nothing it receives is trusted (§3.4.8).

#### 3.4.3 Framing and versioning

- **One record per datagram.** The header is the display ring's (display
  §4.2): `u16 type`, `u16 flags` (must be 0), `u32 length` (of the
  whole record), `u64 sequence`. Little-endian; no pointers, descriptors,
  paths of the host, port ids or area ids.
- **Fixed sizes.** Every type has one fixed record length, except the
  pixel records, whose length is fixed by their size field, which is one
  of four values (16, 32, 64 or 128 pixels square, B_RGBA32). Strings
  are a `u16` byte length and a fixed-size array; bytes past the length
  must be zero.
- **Limits:** the largest record is `Thumbnail` at 128 × 128 × 4 +
  32 = 65 568 bytes. A receive uses a buffer one byte larger and
  `MSG_TRUNC`; a record that is longer than its type allows, or than the
  buffer, ends the connection.
- **Sequence:** each side numbers its records from 1, without gaps. A gap
  or repeat ends the connection.
- **Version:** `Hello` carries a magic (`PDCS`), a major and a minor
  version, the role, and the limits the sender expects. The majors must
  be equal; each side then uses the smaller minor and sends no type that
  minor lacks. A type that is unknown, or too new for the agreed minor,
  ends the connection (fail closed, as the display ring does, display
  §6.2).
- **Decoding** is a pure function from bytes to a typed record, apart
  from the socket I/O (`rules/parse-apart-from-io.md`), with no
  allocation, no panic on any input, and typed ids
  (`rules/newtype-ids.md`). Both ends' decoders get the same fuzz corpus
  (§4, F1).

#### 3.4.4 The messages

**Front end → server** (and `cli`, where marked):

| Type | Body | Limit | What the server does |
|---|---|---|---|
| `Hello` | magic, major, minor, role, limits | once, first | version and role check |
| `Status` (cli too) | none | 4/s | answers `StatusReply` |
| `Stop` (cli too) | none | 1 per 5 s | the guest system's shutdown (§3.2) |
| `Snapshot` | none | 1 per 5 s | sends the whole app and replicant lists |
| `Launch` | prefix id (32 B), app token (u64) | 4/s | forwards to the guest Deskbar stand-in |
| `ReplicantShow` | replicant id (u32) | 4/s | asks the shelf host to show it live |
| `ReplicantRemove` | replicant id (u32) | 4/s | asks the shelf host to remove it |
| `Gallery` | open or closed (u8) | 2/s | sets the thumbnail rate (§3.7.5) |
| `Ping` | nonce (u64) | 1/s | `Pong` |

**Server → front end:**

| Type | Body | Limit |
|---|---|---|
| `Hello` | magic, major, minor, boot id (16 random bytes, new at each server start), prefix id | once, first |
| `StatusReply` | state (starting, running, stopping), session up (u8), counts | on change, and on request |
| `AppsBegin` / `AppsEnd` | generation (u64), count (≤ 512) | per snapshot |
| `App` | token (u64), category index (u8), flags (u8), name (≤ 256 B), signature (≤ 239 B) | ≤ 512 per snapshot |
| `AppRemoved` | token | on change |
| `Icon` | token, size (16, 32 or 64), pixels | on change |
| `ReplicantsBegin` / `ReplicantsEnd` | generation, count (≤ 96) | per snapshot |
| `Replicant` | id (u32), shelf (desktop or tray), state (live, zombie, quarantined), app name (≤ 256 B), replicant name (≤ 256 B), width and height (u16, ≤ 4096) | ≤ 96 per snapshot |
| `ReplicantRemoved` | id | on change |
| `Thumbnail` | id, size (128 for the gallery, 16 for the applet), pixels | §3.7.5 |
| `FolderOpen` | request id (u32), path relative to the shared folder (≤ 1024 B) | 1/s, §3.5.4 |
| `Notice` | code (u16), count (u32) | on change; codes only, no text |
| `Pong` | nonce | |
| `Goodbye` (both ways) | reason code (u16) | last record |

Twenty-two types in all, counting `Hello` once and each Begin/End pair once. The front end shows
notices in its own words from a fixed table: the guest never supplies
the text of anything the front end shows, other than the sanitized
names.

**Rates and queues.**

- **Inbound:** each connection has a token bucket for records (100 per
  second, a burst of 200) and the per-type limits above. Over the limit,
  records are dropped and counted; three overruns in 10 s end the
  connection.
- **Outbound:** each connection has one writer thread and a bounded
  queue of 4 MiB. The server's other threads never block on the front
  end: if the queue is full, the connection is ended and the front end
  resynchronizes with `Snapshot` when it reconnects.
- **Deltas, not replays:** after a snapshot, only changes are sent. An
  icon or thumbnail is sent only when its bytes changed.

#### 3.4.5 When either side ends or restarts

- **The front end crashes or quits.** The server sees end-of-file,
  drops the connection's state and goes on. Host Deskbar entries stay on
  disk, which is right: they are the user's menu. Starting an entry
  starts the front end again (§3.6.4).
- **The server crashes, stops or restarts.** The front end sees
  end-of-file. It marks the prefix "stopped", keeps its entries, and
  watches the runtime directory with the host node monitor for
  `control/control.sock` to appear; it never polls. On reconnection,
  the new `Hello` has a new boot id: the front end discards its
  per-connection state, asks for `Snapshot`, and compares the result with
  what is on disk, writing only what changed (§3.6.3). Tokens are
  stable across restarts (§3.6.2), so an unchanged guest gives no disk
  writes.
- **A stuck peer.** `Ping` gets `Pong` within 2 s, or the front end
  shows "not responding"; after 10 s it closes the connection and
  reconnects (the deadlines of display §6.2).
- **A launch while the runtime is down.** The front end runs
  `hyclone start` for that prefix and sends `Launch` once the session is
  up (`StatusReply` with session up), or gives up after 60 s with a
  notice. If another prefix is running, it asks the user first.
- **Stale answers.** A `Launch`, `ReplicantShow` or `ReplicantRemove`
  carries a token or id from the current snapshot generation; one from
  an older generation, or from before a restart, is refused by the
  server (`rules/teardown-and-stale-answers.md`).

#### 3.4.6 Why no record changes host security

- The control socket carries no policy. Policy is written only through
  `hyclone-policy`, by the command and the bridge's dialog (§3.2).
- `Stop` is what a guest can already do with `shutdown`
  [R server.rs:228-251].
- `Launch`, `ReplicantShow` and `ReplicantRemove` act only inside the
  guest.
- `Snapshot`, `Status`, `Gallery` and `Ping` return or rate-limit guest
  data.
- So a guest that reaches the socket as a front end, as it can before
  M4, gains nothing it does not have. A guest posing as the *server* to
  the front end (by binding a fake `control.sock` before M4, as the same
  user) can only send records the front end treats as hostile anyway:
  names that are re-validated and always shown with ` (Sandbox)`,
  pixels of a fixed size, and folder requests that are checked against
  the shared folder and the policy, with the user's consent on `ask`
  (§3.5.4).

#### 3.4.7 Every guest-derived field, and why it cannot hurt the host

| Field | Origin | Server | Front end |
|---|---|---|---|
| App or replicant name | guest file, guest program | the display title sanitizer, one implementation (display §6.5): UTF-8, controls and invisible characters removed, lookalikes of "Sandbox" removed, 64 characters | checks UTF-8, no C0/C1, ≤ 64 characters; appends ` (Sandbox)` itself; escapes for the desktop-entry format (§3.6.3); never puts it in a file name, `Exec`, a path or a command |
| Signature | guest attribute | ASCII letters, digits and `.+-_/` only, ≤ 239 bytes [V StorageDefs.h:16-19], else dropped | shown in the Applications tab only; never registered or used as a host signature (K3's rule) |
| Category | guest folder name | an index into a fixed list (§2.1); unknown folders map to "Other" | used for grouping only |
| Icon, thumbnail pixels | rendered in the guest | size field one of the allowed values; length must match exactly | wrapped in a host `BBitmap` of that size; every byte is a valid pixel, so nothing is parsed (display §5.3) |
| Width, height of a replicant | guest view | clamped to 1..=4096 | used only to lay out a tile, clamped again |
| Folder path | guest reference | mapped to a path relative to the shared folder by the server's own VFS, or refused (§3.5.4) | opened with `openat2` beneath the shared folder, no symlinks (display §6.3) |
| Token, replicant id | server-made | server-made (§3.6.2) | opaque; formatted as hexadecimal into the `Exec` line |
| Counts | guest program | capped (512 apps, 96 replicants) | capped again |

No field can make the front end allocate more than its fixed tables, run
a program other than its own, write outside its own files, or parse an
image format.

#### 3.4.8 A guest can never reach the socket or forge front-end messages: the plain truth

- **Before M4** a guest can reach `control.sock` (and any file of the
  host user, through `/SystemRoot` or raw system calls; ARCHITECTURE.md
  §6.4), and can pose as either side. §3.4.6 shows what that gains: no
  more than it has. The guest-held-pid check (§3.4.2, step 2) stops only
  careless guests.
- **From M4,** two independent mechanisms make it impossible:
  1. confined guests see the runtime directory without `control/` (the
     guest's mount view has only `server.sock`) [A: M4's mount design
     allows this];
  2. even through a leaked descriptor or path, a confined guest fails
     the user-namespace check (§3.4.2, step 3).
- **Guest data never reaches the front end except through the server's
  re-encoding:** the server never forwards guest bytes as they came,
  except fixed-size pixel arrays, and builds every record itself.

### 3.5 No second shell in the guest

#### 3.5.1 Two session modes

- **`shell = host`** (the default whenever the display back-end is the
  host's app_server, and for headless sessions): the guest runs no
  Tracker and no Deskbar. Their jobs start HyClone's stand-ins
  (§3.5.2). This is the mode the rest of this section describes.
- **`shell = guest`:** the guest's own Tracker and Deskbar run, as in
  G2 and G3 [R docs/goals/specs/G3-glteapot-tracker.md:6-8]. It is meant
  for the whole-desktop mode that replaces G2's remote path (display
  §3.3), where the guest desktop is one host window and duplicates
  nothing. In seamless mode with `shell = guest`, the bridge still
  refuses the desktop window (§3.5.3), so there is no second desktop;
  Deskbar would show as a sandbox window (§7 Q3).

#### 3.5.2 What the session starts instead

The server keeps one launch file in the prefix,
`boot/system/settings/user_launch/hyclone-shell`. The user session daemon
reads `settings/user_launch` of the system after the system's
`data/user_launch` [V LaunchDaemon.cpp:512-536], and a later file amends
a job with the same name [V LaunchDaemon.cpp:1586-1629]. The file amends
four jobs (written here in the launch file format, as this design's own
text):

```
service x-vnd.Be-TRAK { launch /boot/system/bin/pd_tracker }
service x-vnd.Be-TSKB { launch /boot/system/bin/pd_deskbar }
job x-vnd.airos-SystemUpdater-boot-check { disabled }
job create-installer-link { disabled }
```

- **The job names stay.** Messengers and `GetData` for the Tracker and
  Deskbar signatures [V Messenger.cpp:319-341] reach the stand-ins, and
  `requires x-vnd.Be-TSKB` is still satisfied
  [V data/launch/user:71-75].
- **System Updater's check** waits for Tracker and Deskbar
  [V data/launch/user:52-59], and updating the guest system is the
  runtime's or the user's job; it is disabled (§7 Q5). The
  installer link writes into `~/Desktop` [V data/launch/user:77-84],
  which is not shown; it is disabled.
- **The file is written by the server** at session setup, only when its
  bytes differ, as the prefix's `passwd` is [R main.rs:156-165]. It is
  removed when `shell = guest`. The guest can edit it; that only changes
  the guest's own session (§3.5.3 holds regardless).
- **The real binaries are hidden from the guest.** `BRoster::Launch`
  does not need launch_daemon [V Roster.cpp:1922, 1964], so a guest app
  could still start `/system/Tracker` by signature or by folder. The
  server's package file system therefore hides `Tracker` and `Deskbar`
  of the system package while `shell = host`.
  - The kernel's packagefs has a mechanism with this meaning: per-package
    blocked entries, read from the volume's `settings/packages`
    [V src/add-ons/kernel/file_systems/packagefs/volume/PackageSettings.cpp:19-20, 174-215].
    `hpkgvfs` does not implement it [R: no match for "Blocked" in
    `crates/hpkgvfs/src` or `crates/hyclone-vfs/src`].
  - F2 adds blocked entries to `hpkgvfs` with the kernel's semantics,
    fed from two sources: the guest's own `settings/packages` (parity),
    and a server-side list (Tracker and Deskbar of the system package)
    that the guest cannot see or edit. The exact entry-path format is
    **to verify** in `PackageSettings.cpp`.
- **The stand-ins** are three guest programs, C++ against the guest's
  libbe, in a HyClone guest package (the K1 add-on package of display
  M1b):
  - `pd_tracker`, signature `application/x-vnd.Be-TRAK`: the desktop
    shelf's front door, folder opens and the observer messages file
    panels send;
  - `pd_deskbar`, signature `application/x-vnd.Be-TSKB`: the tray
    shelf's front door, the application scan, launches, and the
    supervisor of the shelf host;
  - `pd_shelf`: the shelf host (§3.7), the only one of the three that
    loads replicant code or renders guest icons.

  The two front doors load no add-on and parse no image, so the services
  launch_daemon restarts without a throttle [V LaunchDaemon.cpp:575-592]
  are the parts least likely to crash. That a stand-in with the Tracker or
  Deskbar signature is the one the registrar resolves, once the real
  binaries are hidden, is **to verify**.

#### 3.5.3 What a guest app gets when it asks for the shell

| Request | Answer |
|---|---|
| `BDeskbar` queries: frame, location, expanded, item counts, `HasItem` [V Deskbar.cpp] | `pd_deskbar` answers from its own state: a zero frame, the default location, the tray items it holds |
| `BDeskbar::AddItem(BView*)` (`kMsgAddView`), `AddItem(entry_ref*)` (`kMsgAddAddOn`) [V Deskbar.cpp:353-391] | forwarded to the shelf host; the reply carries its id or its error |
| `BDeskbar::RemoveItem` | forwarded to the shelf host |
| Any other Deskbar message (location changes, auto-raise, and the rest) | `B_NOT_SUPPORTED`, with no effect |
| Scripting of the desktop shelf (`Replicant`) [V Shelf.cpp:96-115] | forwarded to the shelf host, which answers as a shelf; reply deadline 2 s, else `B_TIMED_OUT` |
| `B_REFS_RECEIVED` with folders, or `be_roster->Launch` of a folder | `pd_tracker` sends `FolderOpen` (§3.5.4) |
| File panels' start/stop watching [V FilePanelPriv.cpp:278, 295, 1731, 1748] | accepted, never notified |
| Any other Tracker message | `B_NOT_SUPPORTED` |
| Tracker add-ons | unavailable: they run inside Tracker, which does not run |

On the host side, **the bridge refuses the shell's windows** whatever
the guest does: the desktop look and feel [V WindowPrivate.h:14, 19] are
not in the bridge's allow-lists, nor are floating-all feels (display
§6.2). A guest that copies Tracker under another name and runs it gets
no desktop on the host.

#### 3.5.4 Folder opens, routed through the front end

1. `pd_tracker` gets a folder reference and sends the guest path to the
   server (§3.6.1's channel), at most one a second.
2. The server resolves the path with its own VFS. If it lies inside the
   guest's view of the shared folder, it becomes a path relative to the
   shared folder; otherwise it is refused, and a `Notice` (code
   "folder outside the shared folder") is counted, sent at most once a
   minute. With no shared folder configured, every request is refused.
3. The front end applies `folder.to-host`. On `ask`, it shows a host
   alert in the form of the display's consent dialog, with the same
   rules against click-jacking: modal and frontmost, buttons enabled
   after about 1 s, no default button during the delay, at most one at a
   time, and a "Deny" asks again at most once a minute (display §6.3).
   "Allow always" and "Never" run `hyclone sandbox folder on|off`.
4. On allow, it opens the path with `openat2` beneath the shared folder's
   descriptor, refusing symlinks and magic links (display §6.3), and
   asks the host's Tracker to show the opened directory, by its
   `entry_ref` rather than by a path [A: the host API to open a folder
   from an `entry_ref` taken from a descriptor; to verify on both hosts].

### 3.6 Installed software and host Deskbar entries

#### 3.6.1 The guest scan, and the channel to the server

- **Who scans:** `pd_deskbar`, in the guest, with the guest's own
  libraries. It lists what the guest's Deskbar would: the effective
  `menu_entries`, settings first, then data [V BarWindow.cpp:114-137],
  merged through the guest's own Tracker code (§2.1), one level of
  category folders, links resolved in the guest. Paths are never
  resolved on the host: a guest link resolved by the host would be a
  path-traversal deputy.
- **What it keeps:** entries whose target is an executable with an
  application signature [V AppFileInfo.cpp:42, 55]. Background
  applications (per `BEOS:APP_FLAGS`) are left out [A: the flag to
  test]. At most 512 entries; the rest are counted and dropped.
- **Icons are rendered in the guest.** `pd_deskbar` asks the shelf host
  to render each icon with the guest's icon code into B_RGBA32 bitmaps
  of 16, 32 and 64 pixels. The shelf host is the guest process that may
  crash (§3.7.4). The host never sees vector data, bitmaps in a guest
  format, or any file a guest made.
- **Sync.** `pd_deskbar` watches the merged directories and the
  `menu_entries` files with guest node monitoring, waits 2 s after the
  last event, rescans, and sends only the differences. That package
  activation changes give node-monitor events in the merged directories
  under `hpkgvfs` is **to verify**.
- **The guest–server channel.** Two new servercalls, with the server's
  usual checks (HARDENING.md, the S checklist):
  - `frontend_attach(role)` with role `deskbar`, `tracker` or `shelf`:
    the first live team to attach a role holds it until its pidfd says it
    ended; others get `B_NOT_ALLOWED`. The server returns a port it owns,
    on which it posts server-to-guest records (`Launch`, `ReplicantShow`,
    …), so the guest waits with an ordinary `read_port`, an event and not
    a poll [A: the server can create a port on a team's behalf and post
    to it; check ipc.rs in F3].
  - `frontend_post(record, length)`: one guest record of the fixed
    formats of §3.4.3, read once from guest memory into a server buffer
    of the type's size, then validated.

  A squatter on a role can block the real stand-in. That denies only the
  guest's own entries, which a hostile guest can do anyway. How a
  HyClone guest program reaches a new servercall (the glue the guest test
  programs link with) is **to verify** in F3.
- **The server's part:** it sanitizes names (display §6.5), checks
  signatures, assigns tokens, keeps the latest snapshot in memory only,
  and forwards changes to the front end. It writes nothing to disk for
  this.

#### 3.6.2 Tokens

- A token is a stable 64-bit value: an in-tree, non-cryptographic hash
  (FNV-1a, a few lines of own code) of the prefix id and the guest path
  of the menu entry. Stable tokens make stable file names, so an
  unchanged guest means no disk writes across restarts.
- A guest controls the path, so it can make two of its own entries
  collide. The server keeps the first and counts the second. A collision
  never reaches another prefix: the prefix id is part of the input and of
  the file name.

#### 3.6.3 The host entries

**Mechanism: freedesktop desktop entries**, one per guest application,
in `$XDG_DATA_HOME/applications` (else `~/.local/share/applications`).
Both hosts list that directory in Deskbar (§2.6, §2.7), and so does any
freedesktop menu, which serves display M7's hosts as well. Executable
files in the Deskbar menu directory (the NetPlus way, §2.6) were
considered: they show icons on Vitruvian, but they are a second
mechanism, and they would show on Koan beside the mounted applications
(§7 Q6).

- **File name:** `planetdepot-<prefix id, 16 hex>-<token, 16 hex>.desktop`.
  Nothing in it comes from the guest.
- **Content,** built by the front end from validated fields; a sketch of
  the fields, not of code:

```
[Desktop Entry]
Type=Application
Name=<sanitized guest name> (Sandbox)
Comment=<prefix label>, in the PlanetDepot sandbox
Exec=/usr/bin/planetdepot --launch <prefix id>:<token>
TryExec=/usr/bin/planetdepot
Icon=<$XDG_DATA_HOME>/planetdepot/icons/<prefix id>-<token>.png
X-PlanetDepot-Prefix=<prefix id>
X-PlanetDepot-Token=<token>
```

- **`Exec` holds no guest data:** the front end's own path and two
  hexadecimal numbers, with no field codes (Vitruvian expands `%c` to
  the name [V DesktopEntryLauncher.cpp:122-124]) and no characters that
  need quoting. The front end refuses to write entries if its own path
  has characters outside `A–Z a–z 0–9 / _ . -`, and says so once.
- **`Name`** is the sanitized name plus ` (Sandbox)`, with the
  desktop-entry escapes applied (`\` written as `\\`; no control
  characters remain to escape). The prefix label, which the user chose,
  goes in `Comment`. Two prefixes with the same app show the same name;
  the comment tells them apart (§7 Q7).
- **The icon** is a PNG the front end encodes from the 64-pixel pixels
  with the host's Translation Kit: the host encodes trusted pixels and
  parses nothing [A: a PNG translator on both hosts; that both hosts
  accept an absolute `Icon` path is **to verify**].
- **`TryExec`** hides the entries if PlanetDepot is uninstalled
  [V Koan DesktopEntry.cpp:758-768, 796]; whether Vitruvian's scanner
  honours it is **to verify**.
- **On Koan** each entry is an application with signature
  `application/x-vnd.xdg-<desktop file ID>` [V Koan PORTING.md:1186-1188],
  so the guest app's signature never becomes a host signature.

**Writes, only on change** (`rules/disk-wear.md`):

- For each entry, the front end renders the bytes, compares them with
  the file on disk, and writes only if they differ, through a temporary
  file in the same directory and a rename. Icons the same.
- The front end keeps no other state file: the directory itself, filtered
  by the `planetdepot-<prefix id>-` prefix and the
  `X-PlanetDepot-Prefix` key, is the record of what it wrote. It
  removes only files that match both.
- **Install:** a new `App` record → a new file. **Uninstall:**
  `AppRemoved` → the file and its icon removed. **After a reconnect:**
  the snapshot is compared with the directory; only differences are
  written or removed.
- **Prefix removal or `deskbar.entries = off`:** every file of that
  prefix id is removed, and its icons.
- **Limits:** at most 512 entries per prefix; at most 20 file writes a
  second, the rest queued (bounded by the entry limit).

#### 3.6.4 Launching

1. The host Deskbar runs `planetdepot --launch <prefix>:<token>`.
2. PlanetDepot is single-launch: a second start hands its arguments to
   the running instance [A: `B_SINGLE_LAUNCH` and `B_ARGV_RECEIVED`
   behave so when the host starts a desktop entry, on both hosts].
3. The front end sends `Launch` (starting the prefix first if needed,
   §3.4.5).
4. The server posts it to `pd_deskbar`'s port; `pd_deskbar` looks the
   token up in its own table and launches the entry with the guest
   roster. The token never maps to a host path; the worst a forged
   `Launch` does is start a guest application inside the guest.

### 3.7 Replicants: a guest shelf host, a gallery and an applet

#### 3.7.1 The rule

Guest replicant code never loads into a host process: not the host's
Deskbar, Tracker, PlanetDepot or its applet. Instantiating an archive
loads the add-on its `add_on` signature names into the instantiating
process [V Archivable.cpp:663-716]. On the host that would run guest
code with the user's full rights. So guest archives never leave the
guest: the bridge's drop types are `text/plain` and `image/png` only
(display §6.3), and no control record carries an archive.

#### 3.7.2 The shelf host

`pd_shelf` is one guest process. It owns the desktop shelf and the tray
shelf, and instantiates every replicant inside the sandbox, as Tracker
and Deskbar do on the real system (§2.4).

- **Adding.** Archives come from the two front doors: `kMsgAddView`,
  `kMsgAddAddOn` and shelf scripting (§3.5.3). An add-on reference is a
  guest path, loaded in the guest with the tray's two entry points
  [V StatusView.cpp:95-96, 637-700]. The shelf host also has a bridged
  guest window, "Sandbox shelf", that accepts replicant drags from other
  guest windows: a drag between two guest windows stays inside the guest
  app_server [A: guest-to-guest drags stay guest-internal under the
  bridge; settle in M5].
- **One window per replicant.** Each replicant lives in its own guest
  window holding a one-replicant `BShelf` that saves to memory
  (`SetSaveLocation` with a `BDataIO` [V Shelf.cpp:906]). The window is
  not forwarded to the host until the user asks for it (§3.7.3). So a
  live replicant can be shown alone, with a trusted host title.
  [A: a window flag the seamless decorator of display M5 honours, "do
  not forward"; a guest that sets it on its own windows only hides them,
  which is not spoofing.]
- **Persistence.** The shelf host keeps one store in the guest,
  `B_USER_SETTINGS_DIRECTORY/PlanetDepot/shelves`, a flattened message
  with each replicant's archive, shelf and state. It writes the store
  only when its bytes change, unlike `BShelf::Save`, which erases and
  rewrites on every destruction [V Shelf.cpp:551-553, 703-724]. At its
  first start it imports, once, Tracker's `tracker_shelf`
  [V DeskWindow.cpp:74, 263-273] and Deskbar's `replicants`
  [V StatusView.cpp:97-98, 479-507], and never writes those files: a
  later `shell = guest` session finds them as it left them. Whether a
  flattened message is byte-stable for an unchanged shelf is **to
  verify** (if not, the store is compared field by field).
- **Limits** (initial values, fixed in the shelf host and checked again
  by the server):
  - 64 desktop replicants and 32 tray replicants;
  - 256 KiB per archive and 4 MiB for the store;
  - 4 live replicant windows forwarded at once;
  - replicant windows drawn at most 30 times a second, and pulse no
    faster than every 100 ms;
  - one `be:load_each_time` replicant per class and add-on, as the shelf
    already enforces [V Shelf.cpp:1286-1298].

#### 3.7.3 What the host shows: one model, two views

- **The model** is in the PlanetDepot application: the `Replicant`
  records (sanitized app and replicant names, shelf, state, size) and
  their thumbnails.
- **The gallery** is the primary view, the "program the user runs". It
  is a host window of the PlanetDepot application, opened from its own
  host Deskbar entry ("Sandbox replicants", written by the front end
  with no guest data) or from the applet. A grid of tiles: each shows the
  replicant's thumbnail, and under it a label drawn by the host,
  `<app name> — <replicant name> (Sandbox)`. A tile's actions are real:
  - "Show" (or a double click): `ReplicantShow`, and the replicant's
    own guest window is forwarded through the bridge, live, titled
    `<replicant name> (Sandbox)` by the bridge's rule (display §6.5);
  - "Remove": `ReplicantRemove`, after a confirmation;
  - quarantined replicants show "Enable", which clears the quarantine.
  Keyboard: arrow keys move between tiles, Enter shows, Delete removes.
- **The applet** is the compact view: a host Deskbar tray replicant
  shipped by PlanetDepot (host code only), added with
  `BDeskbar::AddItem(entry_ref*)` [V Vitruvian Deskbar.cpp:376; Koan
  Deskbar.cpp:376] and kept by the host tray in its `replicants` file. It
  shows one icon; its menu lists the replicants with 16-pixel
  thumbnails, "Show" for each, and "Show all…", which opens the gallery.
  It gets its data only from the PlanetDepot application by
  `BMessenger` on the host, never from the socket, and validates what it
  gets. If PlanetDepot is not running, the menu says so and offers to
  start it.
- **Why both, and why one model:** the applet is always visible and costs
  almost nothing, but a tray menu cannot hold live replicants. The
  gallery holds every replicant at a usable size. Two views of one model
  keep one source of truth (`rules/one-source-of-truth.md`), and either
  view can be left out without changing the other.
- **Why the gallery is not itself live.** A live grid would need the
  front end to map guest surfaces, making it a second bridge client, or
  would need guest-drawn labels, which cannot be trusted. Live use is
  one click away, through the bridge, with a trusted title. A live grid
  as a bridged guest window is the alternative (§7 Q8).

#### 3.7.4 Crashes

- **A crashing replicant takes down only `pd_shelf`.** The front doors
  and the guest session go on.
- **`pd_deskbar` supervises it,** not launch_daemon, because services
  restart with no throttle [V LaunchDaemon.cpp:575-592]. Restarts back
  off 1 s, 4 s and 16 s; after 3 crashes in 10 minutes it stays down and
  the front end shows a `Notice` with a "Restart" button. A user action
  resets the count.
- **Blame:** before instantiating each replicant, the shelf host tells
  its supervisor its id over a pipe. A crash during instantiation
  quarantines that replicant: it comes back as a zombie and is not loaded
  until the user enables it (zombies exist in the shelf already
  [V Shelf.cpp:1322-1328]). A crash at any other time is not blamed on
  one replicant; after the third, the shelf host starts with every
  replicant quarantined.
- **Icon rendering** for §3.6.1 runs in the same process with the same
  supervision; a crash while rendering an icon drops that icon, not the
  entry.

#### 3.7.5 Thumbnails, rates and the display budget

- **How they are made:** the shelf host captures each replicant window's
  content in the guest [A: the guest call a program uses to capture its
  own window, cf. `QueueCapture` in display §3.1; if none fits, the
  thumbnail is the replicant's application icon], and scales it to 128
  and 16 pixels.
- **Rates:** with the gallery open, each visible replicant at most once
  every 2 s; with it closed, at most once every 30 s; never more than 8
  thumbnails a second in all; and only when the bytes changed. The
  server enforces the same caps.
- **Cost against the budget.** The display budget is under 0.50 ms p99
  added per record on the display ring (display §5). Thumbnails do not
  use the ring: they go guest → server → control socket on their own
  threads. Per 128-pixel thumbnail (64 KiB):
  - one bounded read from guest memory, about the cost of a 64 KiB copy:
    a 256 × 256 × 4 copy took 4.5 µs (display §5.1);
  - a size check, no parse;
  - one socket send: 64 KiB measured at 10.0 µs p50 and 32.3 µs p99
    (display §5.1).

  So about 40 µs p99 each, and at 8 a second about 0.03% of one core.
  With 96 replicants, a full refresh takes 12 s at the cap. That is the
  price of the bound.
- **Live replicant windows** are ordinary bridged windows. At most four
  are forwarded at once, each drawn at most 30 times a second, so they
  stay within what the display harness of M3 measures.

#### 3.7.6 Input and drag and drop

- Input reaches a live replicant as it reaches any guest window: from
  the host to the guest only, to the window under the pointer or with
  focus (display §4.1, §6.2).
- Drops onto a replicant follow `drop.to-guest`, and drags out of one
  follow `drop.to-host`, with the shared-folder rules for files (display
  §6.3). A replicant's own dragger produces a `B_ARCHIVED_OBJECT` drag,
  which is not an allowed drop type, so a replicant can never be dropped
  onto the host.
- The gallery's thumbnails are host pixels: dragging one does nothing.

### 3.8 Logging and disk writes

Every log call this design adds, with what triggers it
(`rules/bounded-logging.md`):

| Where | Trigger | Bound |
|---|---|---|
| server | control connection refused | `RateLimit` |
| server | a control connection ended for a protocol error | `RateLimit`, the reason code only |
| server | a role squatted (`frontend_attach` refused) | `Condition`: when it appears and when it clears |
| server | guest records dropped (rate, size, count limits) | counted; one line per minute with the count |
| server | stand-in or shelf host crash and restart | `Condition` with the count |
| front end | a write or removal failed | `Repeats`: once per run per file |
| front end | cannot write entries (unsafe own path, no directory) | once per run |
| shelf host | replicant quarantined | once per replicant per run |

Guest text is never logged except through `shown`, truncated and
escaped. Nothing carries over between runs.

Disk writes (`rules/disk-wear.md`): the policy store, the launch file in
the prefix, the desktop entries, the icons and the shelf store are all
written only when their bytes change. Snapshots, tokens and thumbnails
live in memory only. A restart of the server, the front end or the
session writes nothing when nothing changed; F5 and F7 test this with
inode, mtime and ctime checks, as `tests/guest/restart.sh` does
(HARDENING.md, the S checklist).

## 4. Milestones

Each milestone has a writer (a subagent in its own worktree) and a
different, read-only reviewer (§5). Tests come first and are shown red.
Host-side milestones (F4, F5, F7's applet and gallery) are written in
the host trees through their own worktrees, never in the Vitruvian
checkout that holds user changes.

Dependencies on the display design: F2 needs M1a (a user session) and
M1b (a screen for the stand-ins' app_server); F8 needs M5; F9 needs M4.

- **F0: the policy store and the commands.**
  - `hyclone-policy`: parse, render, prefix id, keys, defaults, write on
    change through a rename; and `hyclone sandbox …`, `hyclone prefix …`,
    `hyclone start|stop|status`, `show --porcelain`.
  - Tests first: round trip of every key; a set to the same value leaves
    inode, mtime and ctime unchanged; a malformed line is refused with one
    bounded message; concurrent writers never leave half a file; the
    porcelain output is stable (golden text); unknown keys survive a
    rewrite.
  - Done when the tests pass, display M5's bridge can use the crate, and
    `hyclone sandbox show` works on a fresh prefix.
- **F1: the control socket in the server.**
  - Listener, the checks of §3.4.2, framing, `Hello`, `Status`, `Stop`,
    `Ping`, `Goodbye`, the queues and rates; `hyclone status` and
    `hyclone stop` as clients.
  - Tests first, as hostile-client tests: an oversized datagram, a
    truncated one, a wrong length for the type, an unknown type, a type
    beyond the agreed minor, a sequence gap, no `Hello` in 2 s, a `cli`
    sending `Launch`, a second front end, a flood past the buckets, a
    reader that never reads (the server must not block: another client's
    `Status` still answers). Another user's connection is refused (the
    security suite). A registered guest pid is refused.
  - A fuzz target on the record decoder (10 minutes in the matrix), and
    the same corpus for the front end's decoder in F4.
  - Restart: the server restarted with a client waiting gives a new boot
    id and the client resynchronizes.
  - Done when all pass, plus the gates and the security suite.
- **F2: no second shell** (after M1a and M1b).
  - The launch file, written on change; blocked entries in `hpkgvfs`
    with the kernel's semantics and the server-side list; minimal
    stand-ins that hold the signatures and answer §3.5.3's table with
    refusals.
  - Tests first:
    - a G1 step: 30 s after the session starts, no team ran the images
      `/boot/system/Tracker` or `/boot/system/Deskbar` (counted from the
      server's team registrations, not by sampling); no guest window has
      the desktop look or feel (a guest probe program);
    - a guest program calls `be_roster->Launch` with Tracker's
      signature and with a folder: Tracker does not start;
    - a guest program uses `BDeskbar` (`IsRunning`, `Frame`,
      `AddItem` of a view, `RemoveItem`) and gets the answers of
      §3.5.3, not a hang;
    - a guest program opens a `BFilePanel`, navigates, and closes it;
    - `hpkgvfs` blocked entries: parity tests against the
      `PackageSettings.cpp` semantics;
    - `shell = guest` brings Tracker and Deskbar back.
  - Done when these pass on a fresh prefix, twice.
- **F3: the scan and the guest channel.**
  - `frontend_attach`, `frontend_post`, the server's port; the scan in
    `pd_deskbar`; icon rendering in `pd_shelf`; the server's
    validation, tokens and snapshot.
  - Tests first: guest fixture apps (plain-text recipes built in the
    test, no compressed fixtures) with hostile names (bidirectional
    overrides, Hangul fillers, lookalikes of "Sandbox", 10 000 bytes, no
    UTF-8), hostile signatures, 600 entries, a colliding path; a crashing
    icon (the shelf host dies, the entry stays without its icon); a
    second team attaching a held role; installing and removing a package
    gives one `App` and one `AppRemoved`; an unchanged rescan sends
    nothing.
  - Done when a Rust test client sees the expected records from a real
    guest session.
- **F4: the PlanetDepot application, its panel and its socket client.**
  - Host C++ for Koan and Vitruvian: the model, the client, the decoder,
    the panel of §3.3 on top of F0's commands.
  - Tests first: the decoder against F1's corpus; a fake server in Rust
    driving the client through end-of-file, restart, stuck peer and a
    flood; every panel control changes the store through the command
    (checked by reading it back); keyboard navigation and labels; light
    and dark.
  - Done when both hosts build it and the tests pass in each host's
    test runner.
- **F5: host Deskbar entries and launch.**
  - The entry writer, icons, removal, prefix removal, single launch,
    start on launch.
  - Tests first: golden desktop files for hostile names (the `Exec`
    line never changes with the name); a restart of each side writes
    nothing (inode and times); removal leaves foreign files in the
    directory alone; a `Launch` with an old generation is refused.
  - In QEMU on a Koan image and on a Vitruvian image: a guest app
    installed with `pkgman` appears in Deskbar as `<name> (Sandbox)`,
    starts from there, and disappears when removed.
  - Done when both QEMU checks pass.
- **F6: folder opens through the front end** (after the shared-folder
  plan).
  - Tests first: a guest open outside the shared folder is refused with
    one notice; inside it, `ask` shows the dialog once, with the
    click-jacking rules; a symlink inside the shared folder leading out
    is refused.
- **F7: replicants, the gallery and the applet.**
  - The shelf host, its store and import, the supervisor, the
    `Replicant` and `Thumbnail` records, the gallery and the applet.
  - Tests first: a guest program adds a replicant by `BDeskbar::AddItem`
    and by shelf scripting, and one record appears; 100 adds stop at the
    limits; a replicant that crashes on load is quarantined after one
    crash; a replicant that crashes later stops the shelf host after
    three crashes in 10 minutes and nothing else; the thumbnail rate never
    exceeds the caps under a guest that redraws continuously; the shelf
    store is not rewritten by a restart; no host process ever maps a guest
    add-on (checked by the host processes' maps in the QEMU test).
  - Done when the gallery and the applet show a guest replicant's
    thumbnail on both hosts.
- **F8: live replicants through the bridge** (after M5).
  - "Show" forwards the replicant's window, titled `… (Sandbox)`; input
    reaches it; drops follow the policy; a dragger drag to the host is
    refused; at most four are forwarded.
  - Done when M3's harness still passes with four live replicants
    drawing at their cap.
- **F9: the hard boundary** (after M4).
  - Tests: a confined guest cannot see `control/`; a confined process
    given a connected descriptor fails the namespace check; a fake
    `control.sock` cannot be bound by a confined guest.

## 5. How the work is done

- **Writer** per milestone, in its own worktree, with this document and
  `docs/bug-fixing.md`. It writes the failing tests first and shows them
  red, then the code. It reports the commits, the red and green
  evidence, every test it changed with the reason, the new `unsafe`
  sites, and what it did not do.
- **Reviewer,** a different read-only subagent. It works from the code,
  checks every guest-derived field against §3.4.7, the logging table of
  §3.8, the write-on-change claims with the restart test, the `unsafe`
  fence, lock order and no lock across a wait, and every citation against
  the sources. It looks for weakened tests and removed assertions in the
  diff. Findings go back to the writer until nothing blocks.
- **Host-side writers** follow the host tree's own rules (Vitruvian
  AGENTS.md: BeAPI compatibility, no other toolkit, no control without
  behaviour, accessible names where supported, light and dark), work in
  their own worktrees of the host trees, and never touch the Vitruvian
  checkout that has user changes.
- **Verifier** (the main session): audits the test diffs itself,
  rebuilds, runs the matrix of `docs/bug-fixing.md` (gates, Miri for
  `unsafe`, fuzz targets for the decoders, the security suite for the
  socket, G1 and restart for F2 and F5), and the QEMU checks for F5 and
  F7. It merges, and pushes only when the owner says so. It notifies
  running writers on each merge, as `docs/bug-fixing.md` requires: F0's
  crate and F1's framing are shared with display M5.

## 6. Assumptions and claims to verify

| # | Claim | Settled in |
|---|---|---|
| 1 | Which of two same-named merged menu entries wins in the guest tree | F3 |
| 2 | Whether the guest Deskbar shows the link name or `SYS:NAME` | F3 |
| 3 | The packaged user launch file has the same job names and targets as the source tree | F2 |
| 4 | Whether archived-view tray items persist across a Deskbar restart | F7 |
| 5 | A file panel works when Tracker's signature answers nothing | F2 |
| 6 | The preferred application of the folder type in the packaged MIME database | F2 |
| 7 | The registrar resolves the stand-ins for the Tracker and Deskbar signatures once the real binaries are hidden | F2 |
| 8 | The entry-path format of packagefs blocked entries | F2 |
| 9 | Package activation gives node-monitor events in the merged menu directories under `hpkgvfs` | F3 |
| 10 | How a HyClone guest program reaches a new servercall; the server can create and post to a port for a team | F3 |
| 11 | The background-application flag to test when scanning | F3 |
| 12 | A flattened shelf message is byte-stable for an unchanged shelf | F7 |
| 13 | A guest program can capture its own window's content | F7 |
| 14 | Guest-to-guest drags stay inside the guest under the bridge; a "do not forward" window flag for the seamless decorator | M5, F8 |
| 15 | Both hosts accept an absolute `Icon` path; both have a PNG translator; Vitruvian's scanner honours `TryExec` | F5 |
| 16 | Single launch hands `--launch` to the running instance when the host starts a desktop entry | F5 |
| 17 | The host node monitor reports changes in `$XDG_CONFIG_HOME` and the runtime directory | F4 |
| 18 | The host API to open a folder from an `entry_ref` | F6 |
| 19 | The host accessibility API for accessible names | F4 |
| 20 | How the server starts the guest system's own shutdown | F1 |
| 21 | K1 delivers `/usr/bin/hyclone`, the user units and `/usr/bin/planetdepot` at these paths | F0, F5 |
| 22 | M4's mount view can give guests `server.sock` without `control/` | M4, F9 |

## 7. Questions for the owner

1. **Dependencies:** none are needed. FNV-1a, the record codec and the
   policy parser are in-tree code; the host side uses only host APIs.
   Confirm that the host's Translation Kit for PNG output counts as a host
   API, not a dependency.
2. **One running prefix at a time** per user, switching by stop and
   start (§3.2). Or should two prefixes run at once, each with its own
   runtime directory?
3. **`shell = guest` in seamless mode:** allow it (the guest Deskbar
   shown as a sandbox window, the desktop always refused), or allow
   `shell = guest` only in the whole-desktop mode?
4. **Which guest categories** go to the host Deskbar by default: all, or
   all but "Desktop applets" and "Preferences"?
5. **System Updater in the sandbox:** disabled in `shell = host` (§3.5.2).
   Should guest system updates be offered by the front end instead?
6. **Vitruvian icons:** its "Installed applications" submenu shows no
   icons. Accept that, or also write NetPlus-style entries on Vitruvian
   (a second mechanism)?
7. **Duplicate names across prefixes** show the same `Name` with the
   prefix label in the comment, keeping the decided `Title (Sandbox)`
   format. Or should the label be part of the suffix, for example
   `Title (Sandbox: work)`?
8. **The gallery:** thumbnails with live view on demand (§3.7.3), or a
   live grid as one bridged guest window, whose labels inside would then
   be guest-drawn and untrusted?
9. **One shelf host for all replicants** (a crash restarts all of them),
   or one guest process per replicant (more memory, a crash takes only
   one)?
10. **Tray replicants on the host:** the applet lists them; should a
    tray replicant that is a status icon also get its own host tray icon
    (host-drawn from its thumbnail), or stay in the applet's menu?
11. **Headless sessions** (no back-end): `shell = host` as well, so that
    no Tracker runs unseen?
