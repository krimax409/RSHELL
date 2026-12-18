"""Portable regressions for lab isolation; no compositor or Wayland socket required."""

from pathlib import Path
import os
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import json
from contextlib import ExitStack
from types import SimpleNamespace

sys.dont_write_bytecode = True
from ui_lab import Lab, ROOT, SIGNATURE, checked_session, lab_env, make_fixtures
from ui_smoke import INK, menu_region, rgb_count


class UiLabTests(unittest.TestCase):
    def setUp(self):
        scope = tempfile.TemporaryDirectory(prefix="rs-ui-", dir="/tmp")
        self.addCleanup(scope.cleanup)
        self.root = Path(scope.name)
        self.runtime = self.root / "r"
        self.runtime.mkdir(mode=0o700)

    def test_strips_host_sessions_and_stubs_system_commands(self):
        host = {
            "DISPLAY": ":1", "WAYLAND_DISPLAY": "wayland-7", "WAYLAND_SOCKET": "11",
            "XDG_RUNTIME_DIR": "/run/user/10321", "DBUS_SESSION_BUS_ADDRESS": "unix:path=/real",
            "HOME": "/home/real", "NOTIFY_SOCKET": "/real-notifier", "START_MENU_PREVIEW": "power",
            "SWAYSOCK": "/real", "WLR_DRM_DEVICES": "/dev/dri/card0",
        }
        with patch.dict(os.environ, host):
            env = lab_env(self.root, self.runtime)
        self.assertEqual(env["XDG_RUNTIME_DIR"], str(self.runtime))
        self.assertEqual(env["HOME"], str(self.root))
        self.assertEqual(env["WAYLAND_DISPLAY"], "rshell-lab-unbound")
        self.assertEqual(env["HYPRLAND_INSTANCE_SIGNATURE"], SIGNATURE)
        self.assertEqual(env["DBUS_SESSION_BUS_ADDRESS"], f"unix:path={self.runtime / 'bus'}")
        self.assertEqual(env["DBUS_SYSTEM_BUS_ADDRESS"], f"unix:path={self.runtime / 'no-system-bus'}")
        for key in ("DISPLAY", "WAYLAND_SOCKET", "SWAYSOCK", "NOTIFY_SOCKET",
                    "START_MENU_PREVIEW", "WLR_DRM_DEVICES"):
            self.assertNotIn(key, env)
        for command in ("systemctl", "loginctl", "systemd-run", "poweroff"):
            stub = self.root / "bin" / command
            self.assertTrue(os.access(stub, os.X_OK))
            self.assertIn("exit 125", stub.read_text())

    def test_guard_rejects_host_runtime_or_forwarded_wayland_fd(self):
        env = lab_env(self.root, self.runtime)
        sway = str(self.runtime / "sway-ipc.1000.123.sock")
        env.update(RSHELL_LAB_DIR=str(self.root), WAYLAND_DISPLAY="wayland-42", SWAYSOCK=sway)
        (self.root / "session.json").write_text(json.dumps({
            "display": "wayland-42", "sway_socket": sway,
        }))
        with patch("ui_lab.is_socket", return_value=True):
            with patch.dict(os.environ, env, clear=True):
                self.assertEqual(checked_session()[0], self.root)
            for diff in ({"XDG_RUNTIME_DIR": "/run/user/1000"}, {"WAYLAND_SOCKET": "7"},
                         {"WAYLAND_DISPLAY": "wayland-0"}, {"DBUS_SESSION_BUS_ADDRESS": "unix:path=/elsewhere"},
                         {"SWAYSOCK": "/some/other/sway.sock"}):
                with self.subTest(diff=diff), patch.dict(os.environ, {**env, **diff}, clear=True):
                    with self.assertRaises(RuntimeError):
                        checked_session()

    def test_quit_never_reports_an_unexpected_daemon_exit_as_success(self):
        lab = Lab(self.root, {}, ExitStack(), "/not/run", (720, 540))
        lab.services["daemon"] = SimpleNamespace(poll=lambda: 139, returncode=139)
        with self.assertRaisesRegex(RuntimeError, r"stopped before quit \(exit 139\)"):
            lab.shutdown()

    def test_controls_refuse_to_run_outside_lab(self):
        env = {k: v for k, v in os.environ.items() if not k.startswith("RSHELL_LAB_")}
        result = subprocess.run([ROOT / "scripts/ui-lab", "menu", "show"],
                                env=env, capture_output=True, timeout=3)
        self.assertEqual(result.returncode, 1)
        self.assertIn(b"require a private session", result.stderr)

    def test_compact_menu_probe_includes_the_plate_not_the_bar(self):
        # At 720×540 the panel fits to ~0.67 scale. Its START plate sits
        # near (166, 14), above the old crop, while the bar starts at y=500.
        rows = [[(0, 0, 0)] * 720 for _ in range(540)]
        for y in range(14, 29):
            rows[y][166:195] = [INK] * 29
        for y in range(500, 540):
            rows[y][310:350] = [INK] * 40
        origin, size = menu_region(720, 540).split()
        x, y = map(int, origin.split(","))
        width, height = map(int, size.split("x"))
        self.assertEqual(rgb_count([row[x:x + width] for row in rows[y:y + height]], INK),
                         29 * 15)

    def test_compact_fixture_uses_private_files_and_logical_size(self):
        mock = make_fixtures(self.root, 720, 540, "bar-worst", {"autohide": True}, {"scale": 1.25})
        monitor = json.loads(mock.read_text())["monitors"][0]
        self.assertEqual((monitor["width"], monitor["height"]), (720, 540))
        bar = json.loads((self.root / "config/rshell/bar.json").read_text())
        self.assertEqual(bar, {"autohide": True, "live_preview": "never"})
        self.assertEqual(len(list((self.root / "data/applications").glob("*.desktop"))), 51)


if __name__ == "__main__":
    unittest.main()
