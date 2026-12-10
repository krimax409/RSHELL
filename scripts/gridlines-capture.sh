#!/usr/bin/env bash
# Captures the bar and its popups in a headless session for a gridlines pass:
#   scripts/gridlines-capture.sh OUTDIR [BIN]
# Writes bar.png (full bar), drawer.png, tray-menu.png, task-menu.png, bar-menu.png,
# start.png. Only opens menus (tray menus too: AboutToShow/GetLayout), never clicks an
# entry. Tears the session down at the end.
set -euo pipefail
cd "$(dirname "$0")/.."
out=${1:?OUTDIR} bin=${2:-./target/debug/start-menu}
mkdir -p "$out"
S=scripts/bar-headless.sh B=~/.agents/skills/background-ui-checks/scripts/bgwl
# Hide everything but two tray items, so the drawer has rows and the bar keeps a chevron.
$S up gl bar-normal '{"tray_hidden": ["Throne", "steam", "Bitwarden_status_icon_1", "com.discord.libdiscord", "tray-icon tray app windows-tray"]}' "$bin" >/dev/null
trap '$S down gl >/dev/null 2>&1 || true' EXIT
sleep 2
shot() { $B shot bar-gl "$out/$1" "$2" >/dev/null; }
park() { $S ptr gl abs 1280 300; sleep 0.4; }
park; shot bar.png "0,1400 2560x40"
# The drawer: the chevron is the tray's last cell, find it from the bar picture.
x=$(python3 scripts/gridlines.py "$out/bar.png" --crop 1900,0,660,40 | awk '/^   [0-9][0-9] /{print}' | sed -n 3p | sed -E 's/.*x *([0-9]+)\.\..*/\1/')
$S ptr gl abs $((1900 + x + 3)) 1420; sleep 0.3; $S ptr gl click left; sleep 0.3; park; sleep 0.5
shot drawer.png "1700,1000 860x400"
$S ptr gl abs 1280 1430; sleep 0.2; $S ptr gl click left; sleep 0.3
# Tray menu of the first visible tray icon (Telegram).
x1=$(python3 scripts/gridlines.py "$out/bar.png" --crop 1900,0,660,40 | awk '/^   00 /' | sed -E 's/.*x *([0-9]+)\.\..*/\1/')
$S ptr gl abs $((1900 + x1 + 6)) 1420; sleep 0.3; $S ptr gl click right; sleep 1.2; park; sleep 0.4
shot tray-menu.png "1700,900 860x500"
$S ptr gl abs 1280 1430; sleep 0.2; $S ptr gl click left; sleep 0.3
# Window menu of the first task (kitty in the fixture).
$S ptr gl abs 1200 1420; sleep 0.3; $S ptr gl click right; sleep 1; park
shot task-menu.png "900,1100 760x300"
$S ptr gl abs 1280 1430; sleep 0.2; $S ptr gl click left; sleep 0.3
# Bar menu: right click on the empty middle-left of the bar.
$S ptr gl abs 800 1420; sleep 0.3; $S ptr gl click right; sleep 1; park
shot bar-menu.png "500,1100 760x300"
$S ptr gl abs 1280 1430; sleep 0.2; $S ptr gl click left; sleep 0.3
# Start menu.
$B exec bar-gl -- "$bin" show >/dev/null 2>&1; sleep 1.2
shot start.png "900,600 760x800"
echo "$out"
