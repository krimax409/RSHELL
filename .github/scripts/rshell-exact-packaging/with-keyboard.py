#!/usr/bin/env python3
"""Supply the real keyboard fixture to the exact archived package smoke."""
from importlib.util import module_from_spec, spec_from_file_location
import os
from pathlib import Path
import sys


def inject_keyboard(original, fixture):
    def open_lab(*args, keyboard, **kwargs):
        if keyboard is not None:
            raise RuntimeError("archive smoke unexpectedly supplies its own keyboard")
        return original(*args, keyboard=fixture, **kwargs)
    return open_lab


def main():
    if len(sys.argv) < 3:
        raise SystemExit("usage: with-keyboard.py PRODUCT REAL_VKEYBOARD [packaged smoke options]")
    repo, keyboard = map(Path, sys.argv[1:3])
    keyboard = keyboard.resolve(strict=True)
    if keyboard.name != "vkeyboard" or not keyboard.is_file() or not os.access(keyboard,os.X_OK):
        raise SystemExit("pass the executable vkeyboard fixture built from the reviewed source")
    path = repo.resolve(strict=True) / "packaging/smoke-installed.py"
    spec = spec_from_file_location("exact_arch_smoke",path)
    smoke = module_from_spec(spec)
    spec.loader.exec_module(smoke)
    smoke.open_lab = inject_keyboard(smoke.open_lab,keyboard)
    sys.argv = [str(path), *sys.argv[3:]]
    smoke.main()


if __name__ == "__main__":
    main()
