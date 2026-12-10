#!/usr/bin/env bash
# Worst-case catalog and pins for checking the start menu layout (see AGENTS.md).
# Usage: scripts/worst-case-fixture.sh [dir]; then start the daemon with the printed env.
set -euo pipefail
B=${1:-/tmp/sm-worst}
I=/run/current-system/sw/share/icons/hicolor/48x48/apps
rm -rf "${B:?}/data" "${B:?}/state"; mkdir -p "$B/data/applications" "$B/state/rshell"
while IFS='|' read -r id name icon; do
  [ "$icon" = none ] && icon=does-not-exist-icon || icon=$I/$icon
  printf '[Desktop Entry]\nType=Application\nName=%s\nExec=true\nIcon=%s\n' "$name" "$icon" \
    > "$B/data/applications/$id.desktop"
done <<'LIST'
discord-canary|Discord Canary|steam.png
brave-browser|Brave Web Browser|qemu.png
gimp|GNU Image Manipulation Program|virt-manager.png
code-insiders|Visual Studio Code - Insiders|virt-viewer.png
edge-work|Microsoft Edge Beta — профиль «Работа»|qemu.png
kdeconnect|Взаимодействие с устройствами KDE Connect|steam.png
q|Q|nix-snowflake.png
easycli|EasyCLIProxyAPIDesktopManager|virt-manager.png
missing-icon|Приложение без иконки|none
webapp|chat.openai.com/g/g-abc123-custom-gpt|qemu.png
mozc|日本語入力の設定ツール|virt-viewer.png
lutris|🎮 Lutris|steam.png
wine|Wine Windows Program Loader|nix-snowflake-white.png
ff-dev|Firefox Developer Edition|qemu.png
go|Go|nix-snowflake.png
settings|Параметры системы|virt-manager.png
LIST
cat > "$B/state/rshell/start-menu.json" <<'JSON'
{"version": 3, "recent": [], "pinned": ["discord-canary", "brave-browser", "gimp", "code-insiders",
 "edge-work", "kdeconnect", {"name": "Разработка и инструменты администрирования системы",
 "apps": ["q", "easycli", "wine"]}, "missing-icon", "webapp", "mozc", "lutris", "go"]}
JSON
echo "XDG_DATA_HOME=$B/data XDG_DATA_DIRS=$B/data XDG_STATE_HOME=$B/state"
