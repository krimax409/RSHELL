#!/usr/bin/env bash
# Capture repeatable GPUI screenshots in a headless compositor and a private D-Bus session.
# Usage: scripts/gridlines-capture.sh OUTDIR [BIN]
# Prep: nix develop -c cargo build --bin start-menu --example vpointer --example gridlines_tray
set -euo pipefail
cd "$(dirname "$0")/.."
out=$(realpath -m -- "${1:?OUTDIR}")
bin=$(realpath -e -- "${2:-target/debug/start-menu}")
fixture=$PWD/target/debug/examples/gridlines_tray
[[ -x $fixture ]] || { echo "Build the gridlines_tray example first" >&2; exit 2; }
mkdir -p "$out/states"
inputs=$(mktemp -d "$out/.capture.XXXXXX")

S=scripts/bar-headless.sh B=$HOME/.agents/skills/background-ui-checks/scripts/bgwl
name=gl-$$ session=bar-gl-$$
work=/tmp/rshell-bar-check/$session
export BGWL_TTL=3min
ft=$(nix build --no-link --print-out-paths 'nixpkgs#libfaketime^out')/bin/faketime

cleanup() {
  local rc=$?
  if ((rc)); then "$B" logs "$session" >&2 || true; fi
  "$S" down "$name" || exit 1
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# No calls to the actual Noctalia: only its read-only DND status is needed here.
printf '#!/bin/sh
[ "$*" = "msg notification-dnd-status" ] && echo false
' > "$inputs/noctalia"
chmod +x "$inputs/noctalia"
export PATH="$inputs:$PATH"

# The private bus must not activate desktop services: GPUI always asks
# org.freedesktop.portal.Settings for the desktop appearance, and a portal
# started on this bus shares the session's XDG_RUNTIME_DIR with the real one,
# unmounts the real document portal and leaves Flatpak apps unable to start.
# scripts/bench-run uses the same bus config for the same reason.
cat > "$inputs/session-bus.conf" <<'EOF'
<busconfig>
  <type>session</type>
  <listen>unix:tmpdir=/tmp</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow own="*"/>
    <allow send_destination="*"/>
    <allow receive_sender="*"/>
  </policy>
</busconfig>
EOF

# Neither `show` nor `hide` should start a process if the daemon failed to launch.
ipc() {
  "$B" exec "$session" -- python3 - "$1" <<'PY'
import os, socket, sys, time

path = os.path.join(os.environ["XDG_RUNTIME_DIR"], f"rshell-start-menu-{os.environ['WAYLAND_DISPLAY']}.sock")
for _ in range(20):
    try:
        with socket.socket(socket.AF_UNIX) as sock:
            sock.settimeout(.2)
            sock.connect(path)
            if sys.argv[1] != "ready":
                sock.sendall((sys.argv[1] + "\n").encode())
        break
    except OSError:
        time.sleep(.1)
else:
    sys.exit(f"Headless daemon did not accept IPC at {path}")
PY
}

up() { # fixture, config, HH:MM:SS, tray count, output size
  local wrapper=$inputs/daemon.sh
  printf '#!/usr/bin/env bash
exec dbus-run-session --config-file=%q -- env GRIDLINES_PRIVATE_BUS=1 FAKETIME_DONT_FAKE_MONOTONIC=1 %q %q %q -f %q %q "$@"
' \
    "$inputs/session-bus.conf" "$fixture" "$4" "$ft" "2026-12-11 $3" "$bin" > "$wrapper"
  chmod +x "$wrapper"
  BAR_HEADLESS_SIZE=${5:-2560x1440} "$S" up "$name" "$1" "$2" "$wrapper"
  ipc ready
}
shot() { "$B" shot "$session" "$out/$1" "$2"; }
bar() { shot "$1" "0,1400 2560x40"; }
park() { "$S" ptr "$name" abs 20 20; sleep .2; }
click() { "$S" ptr "$name" abs "$1" 1420; sleep .15; "$S" ptr "$name" click "$2"; }
close() { click 850 left; sleep .15; }  # empty area in bar-normal

hidden='{"tray_hidden": ["Music", "Chat", "Updates", "Mail", "Backup", "Keys"]}'
up bar-normal "$hidden" 00:00:00 8
bar bar.png
# Absolute coordinates for bar-normal at 2560 x 1440, scale 1. No real tray items.
click 2250 left; sleep .3; park; shot drawer.png "1700,1000 860x400"; close
click 2196 right; sleep .35; park; shot tray-menu.png "1700,900 860x500"; close
click 1200 right; sleep .3; park; shot task-menu.png "900,1100 760x300"; close
click 800 right; sleep .3; park; shot bar-menu.png "500,1100 760x300"; close
ipc show; sleep .9; shot start.png "870,540 820x860"
ipc hide; sleep .3
printf '{"scale": 1.08}\n' > "$work/config/rshell/start-menu.json"
ipc show; sleep .9; shot start-108.png "870,540 820x860"

state() {
  local variant=$1; shift
  up "$@"
  bar "states/$variant.png"
}
state time bar-normal "$hidden" 23:59:00 8
state seconds bar-normal "{\"seconds\": true, ${hidden:1}" 23:59:59 8
state tray-one bar-normal '{}' 00:00:00 1
state tray-eight bar-normal '{}' 00:00:00 8

python3 - "$inputs" <<'PY'
import json, sys
from pathlib import Path

base = json.loads(Path("scripts/fixtures/bar-normal.json").read_text())
out = Path(sys.argv[1])
(out / "english.json").write_text(json.dumps(dict(base, keymap="English (US)")))
(out / "notification.json").write_text(json.dumps(dict(base, notification=True)))
for client in base["clients"]:
    if client["address"] == base["activewindow"]:
        client["title"] = "Очень длинный заголовок окна · A very long window title that keeps going — Chromium " * 3
(out / "long-title.json").write_text(json.dumps(base))
worst = json.loads(Path("scripts/fixtures/bar-worst.json").read_text())
worst["monitors"][0].update(width=1440, height=900)
(out / "compact.json").write_text(json.dumps(worst))
PY
state layout-en "$inputs/english.json" "$hidden" 00:00:00 8
state notification "$inputs/notification.json" "$hidden" 00:00:00 8
state long-title "$inputs/long-title.json" "$hidden" 00:00:00 8
up "$inputs/compact.json" "$hidden" 00:00:00 8 1440x900
shot compact.png "0,860 1440x40"
