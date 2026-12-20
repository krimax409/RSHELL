"""Private, disposable Sway sandbox shared by the UI lab and CI smoke tests."""

import errno
import json
import os
from pathlib import Path
import re
import shutil
import signal
import socket
import stat
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager, ExitStack

ROOT = Path(__file__).resolve().parents[1]
SIGNATURE = "agent-fake-ui"
DISPLAY = re.compile(r"wayland-\d+")
LOGS = ("dbus", "sway", "hypr", "pointer", "keyboard", "tray", "daemon")


def wait_for(description, check, timeout=8):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if result := check():
            return result
        time.sleep(0.06)
    raise RuntimeError(f"timed out waiting for {description}")


def is_socket(path):
    try:
        info = path.lstat()
        return stat.S_ISSOCK(info.st_mode) and info.st_uid == os.getuid()
    except FileNotFoundError:
        return False


def private_dir(path):
    try:
        info = path.lstat()
        return (stat.S_ISDIR(info.st_mode) and info.st_uid == os.getuid()
                and not (info.st_mode & 0o077))
    except FileNotFoundError:
        return False


def lab_env(directory, runtime):
    env = os.environ.copy()
    # Do not let a caller's graphical session, D-Bus activation, or debug
    # flags leak into the lab. Keep the toolchain/PATH and explicit driver paths.
    for key in ("DISPLAY", "WAYLAND_SOCKET", "SWAYSOCK", "I3SOCK", "XAUTHORITY",
                "XDG_CURRENT_DESKTOP", "XDG_SESSION_ID", "XDG_SEAT", "NOTIFY_SOCKET",
                "DBUS_STARTER_ADDRESS", "DBUS_STARTER_BUS_TYPE", "AT_SPI_BUS_ADDRESS",
                "WLR_RENDERER_ALLOW_SOFTWARE", "EGL_PLATFORM"):
        env.pop(key, None)
    for key in list(env):
        if key.startswith(("START_MENU_", "WLR_", "RSHELL_LAB_")):
            env.pop(key)
    env.update(HOME=str(directory), XDG_RUNTIME_DIR=str(runtime),
               XDG_CONFIG_HOME=str(directory / "config"), XDG_STATE_HOME=str(directory / "state"),
               XDG_CACHE_HOME=str(directory / "cache"), XDG_DATA_HOME=str(directory / "data"),
               XDG_DATA_DIRS=str(directory / "data"), XDG_CONFIG_DIRS=str(directory / "config"),
               XDG_SESSION_TYPE="wayland", WAYLAND_DISPLAY="rshell-lab-unbound",
               HYPRLAND_INSTANCE_SIGNATURE=SIGNATURE,
               WLR_BACKENDS="headless", WLR_RENDERER="pixman", WLR_HEADLESS_OUTPUTS="1",
               WLR_LIBINPUT_NO_DEVICES="1", LIBGL_ALWAYS_SOFTWARE="1", LC_ALL="C.UTF-8",
               START_MENU_DEBUG="1", GRIDLINES_PRIVATE_BUS="1")
    env["DBUS_SESSION_BUS_ADDRESS"] = f"unix:path={runtime / 'bus'}"
    env["DBUS_SYSTEM_BUS_ADDRESS"] = f"unix:path={runtime / 'no-system-bus'}"

    mesa = os.environ.get("RSHELL_LAB_MESA_DIR")
    if mesa:
        base = Path(mesa)
        icd = next(iter(sorted((base / "share/vulkan/icd.d").glob("lvp_icd*.json"))), None)
        if icd is None:
            raise RuntimeError(f"no Lavapipe ICD in {base}")
        env["VK_DRIVER_FILES"] = str(icd)
        env["LIBGL_DRIVERS_PATH"] = str(base / "lib/dri")
        env["__EGL_VENDOR_LIBRARY_FILENAMES"] = str(base / "share/glvnd/egl_vendor.d/50_mesa.json")
    font_config = os.environ.get("RSHELL_LAB_FONTCONFIG_FILE")
    if font_config:
        env["FONTCONFIG_FILE"] = font_config

    stubs = directory / "bin"
    stubs.mkdir()
    for utility in ("systemctl", "loginctl", "systemd-run", "hyprctl", "hyprshutdown",
                    "reboot", "poweroff", "shutdown", "suspend"):
        path = stubs / utility
        path.write_text("#!/bin/sh\nprintf '%s\\n' 'system action blocked by the RSHELL lab' >&2\nexit 125\n")
        path.chmod(0o700)
    noctalia = stubs / "noctalia"
    noctalia.write_text("#!/bin/sh\n[ \"$*\" = 'msg notification-dnd-status' ] || exit 125\nprintf 'false\\n'\n")
    noctalia.chmod(0o700)
    env["PATH"] = f"{stubs}:{ROOT / 'scripts'}:{env['PATH']}"
    return env


def make_fixtures(directory, width, height, fixture, bar, menu, *, extra_apps=None, events=None, output_scale=1,
                  second_output=False):
    apps = directory / "data/applications"
    apps.mkdir(parents=True)
    colors = {"telegram": "#08f582", "notes": "#a8a0ed", "terminal": "#68b9e8"}
    for i, (name, color) in enumerate(colors.items()):
        icon = directory / f"{name}.svg"
        icon.write_text('<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">'
                        f'<rect x="{i}" width="{32 - 2*i}" height="32" fill="{color}"/></svg>')
        (apps / f"sample-{name}.desktop").write_text(
            f"[Desktop Entry]\nType=Application\nName={name.title()}\nExec=/bin/true\nIcon={icon}\n")
    if extra_apps is None:
        extra_apps = 48 if fixture == "bar-worst" else 0
    if extra_apps:
        for i in range(extra_apps):
            (apps / f"sample-extra-{i}.desktop").write_text(
                f"[Desktop Entry]\nType=Application\nName=Sample application {i:02}\nExec=/bin/true\n")
    state = directory / "state/rshell"
    state.mkdir(parents=True)
    # Keep Telegram unpinned: a screenshot of the search dossier is distinct
    # from the ordinary catalogue. Pin a pair to exercise predictable tiles.
    (state / "start-menu.json").write_text(json.dumps({
        "version": 3, "pinned": ["sample-notes", "sample-terminal"], "recent": [],
    }))
    config = directory / "config/rshell"
    config.mkdir(parents=True)
    (config / "bar.json").write_text(json.dumps({"live_preview": "never", **bar}))
    (config / "start-menu.json").write_text(json.dumps({"user_name": "RSHELL LAB", **menu}))
    contents = json.loads((ROOT / "scripts/fixtures" / f"{fixture}.json").read_text())
    contents["monitors"][0].update(width=round(width * output_scale),
                                    height=round(height * output_scale), scale=output_scale)
    if second_output:
        other = dict(contents["monitors"][0], id=1, name="HEADLESS-2",
                     x=width, focused=False, activeWorkspace={"id": 100, "name": "100"})
        contents["monitors"].append(other)
        contents["workspaces"].append(
            {"id": 100, "name": "100", "monitor": "HEADLESS-2", "windows": 0})
    if events is not None:
        contents["events"] = events
    mock = directory / "hypr.json"
    mock.write_text(json.dumps(contents))
    return mock


def stop_group(process):
    # Every service is created in its own session. Signal only that process
    # group and any children a service started.
    if process.poll() is not None:
        return
    try:
        os.killpg(process.pid, signal.SIGTERM)
    except ProcessLookupError:
        return
    try:
        process.wait(timeout=3)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        process.wait(timeout=3)


class Lab:
    def __init__(self, directory, env, stack, binary, size):
        self.directory, self.env, self.stack = directory, env, stack
        self.binary, self.size = binary, size
        self.services = {}
        self.shutdown_argv = (str(binary), "quit")

    def spawn(self, name, *command, pass_fds=()):
        if name in self.services:
            raise RuntimeError(f"duplicate lab service: {name}")
        log = self.stack.enter_context((self.directory / f"{name}.log").open("w"))
        proc = subprocess.Popen(command, env=self.env, stdout=log, stderr=subprocess.STDOUT,
                                start_new_session=True, pass_fds=pass_fds)
        self.stack.callback(stop_group, proc)
        self.services[name] = proc
        return proc

    def wait(self, name, check, timeout=8):
        def live_check():
            for service, proc in self.services.items():
                if proc.poll() is not None:
                    raise RuntimeError(f"{service} exited with code {proc.returncode} before {name}")
            return check()
        return wait_for(name, live_check, timeout)

    def run(self, *command, timeout=8, **kwargs):
        return subprocess.run(command, env=self.env, check=True, timeout=timeout, **kwargs)

    def capture(self, output, region=None):
        self.run("grim", *([] if region is None else ["-g", region]), output)

    def shutdown(self):
        proc = self.services.get("daemon")
        if proc is None or proc.poll() is not None or not is_socket(self.ipc):
            status = None if proc is None else proc.returncode
            raise RuntimeError(f"RSHELL daemon stopped before quit (exit {status})")
        self.run(*self.shutdown_argv)
        if proc.wait(timeout=6) != 0 or self.ipc.exists():
            raise RuntimeError("quit did not shut down the daemon and unlink its socket")


@contextmanager
def open_lab(binary, *, size=(1152, 800), fixture="bar-normal", bar=None, menu=None,
             pointer, keyboard, tray=None, tray_count=4, artifacts=None,
             defer_daemon=False, extra_apps=None, events=None, output_scale=1,
             second_output=False, prepare_fixture=None, private_sway_prefix=()):
    if os.getuid() == 0:
        raise RuntimeError("run as a regular user; sway will not run as root")
    if private_sway_prefix:
        if (os.environ.get("GITHUB_ACTIONS") != "true" or
                os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted" or
                len(private_sway_prefix) not in (3, 4) or private_sway_prefix[0] != "env" or
                not private_sway_prefix[1].startswith("LD_PRELOAD=") or
                private_sway_prefix[2] != "RSHELL_QA_ROUTE_TRACE=1" or
                (len(private_sway_prefix) == 4 and private_sway_prefix[3] != "RSHELL_QA_FRAME_TRACE=1")):
            raise RuntimeError("scoped route observer is restricted to the private hosted lab")
        observer = Path(private_sway_prefix[1].split("=", 1)[1])
        if not observer.is_absolute() or not observer.is_file():
            raise RuntimeError("scoped route observer must be the built fixture")
    for tool in (binary, "sway", "grim", "dbus-daemon", pointer, keyboard, tray):
        if tool is not None and not shutil.which(str(tool)):
            raise RuntimeError(f"not executable or not in PATH: {tool}")
    with tempfile.TemporaryDirectory(prefix="rs-ui-", dir="/tmp") as work:
        directory = Path(work)
        runtime = directory / "r"
        runtime.mkdir(mode=0o700)
        try:
            # Distinguish an executor restriction from a compositor/RSHELL bug.
            try:
                with socket.socket(socket.AF_UNIX) as probe:
                    probe.bind(str(runtime / "probe"))
                (runtime / "probe").unlink()
            except OSError as err:
                raise RuntimeError(f"cannot create a private Unix socket: {err}; use a regular "
                                   "Linux host or the GitHub Actions runner") from err
            env = lab_env(directory, runtime)
            width, height = size
            mock = make_fixtures(directory, width, height, fixture, bar or {}, menu or {},
                                 extra_apps=extra_apps, events=events, output_scale=output_scale,
                                 second_output=second_output)
            bus = directory / "dbus.conf"
            bus.write_text(f"""<busconfig>
  <type>session</type>
  <listen>{env["DBUS_SESSION_BUS_ADDRESS"]}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow own="*"/><allow send_destination="*"/><allow receive_sender="*"/>
  </policy>
</busconfig>""")
            sway = directory / "sway.conf"
            mode = f"{round(width * output_scale)}x{round(height * output_scale)}"
            config = f"xwayland disable\noutput HEADLESS-1 mode {mode}\n"
            if output_scale != 1 or second_output:
                config += f"output HEADLESS-1 scale {output_scale} pos 0 0\n"
            if second_output:
                env["WLR_HEADLESS_OUTPUTS"] = "2"
                config += f"output HEADLESS-2 mode {mode} scale {output_scale} pos {width} 0\n"
            sway.write_text(config)
            with ExitStack() as stack:
                lab = Lab(directory, env, stack, binary, size)
                lab.spawn("dbus", "dbus-daemon", "--nofork", f"--config-file={bus}")
                lab.wait("private D-Bus", lambda: is_socket(runtime / "bus"))
                lab.spawn("sway", *private_sway_prefix, "sway", "--config", sway)
                display = lab.wait("private Wayland", lambda: next(
                    (path.name for path in runtime.glob("wayland-*") if DISPLAY.fullmatch(path.name)
                     and is_socket(path)), None))
                env["WAYLAND_DISPLAY"] = display
                sway_ipc = lab.wait("private Sway IPC", lambda: next(
                    (str(path) for path in runtime.glob("sway-ipc.*.sock") if is_socket(path)), None))
                env["SWAYSOCK"] = sway_ipc

                def configured_outputs():
                    # The IPC socket can exist before Sway has committed its
                    # headless output configuration. Don't launch the app
                    # with an empty registry or measure this bootstrap.
                    try:
                        result = lab.run("swaymsg", "-t", "get_outputs", "-r",
                                         capture_output=True, text=True)
                        outputs = [o for o in json.loads(result.stdout) if o["active"]]
                    except (OSError, ValueError, subprocess.SubprocessError):
                        return None
                    if len(outputs) != 1 + second_output:
                        return None
                    return outputs if all(
                        o["rect"]["width"] == width and o["rect"]["height"] == height
                        and abs(o["scale"] - output_scale) < 0.01 for o in outputs
                    ) else None

                active_outputs = lab.wait("configured private Sway outputs", configured_outputs)
                (directory / "configured-outputs.log").write_text(json.dumps(active_outputs) + "\n")
                if prepare_fixture is not None:
                    prepare_fixture(lab, mock)
                lab.spawn("hypr", "python3", "-B", ROOT / "scripts/fake-hyprland.py", mock)
                fake = runtime / "hypr" / SIGNATURE / ".socket.sock"
                lab.wait("mock Hyprland", lambda: is_socket(fake))

                if pointer is not None:
                    fifo = directory / "pointer.pipe"
                    os.mkfifo(fifo, 0o600)
                    lab.spawn("pointer", pointer, fifo, str(width * (2 if second_output else 1)), str(height))
                    lab.wait("virtual pointer", lambda: "vpointer: ready" in
                             (directory / "pointer.log").read_text())
                keyboard_socket = directory / "keyboard.sock"
                lab.spawn("keyboard", keyboard, keyboard_socket)
                lab.wait("persistent virtual keyboard", lambda: is_socket(keyboard_socket))
                if tray is not None:
                    # Do not wrap the daemon: it must be stopped/tested independently.
                    lab.spawn("tray", tray, str(tray_count), "--serve")
                    # All registry updates happen on the private bus. The StatusNotifier
                    # proxy in RSHELL also discovers the watcher arriving after startup.
                lab.ipc = runtime / f"rshell-start-menu-{display}.sock"
                if not defer_daemon:
                    lab.spawn("daemon", binary, "daemon")
                    lab.wait("RSHELL IPC", lambda: is_socket(lab.ipc) and subprocess.run(
                        [binary, "reload"], env=env, timeout=4, capture_output=True).returncode == 0)
                env["RSHELL_LAB_DIR"] = str(directory)
                (directory / "session.json").write_text(json.dumps({
                    "binary": str(binary), "size": size, "display": display, "sway_socket": sway_ipc,
                }))
                yield lab
                if "daemon" in lab.services:
                    lab.shutdown()
        except (OSError, RuntimeError, subprocess.SubprocessError, AssertionError):
            for name in LOGS:
                log = directory / f"{name}.log"
                if log.is_file():
                    print(f"--- {log.name} ---\n{log.read_text(errors='replace')[-6000:]}",
                          file=sys.stderr)
            raise
        finally:
            if artifacts is not None:
                artifacts.mkdir(parents=True, exist_ok=True)
                for path in [*directory.glob("*.log"), *directory.glob("*.png")]:
                    if path.is_file() and not path.is_symlink():
                        shutil.copy2(path, artifacts / path.name)


def checked_session():
    """Reject controls outside a lab, before running a CLI or input utility."""
    root = Path(os.environ.get("RSHELL_LAB_DIR", ""))
    runtime = root / "r"
    if (root.parent != Path("/tmp") or not root.name.startswith("rs-ui-") or
            not private_dir(root) or not private_dir(runtime) or
            os.environ.get("XDG_RUNTIME_DIR") != str(runtime) or
            os.environ.get("HYPRLAND_INSTANCE_SIGNATURE") != SIGNATURE or
            os.environ.get("DBUS_SESSION_BUS_ADDRESS") != f"unix:path={runtime / 'bus'}" or
            os.environ.get("DBUS_SYSTEM_BUS_ADDRESS") != f"unix:path={runtime / 'no-system-bus'}" or
            "WAYLAND_SOCKET" in os.environ or "DISPLAY" in os.environ):
        raise RuntimeError("UI controls require a private session: start with ui-lab run")
    session = json.loads((root / "session.json").read_text())
    display = session["display"]
    if (not DISPLAY.fullmatch(display) or os.environ.get("WAYLAND_DISPLAY") != display or
            not is_socket(runtime / display)):
        raise RuntimeError("the private Wayland socket is missing or does not match the session")
    sway_ipc = Path(session["sway_socket"])
    if (sway_ipc.parent != runtime or not re.fullmatch(r"sway-ipc\.\d+\.\d+\.sock", sway_ipc.name) or
            os.environ.get("SWAYSOCK") != str(sway_ipc) or not is_socket(sway_ipc)):
        raise RuntimeError("the private Sway socket is missing or does not match the session")
    return root, session


def pointer_command(fifo, words):
    def write():
        try:
            fd = os.open(fifo, os.O_WRONLY | os.O_NONBLOCK | os.O_NOFOLLOW)
        except OSError as err:
            if err.errno == errno.ENXIO:
                return False
            raise
        try:
            if not stat.S_ISFIFO(os.fstat(fd).st_mode):
                raise RuntimeError("not a virtual-pointer FIFO")
            os.write(fd, (" ".join(words) + "\n").encode())
            return True
        finally:
            os.close(fd)
    wait_for("the private virtual pointer", write, timeout=2)
