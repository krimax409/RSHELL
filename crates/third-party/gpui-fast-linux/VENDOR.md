# Vendored gpui-fast-linux

Source: crates.io release `gpui-fast-linux 0.1.22` from the repository's existing lock.
Original crate checksum: `bdf78290e51db6ea03940888af6cca2e1c0075a32637a369d9a43cfd2c486100`. The published Rust source, normalized and original manifest, README, and LICENSE are included; the registry's package-local lock and extractor metadata are not needed by this workspace.

RSHELL adds a Wayland-only preparation seam for the `rshell-start-menu-prepared` Overlay with no initial keyboard interactivity. Other layer/toplevel/popup namespaces and X11 are unchanged. See the parent workspace's `gpui-fast-wgpu` patch for the before-present hook.

## Preparation contract

A prepared window is one-shot. Render the parked overlay without text. In a single UI transaction make the menu content visible, focus its search handle, dirty the content, and request `activate_window()`. A scene without monochrome/subpixel glyph sprites cannot enable input. The first successfully rendered qualifying frame latches the full pointer region and Exclusive keyboard interactivity immediately before WGPU's documented Wayland attach/commit. Device loss or acquisition/render failures before that leave activation pending. WGPU exposes no synchronous result for a late present error and this hook is not scanout/keyboard-focus confirmation. The app must destroy this window on closing or cancellation; it must not return a submitted window to the parked pool. Prepared surfaces do not support native window composition.

The preparation namespace is an internal sentinel. The compositor sees the existing `rshell-start-menu` namespace, preserving the user's layer rules; app ID is unchanged.
