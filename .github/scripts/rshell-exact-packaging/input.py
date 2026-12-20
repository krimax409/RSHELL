#!/usr/bin/env python3
"""Exercise the selected product's existing input gate against an installed CLI."""
import sys
from pathlib import Path
from types import SimpleNamespace

if len(sys.argv) != 5:
    raise SystemExit("usage: input.py PRODUCT PACKAGED_START_MENU FIXTURE_EXAMPLES OUT")
repo, cli, helpers, out = (Path(s).absolute() for s in sys.argv[1:])
sys.path.insert(0, str(repo / "scripts"))
from bench_classic_parity import bench, packaged_entry_smoke

bench.hosted_only()
if cli.name != "start-menu" or not cli.is_file():
    raise SystemExit("Use the real packaged start-menu entrypoint")
out.mkdir(parents=True)
args = SimpleNamespace(out=out, pointer=helpers / "vpointer",
                       keyboard=helpers / "vkeyboard", tray=helpers / "gridlines_tray",
                       scale=1.0)
packaged_entry_smoke(args, {"launch": [cli]})
