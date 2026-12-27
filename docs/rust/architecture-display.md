# Display: a headless screen, and guest windows on the host desktop

- **Status:** design, revision 3 (2026-12-27). No production code yet.
- **Revision 3** applies the owner's answers of 2026-12-27 and the
  review's findings:
  - the title format, `Title (Sandbox)`;
  - lookalikes from an in-tree table, with no new crates (§6.5);
  - a real user session (M1a);
  - a dialog that resists click-jacking, and symlinks refused in drops
    (§6.3);
  - invisible characters stripped from titles, and the suffix always
    shown (§6.5);
  - the memfd checks of the host library call, and Koan's module marked
    to verify (§5.3).
- **Revision 2** applies the owner's answers to the first version:
  - the virtual screen is for headless sessions only, and is not the
    multi-monitor mechanism; real screens come only from a display
    back-end (§2, §4.1);
  - clipboard and drag-and-drop consent comes from a host dialog on Koan
    and Vitruvian, and from a sandbox command elsewhere (§6.3);
  - guest titles carry a ` (Sandbox)` suffix that the guest cannot remove
    or imitate (§6.5);
  - confinement comes before seamless windows (§7);
  - host areas over a sealed memfd are settled from the host sources
    (§5.3).
- **Relates to:** G1 (system servers), G2 (nested desktop), G4 (seamless
  windows), ARCHITECTURE.md §6.4 (the security boundary, on the
  `pfix-misc` branch at the time of writing), the shared-folder plan
  (`architecture-shared-folder.md`, to be written).
- **Method:** `docs/bug-fixing.md`, "When a fix needs a design". The fix
  is a contract between components (launch_daemon, app_server, the
  HyClone server and the host), so it needs a design document first.

Sources and how claims are marked:

- `src/…` and `data/…` are the system's sources in the **guest tree**:
  the air/OS checkout `hyclone-deps/airos` beside this repository,
  commit `12ad0480dc`. That tree matches the guest objects.
- "Vitruvian" names the **Vitruvian tree** (a VitruvianOS checkout) and
  "airos-haiku-master" the **Koan tree** (a Koan checkout); both are
  cited by paths relative to their roots.
- "package" means the system package installed in the test prefix
  (`hyclone-deps/prefix-fresh`, release `airos_release-20261208.1138`).
  Its launch files differ from the source tree; the differences are
  noted where they matter.
- **[V file:line]**: verified in the source at that place.
- **[M]**: measured. The command and result are in §1.4.
- **[A]**: assumed, not checked. Each [A] is a claim to verify before
  the milestone that depends on it.

## 0. Summary

1. **The crash loop** is media_server, measured at 514 to 539 starts in
   20 s. media_server is a GUI server: it needs a running app_server with
   a screen [V][M]. Once an app_server with a screen is running and
   registered, media_server stays up: 1 process in 20 s [M].
   bluetooth_server is *not* looping in the packaged system: its job
   starts only when `/dev/bluetooth` appears [V package]. The user session
   that should start app_server does not survive under HyClone. Its cause
   is not yet found (§1.3).
2. **The headless screen** fixes the loop, and it is justified on its
   own merits. It is a guest accelerant add-on, loaded by app_server's
   own accelerant mechanism [V], on a virtual graphics device that the
   HyClone server provides. It has one fixed output, and it exists only
   so that GUI services start when no host display is attached. It is
   not a real screen, and not the multi-monitor mechanism.
   **Real screens come only from a display back-end:**
   - the sanitized app_server bridge, to a host with a compatible
     app_server (Koan, Vitruvian);
   - a display add-on, for other hosts (Wayland, X11).

   The back-end reports the host's screens (count, layout, modes, scale,
   hot-plug) to the guest. That is where multi-monitor support lives
   (§4.1).
3. **Seamless windows.** The guest keeps its own app_server. A host-side
   **bridge** process forwards *windows*, not protocol: surfaces, damage,
   geometry and titles go out, and input comes back. The bridge is an
   ordinary client of the host app_server. The guest never sends one byte
   to the host app_server. The host only receives what the bridge's own
   trusted libbe produces from validated values. Proxying the full link
   protocol (about 289 codes) was examined and rejected (§3.2): it is
   much wider, it exposes host areas, tokens and ports, and its font and
   picture data cannot be validated within the budget.
4. **The sanitizer** is in the bridge: a Rust parser with an allow-list,
   working in place on a shared ring, with fixed-size records and no
   allocation. Large pixel data is never copied or scanned. It goes
   through sealed shared memory that the host app_server maps itself.
   **Budget: under 0.50 ms p99 added per message.** The measured hop is
   8 to 15 µs p99 per round trip on this machine (§5).
5. **Plainly stated:** the sanitizer protects the host against a buggy
   guest. Against a *malicious* guest it is only effective once guests are
   confined. Today a guest runs as the host user and can ptrace or open
   anything that user can (§6.4), including the host app_server's
   process. Confinement is a prerequisite milestone (M4), and it comes
   before seamless windows (M5).
6. **Consent and identity:**
   - the clipboard and drag and drop need the user's consent, per
     direction (§6.3);
   - file drops are limited to the shared folder;
   - every guest title on the host ends in ` (Sandbox)`, appended by the
     bridge (§6.5).

## 1. Diagnosis of the crash loop

### 1.1 The claims in the brief, checked

| # | Claim | Result |
|---|---|---|
| 1 | bluetooth_server and media_server are GUI BApplications that fail in `_InitGUIContext` | **Confirmed for media_server, refuted as a looping job for bluetooth_server** |
| 2 | `GetData("application/x-vnd.Haiku-app_server")` fails because the user session never starts | **Confirmed in the sources**; the session daemon is absent [M]; the exact return value was not probed |
| 3 | launch_daemon restarts a crashing job with no throttle | **Confirmed**; services are restarted by design |
| 4 | The real system would loop the same way without a session | **Inference only**: it follows from 1–3, but was not measured on a real system |

**1. GUI servers.**

- bluetooth_server: `class BluetoothServer : public BApplication`
  [V src/servers/bluetooth/BluetoothServer.h:52]. It is constructed with
  `BApplication(BLUETOOTH_SIGNATURE)` [V BluetoothServer.cpp:81], which
  is `_InitData(signature, true, NULL)`, so the GUI is on and there is no
  error pointer [V src/kits/app/Application.cpp:251-256]. A failed GUI
  init then ends in `exit(0)` [V Application.cpp:530-544].
- But the packaged system starts bluetooth_server only `on_demand` and
  `on device_added /dev/bluetooth` [V package
  `system/data/launch/system`:49-54]. Headless it is never started, and
  no bluetooth_server process appeared in 20 s of sampling [M]. The
  source tree at `12ad0480dc` still has `on initial_volumes_mounted`
  [V data/launch/system:46-51]. A prefix built from those sources would
  loop on it as well [A].
- media_server: `class ServerApp : public BServer`, constructed with
  `BServer(B_MEDIA_SERVER_SIGNATURE, true, &error)`
  [V src/servers/media/media_server.cpp:73,105]. The `initGUI` argument
  `true` goes straight through to BApplication
  [V src/kits/app/Server.cpp:14-19]. With an error pointer there is no
  `exit(0)`: `main` returns `EXIT_FAILURE` [V media_server.cpp:1017-1027].
  Run by hand headless, it exits with status 1 [M].
- The causal check: with app_server running on a screen, media_server
  goes from 514 starts in 20 s to 1 [M, §1.4]. Its failure is the
  missing desktop connection. Its `QueryPort: write_port failed … port
  -222` messages were seen in both runs and were not investigated.

**2. Where app_server's launch data comes from.**

- app_server is a *user-session* service:
  `service x-vnd.Haiku-app_server { launch /system/servers/app_server }`
  [V data/launch/user:1-4; the same in package
  `system/data/user_launch/user`:1-4]. It is not in the system launch
  file.
- A BApplication finds it in `create_desktop_connection`, through
  `BMessenger("application/x-vnd.Haiku-app_server")`
  [V src/kits/app/AppMisc.cpp:211-235]. That messenger first asks
  `BLaunchRoster().GetData` and then the registrar
  (`be_roster->GetAppInfo`) [V src/kits/app/Messenger.cpp:319-341].
- The system launch_daemon does not know the job. It forwards the request
  to the session daemon registered for that user. With no session, it
  answers `B_NAME_NOT_FOUND`
  [V src/servers/launch/LaunchDaemon.cpp:724-741].
- A session is started by the `x-vnd.Haiku-autologin` job
  [V package launch/system:150-152; data/launch/system:122-124]. That
  job runs `BLaunchRoster().StartSession(getpwuid(0)->pw_name)`, and only
  as uid 0 [V src/bin/autologin.cpp:14-31]. `_StartSession` spawns
  launch_daemon with the login name [V LaunchDaemon.cpp:2024-2038], and
  that process becomes the user daemon (`user_main`: getpwnam, setsid,
  initgroups, setgid, setuid, `LaunchDaemon(true)`)
  [V LaunchDaemon.cpp:2114-2160].
- Under HyClone [M]: the guest is `uid=0(vitruvian)`. `launch_roster
  info x-vnd.Haiku-app_server` fails both before and after running
  `autologin` by hand. `autologin` itself exits 0, but no second
  launch_daemon process exists 5 s later. The session daemon dies or is
  never started; *why* is not diagnosed yet (see §1.3).
- Why app_server started by hand works (G1): it is a BServer
  [V src/servers/app/AppServer.cpp:51-54], registered with the registrar
  (`roster` lists it [M]). The messenger then succeeds through the
  registrar fallback [V Messenger.cpp:334-340].

**3. Restarts.** When a job's team ends, launch_daemon relaunches it if
it is a service and no shutdown is in progress. The relaunch has no
throttle: `// TODO: take restart throttle into account`
[V LaunchDaemon.cpp:575-592]. `Job::TeamDeleted` puts a service back to
waiting-to-run [V src/servers/launch/Job.cpp:423-432]. media_server is a
`service` [V package launch/system:36-41], so it is meant to be
restarted. `legacy` only controls whether launch_daemon creates the
default port [V LaunchDaemon.cpp:1605-1616]. Measured rate: about 26
starts per second [M].

**4. The real system.** On a real system the user session exists, and a
`GetData` for app_server before it runs would launch it on demand
[V LaunchDaemon.cpp:742-765]. The loop only follows if the session is
missing. That is the HyClone condition, but it was not reproduced on real
hardware.

### 1.2 Is the headless screen still justified?

Yes, for two reasons that do not depend on the session question:

- Every GUI BApplication needs a desktop, and a desktop needs a screen
  [V src/servers/app/Desktop.cpp:551-563]. Without a target, app_server
  only tries the accelerant path [V src/servers/app/ScreenManager.cpp:247-268].
  If no screen exists, `AcquireScreens` returns `B_ENTRY_NOT_FOUND`
  [V ScreenManager.cpp:123-167] and `Desktop::Init` fails.
- When `Desktop::Init` fails, G1 found a use-after-free in the system's
  `~Desktop` (G1 spec, "Limits"). The headless screen keeps every
  client off that path.

But a screen alone does not register app_server with launch_daemon.
M1 has two parts: the screen (M1b), and app_server reachable from
launch (M1a, §1.3).

### 1.3 Still open: why the session daemon does not stay up

Hypotheses, ranked. Each has the prediction that would confirm it. These
are for M1a's writer, under the loop-first rules.

1. `posix_spawn` of a guest program from a guest program does not go
   through the loader's spawn path, so the child never becomes a guest
   team. Prediction: no team registration for the spawned pid in the
   server, and a host `exec` of `/boot/system/servers/launch_daemon`
   fails with ENOENT.
2. `initgroups` or `setgid`/`setuid` fails, and `user_main` exits with
   `EXIT_FAILURE` [V LaunchDaemon.cpp:2128-2133]. Prediction: the child
   ends with status 1 soon after `setsid`, and a probe at each step shows
   which one fails.
3. `RegisterSessionDaemon` fails, or the system daemon refuses the
   session, and the user daemon quits. Prediction: the user daemon
   reaches `ReadyToRun` [V LaunchDaemon.cpp:504-507], then exits.
4. `getpwnam("vitruvian")` disagrees with `getpwuid(0)` (P1 user names).
   Prediction: `user_main` returns `B_NAME_NOT_FOUND` at
   LaunchDaemon.cpp:2116-2120.

**The owner's decision (2026-12-27): a real user session.** autologin
must start the user launch_daemon, and that daemon must start app_server,
as the system does. A system-level app_server job in a HyClone launch
file would answer `GetData` directly [V LaunchDaemon.cpp:733]. That is
rejected: it hides the session bug, and it would duplicate the job once
sessions work.

### 1.4 Measurements

All runs used `localhost/hyclone-objects-env` with
`podman run --network=none --userns=keep-id`, install
`hyclone-deps/install-mti` (koan `b4d0b69`), and a fresh copy of
`prefix-fresh`. Every guest `haiku_loader` process's command line was
sampled every 20 ms for 20 s, starting 25 to 30 s after the server
started, and distinct pids were counted per program. Samples miss very
short-lived processes, so the counts are lower bounds. The scripts are
throwaway; they were kept in the session scratchpad only.

| Run | media_server pids in 20 s | Others |
|---|---|---|
| A: headless, as today (two runs) | 539, 514 | registrar, debug_server, package_daemon, syslog_daemon, mount_server, mcp_server: 1 each; bluetooth_server: none |
| B: `TARGET_SCREEN=10901`, guest app_server started by hand, `screenmode` → "Resolution: 640 480" | before app_server: 514; after: **1** | `roster` lists app_server and `x-vnd.Be.media-server` |

## 2. What a guest GUI program needs

All verified unless marked:

1. **registrar.** It is running (G1).
2. **app_server reachable by signature,** through `GetData` or the
   registrar (§1.1 item 2).
3. **A desktop for the user and target.** app_server finds one or
   creates one from `AS_GET_DESKTOP`. The request carries `user`
   (`getuid()`), `version` and `target` (the client's `TARGET_SCREEN`)
   [V AppMisc.cpp:218-221; AppServer.cpp:112-143].
4. **A screen for that desktop.** `VirtualScreen::SetConfiguration` gets
   it from `ScreenManager::AcquireScreens`. With a target, that function
   makes a `RemoteHWInterface(target)`, which listens on TCP
   [V ScreenManager.cpp:147-163; RemoteHWInterface.cpp:39-75]. Without
   one, it uses the accelerant interface found at start
   [V ScreenManager.cpp:82-90, 247-268].
5. **A mode.** The preferred mode, else 1024×768, else 800×600
   [V VirtualScreen.cpp:113-150].
6. **An event stream.** It comes from the HWInterface if it has one,
   else from input_server, which the desktop launches
   [V Desktop.cpp:660-667, 2872-2890].

So the **minimal headless screen** is an HWInterface that
initialises without hardware and offers a mode. Input can be absent:
EventDispatcher works without input_server, and the desktop only tries to
launch it [A: no input_server under HyClone is harmless; check in M1b].

**The headless screen, and only that.** It is used when no display
back-end is attached, so that GUI services start and stay up. It is one
output in a fixed mode (1024×768 at 100 percent). Nothing is shown
anywhere. There is no input, no hot-plug and no layout. As soon as a
back-end attaches, the screens the guest sees are the back-end's (§4.1).

**Mechanism chosen: an accelerant add-on, not a patched app_server.**

- `AccelerantHWInterface` scans `/dev/graphics/*`, asks the device for
  its accelerant name (`B_GET_ACCELERANT_SIGNATURE`), and loads
  `add-ons/accelerants/<name>` from any add-on directory through
  `BPathFinder` [V drawing/interface/local/AccelerantHWInterface.cpp:242-273, 326-420].
  A HyClone package can therefore ship one.
- It needs the hooks for mode count, mode list, frame-buffer config,
  set/get display mode and pixel-clock limits [V AccelerantHWInterface.cpp:426-445].
- The headless screen uses none of the optional display-output hooks.
  §4.1 explains why the same add-on is still the place where a back-end's
  screens enter the guest.
- The device node needs new work in the server. The guest's `/dev` is
  the host's `/dev` today (`DevfsDevice` is a `HostfsDevice("/dev")`
  [V hyclone_server/fs/devfs.cpp:8-10]). HyClone must provide one
  emulated node, `/dev/graphics/hyclone_display`, that answers
  `B_GET_ACCELERANT_SIGNATURE` and refuses every other ioctl.
- Rejected:
  - `TARGET_SCREEN` for everyone: it is an unauthenticated TCP listener
    (G2), and it needs the variable in every client's environment. Under
    the owner's rule it is not a real screen either, because it is
    neither the bridge nor a display add-on. `RemoteHWInterface` stays as
    a test fixture of G1 only.
  - A new app_server HWInterface: a system-source patch, and upstream
    work.

## 3. The forwarding path

### 3.1 The two candidate boundaries

**(A) No guest app_server; a protocol proxy between guest clients and
the host app_server.** What would have to cross:

- **The link protocol.** Batched `message_header {size, code, flags}`
  records in port messages of up to 64 KiB
  [V src/kits/app/link_message.h:15-25]. Attachments of 64 KiB or more
  become an *area transferred to the receiving team*
  [V src/kits/app/LinkSender.cpp:150-213]. The receiver reads and deletes
  that area [V src/kits/app/LinkReceiver.cpp:288-314].
- **About 289 codes** [V headers/private/app/ServerProtocol.h:32-405],
  handled in `ServerApp` (123 cases) and `ServerWindow` (245 cases)
  [V `grep -c "case AS_"`].
- **Host objects handed to the client:**
  - the shared read-only desktop area that every client clones
    [V Desktop.cpp:525-527; Application.cpp:1431-1457];
  - bitmap areas from the server's allocator, which clients clone
    (`AS_CREATE_BITMAP` replies with an area id and offset)
    [V ServerApp.cpp:731-790; ClientMemoryAllocator.cpp:295-296];
  - per-window server ports;
  - input events written straight to client looper ports.
- **Codes that take another client's identifiers without an ownership
  check:**
  - `AS_GET_WINDOW_INFO` (any server token) [V ServerApp.cpp:598-604];
  - `AS_MINIMIZE_TEAM` and `AS_BRING_TEAM_TO_FRONT` (any team)
    [V ServerApp.cpp:622-636];
  - `AS_READ_WINDOW_BITMAP`, which reads any window's contents, covered
    or not [V ServerApp.cpp:638-657; Desktop.cpp:2605-2670].
- **Codes that make app_server clone an area the client names:**
  - `AS_RECONNECT_BITMAP` [V ServerApp.cpp:890-925; BitmapManager.cpp:192-207];
  - `AS_ADD_FONT_MEMORY` [V ServerApp.cpp:1700-1730].
- **Host-wide settings:** `AS_SET_UI_COLOR`, `AS_SET_DECORATOR`,
  `AS_SCREEN_SET_MODE` and others [V ServerProtocol.h:156,186-188].
- **Data parsed by the host app_server:** font files (FreeType), pictures,
  shapes, and flattened BMessages for drag and drop
  [V ServerWindow.cpp:2381-2410].
- **The desktop target** chosen by the client, which can make app_server
  open a new remote screen listener [V AppServer.cpp:116-131;
  ScreenManager.cpp:147-163].
- Ports, areas and tokens are HyClone objects on one side and the host's
  on the other. The proxy would translate every one of them, both ways,
  including mapping host areas into guests.

**(B) The guest keeps its app_server; windows are forwarded at the
window level.**

- The guest renders everything itself: fonts, pictures and shapes never
  leave the guest.
- What crosses is a small, fixed schema (§4.2): surfaces with damage,
  window geometry and state, titles, cursors, input, clipboard and drag
  offers, and display layout.
- The guest-side seams already exist:
  - **Window lifecycle:** `DesktopListener` (`WindowAdded`, `Removed`,
    `Moved`, `Resized`, `Activated`, `Hidden`, `Minimized`, …)
    [V src/servers/app/DesktopListener.h:27-65]. It is registered from
    the current decorator add-on [V Desktop.cpp:486-490;
    decorator/DecorManager.cpp:93, 227-229, 291-300]. A "seamless"
    decorator add-on that draws no frame (the host draws the frame) can
    supply it [A: a decorator with zero-size borders works].
  - **Window contents,** including covered windows: the per-window
    capture used by `read_window_bitmap` (`Window::QueueCapture`,
    `AS_CAPTURE_WINDOW_CONTENT`) [V Desktop.cpp:2605-2670]. For
    uncovered windows, the frame buffer is read directly.
  - **Screens:** the accelerant of §2.
  - **Input into the guest:** an input_server device add-on
    (`BInputServerDevice::EnqueueMessage`)
    [V headers/os/add-ons/input_server/InputServerDevice.h:42-58].

### 3.2 Decision: (B)

| | (A) protocol proxy | (B) window bridge |
|---|---|---|
| Message types to validate | about 289, many with nested data | about 15 fixed-size records (§4.2) |
| Untrusted data parsed on the host | fonts, pictures, shapes, flattened BMessages | none: pixels are never parsed; clipboard and drag data go through an allow-listed, fuzzed parser in the bridge only |
| Host objects exposed to the guest | desktop area, allocator areas, ports, tokens | only the memory of the guest's own surfaces |
| Cross-client reach to remove | GET_WINDOW_INFO, MINIMIZE_TEAM, READ_WINDOW_BITMAP, … | none: the bridge holds only its own windows |
| Font and picture validation within 0.5 ms | **no** (§5.4) | not needed |
| Guest app_server crashes | n/a | contained in the guest |
| Cost | none extra | the guest renders, and covered windows are captured [A: capture cost acceptable; measure in M5] |

(B) is the narrower boundary and the one that can be validated. The
owner's "forward in the same protocol" still holds on the host side: the
bridge speaks the host app_server protocol, as any host application
does, through the host's own libbe. Koan only appends codes after the
system's [G4 spec, verified there].

### 3.3 The pieces

```
 guest (HyClone)                                         host (Koan / Vitruvian)
 ┌────────────────────────────────────┐                 ┌───────────────────────────┐
 │ guest apps ──link──► guest app_server│                 │ hyclone-display-bridge    │
 │   hyclone_display.accelerant (screens)│  ring + sealed │  (Rust sanitizer, then a  │
 │   seamless decorator + DesktopListener│ ═ shared mem ═►│   host BApplication)      │
 │   input_server device add-on   ◄──────┼── input ring ──┤  back-end: host app_server│──► host app_server
 └────────────────────────────────────┘   (memfd, futex) └───────────────────────────┘
```

- **Guest side (system add-ons, no app_server patch):** the accelerant,
  the seamless decorator with its DesktopListener, and the input device.
  All three are C++ (guest ABI). They share one guest library,
  `libhyclone_display`, that owns the rings.
- **HyClone server:**
  - creates the session's sealed memory and passes it out;
  - provides the `/dev/graphics/hyclone_display` node (§2);
  - starts the bridge for a session, if a back-end is configured.
- **Bridge:** one host-native process per guest session. It starts only
  when a display back-end is configured. Its back-ends are add-ons behind
  one Rust trait, `DisplayBackend` (§4.1):
  - `host-app-server`: Koan and Vitruvian; the primary seamless
    back-end;
  - `wayland` and `x11`: display add-ons for other hosts; later; the
    same trait.

  Every back-end sits behind the same sanitizer. The ring is validated
  before any back-end sees a record.
- **No bridge, headless:** with no back-end attached, the guest
  accelerant serves the headless screen of §2 on its own. No process is
  started and nothing leaves the guest.
- **The remote-desktop screen (G2),** a `RemoteHWInterface` selected by
  `TARGET_SCREEN`, is not a supported screen under this design: it is
  neither the bridge nor a display add-on. G2's goal, a guest desktop in
  one host window, becomes a whole-desktop mode of a back-end
  (one host window showing the guest's desktop) [A: the owner agrees
  that this replaces G2's remote path].

**Where the sanitizer runs: in the bridge, a separate process.**

| Placement | Added hops | Isolation |
|---|---|---|
| In the guest app_server | 0 | none: the guest validates itself |
| In the HyClone server | 0 extra for guest→server, but the server would have to link the host's libbe | a bridge crash takes every guest down; it mixes the server's trust with the host GUI |
| **Separate bridge process** | **+1 each way** (8–15 µs p99 per round trip, measured, §5.1) | a crash ends only that session's windows. The host app_server sees an ordinary client die, which it already handles (it cleans up crashed clients, e.g. `AS_APP_CRASHED`) [V ServerApp.cpp:530-550] |

## 4. The back-end interface

### 4.1 Responsibilities

`DisplayBackend` has one implementation per back-end. The bridge core
owns the rings, the sanitizer, the limits and the guest's object table.

- **Screens and multi-monitor: the back-end's job.** The back-end is the
  only source of real screens.
  - `outputs()` returns the host's screens. Each has an id that stays
    stable while the screen exists, a name, a position in logical pixels,
    a size, a mode list, and a scale in percent.
  - `on_outputs_changed` pushes hot-plug, layout and scale changes.
  - The `Outputs` record (h→g, §4.2) carries the list to the guest. That
    record is the one interface that carries the screen list.
- **Where each back-end reads the host's screens:**
  - **Koan host:** `get_display_layout`, the public call over
    `AS_GET_DISPLAY_LAYOUT` [V airos-haiku-master
    src/kits/interface/InterfaceDefs.cpp:1691-1694]. It gives outputs
    with a position and a scale.
  - **Vitruvian host (0.7.0):**
    - It has no `get_display_layout` [V: not in Vitruvian
      src/kits/interface/InterfaceDefs.cpp]. Its multi-monitor support is
      several HWInterfaces, each with an origin in one VirtualScreen
      [V Vitruvian src/servers/app/VirtualScreen.cpp:113-175, 211-290].
    - The back-end enumerates the screens with `BScreen::SetToNext`
      (`AS_GET_NEXT_SCREEN_ID`) and `Frame()`
      [V Vitruvian src/kits/interface/Screen.cpp:48-58;
      src/servers/app/ServerApp.cpp:3039-3066].
    - The scale is always 1.0 (`DeviceScale()` returns `1.0f`)
      [V Vitruvian Screen.cpp:89-93].
    - Changes arrive as `B_SCREEN_CHANGED` / `BWindow::ScreenChanged`
      [V Vitruvian headers/os/interface/Window.h:131].
  - **Wayland and X11 add-ons:** the host's output list from that
    protocol [A: designed with those add-ons].
- **How the guest's app_server represents several host screens**
  (re-checked against the guest sources, `12ad0480dc`):
  - **Not as several HWInterfaces.** `VirtualScreen::AddScreen` keeps
    only the last screen's interface and engine (`TODO: this works only
    for single screen configurations`). `UpdateFrame` just sets screens
    side by side [V src/servers/app/VirtualScreen.cpp:157, 176-195]. The
    owner's reading is right: VirtualScreen holds one display interface.
  - **Not as one remote-style interface per back-end screen.** A
    `RemoteHWInterface` is made per *target*, and app_server keeps one
    desktop per user and target [V ScreenManager.cpp:147-163;
    AppServer.cpp:212-229]. N targets would be N separate desktops, not
    one desktop across N screens. `RemoteHWInterface` has no display
    layout either: only `AccelerantHWInterface` overrides
    `HasDisplayLayout` [V drawing/HWInterface.h:100;
    drawing/interface/local/AccelerantHWInterface.h:52].
  - **So, in the unpatched guest app_server, several screens are the
    display outputs of one HWInterface**, and the only HWInterface with
    outputs is the accelerant one [V HWInterface.h:97-135;
    AccelerantHWInterface.cpp:486-540; Desktop.cpp:538-548].
- **The guest accelerant is therefore the back-end's guest-side adapter,
  not a source of screens.**
  - With a back-end attached, it answers `B_GET_DISPLAY_OUTPUT_COUNT`,
    `B_GET_DISPLAY_OUTPUTS` and `B_SET_DISPLAY_LAYOUT` from the latest
    `Outputs` record. It maps each host screen onto a `display_output`
    (position, size, `scale`, `render_scale`) [V Accelerant.h:229-264].
  - It writes each `Outputs` change to app_server's display change port
    [V AccelerantHWInterface.cpp:495, 540].
  - It never adds or invents a screen. With no back-end, it serves the
    headless screen of §2, and nothing else.
  - Patching the guest app_server with a bridge HWInterface is the
    alternative. It is kept as a later option, if the accelerant's
    vertical-blank and flush model does not fit [A].
- **Per-screen scale:** the guest takes each host screen's scale. That
  keeps logical sizes equal on both sides, so geometry crosses without
  rescaling. On a Vitruvian host every scale is 100.
- **Windows:**
  - `create(id, frame, look, feel, flags, title)`, `destroy`, `move`,
    `resize`, `show`/`hide`, `minimize`, `activate_request`,
    `set_title`, `set_size_limits`;
  - from the host: `close_requested`, `frame_changed`, `activated`,
    `minimized`, `workspace_changed`;
  - the host window frame is drawn by the host.
- **Surfaces and damage:**
  - a surface is a slot in the session's sealed memory region, with
    width, height, stride and format;
  - each surface is double-buffered, with a generation counter;
  - `present(surface, generation, damage[≤ 64 rects])` publishes a
    frame;
  - the back-end displays it **without copying** (§5.3).
- **Input:**
  - host to guest only: pointer, buttons, wheel, keys and modifiers;
  - each event is addressed to one guest window, in its coordinates, and
    only while that host window has the pointer or the focus;
  - the guest never sends input.
- **Cursors:** `set_cursor(window, bitmap ≤ 256×256, hotspot)`. It
  applies only inside that guest window (a view cursor on the host).
- **Clipboard and drag and drop:** these are offers, not pushes. The
  policy is in §6.3.

### 4.2 The wire format

The session's sealed memory region holds:

1. a control page, with version, limits and counters;
2. a guest→host ring;
3. a host→guest ring;
4. a surface heap.

Each record has a 16-byte header: `u16 type`, `u16 flags`,
`u32 length`, `u64 sequence`. A fixed-layout body follows, little-endian,
with no pointers, no area ids and no port ids. Records only name objects
by small **guest-local ids** (window 1..=256, surface 1..=1024). The
bridge maps those ids to its own objects. A guest can never name a host
token, team, port or area.

| Type | Direction | Body |
|---|---|---|
| `Hello` | g→h | version, the limits it expects |
| `WindowCreate` / `Destroy` | g→h | id, frame (4×i32), look, feel, flags (allow-list), title length, title (UTF-8, ≤ 256 B) |
| `WindowGeometry` | g→h | id, frame, size limits |
| `WindowState` | g→h | id, shown, minimized, activation request |
| `WindowTitle` | g→h | id, title |
| `SurfaceAttach` | g→h | window id, surface id, heap offset, width, height, stride, format (B_RGB32 or B_RGBA32) |
| `Present` | g→h | surface id, generation, count n ≤ 64, n rects |
| `Cursor` | g→h | window id, surface id (≤ 256×256), hotspot |
| `ClipboardOffer` / `DragOffer` | g→h | MIME list (allow-list), size, heap offset |
| `Outputs` | h→g | the back-end's screen list: n ≤ 16 records (id, name, x, y, width, height, scale, mode list), sent whole on every change |
| `Input` | h→g | window id, kind, position, buttons, key, modifiers, time |
| `WindowEvent` | h→g | id, close, frame, activated, minimized |
| `ClipboardData` / `DropData` | h→g | as offered by the host, after the same parser |
| `Ping` / `Pong` | both | liveness |

## 5. Performance: under 0.50 ms p99

### 5.1 Units, and measured hop costs

- **Unit of the budget:** the added latency, at p99, from the guest
  back-end publishing a record to the bridge's call into host libbe,
  compared with a host-native client making the same call. This is per
  record. Records are batched per ring drain, as link messages are
  batched per port write.
- **Also stated:**
  - **per round trip** (window create, then the host's reply), where the
    hop counts twice;
  - **per frame** (`Present` through to the host's drawing), where pixel
    transfer dominates.
- **Measured hop** on this machine (AMD Ryzen AI 9 HX 370, 24 threads,
  kernel 7.0). Two processes ping-pong over an `AF_UNIX`
  `SOCK_SEQPACKET` socketpair, 200 000 round trips each [M]:
  - 64 B: p50 4.5, p99 15.1, p99.9 53.2 µs;
  - 2 KiB: p50 3.5, p99 8.4, p99.9 23.1 µs;
  - 64 KiB: p50 10.0, p99 32.3, p99.9 80.4 µs.
- **What that leaves.** One extra hop each way is at most about 15 µs at
  p99 per small round trip: 3% of the budget. A shared-memory ring with a
  futex doorbell costs no more than a socket. It costs less when the
  bridge is already draining, because then no wake is needed
  [A: measure in M2].
- **Memory copies** on the same machine, best of 50 runs [M]:
  - 64×64×4 bytes: 0.3 µs;
  - 256×256×4 bytes: 4.5 µs;
  - 1080p frame: **247 µs**;
  - 4K frame: **1 323 µs**.

### 5.2 Validation in place, with no allocation

- The bridge reads each record where it lies in the ring, mapped
  read-only into the bridge. The guest can still write the ring while the
  bridge reads it. So the parser first copies the **fixed-size header and
  body**, at most 4 KiB, into a stack buffer, and validates that copy.
  That is one bounded `memcpy`, about 0.1 µs, and it removes
  time-of-check to time-of-use for structured fields. Variable data (a
  title of 256 bytes or less, up to 64 rects) is part of that copy.
- Fields are decoded with `from_le_bytes` into typed values (newtype ids,
  `rules/newtype-ids.md`), checked against the limits, and handed on as
  a `&Record`.
- No `Vec`, `Box` or `String` is created on that path: object tables are
  fixed-capacity arrays sized by the limits.
- Expected cost: well under 1 µs per record [A: benchmarked in M3; a
  record whose cost goes over 5 µs p99 is a design bug].

### 5.3 Large payloads: shared, bounds-checked, never scanned

- **Pixels are never parsed.** Every byte value is a valid pixel, so the
  only checks are:
  - offset + stride × height lies inside the heap, using checked
    arithmetic;
  - stride ≥ width × 4;
  - width and height are between 1 and 16 384;
  - the guest's total surface bytes stay within its quota.
- **Torn frames** are the guest's own problem. Double buffering with a
  generation counter gives the guest a way to avoid them. The host cannot
  be harmed by them.
- **The memory must never shrink.** The bridge and the host app_server
  map the heap. If a guest could truncate the file behind it, their next
  read would fault (SIGBUS) and kill the host app_server. So the heap is
  a memfd sealed with `F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_SEAL`, like
  the server's own kernel areas [V crates/hyclone-server-core/src/sys.rs:288-311;
  area.rs:311-360].
- **Correction to the brief:** guest *shared areas* are **not** sealed
  memfds today. They are plain files in `shm/`
  [V area.rs:1-15, 609-660]. The display heap must not use them. It must
  stay writable (`F_SEAL_WRITE` would stop the guest from drawing).
- **Zero copy into the host app_server:**
  - A host client can make a `BBitmap` over its own area,
    `BBitmap(area_id, offset, …)` [V headers/os/interface/Bitmap.h:60].
    app_server then clones that area through `AS_RECONNECT_BITMAP` and
    `CloneFromClient` [V src/kits/interface/Bitmap.cpp:1284;
    ServerApp.cpp:890-925; BitmapManager.cpp:192-207].
  - The bridge makes the host area over the sealed heap, makes one
    BBitmap per surface buffer, and draws it into the host window with
    `DrawBitmap` of the damaged rects. The host app_server reads the
    guest's pixels where they lie.
  - Both hosts' zero-copy client path is the same: `AS_RECONNECT_BITMAP`
    and `CloneFromClient` exist in both, and so does
    `BBitmap(area_id, …)` [V Vitruvian ServerApp.cpp:873,
    BitmapManager.cpp:366, headers/os/interface/Bitmap.h:68;
    airos-haiku-master ServerApp.cpp:929, BitmapManager.cpp:229,
    Bitmap.h:62].

- **Can a host area wrap an external, sealed memfd?** This was open
  question Q3 of the first version; it is settled from the host sources. **Yes, in the host
  kernel module; there is no library call for it yet.**
  - **How a host area works.** An area is a file descriptor registered
    with the Nexus kernel module (`NEXUS_AREA_CREATE` with `create.fd`).
    A clone gets a new descriptor for **the same `struct file`**
    [V Vitruvian src/system/libroot2/area.cpp:181-240, 332-389;
    src/system/kernel/nexus/nexus/area.c:125-187, 225-262, nexus at
    `52d3af9`]. Seals on that file therefore hold for every process that
    clones it, the host app_server included.
  - **Vitruvian:**
    - The module accepts any shmem-backed file at least the requested
      size for the default kind (`shmem_mapping(...) && i_size >= size`)
      [V Vitruvian nexus/area.c:104-121]. A sealed memfd is a shmem file,
      so it passes [A: checked by reading, not by running].
    - The library has no call that takes an outside descriptor for the
      default kind. `create_area` always makes its own memfd, and that
      memfd is not sealable (`memfd_create(name, 0)`)
      [V Vitruvian libroot2/area.cpp:196]. The only call that takes a
      descriptor, `_kern_create_gbm_area`, is for dma-bufs alone
      [V area.cpp:250-317; nexus/area.c:114-119].
  - **Koan** (`airos-haiku-master`, nexus `71e5929`):
    - `create_area` makes sealable memfds (`MFD_ALLOW_SEALING`) and
      exposes them through `__vos_area_memfd`
      [V airos-haiku-master src/system/libroot2/area.cpp:179-207;
      headers/private/system/area_memfd.h:20].
    - Its module seems to take `create.fd` without checking the file:
      no file-kind or size check before it registers the area. This is
      **to verify**. The writer read it at airos-haiku-master
      src/system/kernel/nexus/nexus/area.c:95-130, but the review did not
      check nexus `71e5929`. The library call below does its own checks,
      so the design does not depend on what the module checks.
  - **So the plan is:**
    - Add one small private library call on each host,
      `_kern_create_area_from_memfd(name, address, spec, size, lock,
      protection, fd)`. Before it registers anything, it checks:
      - that the descriptor **is a memfd**:
        - `fcntl(fd, F_GET_SEALS)` succeeds. It fails with `EINVAL` on
          files that do not support seals;
        - the file is a regular file on the kernel's shmem, which the
          Vitruvian module already tests with `shmem_mapping`
          [V Vitruvian nexus/area.c:111-113];
        - [A: the exact userspace memfd test is chosen in M5];
      - that `F_GET_SEALS` includes **at least `F_SEAL_SHRINK |
        F_SEAL_GROW`**;
      - that the file's size is at least the area's size.

      Anything else is `B_BAD_VALUE`. Then it registers the file as a
      default-kind area.
    - The bridge seals the heap and wraps it in a host area with this
      call. The HyClone server maps the same memfd into the guest.
      Nothing is copied, and no process can resize the file.
    - This is a host change in Koan and Vitruvian, additive and private
      (M5).
    - Until it lands, the bridge can call `NEXUS_AREA_CREATE` itself.
      That uses a private interface, so it is not the goal.
  - **Side finding, not ours to fix here:** ordinary host areas cannot be
    sealed on Vitruvian, and are not sealed by default on Koan. So any
    native client that gives the host app_server an area through
    `AS_RECONNECT_BITMAP` can shrink it afterwards. This is the same
    SIGBUS risk as in §5.3, from native clients [A: not reproduced].
- **The copy fallback is not acceptable for full frames.** A full 1080p
  copy (247 µs best case) uses half the budget. A 4K copy (1.3 ms) is
  over it. A copy is allowed only for damage below a fixed size, about
  256 KiB (4.5 µs).

### 5.4 Floods and limits, with no per-message system calls

- **Limits are counters in the bridge's own memory.** Each guest gets a
  token bucket for records per second and bytes per second. It is
  refilled once per ring drain from `clock_gettime(CLOCK_MONOTONIC)`,
  which is a vDSO call, not a system call.
- **The rings are fixed-size.** When the guest→host ring is full, the
  *guest* waits. The bridge never buffers without bound.
- **Doorbells:**
  - the bridge sleeps on a futex only when the ring is empty;
  - the guest wakes it only if a "sleeping" flag is set;
  - so a busy stream needs no system calls at all.
- **Fixed limits (initial values, in the control page):**
  - 256 windows;
  - 1024 surfaces;
  - 512 MiB of surface heap;
  - 64 damage rects per present, more being merged to their bounding
    box;
  - 256 B titles;
  - 256×256 cursors;
  - 16 outputs;
  - 4 MiB of clipboard or drag data;
  - 200 window creations per second.

**What cannot meet the budget, plainly stated:**

- In design (A), font files, pictures and shapes would be parsed by the
  host app_server. Validating them is a full parse, which grows with the
  input size. That cannot be held under 0.5 ms for real fonts (hundreds
  of KiB) or large pictures. This is one more reason for (B), where they
  never leave the guest.
- In (B), the only variable-size structured data is clipboard and drag
  data. It is **off the latency path**:
  - it is validated on its own thread, after a user action;
  - its size is capped;
  - it is fail-closed: on a timeout or a parse error, the offer is
    dropped and nothing reaches the host.

## 6. "Sanitized": security of the guest–host display path

### 6.1 The trust boundary today

- ARCHITECTURE.md §6.4 (on `pfix-misc`) says the boundary between guests
  and the host is **the host user**. A guest can make raw Linux system
  calls past monika, exec host binaries, and see the host's whole tree
  through `/SystemRoot`.
- So today a malicious guest can skip any display bridge:
  - it can `ptrace` the bridge, or the host app_server if it runs as the
    same user;
  - it can open `/proc/<pid>/mem`;
  - it can use the host's IPC (Nexus) directly, as a native host client
    [A: the Nexus device is reachable by that user].
- **Until guests are confined, the sanitizer protects against buggy
  guests, not against hostile ones.** Confinement is M4, and it comes
  before seamless windows (M5). It is shared with the shared-folder plan
  (`docs/rust/architecture-shared-folder.md`, to be written):
  - guests see one shared folder instead of `/SystemRoot`, the host's
    whole tree;
  - it closes the escapes that §6.4 lists:
    - the exec of host binaries, including the host loader with its own
      `--root`;
    - raw double forks, whose grandchild starts as a process started by
      the host;
    - raw Linux system calls from guest code;
  - the direct unchecked `change_root` escape is already closed: the
    loader's `change_root` is accepted only while a new team starts
    [V commit `0660df1`, "fs calls: the loader's change_root only while a
    new team starts", on `pfix-misc` and `d0-server`, not yet on `koan`];
  - a separate user namespace;
  - seccomp that denies `ptrace`, `process_vm_*`, `pidfd_getfd` and raw
    access to host IPC devices;
  - the host's configuration, including the sandbox policy store (§6.3),
    out of the guest's reach.

### 6.2 Threats and mitigations (with B)

| Threat | Mitigation |
|---|---|
| Malformed or oversized records | Length checked against the type's fixed size and the ring bounds; unknown `type` ⇒ the session is dropped (fail closed); fuzzed (M3) |
| Bogus codes | Allow-list of about 15 types; window `flags`, `look` and `feel` are allow-lists too (no `B_FLOATING_ALL`, screen feels or modal-all) |
| Huge or negative sizes, rects or bitmap dimensions | All i32 rects normalised and clamped to the union of the host outputs ± 16 384; widths and heights 1..=16 384; checked multiplication for stride × height; heap quota |
| Area sharing, host memory | The guest names only offsets in its own sealed heap; no area id, port or token crosses; the host never clones a guest-named area |
| Fonts and shapes | Never leave the guest (rendered by the guest app_server) |
| Floods | Token buckets, fixed rings, guest-side backpressure (§5.4) |
| Window counts, nesting, cursor data | 256 windows; no views cross, so there is nothing to nest; cursor ≤ 256×256, scoped to its own window |
| Posing as a host window, dialog or app (spoofing) | Every guest title ends in ` (Sandbox)`, appended by the bridge; lookalikes are stripped from guest titles; tabless looks are limited (§6.5) |
| Focus and input stealing | Activation only on a user action in that session's window, or rate-limited to one request per second while the session already has focus; input goes only to the guest window under the pointer or with focus; the guest never sends input |
| Clipboard injection or snooping | User consent per direction, with a host dialog or the sandbox command; the default is ask, and fail closed where no dialog can be shown (§6.3) |
| Drag-and-drop injection | The same consent; drops are rebuilt by the bridge from allow-listed MIME types; file drops only inside the shared folder (§6.3) |
| Holding host locks, blocking replies | The guest never takes a host lock; the bridge never waits on the guest while holding a host `BWindow` lock; guest replies (`Pong`, close acknowledgement) have deadlines of 2 s; past one, the windows are marked unresponsive, and past 10 s the session is dropped |
| Access to other apps' windows, tokens or ports | The bridge holds only its own windows; guest ids are indices into the bridge's per-session table; there is no API to enumerate or address host windows |
| Bridge bug | Rust, with `unsafe` fenced to the ring and mapping module (`rules/unsafe-fenced-and-documented.md`); parser fuzzed; one process per session; a crash only drops that session's windows |

### 6.3 Clipboard and drag-and-drop: consent and policy

**What crosses, and in which direction.**

- The guest's clipboard lives in the guest registrar
  [V src/servers/registrar/ClipboardHandler.cpp:67,161]. It is never
  shared directly with the host. The bridge moves data between the two
  clipboards. Each transfer is one of four directions, and each has its
  own policy:
  - `clipboard.to-guest`: the host clipboard delivered to the guest.
    It happens when a guest window gains host focus and the host
    clipboard changed since the last delivery.
  - `clipboard.to-host`: a guest clipboard change taken to the host.
    It happens only while a guest window has host focus, and within 1 s
    of a key or pointer event the bridge delivered.
  - `drop.to-guest`: a host drag dropped on a guest window.
  - `drop.to-host`: a guest drag dropped on a host window.
- **Types:** `text/plain` and `image/png` only, up to 4 MiB each. The
  data is parsed off the latency path, and the transfer fails closed
  (§5.4).
- **File drops are limited to the shared folder,** in both directions:
  - a host file drop is delivered only for files inside the host's shared
    folder, translated to the guest's path for that folder; any other
    file in the drop is left out;
  - a guest file drop is taken only for files inside the guest's view of
    the shared folder, translated to the host path;
  - nothing else is ever turned into a path on the other side;
  - with no shared folder configured, file drops are refused;
  - **symlinks are refused, not resolved.** A path inside the shared
    folder can be a symlink, or pass through one, that leads out of it.
    Each dropped path is opened relative to the shared folder's
    descriptor with `openat2(dirfd, path, &how)`, where
    `how.resolve = RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS |
    RESOLVE_NO_MAGICLINKS`. Any symlink on the way, a `..` that leaves
    the folder, or a magic link fails, and the file is left out of the
    drop. Only a path that opens this way is translated, and the open
    descriptor is what proves it (no second lookup by name). Resolving
    the link and checking again was rejected, because the check races
    with renames.

**Policy values,** per direction: `on`, `off` or `ask`.

**Defaults until the user chooses:**

| Host | All four directions |
|---|---|
| Koan, Vitruvian (the `host-app-server` back-end) | `ask`: a dialog on the first attempt |
| Other Linux hosts (Wayland and X11 add-ons, or no desktop) | `off`, until set with the sandbox command |

Where no dialog can be shown, `ask` behaves as `off`. The first refused
attempt in each direction gives one notice per session on stderr, which
names the command (bounded logging, `rules/bounded-logging.md`).

**The dialog on Koan and Vitruvian.**

- It is shown by the bridge, which is a host application: an ordinary
  host alert, owned by the bridge, never drawn by the guest. Its title is
  "HyClone sandbox". A guest window cannot look the same, because every
  guest title ends in ` (Sandbox)` (§6.5).
- It is shown on the first attempt in each direction while the policy is
  `ask`. It explains the security choice for that direction:
  - **to the guest:** "A program in the sandbox wants to read your
    clipboard. Whatever you copied, including passwords, becomes
    readable by sandboxed programs.";
  - **to the host:** "A program in the sandbox wants to put data on
    your clipboard. Data from the sandbox may be crafted to mislead
    you."
  - The drag-and-drop dialogs say the same for drops, and add that files
    only cross inside the shared folder.
- **Buttons:**
  - "Allow always" stores `on`;
  - "Allow once" allows this transfer and keeps `ask`;
  - "Deny" denies this transfer and keeps `ask`;
  - "Never" stores `off`.
- **While the dialog is open,** the transfer is held in the bridge, never
  in the host app_server. The guest is not blocked. With no answer in
  60 s, the transfer is denied.
- **Against click-jacking:** a guest could raise a window under the
  pointer just as the dialog appears, so that a click meant for its own
  window lands on "Allow always". So:
  - the dialog is modal and frontmost: modal to all windows, above every
    guest window, and no guest activation request is honoured while it
    is open;
  - its buttons are enabled only after a delay of about 1 s from when it
    is first shown and frontmost, and the delay starts again if it is
    covered or moved;
  - no button is the default for Enter while the delay runs.
- **At most one dialog per session at a time.** After "Deny", the same
  direction asks again at most once a minute, so that a guest cannot
  flood the user with dialogs.

**The command on other hosts** (it works on Koan and Vitruvian too):

```
hyclone sandbox clipboard [to-guest|to-host|both] on|off|ask
hyclone sandbox drop      [to-guest|to-host|both] on|off|ask
hyclone sandbox show
```

The direction defaults to `both`. The command takes the prefix from
`HPREFIX`, as the other tools do [A: the `hyclone` command-line tool
gains a `sandbox` subcommand].

**The policy store.**

- One file per prefix, on the host:
  `$XDG_CONFIG_HOME/hyclone/sandbox/<prefix id>.conf`, with
  `~/.config` when the variable is unset.
  - `<prefix id>` is a hash of the prefix's canonical path.
  - The file holds `key = value` lines: `clipboard.to-guest`,
    `clipboard.to-host`, `drop.to-guest`, `drop.to-host`.
  - A missing key means the host's default.
- **Who writes it:** the command, and the dialog's "Allow always" and
  "Never".
  - It is written only when a value changes (`rules/disk-wear.md`), to a
    temporary file then renamed, so that a reader never sees half a
    file.
- **Who reads it:** the bridge, at session start, and again on an
  inotify event for the file. It never polls.
- **Trust:**
  - Before confinement (M4), a guest runs as the host user and can edit
    this file. The policy then only guards against buggy guests, as
    §6.1 says of the sanitizer.
  - After M4, the host's configuration is out of the guest's reach.

### 6.4 Failure isolation

The bridge drops a session (its host windows, rings and memory) in any
of these cases:

- a record fails validation;
- a quota is broken repeatedly;
- the deadlines of §6.2 pass;
- the guest's team or the HyClone server ends (a pidfd on the server).

In each case the host app_server sees one client end normally. Nothing
in the host waits on the guest.

### 6.5 Window identity: the ` (Sandbox)` suffix

**The format.**

- On the host, every guest title is shown as `Title (Sandbox)`: the
  window title, a space, then `(Sandbox)`, with no brackets around the
  title (the owner's decision). For example `Untitled 1 (Sandbox)`.
- An empty guest title becomes `Untitled (Sandbox)`.
- The bridge appends the suffix. The guest never supplies it.

**Sanitizing the guest's title, before the suffix is appended.** Titles
change rarely and are limited to 20 changes a second per window, so this
runs off the latency path of §5.

1. **Check that it is UTF-8 (§4.2), and remove every character that
   is invisible or can reorder text:**
   - C0 and C1 controls;
   - every **Default_Ignorable_Code_Point**. This covers:
     - the format characters: the bidirectional embeddings, overrides
       and isolates (U+202A–U+202E, U+2066–U+2069), LRM and RLM, ZWSP,
       ZWJ and ZWNJ, U+FEFF;
     - variation selectors and tag characters;
     - the Hangul fillers U+115F, U+1160, U+3164 and U+FFA0;
   - **blanks that are not default-ignorable but show nothing:** U+2800
     (Braille blank), U+2000–U+200A and U+205F (spaces other than U+0020;
     these are turned into U+0020, not removed), and the other entries of
     the blank list in the table below.

   Without this, a guest could move the suffix visually, for example with
   a right-to-left override, or pad a title with invisible characters.
   Several spaces in a row become one.
2. **Strip "Sandbox" lookalikes, with an in-tree table and no new
   crates.** The owner ruled out new crates.
   - **The table:**
     - a Rust source file generated from a pinned copy of Unicode's
       `confusables.txt` (UTS #39), version 16.0.0 [A: the version is
       fixed when M3 starts];
     - kept, like the other fixtures, as plain text in
       `crates/hyclone-display-proto/data/` (a new crate of this workspace, not an outside dependency), with its sha256 in that
       directory's `PINNED.sha256`, as `crates/hpkg/tests/fixtures`
       does [V crates/hpkg/tests/fixtures/PINNED.sha256];
     - it keeps **only the entries whose skeleton is one of `s`, `a`,
       `n`, `d`, `b`, `o`, `x` (either case) or a bracket (`(`, `)`,
       `[`, `]`, `{`, `}`)**: a few hundred entries rather than the full
       file;
     - the same file holds the Default_Ignorable_Code_Point ranges and
       the blank list of step 1, from the same pinned Unicode version
       (`DerivedCoreProperties.txt`, also sha256-pinned).
   - **Matching.** Each character of the title is reduced to a skeleton
     character:
     - fullwidth forms U+FF01–U+FF5E fold arithmetically to U+0021–U+007E
       (code point − 0xFEE0), with no table;
     - combining marks (general category Mn, Mc and Me) are ignored, so
       `s̈ạn͟dbox` matches;
     - ASCII letters are lower-cased;
     - anything in the table maps to its skeleton;
     - everything else is its own skeleton.

     Then every span whose skeleton reads `sandbox` is removed, with or
     without a bracket on either side. This repeats until nothing
     changes, because a removal can join two pieces into a new match
     (`SandSandboxbox`).
   - This fails closed: a guest title cannot contain the word at all,
     even innocently.
   - **Regenerating and reviewing the table:**
     - `cargo xtask confusables --update <dir>` reads the two pinned
       Unicode files, checks their sha256 against `PINNED.sha256`,
       filters them, and writes the generated Rust file with a header
       naming the Unicode version and both hashes;
     - `cargo xtask confusables --check` regenerates it in memory and
       fails if it differs from the file in the tree; it runs in the
       gates, so a hand edit cannot pass;
     - a new Unicode version is a separate commit that changes the
       pinned files, their hashes and the generated file together;
     - its reviewer diffs the generated table, and checks that every
       added entry's skeleton is in the kept set and that the confusable
       test table (M3) still passes.
3. **Cap the guest's part** at 64 characters, cutting at a character
   boundary, then append ` (Sandbox)`.

**Every title-bearing surface:**

- **Window titles:** the host window's title is always the sanitized
  title plus the suffix. That includes alerts: a guest alert is a guest
  window like any other.
- **Tab and stack labels:** the host's native window stacking labels
  tabs with window titles, so the suffix shows there too. The bridge
  sends no separate label.
- **Window lists** (Deskbar and the like) show the same title. The
  application shown is the bridge, named "HyClone Sandbox".
- **Windows without a title tab** would hide the suffix:
  - guest windows with a bordered, modal or tabless look are given a
    titled look on the host;
  - a borderless window is allowed only as a menu or tooltip that
    belongs to a guest window with host focus, and only up to 640×480
    [A: limit to be tuned]; any other borderless window gets a titled
    look.

**A host limitation, plainly stated.** Host decorators shorten long
titles:

- in the middle, or at the end in narrow stacked tabs
  [V Vitruvian src/servers/app/decorator/TabDecorator.cpp:1043-1046];
- at the end in other decorators [V Vitruvian
  src/add-ons/decorators/ModernTabDecorator/ModernTabDecorator.cpp:556;
  MacDecorator.cpp:638; WinDecorator.cpp:370].

Shortening at the end can hide the suffix, and the 64-character cap
cannot prevent it in narrow tabs. **So the decorator must always show
the suffix, even when it shortens the title.** This is a host change in
M5:
- the bridge marks its windows as sandbox windows;
- for a marked window, every decorator, and every tab or stack label,
  shortens only the part before ` (Sandbox)` and always draws the suffix
  whole;
- when not even the suffix fits, it shows `(Sandbox)` alone rather than
  the start of the title.

Until that change lands on a host, seamless windows are not enabled
there.

## 7. Milestones

Each milestone has a writer (a subagent in its own worktree) and a
different, read-only reviewer, as in `docs/bug-fixing.md`. Regression
tests come first. Revision 2 changes the order: confinement (old M6) now
comes before seamless windows (old M4). Multi-monitor is now part of the
back-end, so it comes with each back-end.

| Now | Was |
|---|---|
| M4 confinement | M6 |
| M5 seamless windows | M4 |
| M6 multi-monitor through the back-end | M5 |

- **M1a: a real user session under HyClone** (the owner's decision).
  - The problem: no user session survives under HyClone. As a result
    app_server is never started by launch, and media_server crash-loops
    headless (§1.1).
  - The goal: autologin starts the user launch_daemon, and that daemon
    starts app_server, as the system does (`data/launch/user`:1-4,
    autologin.cpp, `user_main`) [V §1.1].
  - **Method,** as `docs/bug-fixing.md` requires; no guessed fix:
    1. a loop: one command that goes red when, 10 s after autologin, no
       second launch_daemon is running, or `launch_roster info
       x-vnd.Haiku-app_server` fails;
    2. the ranked hypotheses of §1.3, each probed with a tagged probe,
       one variable at a time, against the kernel sources;
    3. a regression test at the seam where the cause lies, shown red;
    4. then the fix, in the loader, monika or the server.

    If the cause is a contract between components, its own
    `architecture-<error>-fix.md` comes first.
  - Done when:
    - on a fresh prefix, with no manual steps, the user launch_daemon
      and app_server are running after boot;
    - `launch_roster info x-vnd.Haiku-app_server` answers;
    - the test is a G1 step.

    With the headless screen of M1b, media_server then stays up.
- **M1b: the headless screen.**
  - The emulated `/dev/graphics/hyclone_display` node in the server.
  - `hyclone_display.accelerant` in its headless profile: one fixed
    1024×768 output, the required hooks
    [V AccelerantHWInterface.cpp:426-445], and no display-output hooks.
  - Packaged as a HyClone add-on package (K1).
  - Tests:
    - `screenmode` in a guest with no `TARGET_SCREEN` and no back-end
      reports the headless mode;
    - **the G1 check: no job relaunches more than 3 times in 20 s.**
      Today it fails (media_server 514–539). The count comes from the
      server's team registrations per image path, not from sampling
      `/proc`, so that it counts events.
  - Done when that check passes on a fresh prefix, twice, and
    media_server is in the roster after 60 s.
- **M2: the bridge skeleton.**
  - The session memory (sealed memfd), the rings and doorbells, `Hello`
    and `Outputs`.
  - The accelerant's back-end profile: display outputs and the change
    port, driven by `Outputs`.
  - The trait and the session lifetime (pidfd).
  - The test back-end exists only in the tests and is never shipped. It
    reports a configured screen list, so that M2 can be tested without a
    host display.
- **M3: the sanitizer, its fuzzing and the benchmark harness.**
  - The parser and validator of §4.2 and §5.2, with property tests for
    every limit.
  - A cargo-fuzz target on raw ring bytes (`fuzz/fuzz_targets`), 10
    minutes in the matrix.
  - The title sanitizer of §6.5:
    - its generated table and `xtask confusables --check`;
    - its own fuzz target;
    - a table of test cases: Cyrillic and Greek lookalikes, fullwidth
      forms, combining marks, bidirectional overrides, U+3164, U+115F,
      U+FFA0 and U+2800 padding, and `SandSandboxbox`.
  - **The benchmark harness:**
    - added latency p50, p99 and p99.9, against a host-native baseline;
    - mixes:
      - a drawing-heavy window (60 presents per second, 32 rects);
      - text (many small damage rects);
      - small updates (cursor and geometry);
      - a bitmap upload (a 4K surface attach and present);
    - the target hardware class is open question Q2;
    - **in CI, a p99 above 0.50 ms per record fails the build.**
- **M4: confinement** (before any seamless window), so that the
  sanitizer and the policy store also hold against hostile guests
  (§6.1).
  - Done together with the shared-folder plan
    (`docs/rust/architecture-shared-folder.md`, to be written): guests
    see one shared folder instead of `/SystemRoot`.
  - It closes the escapes listed in ARCHITECTURE.md §6.4:
    - the exec of host binaries and of the host loader with its own
      `--root`;
    - raw double forks;
    - raw Linux system calls.
  - Plus a user namespace, seccomp, and the host's configuration out of
    reach.
  - Tests: a guest cannot ptrace or open the bridge's memory, cannot open
    a host IPC device, cannot read or write the policy store, and cannot
    leave the shared folder.
- **M5: seamless windows on the `host-app-server` back-end.**
  - Guest side: the seamless decorator with its DesktopListener, window
    capture for covered windows, the input_server device add-on.
  - Host side:
    - one BWindow per guest window;
    - zero-copy BBitmaps over the sealed heap, with the private
      library call of §5.3 added to Koan and Vitruvian;
    - input back to the guest;
    - the ` (Sandbox)` titles and the decorator change of §6.5;
    - the clipboard and drag-and-drop consent and policy store of §6.3,
      with the dialog and the `hyclone sandbox` command.
  - Spike first: G4's one window with one rectangle.
  - Done when:
    - a guest StyledEdit window is a host window titled
      `Untitled 1 (Sandbox)`, or whatever StyledEdit titles a new
      document;
    - a copy in the guest, with the policy at `ask`, shows the dialog
      once;
    - the M3 harness still passes.
- **M6: multi-monitor through the back-end.**
  - The host's screens from the back-end: `get_display_layout` on Koan,
    `BScreen::SetToNext` on Vitruvian (§4.1). They reach the guest as
    `Outputs`, and changes go through the accelerant's change port.
  - Tests, with the test back-end:
    - two and three screens at 100, 125, 150 and 175 percent;
    - unplugging and plugging a screen;
    - window geometry across screens.

    Then the same on a two-monitor Koan host and a two-monitor
    Vitruvian host.
- **M7: other hosts.** The `wayland` and `x11` display add-ons, behind
  the same trait and the same sanitizer, each with its own screen list,
  and the sandbox command as the consent path.

Optional, upstream: a restart throttle in launch_daemon
[V LaunchDaemon.cpp:590]. This is defence in depth for any crashing
service. It does not replace M1.

## 8. Open questions for the owner

Decided:

- **In revision 2:** the screen sources, clipboard and drag-and-drop
  consent, window identity, the milestone order, and host areas (Q3 of
  the first version, settled in §5.3).
- **On 2026-12-27:**
  - the title format, `Title (Sandbox)`;
  - lookalikes from an in-tree table, with no new crates;
  - a real user session (M1a).

Still open:

1. **Headless default:** with no back-end attached, should the headless
   screen be on for every session? Or only for sessions that start GUI
   services?
2. **The benchmark's target hardware class,** and whether the CI runner
   counts as it.
3. **Bluetooth in the prefix:** the packaged launch file starts
   bluetooth_server only when `/dev/bluetooth` appears. Is that the
   intended configuration for HyClone guests, or should the source
   tree's `initial_volumes_mounted` apply?

To confirm (assumed): the G2 remote-desktop path is replaced by a
whole-desktop mode of a back-end (§3.3).
