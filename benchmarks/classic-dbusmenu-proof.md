# Optional Classic private tray popup proof

The first Classic comparison does not enable this. In an independent 1× run,
add --sni-menu to the existing bench_classic_parity.py invocation, retaining
--sni-action if both independent checks are wanted. Use the same gridlines_tray
fixture release in both arms. Never run this fixture against the user's bus.

The new option passes the actual private dbus-daemon PID to the fixture via
GRIDLINES_DBUS_MENU_PID. The Rust fixture rejects nonhosted mode, wrong runtime
owner/modes/path, wrong standard lab bus path, and mismatched kernel peer
credentials even if the caller set that value. It uses the same verified fd in
the zbus builder. When not requested, ordinary items expose no useful menu path.

Only /Item0 advertises /Menu0. Real com.canonical.dbusmenu implements the normal
root GetLayout/AboutToShow/Event contract; its bounded layout has enabled leaf
#1, disabled #2, checked #3, submenu #4 with nested #5, and invisible #6.
No action launches processes, the only effect is per-event counters. The test
records actual GetLayout and action, not an injected app command: update the
private item colour via NewIcon, locate its rendered pixels, right-click once,
capture the visible menu against same-frame geometry, click the first valid
leaf once, and require exactly one Event(1,"clicked"). Capture dismissal and
keep a frame plus stage error on failure. Menu grabbing/disabled/toggle/submenu
interaction and focus restoration are not claimed verified by a single leaf.

No live Wayland/DBusMenu run was attempted in the cloud. A hosted smoke should
check the SNI overlay coordinates/header signature at both scales separately;
if a renderer does not open its menu, preserve the failure rather than
substituting Activate or synthetic software clicks.
