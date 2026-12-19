# RSHELL tray transport slice

`rshell_tray_core::tray::spawn` uses the ordinary tray protocol in the
calling process, on its existing worker thread. The same crate is used
by the GPUI app. No Wayland client, GPUI, font engine, or GPU backend is
linked into this crate. SNI snapshots and DBusMenu trees/correlation are
unchanged; the XDG icon resolver is shared. `TrayPixels::bgra` exposes
straight-alpha BGRA at the source dimensions (borrowed for Raw, decoded
only on demand for QOI). Resize and GPU upload still belong to GPUI.
There is no native tray drawing, context menu integration, or additional
resident process in this slice.

## Private D-Bus proof

From the repository root on Linux with `dbus-daemon`/`dbus-send` available:

```sh
cargo test --locked -p rshell-tray-core
cargo build --locked --release -p rshell-tray-core --examples
python3 crates/rshell-tray-core/sni-proof.py \
  --examples target/release/examples --report sni-proof.json
cargo tree --locked -p rshell-tray-core
```

The Python harness starts a temporary bus with a private filesystem socket
and starts the existing eight-item gridlines fixture (also still available
through `cargo run -p start-menu --example gridlines_tray`). The proof
uses the shared transport to read ordered real snapshots and exact BGRA,
sends an Activate and checks terminal reply `request_id=1704, root=None`
and an independent fixture callback count of exactly one, then changes
only Item0 via its real NewIcon D-Bus signal. After dropping the original
snapshot it measures the sole transport-consumer process with all threads
from Linux `smaps_rollup` and `stat`; the harness, session bus and mock
SNI provider are separate lab processes and explicitly excluded. This is
not combined native-bar PSS or a measure of GPUI/Wayland/VRAM.

The dedicated CI job alternates control/transport/transport/control on
one runner. Control uses the identical `sni_probe` ELF and private watcher
fixture but never starts its transport; transport verifies actions and
measures four seconds of warmed idle after NewIcon. Report the absolute
PSS/RSS of the transport variant separately from any paired delta.
