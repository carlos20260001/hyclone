# K3: Deskbar launchers

- **Status:** not started.
- **Needs:** K1.

## Goal

Installed guest applications appear under "Haiku apps" in Deskbar.

## Design (PLAN.md §3.2)

After each install or removal, scan the guest `apps/` and `preferences/`,
read each app's signature, name and vector icon, and write or remove
launchers that run `hyclone run <app>`, through whatever Koan's Deskbar
already uses for its menu (`vos-desktop-sync` is a candidate: check). Guest
signatures are prefixed so they never replace native apps.

## Done when

An app installed by K2 appears in Deskbar and starts from there.
