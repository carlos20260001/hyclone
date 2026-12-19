# R2f: messaging, notifications, node monitoring, debugger

- **Status:** ported (2026-12-19, ARCHITECTURE.md §23): every R2f call, with unit, socket, loom, fuzz and differential tests. Open: the G1 check below (the registrar on the Rust server comes with the switch tests, R2g) and HARDENING.md R2f's open items.
- **Needs:** R2e.

## Goal

The remaining server services: kernel messaging areas
(`server_messaging.cpp`), team/thread/system notifications
(`server_notifications.cpp`, `server_systemnotification.cpp`), node
monitoring with inotify (`server_nodemonitor.cpp`,
`sys/linux/server_inotify.cpp`), app load notifications, and the debugger
calls (`server_debug.cpp`).

## Done when

Each is ported with tests, and the `registrar` (G1) starts on the Rust
server as on the C++ one.
