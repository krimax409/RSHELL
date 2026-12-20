# Native Classic packaging (x86_64 Linux / Hyprland)

Candidate only: no release publishing, package installation, or CI dispatch is
performed here. Both packages provide the existing `start-menu` command and a
desktop entry for `start-menu show`. Nix resolves both the Exec and TryExec of
the desktop entry inside the same output; the ordinary `#default` native alias
and separate manual `#gpui` rollback remain. No service is started on install.

## Build and smoke a reviewed commit

- Nix: from the clean selected checkout, use `nix build --out-link result-native
  .#default`, and optionally `nix build --out-link result-gpui .#gpui` for the
  isolated fallback smoke. Use `result-native/bin/start-menu` (do not resolve
  the basename symlink for CLI invocation).
- Arch: run `packaging/arch/make-release-source VERSION FULL_COMMIT EMPTY_DIR`.
  It pins both archive and template, yields `PKGBUILD`, `SOURCE` and
  `SHA256SUMS`, and does not fetch or publish anything. Verify the source hash,
  keep its tarball next to the recipe and build with `makepkg` as a regular
  user in an isolated compatible x86_64 Arch image with pinned packages. The
  recipe's fallback release download is not usable before release publication.
- From the selected checkout on the matching package runner, run
  `packaging/check-installed PATH_TO_PACKAGED_START_MENU OUT_DIR`. For Wayland
  smoke, first build the standalone keyboard fixture with
  `cargo build --locked --release --manifest-path scripts/fixtures/classic-rust/Cargo.toml --example vkeyboard --target-dir FIXTURES`.
  Run `python3 packaging/smoke-installed.py --cli PATH_TO_PACKAGED_START_MENU
  --keyboard FIXTURES/release/examples/vkeyboard --out OUT_DIR/wayland`
  **only** via the existing authenticated hosted CI lab.
  Add `--rollback-gpui PATH_TO_GPUI_START_MENU` for the Nix rollback scenario.
  The latter smoke checks regular/cold/launcher-only starts, IPC, launcher
  frames and clean quits. Neither check substitutes for feature parity or a
  real Hyprland hardware run. Do not spoof the lab environment on a desktop.

Before release, rerun these checks on the final package SHA, compare independent
binary builds, and resolve the missing Apache-2.0 license/notice evidence in the
source; the font OFL is not the application's license. No release workflow is
added by this packaging port.
