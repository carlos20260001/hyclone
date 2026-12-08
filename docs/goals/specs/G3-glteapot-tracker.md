# G3: GLTeapot and Tracker

- **Status:** not started.
- **Needs:** G2.

## Goal

Tracker and GLTeapot run in the nested desktop.

## Design

- Tracker is in `haiku.hpkg`; it needs `registrar` and `app_server` (G1).
- GLTeapot needs OpenGL: add `mesa`, `mesa_swpipe` and `glu` (and what they
  require) to the selection, as an optional set, and check software
  rendering through the remote screen.

## Done when

Both apps start, draw, and respond to input in the nested desktop.
