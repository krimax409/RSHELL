#!/usr/bin/env python3
"""Private hosted fixture for the existing Noctalia CLI protocol."""
import json
import os
from pathlib import Path
import sys

root = Path(os.environ["RSHELL_LAB_DIR"])
assert root.parent == Path("/tmp") and root.name.startswith("rs-ui-")
assert root.resolve() == root and root.stat().st_uid == os.getuid()
assert root.stat().st_mode & 0o777 == 0o700
assert os.environ["XDG_RUNTIME_DIR"] == str(root / "r")
assert os.environ.get("GITHUB_ACTIONS") == "true"
assert os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted"
assert Path(__file__).resolve() == root / "notification-noctalia"
state_path = root / "notification-noctalia-state.json"
state = json.loads(state_path.read_text()) if state_path.exists() else {"dnd": False}
args = sys.argv[1:]
with (root / "notification-noctalia.log").open("a") as log:
    print(" ".join(args), file=log)
if args == ["msg", "notification-dnd-status"]:
    if state.get("query_error"):
        raise SystemExit(2)
    print("true" if state["dnd"] else "false")
elif args == ["msg", "notification-dnd-toggle"]:
    if state.get("toggle_error"):
        raise SystemExit(2)
    state["dnd"] = not state["dnd"]
    tmp = state_path.with_suffix(".tmp")
    tmp.write_text(json.dumps(state))
    tmp.replace(state_path)
elif args == ["msg", "panel-toggle", "control-center", "notifications"]:
    if state.get("open_error"):
        raise SystemExit(2)
else:
    raise SystemExit(2)
