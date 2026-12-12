#!/usr/bin/env bash
# Runs the daemon (bar + menu) in a headless sway with a fake Hyprland and a virtual
# pointer, away from the user's screen. Built on the background-ui-checks skill (bgwl).
#
#   scripts/bar-headless.sh up NAME FIXTURE [CONFIG_JSON] [BIN]
#       FIXTURE: scripts/fixtures/<FIXTURE>.json or a path to a .json; CONFIG_JSON: bar.json content
#       BIN: daemon binary, default ./target/debug/start-menu
#   scripts/bar-headless.sh ptr NAME COMMAND...   abs X Y | click left|right|middle | scroll DY (120 = one notch)
#   scripts/bar-headless.sh shot NAME OUT.png [GEOMETRY]
#   scripts/bar-headless.sh log NAME              the daemon's log, without Mesa noise
#   scripts/bar-headless.sh down NAME             (or bgwl down --all)
#
# Needs `nix develop -c cargo build --example vpointer` once. Units: agent-bg-bar-NAME-*.
set -euo pipefail
cd "$(dirname "$0")/.."
B=${BGWL:-$HOME/.agents/skills/background-ui-checks/scripts/bgwl}
V=/tmp/rshell-bar-check

cmd=$1 name=bar-$2; shift 2
[[ $name =~ ^bar-[a-z0-9][a-z0-9-]*$ ]] || { echo "Invalid headless session name: $name" >&2; exit 2; }
work=$V/$name
[[ $(realpath -m -- "$work") == "$work" ]] || { echo "Unexpected headless directory: $work" >&2; exit 2; }

send_pointer() { timeout 3 bash -c 'printf "%s\n" "$2" > "$1"' _ "$work/ptr" "$*"; }
case $cmd in
  up)
    fixture=$1 config=${2:-'{}'} bin=${3:-./target/debug/start-menu}
    # A name from scripts/fixtures/, or a path to any fixture JSON.
    if [[ $fixture == *.json ]]; then fixture_file=$fixture; else fixture_file=scripts/fixtures/$fixture.json; fi
    export VK_DRIVER_FILES=/run/opengl-driver/share/vulkan/icd.d/radeon_icd.x86_64.json
    export __EGL_VENDOR_LIBRARY_FILENAMES=/run/opengl-driver/share/glvnd/egl_vendor.d/50_mesa.json
    if [[ -z ${LD_LIBRARY_PATH:-} ]]; then
      eval "$(nix develop -c bash -c 'echo export LD_LIBRARY_PATH=$LD_LIBRARY_PATH' 2>/dev/null)"
    fi
    "$B" down "$name" >/dev/null 2>&1 || true
    rm -rf -- "$work"; mkdir -p "$work/config/rshell" "$work/state"
    ln -sfn ~/.config/fontconfig "$V/$name/config/fontconfig"
    echo "$config" > "$V/$name/config/rshell/bar.json"
    mkfifo "$V/$name/ptr"
    size=${BAR_HEADLESS_SIZE:-2560x1440}
    display=$("$B" up "$name" "$size")
    sway_pid=$(systemctl --user show "agent-bg-$name-sway.service" --property=MainPID --value)
    # bgwl discovers the new Wayland socket by name. Check the peer before sending input.
    python3 - "$display" "$sway_pid" <<'PY'
import os, socket, struct, sys

with socket.socket(socket.AF_UNIX) as sock:
    sock.connect(os.path.join(os.environ["XDG_RUNTIME_DIR"], sys.argv[1]))
    pid, uid, _ = struct.unpack("3i", sock.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
    if pid != int(sys.argv[2]) or uid != os.getuid():
        sys.exit("headless Wayland socket belongs to a different process")
PY
    # The pointer first: clients bind wl_pointer when the seat gains the capability.
    "$B" run "$name" -- "${BAR_HEADLESS_POINTER:-./target/debug/examples/vpointer}" "$work/ptr" "${size%x*}" "${size#*x}" >/dev/null
    send_pointer abs 20 20
    "$B" run "$name" -E HYPRLAND_INSTANCE_SIGNATURE="agent-fake-$name" -- python3 scripts/fake-hyprland.py "$fixture_file" >/dev/null
    sleep 0.3
    "$B" run "$name" -E START_MENU_DEBUG=1 -E HYPRLAND_INSTANCE_SIGNATURE="agent-fake-$name" \
      -E XDG_CONFIG_HOME="$V/$name/config" -E XDG_STATE_HOME="$V/$name/state" -- "$bin" daemon >/dev/null
    sleep 3
    ;;
  ptr) send_pointer "$@" ;;
  shot) "$B" shot "$name" "$1" "${2:-}" >/dev/null; echo "$1" ;;
  log) journalctl --user -u "agent-bg-$name-app3" --no-pager -o cat | grep -v -iE 'mesa|pci id' | tail -${1:-20} ;;
  down) "$B" down "$name"; rm -rf -- "$work" ;;
  *) sed -n '2,14p' "$0"; exit 2 ;;
esac
