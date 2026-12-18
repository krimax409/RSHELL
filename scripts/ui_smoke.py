#!/usr/bin/env python3
"""Exercise the RSHELL binary in private Wayland and D-Bus sessions."""

from subprocess import SubprocessError

from gridlines import read_png

GREEN = (8, 245, 130)
INK = (236, 235, 230)
LABEL = (156, 155, 150)


def rgb_count(rows, color, tolerance=12):
    r, g, b = color
    return sum(abs(px[0] - r) <= tolerance and abs(px[1] - g) <= tolerance and
               abs(px[2] - b) <= tolerance for row in rows for px in row)


def menu_region(width, height):
    # The panel can start just below y=0 after it fits a small output.
    # Include the START plate in the upper-left of the centered panel, but
    # never include the bar: it may be held open while the menu is showing.
    x = width // 8
    return f"{x},0 {width - 2 * x}x{height - 68}"


def smoke(lab, *, autohide=False, tray_count=0, check_compact_workspace=False):
    width, height = lab.size

    def picture(label, region):
        output = lab.directory / f"{label}.png"
        lab.capture(output, region)
        return read_png(output)

    def verify(label, predicate, region):
        try:
            lab.wait(label, lambda: predicate(picture(label, region)))
        except RuntimeError:
            # Preserve the frame outside the assertion crop on a visual timeout.
            try:
                lab.capture(lab.directory / f"{label}-full.png")
            except (OSError, SubprocessError):
                pass
            raise

    # Use the Start plate as the general bar visibility signal.
    bar = f"{width // 4},{height - 35} {width // 2}x31"
    ink = lambda rows: rgb_count(rows, INK) > 30
    if autohide:
        verify("bar-hidden", lambda rows: not ink(rows), bar)
        lab.run("ui-lab", "ptr", "abs", str(width // 2), str(height - 1))
    verify("bar", ink, bar)
    lab.capture(lab.directory / "bar-full.png")
    if check_compact_workspace:
        # In this specific fixture Start is to the right of x=312. Require a
        # substantial off-white area left of it, not just muted workspace digits.
        verify("active-workspace", lambda rows: rgb_count(rows, INK) > 160,
               f"0,{height - 35} 312x30")
    if autohide:
        lab.run("ui-lab", "ptr", "abs", "20", "20")
        verify("bar-returned-to-edge", lambda rows: not ink(rows), bar)

    if tray_count:
        lab.wait("synthetic tray items", lambda: f"tray: {tray_count} item(s)" in lab.run(
            "ui-lab", "menu", "tray-dump", capture_output=True, text=True).stdout)

    menu = menu_region(width, height)
    dossier = f"{width // 2},42 {width * 3 // 8}x{height - 110}"
    lab.capture(lab.directory / "desktop.png")
    blank = picture("closed", menu)
    blank_ink = rgb_count(blank, INK)

    def visible(rows):
        return rgb_count(rows, INK) > blank_ink + 60

    lab.run(lab.binary, "show")
    verify("shown", visible, menu)
    lab.capture(lab.directory / "home.png")
    if check_compact_workspace:
        verify("readable-search-hint", lambda rows: rgb_count(rows, LABEL, tolerance=20) > 10,
               "230,51 128x19")
    lab.run("ui-lab", "type", "telegram")
    verify("search-crop", lambda rows: rgb_count(rows, GREEN) > 60, dossier)
    lab.capture(lab.directory / "search.png")
    # Two distinct input commands must reach the same menu without stealing
    # focus from one another.
    lab.run("ui-lab", "status")
    lab.run("ui-lab", "key", "Escape")
    verify("search-cleared", lambda rows: rgb_count(rows, GREEN) < 60, dossier)
    verify("home-after-escape", visible, menu)
    lab.run("ui-lab", "type", "telegram")
    verify("search-restored", lambda rows: rgb_count(rows, GREEN) > 60, dossier)
    lab.run("ui-lab", "shot", lab.directory / "controls.png")
    lab.run(lab.binary, "hide")
    verify("hidden", lambda rows: rows == blank, menu)
    lab.run(lab.binary, "toggle")
    verify("toggled", visible, menu)
