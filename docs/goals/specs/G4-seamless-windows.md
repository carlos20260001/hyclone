# G4: seamless windows (research)

- **Status:** research, after G2 and Nexus integration.

## Goal

Find out whether a guest window can be a real Koan window.

## Current state

PLAN.md §3.3 step 3 lists what it needs: HyClone's ports, semaphores and
areas on Nexus, a shared registrar, and the guest libbe speaking exactly
Koan's app_server protocol. Verified so far: Koan's `ServerProtocol.h` only
appends codes after air/OS's, so existing codes keep their numbers.

## Design

A spike: one `BWindow` with one `BView` drawing a rectangle, from a guest,
through Nexus, on Koan's app_server. A written go/no-go with what broke.

## Done when

The spike report exists.
