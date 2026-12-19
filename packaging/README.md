# Native Classic packaging (x86_64 Linux / Hyprland)

Both packages install the same public command, `start-menu`. The app picker
uses `start-menu show` and runs only inside an authenticated Hyprland session.
There is no installer hook, extra systemd unit, second daemon, or compositor
restart. The Nix native package builds with the same pinned Rust compiler
and standard library using the minimal toolchain profile. Dev shells and
GPUI keep the original toolchain. The hosted release check rejects compiler
or IDE tooling in the native installation and records its NAR closure size;
this is installed store size, not app RAM.

Existing Hyprland startup (`start-menu daemon`) and bindings such as
`start-menu toggle` are unchanged. The package does not touch the user's
RSHELL settings/data.

## NixOS and Home Manager

For a trial without updating your configuration, replace `SOURCE_SHA` with
the exact 40-character commit reported by the packaging job:

```sh
nix build --out-link ./result-rshell "github:krimax409/RSHELL/SOURCE_SHA#default"
./result-rshell/bin/start-menu --help
```

For a declarative install, pin the same commit in the existing NixOS/Home
Manager flake input and retain its lock file. Select
`inputs.rshell.packages.x86_64-linux.default` in the same package list that
already launches RSHELL, not a second one. Roll back by restoring your previous
RSHELL input pin/package choice. Keeping the rest of the system unchanged,
`#gpui` remains an explicit legacy choice. Stop the old daemon through its
own `start-menu quit` before manually running a different backend in the
same session; no package runs two competing daemons for you.

## Arch Linux

On a current x86_64 Arch installation, use the built package and check its
`ARCH-SHA256SUMS`. Pacman's normal local install/rollback is
`pacman -U ./rshell-VERSION-1-x86_64.pkg.tar.zst` with the installed or
previous verified archive (as an administrator). If building from source,
keep the generated `PKGBUILD`, `SHA256SUMS` and checksum-pinned source
archive together and run `makepkg` as a regular user with `base-devel`,
`rust` and `pkgconf` installed. Cargo resolves only the native Cargo.lock:
prepare fetches it locked, build/check run frozen, and no GPUI/WGPU is built
or shipped. Restore the previous package only after stopping its replacement
with `start-menu quit`; `#gpui` is a Nix opt-in, not an Arch subpackage.
The two distributions are separate install methods, not simultaneously
competing providers of `start-menu`.

## Release candidate checklist (no publishing)

1. Select the reviewed full Git SHA that contains this packaging support.
   Dispatch **Native Classic release packaging** with version `x.y.z` and
   that SHA. Before the workflow is on the default branch, push the reviewed
   packaging candidate to a dedicated `packaging/native-classic-ci-*` branch
   to start the same read-only artifact checks. Push runs use only the commit
   that triggered the run and its standalone native Cargo version; this
   does not tag or publish a release. The evidence records workflow SHA,
   checked-out source SHA and separate Git tree IDs for all crates and the
   native crate. It also records the exact source checksum, installed ELF,
   lock files/Nix closure, Arch base image digest and Arch package inventory.
   The workflow pins the Arch base image digest by default (or accepts an explicit override); Arch mirrors are rolling,
   so this does not promise bit-identical binaries across repository updates.
2. Expect two green gates. Nix must verify default closure, private-launch
   rejection and real Wayland CLI, then verify native → GPUI → native in one
   private Wayland session: each binary owns the same IPC path, accepts
   `show`, renders the launcher and exits cleanly on `quit`. Arch must run
   makepkg without root, install in its throwaway official Arch container
   and verify the installed CLI against the same hosted private Wayland lab.
   The packaging smoke covers daemon/cold show/launcher-only, reload,
   visible/hidden/toggle, not Hyprland hardware, gestures, keyboard or
   the complete Classic parity matrix.
3. **Public release blocker: maintainer license confirmation.** The workspace
   `Cargo.toml` declares Apache-2.0, but the repository root has no
   `LICENSE` or `NOTICE` and the separate native Cargo workspace has no
   `package.license` declaration. Both packages (including the Nix legacy
   choice) include the upstream [Geist OFL-1.1 notice at v1.9.0](https://github.com/vercel/geist-font/blob/v1.9.0/OFL.txt),
   matching the 2024 copyright year and OFL version recorded in the
   embedded TrueType metadata. The checked-in TTFs report version 1.900
   but do not match the binary hashes in the [upstream release ZIP](https://github.com/vercel/geist-font/releases/tag/v1.9.0);
   no font is replaced or claimed to match the upstream release bytes.
   Do not treat this packaging or its CI as approval to distribute;
   confirm the native crate's terms and required notices before publishing.
   For an approved release, upload the exact
   checksum-listed source archive alongside its matching PKGBUILD and .SRCINFO
   to release tag `vVERSION` on that commit. Without the release asset,
   the recipe works with the supplied local archive but cannot download it.
   The workflow intentionally does not create a tag, GitHub Release, AUR entry,
   or publish/upload any installer outside Actions artifacts.

A maintainer can reproduce the source kit without GitHub or network from a
checkout containing the release commit:

```sh
packaging/arch/make-release-source VERSION SOURCE_SHA /path/to/empty/output
(cd /path/to/empty/output && sha256sum --check SHA256SUMS)
```
