<h1 align="center">
  <img src="showcase/rshell.svg" width="1152" alt="RSHELL">
</h1>

<p align="center">
  <strong>An app launcher and bottom bar for Hyprland.</strong><br>
  Open the launcher and start typing. Even <code>еуд</code> finds Telegram when your keyboard is on the Russian layout.
</p>

<p align="center">
  <a href="#quick-start"><strong>Quick start</strong></a> ·
  <a href="#in-action">Demos</a> ·
  <a href="#configuration">Setup</a> ·
  <a href="../README.md">Русский</a>
</p>

[![The RSHELL launcher with pinned apps and a Design folder above the workspace tabs, task buttons and tray](showcase/desktop.webp)](showcase/desktop.webp)

## Quick start

Native Classic is the default Nix package. It draws on the CPU and uses
Wayland `wl_shm` without GPUI/WGPU in its default runtime closure. Explicitly
select `#gpui` for the previous renderer after quitting the current daemon.
See [what differs](native-classic.md) and the [paired lab](https://github.com/krimax409/RSHELL/actions/workflows/classic-parity.yml).

You'll need **Hyprland on x86_64 Linux**, Git, and Nix with `nix-command` and `flakes` enabled.
Run these commands from a terminal in your Hyprland session:

```sh
nix run github:krimax409/RSHELL -- show
```

This opens the launcher and bar. To try **only the launcher** on first start,
put `START_MENU_NO_BAR=1` before the command. To stop RSHELL, run the same command
with `quit` instead of `show` from another terminal. No system configuration changes are needed.

<details>
<summary>Build from a checkout</summary>

```sh
git clone https://github.com/krimax409/RSHELL.git
cd RSHELL
nix build
./result/bin/start-menu show
```

</details>

## In action

### 01 / Search without switching keyboard layouts

`еуд` → `tel` → Telegram. Results appear as you type, with app details to the right.
Use the arrow keys to select a result, <kbd>Enter</kbd> to launch it, or <kbd>Esc</kbd>
to clear the query. Drag pinned apps to edit their order or create a folder; the order persists after restart.

[![The RSHELL search field contains «еуд», with Telegram as the best match and its details open](showcase/search.webp)](showcase/search.gif)

[▶ Watch app search · GIF](showcase/search.gif)

### 02 / Workspaces and windows from the bottom bar

Workspace tabs are on the left, the current workspace's windows are in the center,
and the tray, keyboard layout and clock are on the right. Scroll over the tasks to
cycle windows, or right-click a task for its window menu. The bar can hide until
you move the pointer to the bottom edge.

[![RSHELL's bottom bar showing workspaces 01, 02 and 04, the Start button, tasks and the system tray](showcase/workspaces.webp)](showcase/workspaces.gif)

[▶ Watch workspace switching · GIF](showcase/workspaces.gif)

<sub>Historical GPUI captures, not current Native Classic screenshots. The catalogue
and window data are fixtures. <a href="showcase/README.md">Capture notes</a>.</sub>

## Configuration

RSHELL replaces the launcher and bar, not your whole desktop. Run `nix profile install .`
from the checkout to add `start-menu` to your Nix profile, then add this to your Hyprland Lua configuration:

```lua
hl.on("hyprland.start", function()
    hl.exec_cmd("start-menu daemon")
end)

hl.bind("SUPER + D", hl.dsp.exec_cmd("start-menu toggle"))
```

Use `start-menu daemon --no-bar` to keep only the launcher. Window and workspace
controls use Hyprland 0.57's Lua API.

- **Launcher** · `~/.config/rshell/start-menu.json`: `{"opacity":0.86,"scale":1.05}`.
  Apply changes with `start-menu reload`.
- **Bar** · `~/.config/rshell/bar.json`: `{"autohide":true}`.
  Reload with `start-menu reload`. [Live previews](../LIVE_PREVIEW.md#native-classic) capture only during active taskbar hover.

## Performance and known gaps

See the Russian README's [paired measurements](../README.md#память-и-отклик) for process-tree PSS/RSS, 10-second CPU windows and actual presentation latency. The tested native build supports hover previews, Wayland IME/Compose, keyboard navigation in nested SNI menus, and the unread/DND integration provided by Noctalia. It is not pixel-identical to GPUI, whose Spotify controls in task-hover previews remain separate. A second same-runner Native Classic A/B measured 7.52–7.55 MiB warm hidden PSS and 18.38–19.70 ms p95 Wayland edge presentation; see the linked Russian README for conditions, full tables and the active-preview tradeoff. Off-screen capture, display hotplug and arbitrary third-party IMEs were not part of this test. The [manual GPUI rollback and return](https://github.com/krimax409/RSHELL/actions/runs/50569876279/artifacts/17342814310) passed in the same private Wayland session.

## Development

Built with Rust and native Wayland by default. [GPUI Fast](https://github.com/longbridge/gpui-fast)
remains an explicit opt-in. Both use
`wlr-layer-shell`. The [RhinE](https://github.com/ericzhang12111-cell/RhinE)
influence shows in the Geist Mono typography, fine rules and single orange selection marker.

```sh
nix develop
cargo test --locked --workspace --all-targets
```

[Design notes](../DESIGN.md) · [UI lab](ui-lab.md) ·
[Benchmarks](../BENCHMARK.md) · [Live previews](../LIVE_PREVIEW.md)
