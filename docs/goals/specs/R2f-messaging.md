# R2f: messaging, notifications, node monitoring, debugger

- **Status:** not started.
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
