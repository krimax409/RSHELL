# Showcase media

The launcher and bar were rendered from the RSHELL views at
[`fbde79f`](https://github.com/krimax409/RSHELL/commit/fbde79f6e4d31528a561b2194a484ea3ca4ae163)
using GPUI Fast's headless renderer on Vulkan. The screenshots use a sample
`.desktop` catalogue and sample bar data, not a personal desktop session.

- **Search:** the launcher receives the real key events for `е`, `у`, `д`. The
  capture checks that Telegram is the first result before saving the last frame.
- **Bar:** the real bar renders three different workspace snapshots from the
  fixture. This shows how the bar follows workspace state, not a screen capture
  from a live Hyprland session. Use the [Sway UI lab](../ui-lab.md) to test
  the daemon with real Wayland surfaces and input.
- **Art:** the graphite backdrop is an illustration used only in the showcase.
  The wordmark uses [Geist Mono](../../crates/start-menu/assets/fonts/OFL.txt);
  the demo catalogue uses [KDE Breeze Icons](https://invent.kde.org/frameworks/breeze-icons).

The README loads still images by default. Both animations are optional links.

To render fresh frames and rebuild the GIF, follow the [capture recipe](../launcher-capture.md).
