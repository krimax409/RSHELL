# Opt-in native RSHELL test

Default `start-menu` and the Classic layout are unchanged. `native-test` is a
separate experimental binary, not a NixOS or Home Manager setting. The isolated
lab switches described in [the native proof](../crates/rshell-native-shm-spike/README.md)
still require a verified private compositor and fixture.

From a checkout of the exact source you intend to run:

```sh
nix build --no-link --print-out-paths --no-write-lock-file .#native-test
```

The resulting `bin/rshell-native-shm-spike --check-live` verifies that the current
session's Wayland and Hyprland sockets are owned by the same installed compositor.
It creates no layer, sends no input and does not take over the launcher IPC.

`--live-native` is the explicit one-output, one-seat Hyprland experiment. It
requires the standard launcher socket to be free and never evicts an existing
daemon. Before a live trial, prepare a way to restore your exact prior service
from a terminal. The test binary uses the real XDG app catalog and owns the same
IPC endpoint as `start-menu toggle`; an existing binding to that entry point
works without copying or replaying input. The button and keyboard actions launch
applications only when invoked. It does not import, update or persist the
normal launcher's pins/history. It uses the authenticated local user D-Bus socket
for SNI; the lab continues to use only an independent fixture bus.

Current limits: experimental visuals and ASCII search input; at most six
provided SNI pixmaps and left Activate (no icon-name/path fallback or right-click
menus); no live previews, full Classic UI, multiple outputs or native fractional
viewport. Normal RSHELL remains available and is the default.
