# Native Classic: folder rename and notification evidence

## Folder rename: full paired release gate

The installed Nix packages for [control 1a3df92](https://github.com/krimax409/RSHELL/commit/1a3df92f4e0f2164b8225fed3470d2585611c940) and [candidate 7dc74d7](https://github.com/krimax409/RSHELL/commit/7dc74d76b138cf703ca1dfffd71fd1031e633bbd) alternated in one GitHub Actions job. It ran on a 4-vCPU Intel Xeon 6975P-C VM with private Sway/Pixman, 1152×800 logical pixels, the 243-entry test catalog and eight tray peers. The entry latency uses Wayland enter and the corresponding monotonic presentation feedback, not a screenshot or a timestamp at input injection. PSS and RSS are for the whole RSHELL process tree. CPU is the median of 10-second per-window means, in percent of one core.

| Output | Edge to frame p95, ms (n/arm) | Hidden PSS, MiB | Visible PSS, MiB | Hidden RSS, MiB | Hidden CPU, % |
| --- | ---: | ---: | ---: | ---: | ---: |
| 100%, primary | 6.603 → 6.733 (20) | 7.470 → 7.525 | 7.153 → 7.222 | 9.293 → 9.348 | 0.00050 → 0.00052 |
| 125%, primary | 18.057 → 18.178 (20) | 7.519 → 7.540 | 7.238 → 7.250 | 9.340 → 9.355 | 0.00047 → 0.00046 |
| 125%, second output | 18.322 → 17.914 (4) | 7.624 → 7.521 | 7.413 → 7.331 | 9.439 → 9.342 | 0.00053 → 0.00055 |

The hidden windows were 4/4/2 per arm. Neither arm emitted hidden frames in these windows. The candidate kept all 132 first-input checks across START, F10 and CLI, exact regular bar RGB in the actual same minute, and unchanged stable hidden/home/search pixels. Both active and cached previews passed; 167 Rust tests passed and two were ignored. The environment also exercised cold-show, no-bar, reload and installed entry points. This is not a GPU, VRAM, physical Hyprland or monitor hotplug claim.

At 100% and 125%, a real Wayland IME entered a Cyrillic folder name; it survived restart without changing unrelated state. Escape cancelled, a blank name became «Папка» and an external same-file edit was not overwritten. No tile was launched and the search stayed unchanged. A [separate real stale-IME test](https://github.com/krimax409/RSHELL/actions/runs/50577229138/artifacts/17346068021) on the same application tree passed; it did not identify whether the compositor or the client rejected the old batch. A managed state file and real Ctrl+Backspace were not exercised in these two end-to-end traces.

[Full workflow](https://github.com/krimax409/RSHELL/actions/runs/50575540871), [raw artifact](https://github.com/krimax409/RSHELL/actions/runs/50575540871/artifacts/17346388165), [compact machine-readable evidence](../benchmarks/native-classic-folder-evidence.json).

## Noctalia: real provider, not an unread-history count

[The pinned Noctalia 5.8.0 probe](https://github.com/krimax409/RSHELL/actions/runs/50577660424/artifacts/17346471333) used a genuine provider, Wayland surfaces, D-Bus service and Noctalia IPC at both scales. Sway cannot provide Hyprland's layer events; the test bridged only the provider's observed Wayland layer receipts into the private Hyprland fixture. The native bell opened the actual provider control center. Right click enabled provider-confirmed DND; a third genuine notification ID caused no new toast layer or pixels. An unavailable provider was reported as unknown, not as DND off.

Two distinct notifications did share one Noctalia toast layer, producing a numeric badge of 1 in the tested application. This is not an authoritative unread count. Stock Classic used a Boolean dot; the separate dot prototype does not replace the proven release build. An exact integer would require a provider-supported unread-count API, not reading notification bodies or treating layers as messages.

