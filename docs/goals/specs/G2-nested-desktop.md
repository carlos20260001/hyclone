# G2: nested desktop with private networking

- **Status:** not started.
- **Needs:** G1; decision D8.

## Goal

A guest desktop in a Koan window, reachable by nothing but that window.

## Current state (verified)

The air/OS `app_server` has only accelerant and remote screens outside test
builds. The remote screen (`RemoteHWInterface`) listens with
`BNetEndpoint::Bind(port)`, which binds `INADDR_ANY`, port 10901, with no
authentication; under HyClone that is a host socket open to the network.
Koan builds `RemoteDesktop` (`src/apps/remotedesktop`).

## Design (D8, recommended option)

- The nested `app_server` runs in its own network namespace (unprivileged,
  inside a user namespace), so its listener is unreachable from the host
  network.
- A small forwarder in the server passes the stream between that namespace
  and a Unix socket in the runtime directory (mode 0700).
- `hyclone desktop` starts the nested server and opens `RemoteDesktop` on
  the Unix socket (RemoteDesktop gains a Unix-socket target, or the
  forwarder offers loopback inside Koan's own namespace only).
- Alternatives (D8): rewrite `INADDR_ANY` binds to loopback in monika
  (faster, still reachable by other local users); or teach air/OS's
  `RemoteHWInterface` a Unix-socket target (cleanest, upstream work).

## Tests

`ss -ltn` on the host shows nothing listening from the nested server; a
guest StyledEdit window appears in RemoteDesktop.

## Done when

A guest GUI app is usable in a Koan window with no network listener.
