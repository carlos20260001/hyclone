# The PlanetDepot front end: settings, a control socket, host Deskbar entries, and no second shell

- **Status:** design, revision 4 (2026-12-27). No production code yet.
- **Revision 4:** the launch socket gets peer checks, no ancillary data,
  a strict token grammar and a lock against two cold starts; option D
  says whom it serves; the registrar's handling of an exited
  `pd-launch` is verified; two citations are corrected (§3.6.4, §3.6.3,
  §6).
- **Revision 3** answers two re-reviews of revision 2, all in the
  Vitruvian entry path (§2.6, §3.6.3, §3.6.4, F5b):
  - a second click on an entry now starts a short-lived launcher that is
    never the front end, so it is never "already running";
  - the root helper applies the title sanitizer and the suffix itself,
    and refuses `\`, `;` and a leading `-` in names;
  - concurrent runs of `vos-desktop-sync` need a lock in the script, a
    change to the Vitruvian tree;
  - `pkexec` and `polkitd` become dependencies of PlanetDepot's Vitruvian
    package;
  - the entries also show in "Installed applications".
- **Revision 2** answers two reviews of revision 1:
  - the control socket: what peer credentials prove when a descriptor is
    passed, no ancillary data, `SO_PEERPIDFD` required, bind then
    rename, and the slots and the fake server before M4 (§3.4);
  - stable tokens with no refusal after a restart, and a record for every
    control (§3.4.4, §3.4.5);
  - host entries redesigned for each host: user desktop entries on Koan,
    and on Vitruvian a small root helper feeding `vos-desktop-sync`; every
    field validated, every file opened through a directory descriptor,
    and host-side caps on writes (§3.6);
  - corrected facts on both hosts, on file panels, tray persistence,
    zombies, exclusive launch, blocked entries and package events (§2);
  - resolved claims moved out of §6, with their evidence.
- **Relates to:**
  - `architecture-display.md` (revision 3): the window bridge, the
    clipboard and drop policy and its store (§6.3), the ` (Sandbox)` suffix
    (§6.5), and milestones M1a (a real user session), M4 (confinement)
    and M5 (seamless windows);
  - ARCHITECTURE.md §6.4 (the security boundary is the host user today);
  - the goal specs K1 (Koan packaging), K2 (HaikuDepot source) and K3
    (Deskbar launchers), which this design refines;
  - the shared-folder plan (`architecture-shared-folder.md`, to be
    written), which replaces `/SystemRoot`.
- **Method:** `docs/bug-fixing.md`, "When a fix needs a design": the
  work is a contract between five components (the runtime, guest launch
  data, guest stand-in programs, the host front end and the host
  Deskbar).

Sources and how claims are marked:

- **The guest tree:** the air/OS checkout `hyclone-deps/airos` beside
  this repository, commit `12ad0480dc`, the tree the guest objects come
  from (as in architecture-display.md). `src/…`, `data/…`, `build/…` and
  `headers/…` without a prefix are in it.
- **The Vitruvian tree:** a VitruvianOS checkout at commit `e5138e01f2`
  (V\OS 0.7.0 plus the app_server restore), cited as "Vitruvian …". The
  checkout has uncommitted user changes; the cited files are tracked and
  unmodified, except `docs/hyclone/PLAN.md`, which is untracked there.
- **The Koan tree:** a Koan checkout (`airos-haiku-master`) at commit
  `7a80a27022`, cited as "Koan …". Koan is a fork of air/OS with patches
  from VitruvianOS [V Koan README.md:5]. The Koan host is this tree; the
  guest tree is air/OS itself.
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
   panel, the writer of the host Deskbar entries, a replicant gallery, and
   a small host Deskbar applet. Every policy lives in the one store of
   architecture-display.md §6.3, written by one Rust implementation. The
   panel changes policy only by running the `hyclone` command; it never
   parses or writes the store itself (§3.2).
2. **The control socket** is a second listening socket of
   `hyclone_server`, in its own `0700` subdirectory of the runtime
   directory. It is `SOCK_SEQPACKET`, with fixed-size records, a 16-byte
   header, a version handshake, an allow-list of 24 types, no ancillary
   data, and fixed limits. **No message on it changes a host security
   policy**, and every command it carries is one a guest can already
   perform. Its other content is guest-derived data, which the server
   sanitizes and the front end validates again (§3.4).
3. **Installed software** is found the way the guest's own Deskbar finds
   it: the merged menu directories named by `menu_entries`
   [V src/apps/deskbar/BarWindow.cpp:114-137; src/data/deskbar/menu_entries:1-5].
   A guest program in the sandbox does the scan and rasterizes the icons,
   so the host gets names that went through the ` (Sandbox)` sanitizer
   and pixels of a fixed size, never a guest image (§3.6).
4. **Host Deskbar entries, per host** (§3.6.3):
   - **Koan:** freedesktop desktop entries in the user's
     `$XDG_DATA_HOME/applications`, which Koan's Deskbar mounts, flat,
     into Applications [V Koan src/apps/deskbar/DeskbarUtils.cpp:193-203].
     No privilege is needed.
   - **Vitruvian:** its Applications menu is made by `vos-desktop-sync`,
     a root script that reads only system applications directories
     [V Vitruvian data/libexec/vos-desktop-sync:23-26]. A small root
     helper of PlanetDepot, started through polkit, writes one desktop
     entry and one per-app launcher file per guest application into
     those directories, from fixed-format, validated input, and runs the
     script. Root never decodes an image or parses a file that a user
     process made.
   - Every file is written only when its bytes change, at a capped rate.
5. **No second shell.** In the guest's user session, the Tracker and
   Deskbar jobs are amended to start two small HyClone **stand-ins**
   that keep the Tracker and Deskbar signatures, as exclusive-launch
   applications. While they run, the registrar sends them every launch of
   those signatures and every folder open, and refuses the real binaries
   [V src/servers/registrar/TRoster.cpp:223-231]. The real binaries are
   also hidden from the guest's package file system. A guest that copies
   Tracker under another name can still start it; it still cannot show a
   desktop on the host, because the bridge refuses the desktop's look and
   feel (§3.5).
6. **Replicants run only in the sandbox.** One guest process, the
   **shelf host**, owns the desktop shelf and the tray shelf and runs
   every guest replicant. The host sees metadata, fixed-size thumbnails
   and, after M5, live replicant windows through the display bridge.
   Guest replicant code is never loaded into a host process (§3.7).
7. **Before confinement (display M4)**, a guest runs as the host user and
   can reach the control socket and every file that user can
   (ARCHITECTURE.md §6.4). §3.4.8 lists what that allows. It becomes a
   hard boundary only with M4.

## 1. The problem

What is needed: a settings panel in the host's
Be-compatible GUI API; a Unix socket between the runtime and the
PlanetDepot front end on a Vitruvian or Koan host; installed guest
software detected and entered into the host's Deskbar; and the sandbox
must not duplicate Deskbar or the Tracker desktop folder. A later
addition: a host Deskbar applet or a user-run gallery, "like a current
widget library exposé", showing every replicant guest apps add. On
Vitruvian, host menu entries go through `vos-desktop-sync`.

What is wrong or missing today:

- The runtime has one socket, for guests, and no control interface
  [R crates/hyclone-server-core/src/runtime.rs:18-19, 151-175].
- The policy store of display §6.3 is designed but not built; the
  `hyclone` command is planned in K1 (`run`, `shell`) and has no
  `sandbox` subcommand yet [R docs/goals/specs/K1-koan-packaging.md:17-20;
  architecture-display.md §6.3, marked [A] there].
- Once the user session works (display M1a), the guest's launch data
  starts Tracker, with its desktop window, and Deskbar
  [V data/launch/user:6-18]. Under seamless windows they would appear on
  the host as a second desktop and a second Deskbar.
- K3 planned launchers from a scan of the guest's `apps/` and
  `preferences/` with `hyclone run <app>`
  [R docs/goals/specs/K3-deskbar.md:10-16], and the Vitruvian tree's
  HyClone plan says the same, with a "Haiku apps" submenu, HVIF icons
  passed through unchanged, and prefixed signatures
  [V Vitruvian docs/hyclone/PLAN.md:736-756]. The guest's own menu is
  built differently (§2.1), neither host's menu has submenus for these
  entries (§2.6, §2.7), and guest icons are not passed to the host
  unchanged in this design (§3.6.1).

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
  The directories are merged with the policy "always first": of two
  entries with the same name, the one from the earlier directory is
  listed [V src/kits/tracker/VirtualDirectoryEntryList.cpp:28, 52,
  141-150].
- The entries are symlinks. The system package makes the category
  folders (Applications, Office, Media, Developer, Utilities, Desktop
  applets, Preferences, Demos) under `data/deskbar/menu`, with links to
  `../../../../apps/<name>` and so on; other packages supply their own
  links [V build/jam/packages/Haiku:566-624].
- **Names.** Tracker's models show an entry's localized name only when
  the locale's preference for translated file names is on, else the
  entry's own name [V src/kits/tracker/Model.cpp:400-403, 606-613].
- So "what the guest's Deskbar would list" is: the merged directories
  named by the effective `menu_entries`, their category subfolders, the
  targets of the links in them, and their names as above.

### 2.2 Application identity and icons in guest files

- An application's signature is the `BEOS:APP_SIG` attribute, or
  resource 1 of the same type; its flags, supported types, version,
  icons and localized name have attributes of their own (`BEOS:APP_FLAGS`,
  `BEOS:M:`/`BEOS:L:` with `STD_ICON` bitmaps, `BEOS:ICON` vector icons,
  `SYS:NAME`) [V src/kits/storage/AppFileInfo.cpp:41-51, 53-60].
- The launch flags are `B_SINGLE_LAUNCH` 0x0, `B_MULTIPLE_LAUNCH` 0x1,
  `B_EXCLUSIVE_LAUNCH` 0x2, `B_BACKGROUND_APP` 0x4 and `B_ARGV_ONLY` 0x8
  [V headers/os/app/Roster.h:31-36]. The guest's Deskbar tests
  `B_BACKGROUND_APP` [V src/apps/deskbar/BarApp.cpp:903].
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
  `load_image` [V Roster.cpp:1964]. A signature is resolved through the
  type's application hint [V Roster.cpp:2509-2524], or else a query for
  the `BEOS:APP_SIG` attribute on the volumes [V Roster.cpp:321-350].
  Whether queries work under `hpkgvfs` is **to verify**.
- **The folder type's preferred application is Tracker's signature**
  [V src/data/mime_db/application/x-vnd.be-directory:10].
- **Tracker and Deskbar are exclusive-launch applications**
  [V src/apps/tracker/Tracker.rdef:17; src/apps/deskbar/Deskbar.rdef:17].
  The registrar refuses to register an exclusive-launch application
  whose signature is already registered or pre-registered, answering
  `B_ALREADY_RUNNING` [V src/servers/registrar/TRoster.cpp:223-231].
- **Tracker always makes the desktop.** Its application constructor
  creates the desktop window [V src/kits/tracker/Tracker.cpp:296-298]. The
  desktop window uses the private desktop look and feel
  [V src/kits/tracker/DeskWindow.cpp:211;
  headers/private/interface/WindowPrivate.h:14, 19].
- **Deskbar's window** is a bordered window [V src/apps/deskbar/BarWindow.cpp:90],
  with the floating-all feel only when "always on top" is set
  [V BarWindow.cpp:100-101].

### 2.4 Replicants and shelves

- **Getting on a shelf.** A shelf accepts a dropped or sent archive of
  type `B_ARCHIVED_OBJECT` through its filter
  [V src/kits/interface/Shelf.cpp:432, 487], or `AddReplicant`
  [V Shelf.cpp:954]. `_AddReplicant` checks the shelf type if one is
  enforced, asks `CanAcceptReplicantMessage`, refuses a second copy of a
  `be:load_each_time` replicant of the same class and add-on, then
  instantiates the archive [V Shelf.cpp:1259-1310]. If instantiation
  gives no view: with zombies allowed and shown, the shelf keeps a
  zombie; with zombies not allowed, it refuses; with zombies allowed but
  not shown, it neither keeps a zombie nor refuses
  [V Shelf.cpp:1319-1328]. Instantiation is wrapped to catch C++
  exceptions only [V Shelf.cpp:1545-1553].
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
  - The tray shelf is named `DeskbarShelf` and has no save location
    [V src/apps/deskbar/StatusViewShelf.cpp:49]. Replicants are limited
    to 129 pixels wide and the tab height [V StatusView.cpp:150-157].
  - **Only add-on items persist:** their paths are kept as
    `replicant_path` in the `replicants` file of Deskbar's settings
    directory and reloaded at start [V StatusView.cpp:97-98, 479-507,
    696-698]. Archived-view items are lost when Deskbar ends.
- **Other shelves in the guest sources:** the login application's
  desktop shelf in `B_SYSTEM_SETTINGS_DIRECTORY/x-vnd.Haiku-Login/Shelf`
  [V src/apps/login/DesktopWindow.cpp:44-58], and the "shelf" screen
  saver's [V src/add-ons/screen_savers/shelf/Shelf.cpp:144, 179]. Any
  application can also own a shelf in its own windows; those replicants
  run in that application and are already shown through its windows.

### 2.5 What guest apps expect of Tracker and Deskbar

- **File panels run in the application's own process.** `BFilePanel`
  creates a `TFilePanel` window in the caller
  [V src/kits/tracker/FilePanel.cpp:61-77].
- **They message Tracker by signature in several places:** starting and
  stopping to watch Tracker settings
  [V src/kits/tracker/FilePanelPriv.cpp:278, 295, 1731, 1748], one
  navigation case [V FilePanelPriv.cpp:1358-1370], Get Info and
  date-format watching [V src/kits/tracker/PoseView.cpp:9788-9811,
  11627-11637], and the clipboard of files
  [V src/kits/tracker/FSClipboard.cpp:158-371].
- **All of these are fire-and-forget:** watching is a plain message send
  [V src/kits/app/Handler.cpp:528-535]. A send to a full port blocks
  with no timeout, so whatever answers Tracker's signature must keep
  reading its port, or file panels in guest apps hang.
- **Folder opens** go through `BRoster::Launch` of the folder reference
  (§2.3), whose preferred application is Tracker's signature (§2.3).
- **Messengers by signature** ask launch_daemon, then the registrar
  [V src/kits/app/Messenger.cpp:319-341, as cited in architecture-display.md §1.1].

### 2.6 How the Vitruvian host's Deskbar takes entries

**`vos-desktop-sync`**, a shell script, makes the
Applications menu's launchers from desktop entries.

- **When it runs, always as root:** from the package's `postinst`, both
  on install and when a dpkg trigger fires
  [V Vitruvian data/debian/postinst:4-12, 181]; the triggers are
  `interest-noawait` on `/usr/share/applications`,
  `/usr/local/share/applications` and
  `/var/lib/flatpak/exports/share/applications`
  [V Vitruvian data/debian/triggers:3-5], so they fire only on package
  operations, never for a file a user process writes there; and at boot
  through `vos-desktop-sync.service`, a oneshot whose `ExecCondition`
  runs `--check`, which succeeds when icons were left pending or when a
  signature in the manifest is missing from the MIME database
  [V Vitruvian data/systemd/vos-desktop-sync.service:5-8;
  data/libexec/vos-desktop-sync:29-40], enabled by `postinst`
  [V postinst:179].
- **What it reads:** only `DIRS`, those three system directories
  [V vos-desktop-sync:26], not `$XDG_DATA_HOME/applications`. It keeps an
  entry only if `Type=Application` with a `Name` and an `Exec`, not
  `NoDisplay`, `Hidden` or `Terminal`, and allowed by `OnlyShowIn` and
  `NotShowIn` for "Vitruvian" [V vos-desktop-sync:160-184].
- **What it makes:** one launcher per entry in
  `/system/data/deskbar/menu/Applications` [V vos-desktop-sync:23],
  named after `Name` with `/` turned into `-` [V vos-desktop-sync:191,
  203].
  - Field codes are removed [V vos-desktop-sync:198]. Only the program
    is kept: the first word of `Exec`, after `env`, or the script for
    `sh`, `dash`, `bash`, `python`, `python3`, `perl` and `ruby`,
    resolved through `PATH` and `readlink -f` [V vos-desktop-sync:107-125].
    **The rest of `Exec` is dropped.**
  - The launcher is a symlink to the resolved program
    [V vos-desktop-sync:229-231], or, with `Path=`, a generated wrapper
    script that changes to that directory and execs the program
    [V vos-desktop-sync:219-228].
  - Programs under `/system/` are skipped [V vos-desktop-sync:199-201,
    211].
  - A launcher name already taken by something not in its manifest is
    left alone, and the first entry with a name wins
    [V vos-desktop-sync:203-208].
- **Signature and icon go on the resolved program, not the launcher.**
  - The signature is what `xclientsig "$bin"` prints
    [V vos-desktop-sync:234]: `application/x-vnd.vos-x-` followed by the
    desktop file ID (lower-cased, other characters than letters, digits,
    `-`, `_`, `+` turned into `_`) of the entry in `/usr/share/applications`
    or `/usr/local/share/applications` whose `Exec` resolves to that
    program, the plainest one winning [V Vitruvian
    src/libs/xclient/XClientAttach.cpp:188-197, 340-350, 411-463].
  - The program gets that signature and the flags `0x8`, argv-only and
    single-launch [V vos-desktop-sync:128-133, 250-260; Roster.h values
    as in §2.2].
  - The icon comes from `Icon=`, an absolute path being accepted if it
    names a file [V vos-desktop-sync:59-90]. `iconraw` renders it, as
    root, at 128 pixels as PNG and at 32 and 16 pixels, each under a
    10 s timeout, with the script's memory limited to 1 GiB
    [V vos-desktop-sync:51-52, 92-105]; `iconraw` decodes with the
    installed translators, or SVG through librsvg
    [V Vitruvian src/bin/iconraw.cpp:8, 79-96]. The icon is set on the
    program [V vos-desktop-sync:267], and the signature is installed in
    the system MIME database with the entry's name, types and icons
    [V vos-desktop-sync:135-157, 268].
  - So every entry whose `Exec` resolves to the same program shares one
    signature and one icon.
- **Removal:** launchers of earlier runs that are gone are removed, with
  their signatures [V vos-desktop-sync:277-290]. The manifest is
  rewritten on every run [V vos-desktop-sync:240-241, 292].
- **No lock** is taken by the script, and it always exits 0
  [V vos-desktop-sync:299]. Two runs at once (a dpkg trigger, the boot
  service, another caller) share its state files: the temporary icon
  files it deletes at start, the flags file, the `.raw` icon files and
  `manifest.out` [V vos-desktop-sync:44, 130, 140, 240-241]. One run's
  stale-entry loop can then remove the launchers and signatures the other
  just made [V vos-desktop-sync:277-290], or leave an entry that is never
  updated because its launcher looks foreign [V vos-desktop-sync:206-207].
- **Its parser takes values literally:** it splits each line at the
  first `=` and never undoes desktop-entry escapes
  [V vos-desktop-sync:160-184], and it passes names to `awk -v`, which
  interprets backslashes [V vos-desktop-sync:55-57, 244].
- **Also in that tree:**
  - Deskbar's "Installed applications" submenu lists desktop entries
    from `$XDG_DATA_HOME` and `$XDG_DATA_DIRS`, as plain items with no
    icon, unsorted, skipping symlinked entries
    [V Vitruvian src/apps/deskbar/DeskbarMenu.cpp:285-311;
    src/kits/app/DesktopEntryScanner.cpp:53-90, 110-118]. The session
    starts Deskbar with `XDG_DATA_DIRS` set to
    `/system/data:/usr/local/share:/usr/share` [V Vitruvian
    src/servers/janus/janus.cpp:463], and the scanner's own default
    includes `/usr/local/share` [V DesktopEntryScanner.cpp:78-79], so
    every entry in `/usr/local/share/applications` also shows there,
    and is started from there with `posix_spawnp`, not through the roster
    [V Vitruvian src/kits/app/DesktopEntryLauncher.cpp:85-180].
  - **The roster and argv-only applications.** When a single-launch
    application is already running, the roster sends it no message at
    all if it is argv-only [V Vitruvian src/kits/app/Roster.cpp:2198-2212].
    A pre-registered application keeps the flags the launcher registered
    unless its constructor passes flags of its own; its signature is
    corrected to its own [V Vitruvian src/kits/app/Application.cpp:420-422,
    453-470].
  - **polkit on the image:** only the live-session package depends on
    `polkitd` (and `sudo`), and it is purged from installed systems; no
    package depends on `pkexec` [V Vitruvian build/packages.cmake:272-277].
  - A second instance of a single-launch application sends its
    arguments to the running one as `B_ARGV_RECEIVED`
    [V Vitruvian src/kits/app/Application.cpp:482-505].
  - `BDeskbar::AddItem(entry_ref*)` exists
    [V Vitruvian src/kits/interface/Deskbar.cpp:376], and the tray keeps
    add-on paths in `replicants` [V Vitruvian
    src/apps/deskbar/StatusView.cpp:99-100].
  - K2's plan already has a root helper started by `pkexec` under a
    polkit action, with fixed verbs and strictly matched names
    [R docs/goals/specs/K2-haikudepot.md:13-21].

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
- **A flat list.** In a mounted applications directory, Tracker shows
  only regular files or links that are desktop entries meant to be
  shown; subdirectories are hidden
  [V Koan src/kits/tracker/VirtualDirectoryEntryList.cpp:184-210, 204-205].
  `Hidden`, `NoDisplay`, `OnlyShowIn`/`NotShowIn` and `TryExec` are
  honoured [V Koan src/kits/storage/DesktopEntry.cpp:674-683, 758-796].
  The directories are `$XDG_DATA_HOME` (else `~/.local/share`) and
  `$XDG_DATA_DIRS`, each with `applications`
  [V DesktopEntry.cpp:1148-1175].
- **Names and icons.** Tracker shows a desktop entry by its `Name` in the
  current locale [V Koan src/kits/tracker/Model.cpp:708-716]. An
  absolute `Icon` path is used if it names a regular file
  [V Koan DesktopEntry.cpp:1031-1035].
- **Launch and identity.** The roster launches desktop entries
  [V Koan src/kits/app/Roster.cpp:2158-2300]. Each application entry is
  an application of its own, with signature
  `application/x-vnd.xdg-<desktop file ID>` [V Koan PORTING.md:1182-1188].
  The roster registers the launched process as argv-only and
  multiple-launch, unless the entry says `SingleMainWindow=true`, which
  makes it single-launch [V Koan Roster.cpp:174-178]. The application
  then keeps the flags the launcher registered
  [V Koan src/kits/app/Application.cpp:457-474].
- **`vos-desktop-sync` is gone from Koan:** native desktop-entry support
  replaced it [V Koan PORTING.md:1184-1188, 1547].
- **Tray add-ons and icons** as on Vitruvian [V Koan
  src/kits/interface/Deskbar.cpp:376; src/apps/deskbar/StatusView.cpp:98-99;
  src/kits/storage/NodeInfo.cpp:169, 283].
- **Both hosts have a PNG translator** [V Koan
  src/add-ons/translators/png; Vitruvian src/add-ons/translators/png].

### 2.8 What the repository has

- **The runtime directory** is `HYCLONE_RUNTIME_DIR` if absolute, else
  `/run/user/<uid>/hyclone` [R runtime.rs:25-33]. The server creates it
  `0700`, and refuses it if it is a symlink, another user's, or open to
  others [R runtime.rs:35-73]. `shm/` and `ramfs/` are created and
  checked relative to its descriptor, and emptied at start
  [R runtime.rs:81-123].
- **The guest socket** is `server.sock`. It is checked and unlinked
  relative to the directory's descriptor, but bound by its absolute path,
  with umask `077`; a stale socket is replaced and any other file there
  is an error [R runtime.rs:158-175; sys.rs:366-373]. With systemd socket
  activation, only the first passed descriptor is used and every passed
  descriptor is closed on exec [R sys.rs:424-452].
- **Peers.** Every accepted connection is authenticated by
  `Peer::of`: `SO_PEERCRED`, a check that the uid is the server's, and a
  pidfd from `SO_PEERPIDFD`, or from `pidfd_open(pid)` on kernels before
  6.5, which races with pid reuse [R crates/hyclone-auth/src/peer.rs:43-122].
  Ids are read from `/proc` and then the pidfd is checked alive
  [R peer.rs:148-162]. Refusals are rate-limited [R server.rs:316-322].
  **A guest passes this check:** guests run as the same host user
  (HARDENING.md, "Who the attacker is").
- **The registry** holds every process the server may touch, by pidfd.
  A pid is not reused while its process lives, so a live entry for a pid
  is that process [R crates/hyclone-auth/src/registry.rs:20-76, 56-58].
- **Shutdown.** A guest may end the server: `shutdown` exits the process
  when the binary allowed it, and `hyclone_server` allows it
  [R server.rs:228-251; crates/hyclone-server/src/main.rs:151-154].
- **One prefix per server.** The prefix is `$HPREFIX` or `~/.hprefix`,
  and the server starts the system launch_daemon through `haiku_loader`
  [R main.rs:44-53, 84-108]. The server rewrites the prefix's `passwd`
  and `group` at start [R main.rs:156-165], and a file that already holds
  the bytes is left alone [R crates/hyclone-vfs/src/setup.rs:96-108].
- **Package activation passes through the server:** it answers the
  packagefs `CHANGE_ACTIVATION` request [R docs/rust/ARCHITECTURE.md:1589].
  **Guest node monitoring reports only** entries created and removed as
  host inotify sees them, and mounts and unmounts
  [R crates/hyclone-server-core/src/node_monitor.rs:1-5]; activation
  gives no node-monitor events.
- **Packaging (planned):** `/usr/bin/hyclone` with `run` and `shell`,
  and `hyclone.socket` and `hyclone.service` user units
  [R K1-koan-packaging.md:17-20].
- **Guides in `docs/rust/rules/` the code follows:** `bounded-logging.md`,
  `disk-wear.md`, `bound-untrusted-sizes.md`,
  `no-panic-on-untrusted-input.md`, `parse-apart-from-io.md`,
  `one-source-of-truth.md`, `teardown-and-stale-answers.md`,
  `newtype-ids.md`, `unsafe-fenced-and-documented.md`.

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
 │ Vitruvian only: pd-menu-     │               │                               │
 │  helper (root, via polkit)   │               │                               │
 │  → vos-desktop-sync          │               │                               │
 └──────────────────────────────┘               └───────────────────────────────┘
```

- **Host, trusted:** the PlanetDepot application, its applet, the
  `hyclone` command, the display bridge, `hyclone_server`, and on
  Vitruvian the root helper.
- **Guest, hostile:** everything in the prefix, including the three
  HyClone guest programs: a guest can replace or imitate them, so their
  output is treated exactly like any guest output.
- **Data flow:** guest → server: hostile records, validated and
  sanitized by the server. Server → front end: records the front end
  validates again, because a fake server is possible before M4
  (§3.4.8). Front end → root helper: fixed records the helper validates
  again, because any process of the user can start it. The front end
  never runs, loads, parses or follows anything a guest named: no guest
  path, no guest archive, no guest image format.

### 3.2 One policy store; what is the panel and what is the command

**The store** is the one of display §6.3: one file per prefix,
`$XDG_CONFIG_HOME/hyclone/sandbox/<prefix id>.conf`, of `key = value`
lines, written only when a value changes, through a temporary file and a
rename. This design adds keys and a prefix list, and no second store.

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
  The C++ side never parses the store's format.
- **The prefix id** is defined once, in `hyclone-policy` (display §6.3:
  "a hash of the prefix's canonical path"): 16 bytes, written as 32
  lower-case hexadecimal digits wherever it appears as text (file names,
  launcher files, the porcelain output) and as the 16 bytes in records.
  The hash is an in-tree function chosen in F0; a collision only merges
  two prefixes' settings of the same user.
- **Before M4 a guest can edit the store.** It runs as the host user, so
  it can set `folder.to-host`, `shell`, `label` or any other key, as
  display §6.3 says of the clipboard keys. Every reader validates every
  value as untrusted (§3.6.3 for `label`). After M4 the store is out of
  the guest's reach.
- **New keys** (all per prefix):

| Key | Values | Default | Read by |
|---|---|---|---|
| `clipboard.to-guest`, `clipboard.to-host`, `drop.to-guest`, `drop.to-host` | `on`, `off`, `ask` | display §6.3 | bridge |
| `folder.to-host` | `on`, `off`, `ask` | `ask` on Koan and Vitruvian, `off` elsewhere | front end (§3.5.4) |
| `deskbar.entries` | `on`, `off` | `on` | front end |
| `deskbar.categories` | list of guest category names, from the fixed list of §2.1 | all but "Desktop applets" and "Preferences" (§7 Q4) | the guest scanner, through the server |
| `shell` | `host`, `guest` | `host` (§3.5.1) | server, at session start |
| `replicants` | `on`, `off` | `on` | server, at session start |
| `label` | text, ≤ 32 characters, one line | the prefix's last path element | front end |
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
  [A: K1 delivers the units and the command]. Only the command knows how
  the server is started.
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
(`ui_color`), so it follows light and dark themes. No other toolkit, and
every control performs a real action.

- **Layout:** a prefix chooser at the top (a menu field of labels, with
  "Add…" and "Remove…"), then four tabs:
  - **General:** runtime status text, Start/Stop button, shell mode,
    replicants on/off, and the shelf host's state with a "Restart
    replicants" button when it has stopped after repeated crashes
    (§3.7.4);
  - **Sharing:** the shared folder (a path and "Choose…" with a host
    file panel), and the folder-open policy;
  - **Clipboard and drag and drop:** the four directions, each
    on/off/ask;
  - **Applications:** Deskbar entries on/off, the categories to export
    (check boxes), and the detected guest applications as a read-only
    list.
- **Every control acts:** each change runs the command at once, shows
  the result, and shows the command's error text if it fails. The
  Start/Stop button is disabled while a start or stop is in progress,
  and its label follows the status records. "Restart replicants" sends
  `ShelfRestart`.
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
    no symlink, opened relative to the runtime directory's descriptor)
    [R runtime.rs:81-100]. It is separate from `server.sock` so that
    confinement (M4) can give guests the guest socket without this one
    (§3.4.8).
  - **Bind, listen, then rename.** The server binds a temporary name in
    `control/` (`.control.<pid>.sock`, umask `077`, as `listen_private`
    does [R sys.rs:366-373]), calls `listen`, and only then renames it
    to `control.sock` with `renameat` relative to `control/`'s
    descriptor. The name appears only when a `connect` can succeed: a
    client woken by the name's creation never gets `ECONNREFUSED` from a
    socket that is bound but not yet listening. A stale `control.sock`
    left by a crashed server is replaced by the rename; leftover
    temporary names are removed at start.
  - It is never socket-activated: systemd's descriptors are left as they
    are [R sys.rs:424-452]. A control client cannot start the server by
    connecting; starting is the command's job (§3.2).
- **Socket type:** `AF_UNIX`, `SOCK_SEQPACKET`, `SOCK_CLOEXEC` on every
  descriptor on both sides. The kernel keeps record boundaries, so there
  is no reassembly and no partial record. The hop was measured at
  4.5 µs p50 and 15.1 µs p99 for 64 bytes on this machine (display
  §5.1). Std has no seqpacket listener, so the socket, bind, listen,
  accept, rename and `recvmsg` calls go into the server's fenced `sys`
  module. `Peer::of` takes a `UnixStream` [R peer.rs:51]; an additive
  `Peer::of_fd` is added to `hyclone-auth` (§3.4.2).
- **No ancillary data, either way.** Both sides receive with `recvmsg`
  and a control buffer large enough for one header. A record that
  arrives with any control message, or with `MSG_CTRUNC` set, ends the
  connection, and any descriptor it carried is closed unread. Neither
  side ever sends one. No descriptor or credential is ever passed over
  this socket.
- **The front end finds the directory** in the same way as the
  server [R runtime.rs:25-33]. It opens it with `O_DIRECTORY |
  O_NOFOLLOW`, checks it as the server does (owner, `0700`), and
  connects to the socket relative to that descriptor [A: how, on both
  hosts' C library; chosen in F4].

#### 3.4.2 Authenticating the peer, and what it proves

**What peer credentials prove.** `SO_PEERCRED` and `SO_PEERPIDFD`
describe the process that called `connect`, captured when it connected.
They follow the connection, not the descriptor: a process that connects
and then passes its descriptor to another process (by `SCM_RIGHTS` on
some other socket, or by inheritance) gives that process a connection
that still carries the first process's credentials. No check on this
socket can tell who holds the descriptor now; §3.4.8 says what that
means.

On every accepted connection, in this order:

1. **`Peer::of_fd` with `SO_PEERPIDFD` required.** The uid must be the
   server's, and the pidfd must come from `SO_PEERPIDFD`. The fallback
   to `pidfd_open(pid)` of `Peer::of` [R peer.rs:107-121] races with pid
   reuse, so on a kernel without `SO_PEERPIDFD` (before 6.5) the control
   socket is not created at all, with one log line; the guest socket is
   unchanged.
2. **Not a guest the server holds, compared by process.** The server
   looks the peer's pid up in the registry [R registry.rs:20-76]. If an
   entry exists, it checks that entry's pidfd alive, then the peer's
   pidfd alive. The peer held its pid from before it connected until that
   last check, and the entry was alive in between, so both pidfds name
   the same process: a pid is not reused while its process lives
   [R registry.rs:56-58]. Such a peer is refused. Before M4 this only
   stops a careless guest: guest code can start processes the server
   never sees (ARCHITECTURE.md §6.4).
3. **After M4: the server's own user namespace.** The peer's
   `/proc/<pid>/ns/user` must name the same namespace as the server's.
   It is read, then the peer's pidfd is checked alive, as `Peer::ids`
   does [R peer.rs:148-162], so the read was of the peer. Confined
   guests are in their own namespace (display §6.1, M4), so a confined
   guest that connects is refused.
4. **Role and count.** The first record must be `Hello` within 2 s,
   naming the role: `frontend` or `cli`. At most one `frontend` and
   four `cli` connections at a time; the oldest keeps its slot, and one
   more is refused with `Goodbye(busy)`. A `cli` connection may only
   send `Status`, `Stop` and `Ping`.

Refusals are logged through a `RateLimit`, as guest-socket refusals are
[R server.rs:316-322].

**The front end checks the server's uid** (`SO_PEERCRED`) and nothing
more about its identity; it limits what a fake server can do instead
(§3.4.8).

#### 3.4.3 Framing and versioning

- **One record per datagram.** The header is the display ring's (display
  §4.2): `u16 type`, `u16 flags` (must be 0), `u32 length` (of the
  whole record), `u64 sequence`. Little-endian; no pointers, descriptors,
  host paths, port ids or area ids.
- **Fixed sizes.** Every type has one fixed record length, except the
  pixel records, whose length is fixed by their size field, which is one
  of four values (16, 32, 64 or 128 pixels square, B_RGBA32). Strings
  are a `u16` byte length and a fixed-size array; bytes past the length
  must be zero.
- **Limits:** the largest record is `Icon` or `Thumbnail` at 128 × 128 ×
  4 + 32 = 65 568 bytes. A receive uses a buffer one byte larger and
  `MSG_TRUNC`; a record that is longer than its type allows, or than the
  buffer, ends the connection.
- **Sequence:** each side numbers its records from 1, without gaps. A gap
  or repeat ends the connection.
- **Version:** `Hello` carries a magic (`PDCS`), a major and a minor
  version, the role, and the limits the sender expects. The majors must
  be equal; each side then uses the smaller minor and sends no type that
  minor lacks. A type that is unknown, or too new for the agreed minor,
  ends the connection, as on the display ring (display §6.2).
- **Decoding** is a pure function from bytes to a typed record, apart
  from the socket I/O, with no allocation, no panic on any input, and
  typed ids. Both ends' decoders get the same fuzz corpus (§4, F1).

#### 3.4.4 The messages

**Front end → server** (and `cli`, where marked):

| Type | Body | Limit | What the server does |
|---|---|---|---|
| `Hello` | magic, major, minor, role, limits | once, first | version and role check |
| `Status` (cli too) | none | 4/s | answers `StatusReply` |
| `Stop` (cli too) | none | 1 per 5 s | the guest system's shutdown (§3.2) |
| `Snapshot` | none | 1 per 5 s | sends the whole app and replicant lists |
| `Launch` | prefix id (16 B), app token (u64) | 4/s | forwards to the guest Deskbar stand-in |
| `ReplicantShow` | replicant id (u32) | 4/s | asks the shelf host to show it live |
| `ReplicantRemove` | replicant id (u32) | 4/s | asks the shelf host to remove it |
| `ReplicantEnable` | replicant id (u32) | 4/s | asks the shelf host to clear its quarantine and load it |
| `ShelfRestart` | none | 1 per 10 s | asks `pd_deskbar` to start the shelf host again and resets its crash count (§3.7.4) |
| `Gallery` | open or closed (u8) | 2/s | sets the thumbnail rate (§3.7.5) |
| `Ping` (cli too) | nonce (u64) | 1/s | `Pong` |

**Server → front end:**

| Type | Body | Limit |
|---|---|---|
| `Hello` | magic, major, minor, boot id (16 random bytes, new at each server start), prefix id (16 B) | once, first |
| `StatusReply` | state (starting, running, stopping), session up (u8), shelf host state (running, restarting, stopped), counts | on change, and on request |
| `AppsBegin` / `AppsEnd` | generation (u64), count (≤ 512) | per snapshot |
| `App` | token (u64), category index (u8), flags (u8), name (≤ 200 B), signature (≤ 239 B) | ≤ 512 per snapshot |
| `AppRemoved` | token | on change |
| `Icon` | token, size (16, 32, 64 or 128), pixels | on change |
| `ReplicantsBegin` / `ReplicantsEnd` | generation, count (≤ 96) | per snapshot |
| `Replicant` | id (u32), shelf (desktop or tray), state (live, zombie, quarantined), app name (≤ 200 B), replicant name (≤ 200 B), width and height (u16, ≤ 4096) | ≤ 96 per snapshot |
| `ReplicantRemoved` | id | on change |
| `Thumbnail` | id, size (128 for the gallery, 16 for the applet), pixels | §3.7.5 |
| `FolderOpen` | request id (u32), path relative to the shared folder (≤ 1024 B) | 1/s, §3.5.4 |
| `Notice` | code (u16), count (u32) | on change; codes only, no text |
| `Pong` | nonce | |
| `Goodbye` (both ways) | reason code (u16) | last record |

Twenty-four types in all, counting `Hello` and `Goodbye` once and each
Begin/End pair once. The front end shows notices in its own words from a
fixed table: apart from the sanitized names, no text the front end shows
comes from the guest.

**Tokens and ids are stable, and valid while they are current.** An app
token (§3.6.2) and a replicant id (§3.7.2) stay the same across server,
session and front-end restarts. A `Launch`, `ReplicantShow`,
`ReplicantRemove` or `ReplicantEnable` is accepted if its token or id is
in the server's current table, whatever generation or restart it was
learnt in, and refused with a `Notice` if not: the check is against the
current state, never a remembered one. A `Launch` whose prefix id is not
the server's prefix is refused.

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
  icon or thumbnail is sent only when its bytes changed. One token's
  changes are forwarded at most once every 10 s, the latest state
  winning (§3.6.3, write caps).

#### 3.4.5 When either side ends or restarts

- **The front end crashes or quits.** The server sees end-of-file,
  drops the connection's state and goes on. Host Deskbar entries stay
  where they are: they are the user's menu. Starting an entry starts the
  front end again (§3.6.4).
- **The server crashes, stops or restarts.** The front end sees
  end-of-file. It marks the prefix "stopped", keeps its entries, and
  watches `control/` with the host node monitor for `control.sock` to
  appear; it never polls. The name appears only after `listen` (§3.4.1),
  so the first `connect` after the event succeeds. On reconnection, the
  new `Hello` has a new boot id: the front end discards its
  per-connection state, asks for `Snapshot`, and compares the result with
  the entries it has written, changing only what differs (§3.6.3). Tokens
  are stable across restarts, so an unchanged guest gives no writes.
- **A stuck peer.** `Ping` gets `Pong` within 2 s, or the front end
  shows "not responding"; after 10 s it closes the connection and
  reconnects (the deadlines of display §6.2).
- **A launch while the runtime is down.** The front end runs
  `hyclone start` for that prefix, waits for `StatusReply` with the
  session up and then for the first `AppsEnd`, and sends `Launch`. If
  the token is then absent (the app was removed), the user gets a notice
  "no longer installed" and the entry is removed. It gives up after 60 s
  with a notice. If another prefix is running, it asks the user first.
- **A launch before the first snapshot** of a running server is held by
  the front end until `AppsEnd`; the server never queues launches.

#### 3.4.6 Why no record changes host security

- The control socket carries no policy. Policy is written only through
  `hyclone-policy`, by the command and the bridge's dialog (§3.2).
- `Stop` is what a guest can already do with `shutdown`
  [R server.rs:228-251].
- `Launch`, `ReplicantShow`, `ReplicantRemove`, `ReplicantEnable` and
  `ShelfRestart` act only inside the guest.
- `Snapshot`, `Status`, `Gallery` and `Ping` return or rate-limit guest
  data.

#### 3.4.7 Every guest-derived field, and why it cannot hurt the host

| Field | Origin | Server | Front end (and on Vitruvian, the root helper) |
|---|---|---|---|
| App or replicant name | guest file, guest program | the display title sanitizer, one implementation (display §6.5): UTF-8, controls and invisible characters removed, lookalikes of "Sandbox" removed, 64 characters and 200 bytes | checks UTF-8, no C0/C1, no `/`, not starting with `.`, ≤ 64 characters and 200 bytes; appends ` (Sandbox)` itself; on Koan escapes it for the desktop-entry format, on Vitruvian refuses `\`, `;` and a leading `-` instead (§3.6.3); never puts it in `Exec`, a path or a command. The helper checks the same again |
| Signature | guest attribute | ASCII letters, digits and `.+-_/` only, ≤ 239 bytes [V StorageDefs.h:16-19], else dropped | shown in the Applications tab only; never registered or used as a host signature |
| Category | guest folder name | an index into a fixed list (§2.1); unknown folders map to "Other" | used to filter by `deskbar.categories` only |
| Icon, thumbnail pixels | rendered in the guest | size field one of the allowed values; length must match exactly | wrapped in a host `BBitmap` of that size; every byte is a valid pixel, so nothing is parsed (display §5.3). The helper gets raw pixels too, never an image file |
| Width, height of a replicant | guest view | clamped to 1..=4096 | used only to lay out a tile, clamped again |
| Folder path | guest reference | mapped to a path relative to the shared folder by the server's own VFS, or refused (§3.5.4) | rate-limited by the front end itself; opened with `openat2` beneath the shared folder, no symlinks (display §6.3) |
| Token, replicant id | server-made | server-made (§3.6.2, §3.7.2) | opaque; written as hexadecimal |
| Prefix id | server-made | the server's own | must match a prefix in the prefix list, else the connection is ended |
| Counts | guest program | capped (512 apps, 96 replicants) | capped again; the helper caps entries per uid |
| `label` (host store, guest-editable before M4) | the store | not sent | validated as in §3.6.3 |

No field can make the front end or the helper allocate more than their
fixed tables, run a program other than their own, write outside their
own files, or decode an image a guest made.

#### 3.4.8 Before M4 a guest can reach the socket: what that allows

**Before M4**, a guest can reach `control.sock` (and any file of the
host user, through `/SystemRoot` or raw system calls; ARCHITECTURE.md
§6.4), and can pose as either side. The guest-held-pid check (§3.4.2,
step 2) stops only careless guests. A guest can then:

1. **Act as a front end:** the commands of §3.4.6, all of which it can
   already do inside the guest.
2. **Take the slots first.** By holding the one `frontend` slot and the
   four `cli` slots, it denies the real PlanetDepot and `hyclone stop`
   the socket. The same guest can already stop the server with
   `shutdown`, or kill the front end, as the same user. The front end
   shows "the control socket is busy" on `Goodbye(busy)`, so the denial
   is visible. The oldest connection keeps its slot, so a guest cannot
   disconnect a front end that is already connected.
3. **Pose as the server** by binding a fake `control.sock` as the same
   user. It can then send records the front end treats as hostile
   anyway: names re-validated and always shown with ` (Sandbox)`, pixels
   of a fixed size, folder requests checked against the shared folder
   and the policy, with the user's consent on `ask`, at the front end's
   own rate (§3.5.4). It can name any prefix in `Hello` and, with an
   empty snapshot, **empty that prefix's host entries**. The same guest
   can delete the user's desktop entries on Koan directly, and run the
   Vitruvian helper itself. The front end bounds it: it removes entries
   only at the capped rate of §3.6.3, and logs one line when a snapshot
   removes more than half of a prefix's entries.
4. **Swap the icon files** the front end wrote on Koan, which Koan's
   registrar then decodes (§3.6.3, "Icons").
5. **Start the Vitruvian helper** with entries of its choosing, within
   the helper's validation and its caps per uid (§3.6.3).

**From M4**, the socket is out of reach in two independent ways:

1. confined guests see the runtime directory without `control/` (the
   guest's mount view has only `server.sock`) [A: M4's mount design
   allows this], and they cannot bind there, so there is no fake server;
2. a confined guest that reaches the socket some other way and connects
   fails the user-namespace check (§3.4.2, step 3).

**A leaked descriptor is not stopped by these checks** (§3.4.2). A
confined guest gets a connected descriptor only if a host process passes
it one. The front end and the command hold theirs with `SOCK_CLOEXEC`,
never pass it, and refuse ancillary data; a host process of the same
user that deliberately passes its descriptor to a guest is a stated
limit.

**Guest data never reaches the front end except through the server's
re-encoding:** the server never forwards guest bytes as they came,
except fixed-size pixel arrays, and builds every record itself.

### 3.5 No second shell in the guest

#### 3.5.1 Two session modes

- **`shell = host`** (the default whenever the display back-end is the
  host's app_server, and for headless sessions, §7 Q11): the guest runs
  no Tracker and no Deskbar. Their jobs start HyClone's stand-ins
  (§3.5.2). The rest of this section describes this mode.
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
four jobs:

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
  [V data/launch/user:52-59]; it is disabled (§7 Q5). The installer link
  writes into `~/Desktop` [V data/launch/user:77-84], which is not shown;
  it is disabled.
- **The file is written by the server** at session setup, only when its
  bytes differ, with the same helper as the prefix's `passwd`
  [R crates/hyclone-vfs/src/setup.rs:96-108]. It is removed when
  `shell = guest`. The guest can edit it; that only changes the guest's
  own session (§3.5.3 holds regardless).
- **The stand-ins are exclusive-launch applications with the Tracker
  and Deskbar signatures,** as the real ones are [V
  src/apps/tracker/Tracker.rdef:17; src/apps/deskbar/Deskbar.rdef:17].
  While a stand-in runs, the registrar refuses to register a second
  application with its signature [V TRoster.cpp:223-231]: a launch of
  Tracker's signature, or of a folder (whose preferred application is
  Tracker's signature [V src/data/mime_db/application/x-vnd.be-directory:10]),
  reaches the stand-in, and the real binary cannot register while the
  stand-in runs [A: the refused real binary exits; check in F2].
- **The real binaries are also hidden from the guest,** for the time in
  which a stand-in is not running (before the session starts it, or
  while launch_daemon restarts it). `BRoster::Launch` resolves a
  signature through the type's application hint, or a query for the
  signature attribute (§2.3). The server's package file system
  therefore hides `Tracker` and `Deskbar` of the system package while
  `shell = host`.
  - The kernel's packagefs has this mechanism: per-package blocked
    entries, read from the volume's `settings/packages` as
    `Package <name> { BlockedEntries { … } }`, with paths relative to the
    package [V src/add-ons/kernel/file_systems/packagefs/volume/PackageSettings.cpp:19-20,
    136-146, 174-235]. `hpkgvfs` does not implement it [R: no match for
    "Blocked" in `crates/hpkgvfs/src` or `crates/hyclone-vfs/src`].
  - F2 adds blocked entries to `hpkgvfs` with the kernel's semantics,
    fed from two sources: the guest's own `settings/packages`, and a
    server-side list (`Tracker` and `Deskbar` of the system package) that
    the guest cannot see or edit.
- **A guest can still copy the Tracker binary elsewhere,** give it
  another signature and run it. It gets no desktop on the host: the
  bridge refuses the desktop look and feel and floating-all feels, and
  shows every other guest window with its ` (Sandbox)` title (display
  §6.2, §6.5). A copied Deskbar's bordered window would show as
  `Deskbar (Sandbox)` [V src/apps/deskbar/BarWindow.cpp:90, 100-101].
- **The stand-ins** are three guest programs, C++ against the guest's
  libbe, in a HyClone guest package (the K1 add-on package of display
  M1b):
  - `pd_tracker`, signature `application/x-vnd.Be-TRAK`: the desktop
    shelf's front door, folder opens, and every message file panels send
    Tracker (§2.5);
  - `pd_deskbar`, signature `application/x-vnd.Be-TSKB`: the tray
    shelf's front door, the application scan, launches, and the
    supervisor of the shelf host;
  - `pd_shelf`: the shelf host (§3.7), the only one of the three that
    loads replicant code or renders guest icons.

  The two front doors load no add-on and parse no image, so the services
  launch_daemon restarts without a throttle [V LaunchDaemon.cpp:575-592]
  are the parts least likely to crash. Each front door reads its port on
  a thread that does nothing else, so a sender never blocks on a full
  port (§2.5); past a queue of 256 messages, it answers `B_BUSY` to
  requests that want a reply and drops, and counts, the rest.

#### 3.5.3 What a guest app gets when it asks for the shell

| Request | Answer |
|---|---|
| `BDeskbar` queries: frame, location, expanded, item counts, `HasItem` [V Deskbar.cpp] | `pd_deskbar` answers from its own state: a zero frame, the default location, the tray items it holds |
| `BDeskbar::AddItem(BView*)` (`kMsgAddView`), `AddItem(entry_ref*)` (`kMsgAddAddOn`) [V Deskbar.cpp:353-391] | forwarded to the shelf host; the reply carries its id or its error |
| `BDeskbar::RemoveItem` | forwarded to the shelf host |
| Any other Deskbar message (location changes, auto-raise, and the rest) | `B_NOT_SUPPORTED`, with no effect |
| Scripting of the desktop shelf (`Replicant`) [V Shelf.cpp:96-115] | forwarded to the shelf host, which answers as a shelf; reply deadline 2 s, else `B_TIMED_OUT` |
| `B_REFS_RECEIVED` with folders, or `be_roster->Launch` of a folder | `pd_tracker` sends `FolderOpen` (§3.5.4) |
| File panels' watching, Get Info, date-format and file-clipboard messages [V FilePanelPriv.cpp:278, 295, 1731, 1748; PoseView.cpp:9788-9811, 11627-11637; FSClipboard.cpp:158-371] | read at once; watching is accepted and never notified; a request that wants a reply gets `B_NOT_SUPPORTED`; the rest are dropped |
| Any other Tracker message | `B_NOT_SUPPORTED`, or dropped if it wants no reply |
| Tracker add-ons | unavailable: they run inside Tracker, which does not run |

On the host side, **the bridge refuses the shell's windows** whatever
the guest does: the desktop look and feel [V WindowPrivate.h:14, 19] are
not in the bridge's allow-lists, nor are floating-all feels (display
§6.2).

#### 3.5.4 Folder opens, routed through the front end

1. `pd_tracker` gets a folder reference and sends the guest path to the
   server (§3.6.1's channel), at most one a second.
2. The server resolves the path with its own VFS. If it lies inside the
   guest's view of the shared folder, it becomes a path relative to the
   shared folder; otherwise it is refused, and a `Notice` (code
   "folder outside the shared folder") is counted, sent at most once a
   minute. With no shared folder configured, every request is refused.
3. **The front end enforces its own limits,** since the server may be
   fake before M4: at most one `FolderOpen` acted on per second, at most
   one dialog at a time, and a path over 1024 bytes, with a `..`
   component, a leading `/` or a NUL is dropped.
4. The front end applies `folder.to-host`. On `ask`, it shows a host
   alert in the form of the display's consent dialog, with the same
   protection against click-jacking: modal and frontmost, buttons enabled
   after about 1 s, no default button during the delay, at most one at a
   time, and a "Deny" asks again at most once a minute (display §6.3).
   "Allow always" and "Never" run `hyclone sandbox folder on|off`.
5. On allow, it opens the path with `openat2` beneath the shared folder's
   descriptor, refusing symlinks and magic links (display §6.3), and
   asks the host's Tracker to show the opened directory, by its
   `entry_ref` rather than by a path [A: the host API to open a folder
   from an `entry_ref` taken from a descriptor; to verify on both hosts].

### 3.6 Installed software and host Deskbar entries

#### 3.6.1 The guest scan, and the channel to the server

- **Who scans:** `pd_deskbar`, in the guest, with the guest's own
  libraries. It lists what the guest's Deskbar would: the effective
  `menu_entries`, settings first, then data [V BarWindow.cpp:114-137],
  merged through the guest's own Tracker code, first directory winning
  (§2.1), one level of category folders, links resolved in the guest,
  names as the guest's Tracker shows them (§2.1). Paths are never
  resolved on the host, where a guest link would lead the host to files
  of the guest's choosing.
- **What it keeps:** entries in the categories `deskbar.categories`
  names, whose target is an executable with an application signature
  [V AppFileInfo.cpp:42, 55] and without `B_BACKGROUND_APP`
  [V Roster.h:35], as the guest's Deskbar tests it [V BarApp.cpp:903].
  At most 512 entries; the rest are counted and dropped.
- **Icons are rendered in the guest.** `pd_deskbar` asks the shelf host
  to render each icon with the guest's icon code into B_RGBA32 bitmaps
  of 16, 32, 64 and 128 pixels. The shelf host is the guest process that
  may crash (§3.7.4). The host never sees vector data, bitmaps in a guest
  format, or any file a guest made. (The Vitruvian tree's HyClone plan
  passes guest HVIF to the host unchanged [V Vitruvian
  docs/hyclone/PLAN.md:749-750]; this design does not.)
- **When to rescan.** Package activation gives no node-monitor events
  (§2.8), so the server tells `pd_deskbar`: when it handles a
  `CHANGE_ACTIVATION` request [R ARCHITECTURE.md:1589] it posts `Rescan`
  on the stand-in's port. `pd_deskbar` also watches the non-packaged
  menu directories and the `menu_entries` files with guest node
  monitoring, which reports what host inotify sees there (§2.8). It
  waits 2 s after the last event, rescans, and sends only the
  differences. The server and the front end cap the effects on the host
  side (§3.6.3), since a guest need not debounce.
- **The guest–server channel.** Two new servercalls, with the server's
  usual checks (HARDENING.md, the S checklist):
  - `frontend_attach(role)` with role `deskbar`, `tracker` or `shelf`:
    the first live team to attach a role holds it until its pidfd says it
    ended; others get `B_NOT_ALLOWED`. The server returns a port it owns,
    on which it posts server-to-guest records (`Launch`, `Rescan`,
    `ReplicantShow`, …), so the guest waits with an ordinary `read_port`
    [A: the server can create a port on a team's behalf and post to it;
    check ipc.rs in F3].
  - `frontend_post(record, length)`: one guest record of the fixed
    formats of §3.4.3, read once from guest memory into a server buffer
    of the type's size, then validated.

  A squatter on a role can block the real stand-in, which denies only the
  guest's own entries. How a HyClone guest program reaches a new
  servercall (the glue the guest test programs link with) is **to
  verify** in F3.
- **The server's part:** it sanitizes names (display §6.5), checks
  signatures, assigns tokens, keeps the latest snapshot in memory only,
  forwards each token's changes at most once every 10 s, and writes
  nothing to disk for this.

#### 3.6.2 Tokens

- A token is a stable 64-bit value: an in-tree, non-cryptographic hash
  (FNV-1a) of the prefix id and the guest path of the menu entry. Stable
  tokens make stable file names, so an unchanged guest means no writes
  across restarts.
- A guest controls the path, so it can make two of its own entries
  collide. The server keeps the first and counts the second. A collision
  never reaches another prefix: the prefix id is part of the input and of
  every file name.

#### 3.6.3 The host entries

**What each host's menu does with an entry** (§2.6, §2.7):

| | Vitruvian (`vos-desktop-sync`) | Koan |
|---|---|---|
| Reads entries from | the system applications directories only, as root | `$XDG_DATA_HOME/applications` and `$XDG_DATA_DIRS`, as the user |
| Shows | a launcher in Applications, named after `Name` | the entry inside Applications |
| Grouping | none | none (flat; subdirectories hidden) |
| Icon | from `Icon=`, set by root on the resolved program | from `Icon=`, an absolute path used directly |
| Signature | `application/x-vnd.vos-x-<desktop file ID>`, on the resolved program | `application/x-vnd.xdg-<desktop file ID>` |
| `Exec` arguments | dropped: only the program is kept | used |
| `TryExec` | not read | honoured |
| Reaching the running front end | through `pd-launch` and the launch socket (§3.6.4) | `SingleMainWindow=true`, and the front end forwards |
| Privilege to add an entry | root | none |

Neither host groups entries, so categories only choose what is exported
(`deskbar.categories`), and every entry's name ends in ` (Sandbox)`.

**Validation, both hosts.** No value may contain a C0 or C1 control
(newline and carriage return included), a NUL, or invalid UTF-8. On Koan
the desktop-entry escapes are then applied (`\` written as `\\`, `;` as
`\;`). On Vitruvian nothing is escaped, because `vos-desktop-sync` reads
values literally (§2.6): a name with `\`, `;` or a leading `-` is
refused instead. A value that fails is not written; the entry is
skipped, logged once.

- **`Name`:** the sanitized guest name (§3.4.7) plus ` (Sandbox)`. It has
  no `/` and does not start with `.`, and it is at most 210 bytes, so
  that it is also a valid file name for Vitruvian's launcher (`NAME_MAX`
  is 255 bytes).
- **`Comment`:** the prefix `label`, which a guest can edit before M4
  (§3.2). It goes through the same title sanitizer as guest names, is cut
  to 32 characters, and if empty becomes the prefix's last path element,
  itself validated the same way.
- **`Exec`** holds no guest data and no field codes (both hosts expand
  `%c` and the like, or drop them), only paths and hexadecimal numbers
  in the character set `A–Z a–z 0–9 / _ . : -`.

##### Koan: user desktop entries

- **Where:** `$XDG_DATA_HOME/applications` (else
  `~/.local/share/applications`), as regular files.
- **File name:** `planetdepot-<prefix id, 32 hex>-<token, 16 hex>.desktop`.
- **Content:**

```
[Desktop Entry]
Type=Application
Name=<sanitized guest name> (Sandbox)
Comment=<label>, PlanetDepot sandbox
Exec=<own path> --launch <prefix id>:<token>
TryExec=<own path>
SingleMainWindow=true
Icon=<icons dir>/<prefix id>-<token>.png
X-PlanetDepot-Prefix=<prefix id>
X-PlanetDepot-Token=<token>
```

- **`<own path>`** is the front end's installed path, read from
  `/proc/self/exe` at start. It must be absolute and within the `Exec`
  character set, or the front end writes no entries and says so once.
- **`SingleMainWindow=true`** makes Koan's roster register the launched
  front end as single-launch [V Koan Roster.cpp:174-178].
- **Icons:** `<icons dir>` is `$XDG_DATA_HOME/planetdepot/icons` (else
  `$HOME/.local/share/planetdepot/icons`), validated like `<own path>`;
  if it fails, entries are written without an icon. The icon is a PNG
  the front end encodes from the 64-pixel pixels with the host's PNG
  translator (§2.7). Koan's registrar then decodes that file. Before M4 a
  guest can replace it with a crafted PNG, which the host then decodes,
  as it can with any file the user's desktop reads; the front end checks
  its own icons (regular file, at most 64 KiB) whenever it compares them,
  and after M4 the guest cannot reach them.
- **Files are handled through directory descriptors:**
  - The front end opens `$XDG_DATA_HOME` (validated: absolute, owned by
    the user), then `applications` and `planetdepot/icons` under it, each
    with `openat(…, O_DIRECTORY | O_NOFOLLOW)`, creating them `0755` if
    missing, and checks each is a directory owned by the user. A
    symlinked `applications` or `icons` directory is refused: no
    entries, one log line.
  - **Reading for comparison:** `openat(dirfd, name, O_RDONLY |
    O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)`; `fstat` must show a regular
    file owned by the user and at most 16 KiB (64 KiB for an icon), then
    a bounded read. A FIFO, device, link or larger file is never read; it
    counts as "different" and is replaced.
  - **Writing:** a temporary file `.planetdepot-<random>.tmp` made with
    `openat(dirfd, …, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW |
    O_CLOEXEC, 0644)`, written, then `renameat` onto the entry's name in
    the same directory.
  - **Removing:** `fstatat(…, AT_SYMLINK_NOFOLLOW)` must show a regular
    file or a link; a regular file is read as above and must carry this
    prefix's `X-PlanetDepot-Prefix` key; then `unlinkat`. A link with one
    of these names is removed without being followed. Nothing else is
    ever removed.
  - **Only on change:** the bytes are rendered, compared, and written only
    if they differ. The directory, filtered by the
    `planetdepot-<prefix id>-` prefix and the `X-PlanetDepot-Prefix`
    key, is the record of what was written; there is no other state file.

##### Vitruvian: a root helper feeding `vos-desktop-sync`

`vos-desktop-sync` reads only system directories, runs only as root, and
keeps only the program of each `Exec` line (§2.6). So each guest
application needs **its own program file**, at a unique path, that hands
that application's token on without arguments; that file gets its own
signature, icon and launcher. A root step is needed to write it and to
run the script.

**The options weighed:**

| Option | Root code | Root input | Changes outside PlanetDepot |
|---|---|---|---|
| **A. A PlanetDepot root helper, `pd-menu-helper`, started with `pkexec` under its own polkit action** | one small helper | fixed records on standard input: guest name parts and raw pixels, sanitized and validated by the helper | a lock in `vos-desktop-sync`; `pkexec` and `polkitd` on installed systems |
| B. `vos-desktop-sync` extended to scan a PlanetDepot directory | the script, longer | desktop files written by a user process, parsed by root's `awk`, with `Icon=` paths that root's `iconraw` decodes | the script, and its lock |
| C. A systemd path unit and a root service reading a per-user spool | a new service | files written by a user process | units in the packaging, the lock |
| D. A root service on a socket unit, checking `SO_PEERCRED` | a small helper, started on demand | the same records as A | the lock; no polkit and no setuid `pkexec` |

**Option A is chosen:** root never parses a file or decodes an image a
user process made, and the helper runs only when asked. It follows the
pattern K2 plans for its package helper
[R docs/goals/specs/K2-haikudepot.md:13-21]. D avoids `pkexec`, a
setuid program, at the cost of a root socket any local account can
reach: it would serve only uids in the range of human accounts that
belong to a configured group, take the uid from `SO_PEERCRED`, be
socket-activated and exit after 30 s idle. For either route, the
records can be parsed in a child process that has dropped root to the
caller's uid, with only the validated result passed back to the root
part. A adds a root helper, a polkit
action and two package dependencies, and its menu is shared by all
users; it waits for Q6.

**The script needs a lock first.** The helper, a dpkg trigger and the
boot service can run the script at the same time, and concurrent runs
corrupt each other's state (§2.6). F5b therefore starts with a change to
the Vitruvian tree: `vos-desktop-sync` holds an exclusive lock on a file
in its state directory for its whole run, so runs queue instead of
overlapping. That change waits for Q6. The fallback, the helper holding
dpkg's frontend lock while it runs the script, would exclude trigger runs
but not the boot service, and is untested.

**The helper's contract:**

- **Started** by the front end as `pkexec /usr/libexec/pd-menu-helper
  apply` with the polkit action `org.planetdepot.menu.apply` [A: the
  action's default is Q6]. The caller's uid is taken from polkit
  (`PKEXEC_UID`), never from the input. Any process the user runs can
  start the helper, so it trusts nothing the front end did.
- **Input:** fixed binary records on standard input, the same framing as
  §3.4.3, at most 600 records and 40 MiB in one run: `Begin(prefix id)`,
  then per entry `Upsert(token, name part, pixels 16, 32 and 128)` or
  `Remove(token)`, or one `RemovePrefix(prefix id)`, then `End`. A
  malformed record refuses the whole run.
- **The helper sanitizes names itself.** It is Rust and links the one
  title sanitizer of display §6.5 (`hyclone-display-proto`): it strips
  invisible characters and "Sandbox" lookalikes from the name part, cuts
  it to 64 characters and 200 bytes, refuses `/`, `\`, `;`, a leading `.`
  or `-`, and appends ` (Sandbox)` itself. So an entry in every user's
  menu, and its type in the system MIME database, always carries the
  suffix, however the helper was started; a guest or a user cannot make
  it name an entry plain "Terminal".
- **What it writes, all root-owned, all only when the bytes differ,**
  each through a directory descriptor with `O_NOFOLLOW` and an exclusive
  temporary file renamed into place, as on Koan:
  - **the program file** `/var/lib/planetdepot/launchers/<uid>/<prefix
    id>-<token>`, mode `0755`: a two-line shell script that execs
    `/usr/libexec/pd-launch <prefix id>:<token>` (§3.6.4). It holds only
    that fixed path and hexadecimal numbers. Its path is outside
    `/system/`, it is a regular file reached by an absolute path, and it
    is not one of the interpreters the script treats specially, so
    `vos-desktop-sync` keeps it as the program
    [V vos-desktop-sync:107-125, 199-201, 211];
  - **the icon** `/var/lib/planetdepot/icons/<uid>/<prefix id>-<token>.png`:
    a PNG the helper itself encodes from the 128-pixel raw pixels, with a
    fixed layout (one image chunk of stored, uncompressed deflate blocks).
    Every input byte is a valid pixel, so the file's structure never
    depends on guest data;
  - **the desktop entry**
    `/usr/local/share/applications/planetdepot-<uid>-<prefix id>-<token>.desktop`,
    with `Type=Application`, the sanitized `Name`, `Exec=` the program
    file's path alone, and `Icon=` the icon's absolute path.
- **Then it runs `/usr/libexec/vos-desktop-sync`** once, only if
  something changed; the script's own lock serializes it with other runs.
- **What root then decodes:** `iconraw` reads only the helper's own PNG
  [V vos-desktop-sync:97-105, 267], and the script's `awk` parses only
  the helper's own desktop file. No image or text a user process wrote
  reaches a root decoder or parser.
- **What the script makes of it:** a launcher named `<name> (Sandbox)`
  in `/system/data/deskbar/menu/Applications`, a symlink to the program
  file [V vos-desktop-sync:191, 229-231]; the signature
  `application/x-vnd.vos-x-planetdepot-<uid>-<prefix id>-<token>`
  (the desktop file ID lower-cased, under 100 bytes) and the flags
  argv-only and single-launch on the program file
  [V vos-desktop-sync:128-133, 234; XClientAttach.cpp:411-463]; and its
  icon, from the helper's PNG. Each application has its own program
  file, so its own signature and icon.
- **Name collisions:** the first entry with a name wins, and names taken
  by anything outside the script's manifest are left alone
  [V vos-desktop-sync:203-208]. A guest application named like another
  prefix's shows once; ` (Sandbox)` keeps guest names from taking a
  native application's name unless that name already ends in it.
- **Limits:** at most 512 entries per uid; at most one run per uid every
  10 s, the rate kept in `/run/planetdepot/` (tmpfs); the front end
  batches all pending changes into one run.
- **Removal:** `Remove` and `RemovePrefix` delete the helper's files for
  that uid; the next script run removes the launchers whose entries are
  gone [V vos-desktop-sync:277-290]. The package's removal script deletes
  every file of the helper and runs the script once.
- **Visible to every user:** `/system/data/deskbar/menu/Applications` is
  the system menu. Another user who starts the entry reaches their own
  front end, which has no such prefix and shows a notice. The names are
  visible to all local users (Q6).
- **Shown twice:** the same desktop entries also appear in Deskbar's
  "Installed applications" submenu (§2.6). Started from there, the entry
  runs the program file with `posix_spawnp`, which reaches `pd-launch`
  the same way, so both work. Hiding them there with `NoDisplay` would
  hide them from `vos-desktop-sync` too [V vos-desktop-sync:173], so they
  stay (Q6).

**Write caps, both hosts,** since the guest's debounce cannot be relied
on (§3.6.1):

- the server forwards one token's changes at most once every 10 s
  (§3.4.4);
- the front end applies one token's change at most once a minute,
  keeping only the latest wanted state in memory;
- per prefix, at most 100 file operations a minute and 600 an hour (on
  Vitruvian, at most one helper run every 10 s and 60 an hour); past
  these, further changes wait in memory, at most one pending state per
  token, and a `Notice` is shown once per run;
- at most 512 entries per prefix.

A guest churning forever therefore costs at most 600 small writes an hour
on Koan and 60 helper runs an hour on Vitruvian; a steady guest costs
none.

**When entries change:**

- **Install:** a new `App` record → a new entry. **Uninstall:**
  `AppRemoved` → the entry removed. **After a reconnect:** the snapshot
  is compared with what was written; only differences are applied.
- **Prefix removal or `deskbar.entries = off`:** every entry of that
  prefix is removed.

#### 3.6.4 Launching

- **Koan:** the roster runs `<own path> --launch <prefix>:<token>` from
  the entry, as a single-launch application (`SingleMainWindow=true`).
  When started with `--launch` while another PlanetDepot of the same user
  runs, the front end sends its arguments to that instance by
  `BMessenger` and quits.
- **Vitruvian: a launcher that is never the front end.** The roster
  starts the program file under its own signature with the flags
  argv-only and single-launch (§2.6), pre-registering that process. Had
  the program file exec'd the front end, the front end would keep those
  flags, and a second click on the same entry would find it "already
  running" and, being argv-only, send it nothing
  [V Vitruvian Roster.cpp:2198-2212; Application.cpp:453-470]. So:
  1. the program file execs `/usr/libexec/pd-launch <prefix>:<token>`, a
     small C program that never creates a `BApplication`, so its
     registration is never completed;
  2. `pd-launch` checks its argument against the grammar below, then
     connects to the front end's launch socket (below), sends one fixed
     record (prefix id, token), and exits, within 100 ms;
  3. if nothing listens there, it starts the front end with
     `posix_spawn` (`<front end> --launch <prefix>:<token>`), detached,
     and exits; started that way, the front end registers itself, under
     its own signature and flags;
  4. when `pd-launch` exits, the registrar drops its pre-registration:
     the team's deletion reaches `HandleRemoveApp`, which removes the
     entry whatever its state and withdraws the pre-registrations it
     still owed [V Vitruvian src/servers/registrar/Registrar.cpp:499-503;
     TRoster.cpp:490-512] (the periodic `CheckSanity` is only a fallback
     [V TRoster.cpp:1346]). So the next click on the same entry starts a
     new `pd-launch`.

  A click while `pd-launch` still runs is dropped by the roster
  [V Vitruvian Roster.cpp:2198-2212]; that window is a few milliseconds.

  **The token grammar,** for `pd-launch`'s argument and the front end's
  `--launch` on both hosts: exactly 32 lower-case hexadecimal digits,
  one `:`, exactly 16 lower-case hexadecimal digits, and nothing else,
  49 bytes in all. It is checked byte by byte; no whitespace, sign, `0x`
  prefix, upper case or other form a general number parser would accept.
  Anything else exits with an error and starts nothing.

  **The launch socket:**
  - **Where:** `$XDG_RUNTIME_DIR/planetdepot/launch.sock`. The directory
    is created `0700` and checked as `control/` is (owner, mode, no
    symlink, §3.4.1). If `XDG_RUNTIME_DIR` is unset, not absolute, or not
    a directory owned by the user with mode `0700`, the front end opens
    no launch socket and `pd-launch` exits with an error after one line
    on its standard error: launching from Vitruvian's menu then needs a
    session that sets it.
  - **One listener, decided by a lock.** Before it binds, the front end
    takes an exclusive, non-blocking lock on `planetdepot/lock`
    (`flock`). Only the holder binds; it binds a temporary name, listens,
    then renames it to `launch.sock`, as for the control socket. A
    front end that cannot take the lock is a second instance: it forwards
    its `--launch` to the holder over the socket (waiting for the name
    with the host node monitor, at most 5 s) and quits. Staleness is
    decided by the lock alone: a `launch.sock` whose lock nobody holds is
    stale and is replaced by the rename; no process unlinks the socket to
    test it. So two `pd-launch` runs that both find nothing listening
    start two front ends, one of which takes the lock and receives both
    launches.
  - **Peer checks, both ways:** the front end refuses a connection whose
    `SO_PEERCRED` uid is not its own; `pd-launch` refuses a listener whose
    uid is not its own. As on the control socket, both sides receive with
    `recvmsg`, and a message with any control data or `MSG_CTRUNC` ends
    the connection; neither side sends any.
  - **What it carries:** one fixed record of prefix id and token. The
    front end checks both against its tables; a forged record can only
    start a guest application that is already in the menu. At most 4
    launches a second are acted on.
  - **Before M4,** a guest can take the lock and bind `launch.sock`
    first, and so swallow every menu click. That is a visible denial (the
    menu does nothing, and the front end, if it runs, reports that it
    cannot take the lock), not an escalation: the same guest can already
    kill the front end. After M4 the guest's mount view hides
    `$XDG_RUNTIME_DIR/planetdepot` as it hides `control/` (§3.4.8;
    assumption 22).
- **Then, on both hosts:** the front end sends `Launch`, starting the
  prefix first if needed (§3.4.5). The server posts it to `pd_deskbar`'s
  port; `pd_deskbar` looks the token up in its own table and launches the
  entry with the guest roster. The token never maps to a host path; the
  worst a forged `Launch` does is start a guest application inside the
  guest.

### 3.7 Replicants: a guest shelf host, a gallery and an applet

#### 3.7.1 Where replicant code runs

Guest replicant code never loads into a host process: not the host's
Deskbar, Tracker, PlanetDepot or its applet. Instantiating an archive
loads the add-on its `add_on` signature names into the instantiating
process [V Archivable.cpp:663-716], which on the host would run guest
code with the user's full rights. Guest archives never leave the guest:
the bridge's drop types are `text/plain` and `image/png` only (display
§6.3), and no control record carries an archive.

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
- **Ids.** Each replicant gets a 32-bit id when it is first added, kept
  in the store, so ids are stable across restarts of the shelf host,
  the session and the server.
- **One window per replicant.** Each replicant lives in its own guest
  window holding a one-replicant `BShelf` that saves to memory
  (`SetSaveLocation` with a `BDataIO` [V Shelf.cpp:906]), with zombies
  allowed and shown, so a replicant whose add-on is missing stays a
  visible zombie (§2.4). The window is not forwarded to the host until
  the user asks for it (§3.7.3), so a live replicant can be shown alone,
  with a trusted host title. [A: a window flag the seamless decorator of
  display M5 honours, "do not forward"; a guest that sets it on its own
  windows only hides them.]
- **Persistence.** The shelf host keeps one store in the guest,
  `B_USER_SETTINGS_DIRECTORY/PlanetDepot/shelves`, a flattened message
  with each replicant's id, archive, shelf and state (quarantined or
  not). It keeps tray items added by archive as well as by add-on. It
  writes the store only when its bytes change (`BShelf::Save` erases and
  rewrites on every destruction [V Shelf.cpp:551-553, 703-724]). At its
  first start it imports, once, Tracker's `tracker_shelf`
  [V DeskWindow.cpp:74, 263-273] and Deskbar's `replicants`
  [V StatusView.cpp:97-98, 479-507], and never writes those files, so a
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
- **The gallery** is the primary view, the program the user runs. It is
  a host window of the PlanetDepot application, opened from its own host
  Deskbar entry ("Sandbox replicants", written with no guest data) or
  from the applet. A grid of tiles: each shows the replicant's thumbnail,
  and under it a label drawn by the host,
  `<app name> — <replicant name> (Sandbox)`. Each tile action sends a
  record:
  - "Show" (or a double click): `ReplicantShow`, and the replicant's
    own guest window is forwarded through the bridge, live, titled
    `<replicant name> (Sandbox)` by the bridge (display §6.5);
  - "Remove": `ReplicantRemove`, after a confirmation;
  - "Enable", on a quarantined replicant: `ReplicantEnable`;
  - when the shelf host has stopped after repeated crashes, the gallery
    shows that state and a "Restart replicants" button: `ShelfRestart`.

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
- **Both views, one model:** the applet is always visible and costs
  almost nothing, but a tray menu cannot hold live replicants; the
  gallery holds every replicant at a usable size. Either view can be left
  out without changing the other.
- **The gallery shows thumbnails, not live views.** A live grid would
  need the front end to map guest surfaces, as a second bridge client, or
  guest-drawn labels, which cannot be trusted. Live use is one click
  away, through the bridge, with a trusted title. A live grid as a
  bridged guest window is the alternative (§7 Q8).

#### 3.7.4 Crashes

- **A crashing replicant takes down only `pd_shelf`.** The front doors
  and the guest session go on.
- **`pd_deskbar` supervises it,** not launch_daemon, which restarts
  services with no throttle [V LaunchDaemon.cpp:575-592]. Restarts back
  off 1 s, 4 s and 16 s; after 3 crashes in 10 minutes it stays down,
  `StatusReply` reports "stopped", and the gallery and panel offer
  "Restart replicants" (`ShelfRestart`), which starts it again and resets
  the count. The server limits `ShelfRestart` to one per 10 s.
- **Blame:** before instantiating each replicant, the shelf host tells
  its supervisor the replicant's id over a pipe. A crash during
  instantiation quarantines that replicant: the supervisor records it in
  the store's quarantine list, and the replicant is not loaded until the
  user sends `ReplicantEnable`. A crash at any other time is not blamed
  on one replicant; after the third, the shelf host starts with every
  replicant quarantined, and each comes back with `ReplicantEnable`.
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
  With 96 replicants, a full refresh takes 12 s at the cap.
- **Live replicant windows** are ordinary bridged windows. At most four
  are forwarded at once, each drawn at most 30 times a second, so they
  stay within what the display harness of M3 measures.

#### 3.7.6 Input and drag and drop

- Input reaches a live replicant as it reaches any guest window: from
  the host to the guest only, to the window under the pointer or with
  focus (display §4.1, §6.2).
- Drops onto a replicant follow `drop.to-guest`, and drags out of one
  follow `drop.to-host`, with files limited to the shared folder (display
  §6.3). A replicant's own dragger produces a `B_ARCHIVED_OBJECT` drag,
  which is not an allowed drop type, so a replicant can never be dropped
  onto the host.
- The gallery's thumbnails are host pixels: dragging one does nothing.

### 3.8 Logging and disk writes

Every log call this design adds, with what triggers it:

| Where | Trigger | Bound |
|---|---|---|
| server | control connection refused | `RateLimit` |
| server | a control connection ended for a protocol error or ancillary data | `RateLimit`, the reason code only |
| server | no `SO_PEERPIDFD`: control socket not created | once per run |
| server | a role squatted (`frontend_attach` refused) | `Condition`: when it appears and when it clears |
| server | guest records dropped (rate, size, count limits) | counted; one line per minute with the count |
| server | stand-in or shelf host crash and restart | `Condition` with the count |
| front end | a write or removal failed, or a file refused (link, FIFO, too large) | `Repeats`: once per run per file |
| front end | cannot write entries (unsafe own path, refused directory) | once per run |
| front end | write cap reached | `Condition` |
| front end | a snapshot removes more than half of a prefix's entries | once per connection |
| root helper | a run refused (malformed input, cap, rate) | one line per run, to the journal through `pkexec`'s standard error, with the reason code |
| shelf host | replicant quarantined | once per replicant per run |

Guest text is never logged except through `shown`, truncated and
escaped. Nothing carries over between runs.

**Disk writes:** the policy store, the launch file in the prefix, the
entries, icons and program files, and the shelf store are all written
only when their bytes change, and the entries at a capped rate (§3.6.3).
`vos-desktop-sync` rewrites its manifest on every run
[V vos-desktop-sync:292], so on Vitruvian it is run only when the helper
changed something, at most 60 times an hour per user. Snapshots, tokens
and thumbnails live in memory only. A restart of the server, the front
end or the session writes nothing when nothing changed; F5a, F5b and F7
check this with inode, mtime and ctime, as `tests/guest/restart.sh` does.

## 4. Milestones

Each milestone has a writer (a subagent in its own worktree) and a
different, read-only reviewer (§5). Tests come first and are shown red.
Host-side milestones (F4, F5a, F5b, F7's applet and gallery) are written
in the host trees through their own worktrees, never in the Vitruvian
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
    rewrite; hostile `label` values are stored and reported invalid by the
    porcelain output.
  - Done when the tests pass, display M5's bridge can use the crate, and
    `hyclone sandbox show` works on a fresh prefix.
- **F1: the control socket in the server.**
  - Listener (bind, listen, rename), the checks of §3.4.2, framing,
    `Hello`, `Status`, `Stop`, `Ping`, `Goodbye`, the queues and rates;
    `hyclone status` and `hyclone stop` as clients.
  - Tests first, as hostile-client tests: an oversized datagram, a
    truncated one, a wrong length for the type, an unknown type, a type
    beyond the agreed minor, a sequence gap, no `Hello` in 2 s, a `cli`
    sending `Launch`, a second front end, a flood past the buckets, a
    reader that never reads (the server must not block: another client's
    `Status` still answers); a record carrying `SCM_RIGHTS` or
    `SCM_CREDENTIALS` ends the connection and the passed descriptor is
    closed (checked on the server's descriptor table). Another user's
    connection is refused (the security suite). A registered guest's
    connection is refused, and a new process that gets a dead guest's
    pid is not mistaken for it.
  - **Ordering:** a client that waits for `control.sock` with inotify and
    connects at once never gets `ECONNREFUSED`, over 1 000 server
    restarts.
  - A fuzz target on the record decoder (10 minutes in the matrix), and
    the same corpus for the front end's decoder in F4.
  - Restart: the server restarted with a client waiting gives a new boot
    id and the client resynchronizes.
  - Done when all pass, plus the gates and the security suite.
- **F2: no second shell** (after M1a and M1b).
  - The launch file, written on change; blocked entries in `hpkgvfs`
    with the kernel's semantics and the server-side list; minimal
    stand-ins, exclusive-launch, that hold the signatures, keep reading
    their ports, and answer §3.5.3's table.
  - Tests first:
    - a G1 step: 30 s after the session starts, no team ran the images
      `/boot/system/Tracker` or `/boot/system/Deskbar` (counted from the
      server's team registrations, not by sampling); no guest window has
      the desktop look or feel (a guest probe program);
    - a guest program calls `be_roster->Launch` with Tracker's
      signature and with a folder: the stand-in receives it, and Tracker
      does not start;
    - a guest program uses `BDeskbar` (`IsRunning`, `Frame`,
      `AddItem` of a view, `RemoveItem`) and gets the answers of
      §3.5.3, not a hang;
    - a guest program opens a `BFilePanel`, navigates, uses Get Info and
      copies a file, and closes it, with no hang; a flood of 10 000
      watching messages to the Tracker signature does not block the
      sender;
    - `hpkgvfs` blocked entries: parity tests against the
      `PackageSettings.cpp` semantics;
    - `shell = guest` brings Tracker and Deskbar back.
  - Done when these pass on a fresh prefix, twice.
- **F3: the scan and the guest channel.**
  - `frontend_attach`, `frontend_post`, the server's port and `Rescan`
    on activation changes; the scan in `pd_deskbar`; icon rendering in
    `pd_shelf`; the server's validation, tokens, per-token rate and
    snapshot.
  - Tests first: guest fixture apps (plain-text recipes built in the
    test, no compressed fixtures) with hostile names (bidirectional
    overrides, Hangul fillers, lookalikes of "Sandbox", `/`, a leading
    `.`, 10 000 bytes, no UTF-8), hostile signatures, 600 entries, a
    colliding path; a background app is left out; a crashing icon (the
    shelf host dies, the entry stays without its icon); a second team
    attaching a held role; installing and removing a package gives one
    `App` and one `AppRemoved`; a guest that flips one entry 100 times a
    second produces at most one change per 10 s; an unchanged rescan
    sends nothing.
  - Done when a Rust test client sees the expected records from a real
    guest session.
- **F4: the PlanetDepot application, its panel and its socket client.**
  - Host C++ for Koan and Vitruvian: the model, the client, the decoder,
    the panel of §3.3 on top of F0's commands.
  - Tests first: the decoder against F1's corpus; a fake server in Rust
    driving the client through end-of-file, restart, stuck peer, a
    flood, ancillary data, a wrong prefix id and a `FolderOpen` flood
    (one dialog, one action a second); every panel control changes the
    store through the command (checked by reading it back); keyboard
    navigation and labels; light and dark.
  - Done when both hosts build it and the tests pass in each host's
    test runner.
- **F5a: Koan entries and launch.**
  - The entry writer through directory descriptors, icons, removal,
    prefix removal, the write caps, single launch, start on launch.
  - Tests first:
    - golden desktop files for hostile names and hostile labels
      (newlines, `Exec=` text, `;`, `\`, bidirectional overrides,
      10 000 bytes): every file has exactly one `Exec` line, the front
      end's;
    - a FIFO, a symlink and a 1 GiB sparse file planted under an
      entry's name are never read or written through, and are replaced;
      a symlinked `applications` or `icons` directory gets no writes;
    - a restart of each side writes nothing (inode and times); a
      restart of the server between two launches still launches;
    - a fake server sending 10 000 changes a minute causes at most the
      capped number of file operations;
    - removal leaves foreign files in the directory alone.
  - In QEMU on a Koan image: a guest app installed with `pkgman` appears
    in Applications as `<name> (Sandbox)` with its icon, starts from
    there with PlanetDepot already running and with it not running (one
    instance in both cases), and disappears when removed.
  - Done when the tests and the QEMU check pass.
- **F5b: Vitruvian entries through the root helper** (waits for
  Q6).
  - First, in the Vitruvian tree: the lock in `vos-desktop-sync`, with a
    test that starts two runs at once on a populated state directory and
    checks that every launcher and signature survives.
  - Then `pd-menu-helper`, `pd-launch`, the polkit action and packaging
    (with `pkexec` and `polkitd`); the front end's batching and launch
    socket.
  - Tests first, on the helper alone (run as root in a container):
    malformed records, 601 records, an oversized pixel array, a name
    with a newline, a tab, `/`, `\`, `;`, a leading `.` or `-`, a 300-byte
    name, and a uid over its 512 entries are each refused as a whole
    run; a name part with "Sandbox" lookalikes or a bidirectional
    override comes out sanitized and with the suffix, whoever starts the
    helper; planted links,
    FIFOs and directories at every path it writes are never followed or
    written through; its PNG for random pixels has the fixed layout
    (golden structure); a repeated run with the same input changes no
    inode or time; two runs at once serialize.
  - In QEMU on a Vitruvian image: a guest app appears in Applications as
    `<name> (Sandbox)` with its own icon and signature, two guest apps get
    two different signatures, both start the right guest app with
    PlanetDepot running and not running, and removal removes the
    launcher; **clicking the same entry twice, ten times in a row, with
    PlanetDepot running and not running, launches the guest app each
    time** (no click after `pd-launch` has exited is lost); **two
    `pd-launch` runs started at the same moment with no front end running
    give one front end, which launches both apps**; a stale `launch.sock`
    with no lock holder is replaced; a launch socket bound by another uid
    is refused by `pd-launch`; `--launch` and `pd-launch` refuse
    ` 0x…`, upper-case, signed, short, long and whitespace-padded tokens;
    with `XDG_RUNTIME_DIR` unset, `pd-launch` fails with one line and
    starts nothing; the entry also starts from "Installed applications"; `iconraw` is never started on a file outside
    `/var/lib/planetdepot/icons` (checked by a process audit during the
    test).
  - Done when the tests and the QEMU check pass.
- **F6: folder opens through the front end** (after the shared-folder
  plan).
  - Tests first: a guest open outside the shared folder is refused with
    one notice; inside it, `ask` shows the dialog once, with the
    click-jacking protections; a symlink inside the shared folder leading
    out is refused; a fake server's `FolderOpen` flood gives one dialog
    and at most one action a second.
  - Done when the tests pass and, in QEMU on both hosts, a guest app's
    "open folder" on a folder inside the shared folder opens the host's
    Tracker on the same folder after the user allows it.
- **F7: replicants, the gallery and the applet.**
  - The shelf host, its ids, store and import, the supervisor, the
    `Replicant` and `Thumbnail` records, `ReplicantEnable` and
    `ShelfRestart`, the gallery and the applet.
  - Tests first: a guest program adds a replicant by `BDeskbar::AddItem`
    and by shelf scripting, and one record appears; a tray item added by
    archive survives a session restart with the same id; 100 adds stop
    at the limits; a replicant that crashes on load is quarantined after
    one crash, and `ReplicantEnable` loads it again (and it is
    quarantined again when it crashes); a replicant that crashes later
    stops the shelf host after three crashes in 10 minutes and nothing
    else, and `ShelfRestart` starts it again; the thumbnail rate never
    exceeds the caps under a guest that redraws continuously; the shelf
    store is not rewritten by a restart; no host process ever maps a
    guest add-on (checked by the host processes' maps in the QEMU test).
  - Done when the gallery and the applet show a guest replicant's
    thumbnail on both hosts.
- **F8: live replicants through the bridge** (after M5).
  - "Show" forwards the replicant's window, titled `… (Sandbox)`; input
    reaches it; drops follow the policy; a dragger drag to the host is
    refused; at most four are forwarded.
  - Done when M3's harness still passes with four live replicants
    drawing at their cap.
- **F9: the hard boundary** (after M4).
  - Tests: a confined guest cannot see `control/` or
    `$XDG_RUNTIME_DIR/planetdepot`; a confined guest cannot bind a socket
    or take the lock in either; a confined process that is given
    the socket's path by other means and connects is refused by the
    namespace check. A descriptor passed by a host process is a stated
    limit (§3.4.8), and no test claims otherwise.
  - Done when these pass in the M4 test environment, and the security
    suite still passes.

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
- **Host-side writers** follow the host tree's conventions (Vitruvian
  AGENTS.md: BeAPI compatibility, no other toolkit, no control without
  behaviour, accessible names where supported, light and dark), work in
  their own worktrees of the host trees, and never touch the Vitruvian
  checkout that has user changes. F5b's writer also has the root
  helper's input reviewed by a second reviewer.
- **Verifier** (the main session): audits the test diffs itself,
  rebuilds, runs the matrix of `docs/bug-fixing.md` (gates, Miri for
  `unsafe`, fuzz targets for the decoders, the security suite for the
  socket, G1 and restart for F2 and F5), and the QEMU checks for F5a,
  F5b and F7. It merges, and does not push. It
  notifies running writers on each merge: F0's crate and F1's framing
  are shared with display M5.

## 6. Assumptions and claims to verify

Still open:

| # | Claim | Settled in |
|---|---|---|
| 3 | The packaged user launch file has the same job names and targets as the source tree | F2 |
| 7 | Queries for `BEOS:APP_SIG` work under `hpkgvfs` (the roster's fallback, §2.3); a real binary refused registration by the registrar exits | F2 |
| 10 | How a HyClone guest program reaches a new servercall; the server can create and post to a port for a team | F3 |
| 12 | A flattened shelf message is byte-stable for an unchanged shelf | F7 |
| 13 | A guest program can capture its own window's content | F7 |
| 14 | Guest-to-guest drags stay inside the guest under the bridge; a "do not forward" window flag for the seamless decorator | M5, F8 |
| 17 | The host node monitor reports changes in `$XDG_CONFIG_HOME` and the runtime directory | F4 |
| 18 | The host API to open a folder from an `entry_ref` | F6 |
| 19 | The host accessibility API for accessible names | F4 |
| 20 | How the server starts the guest system's own shutdown | F1 |
| 21 | K1 delivers `/usr/bin/hyclone` and the user units | F0 |
| 22 | M4's mount view can give guests `server.sock` without `control/`, and hides `$XDG_RUNTIME_DIR/planetdepot` | M4, F9 |
| 23 | Connecting to the control socket relative to a directory descriptor on both hosts' C library | F4 |
| 24 | Vitruvian: the roster starts a shell-script program file through its launcher symlink | F5b |
| 27 | Vitruvian: who may write `/usr/local/share/applications` on the target image (a group-writable directory would let its members plant entries that root's script processes) | F5b |
| 28 | Holding dpkg's frontend lock excludes trigger runs of `vos-desktop-sync` (the fallback to the script's own lock) | F5b |

Settled since revision 1 (numbers as in revision 1):

| # | Claim | Evidence |
|---|---|---|
| 1 | Which of two same-named merged entries wins | the first directory: the merge policy is "always first" [V src/kits/tracker/VirtualDirectoryEntryList.cpp:28, 52] |
| 2 | Link name or localized name | the localized name only when the locale prefers translated file names [V src/kits/tracker/Model.cpp:400-403, 606-613] |
| 4 | Archived-view tray items persist | they do not: only add-on paths are saved, and the tray shelf has no save location [V src/apps/deskbar/StatusView.cpp:696-698; StatusViewShelf.cpp:49] |
| 5 | File panels with no Tracker answering | their Tracker messages are fire-and-forget [V src/kits/app/Handler.cpp:528-535]; the stand-in must keep reading its port (§3.5.2) |
| 6 | The folder type's preferred application | Tracker's signature [V src/data/mime_db/application/x-vnd.be-directory:10] |
| 7 (part) | The stand-ins get launches of their signatures | while they run, yes: exclusive launch [V src/apps/tracker/Tracker.rdef:17; src/apps/deskbar/Deskbar.rdef:17; src/servers/registrar/TRoster.cpp:223-231] |
| 8 | The blocked-entries format | `Package <name> { BlockedEntries { … } }`, paths relative to the package [V PackageSettings.cpp:136-146, 224-235] |
| 9 | Activation gives node-monitor events | it does not [R node_monitor.rs:1-5]; the server posts `Rescan` (§3.6.1) |
| 11 | The background flag | `B_BACKGROUND_APP` = `0x4` [V headers/os/app/Roster.h:35], tested at [V src/apps/deskbar/BarApp.cpp:903] |
| 15 | Icons, PNG and `TryExec` on the hosts | Koan uses an absolute `Icon` [V Koan DesktopEntry.cpp:1031-1035] and honours `TryExec`; on Vitruvian the menu goes through `vos-desktop-sync`, which takes the icon from `Icon=` and does not read `TryExec` (§2.6); both have a PNG translator (§2.7) |
| 25 | Vitruvian: entries in `/usr/local/share/applications` also show in "Installed applications" | yes: the session's `XDG_DATA_DIRS` includes `/usr/local/share` [V Vitruvian src/servers/janus/janus.cpp:463; DesktopEntryScanner.cpp:78-79] (§3.6.3) |
| 26 | Vitruvian: the registrar drops a pre-registration whose process exits without registering | yes: team deletion reaches `HandleRemoveApp` and `RemoveApp` whatever the state [V Vitruvian src/servers/registrar/Registrar.cpp:499-503; TRoster.cpp:490-512] |
| 16 | A desktop-entry launch reaches the running instance | on Koan only with `SingleMainWindow=true` [V Koan Roster.cpp:174-178]; on Vitruvian not through the front end, because a pre-registered argv-only application gets no second message [V Vitruvian Roster.cpp:2198-2212]; hence `pd-launch` (§3.6.4) |

## 7. Questions for the owner

1. **Dependencies:** no new crates: FNV-1a, the record codec, the policy
   parser and the helper's PNG writer are in-tree code. On Vitruvian,
   PlanetDepot's package would depend on `pkexec` and `polkitd`, which
   installed systems do not have today (§2.6). Accept those, or prefer
   option D (a root socket service, no polkit)? And does the host's PNG
   translator count as a host API?
2. **One running prefix at a time** per user, switching by stop and
   start (§3.2). Or should two prefixes run at once, each with its own
   runtime directory?
3. **`shell = guest` in seamless mode:** allow it (the guest Deskbar
   shown as a sandbox window, the desktop always refused), or allow
   `shell = guest` only in the whole-desktop mode?
4. **Which guest categories to export.** Neither host's menu can group
   these entries: Koan's mounted list is flat, and on Vitruvian every
   launcher lands in Applications. The default leaves out "Desktop
   applets" and "Preferences" to keep the list short. Keep that, export
   all, or only "Applications"?
5. **System Updater in the sandbox:** disabled in `shell = host` (§3.5.2).
   Should guest system updates be offered by the front end instead?
6. **The Vitruvian root step** (§3.6.3, option A):
   - agree to a PlanetDepot root helper and polkit action in PlanetDepot's
     Vitruvian package;
   - agree to the one change in the Vitruvian tree: a lock in
     `vos-desktop-sync`, so that concurrent runs cannot remove each
     other's launchers;
   - the polkit default: `allow_active` without a password (entries
     update silently), or `auth_self` (a password prompt on each batch);
   - accept that sandbox entries are visible to every local user, since
     `/system/data/deskbar/menu/Applications` is shared;
   - accept that the entries also show in "Installed applications"?
7. **Duplicate names across prefixes:** both hosts show the same name
   once or twice with nothing to tell them apart (the label goes in
   `Comment`, which neither menu shows), and on Vitruvian only the first
   gets a launcher. Keep `Title (Sandbox)`, or put the label in the
   suffix, for example `Title (Sandbox: work)`?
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
12. **Per-application "hide from Deskbar":** revision 1 showed such a
    control with nothing behind it; it is gone. Should it come back, as a
    per-prefix list of tokens in the store?
13. **Kernels before 6.5** get no control socket (§3.4.2). Acceptable,
    given the hosts' kernels?
