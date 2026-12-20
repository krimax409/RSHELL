#!/usr/bin/env bash
# Called only by the hosted workflow; Python entry points verify hosted/private context themselves.
set -euo pipefail
out="${OUT:?}"
tools="${HELPERS:?}"
fixture="$tools/release/examples"
base="${BASE_ALIAS:?}"
candidate="${CANDIDATE_ALIAS:?}"
common=(--pointer "$fixture/vpointer" --keyboard "$fixture/vkeyboard")
paired=("${common[@]}" --tray "$fixture/gridlines_tray" --config "$out/arms.json")
profile=(--native-ab --packaged-native-ab --residency-maps --sni-action --sni-menu
         --idle-s 10 --extra-apps 240 --key-at-ms 50)
export VK_DRIVER_FILES="$(find /usr/share/vulkan/icd.d -name 'lvp_icd*.json' -print -quit)"
test -f "$VK_DRIVER_FILES"
# Native is wl_shm; this inherited environment guard does not identify a real GPU.
status=0
case "${1:?}" in
  paired)
    for scale in 1.0 1.25; do
      python3 -B scripts/bench_classic_parity.py "${paired[@]}" "${profile[@]}" \
        --blocks 4 --repeats 5 --scale "$scale" --out "$out/scale-$scale" || status=1
    done
    python3 -B scripts/bench_classic_parity.py "${paired[@]}" "${profile[@]}" \
      --blocks 2 --repeats 2 --scale 1.25 --outputs 2 --target-output 1 \
      --out "$out/secondary-125" || status=1
    python3 -B - "$out" <<'PYVAL' || status=1
import json
from pathlib import Path
from statistics import median
import sys
root = Path(sys.argv[1])
evidence = {}
for lane, trials, repeats in (("scale-1.0", 4, 5), ("scale-1.25", 4, 5),
                              ("secondary-125", 2, 2)):
    d = root/lane
    m = json.loads((d/"native-ab.json").read_text())
    rows = [json.loads(row) for row in (d/"trials.jsonl").read_text().splitlines()]
    visual = json.loads((d/"visual.json").read_text())
    stable = [v for v in visual if v["state"] in {"hidden", "home", "search"}]
    old = m["arms"]["native_control"]["wayland_enter_to_present_ms"]["p95"]
    new = m["arms"]["native_candidate"]["wayland_enter_to_present_ms"]["p95"]
    roles = ("native_control", "native_candidate")
    residency = {
        role: {
            "hidden_median_pss_kib": m["arms"][role]["warm_hidden"]["pss_kib_median_sampled"]["p50"],
            "hidden_median_cpu_cores": m["arms"][role]["warm_hidden"]["cpu_tree_cores"]["p50"],
            "visible_median_pss_kib": median(r["visible_idle"]["pss_kib_median_sampled"]
                                             for r in rows if r["role"] == role),
        }
        for role in roles
    }
    delta = {key: residency[roles[1]][key] - residency[roles[0]][key]
             for key in residency[roles[0]]}
    gate = {
        "no_half_mib_median_hidden_or_visible_pss_regression":
            delta["hidden_median_pss_kib"] <= 512 and delta["visible_median_pss_kib"] <= 512,
        "no_point_zero_five_hidden_cpu_percent_regression":
            delta["hidden_median_cpu_cores"] <= .0005,
        "paired": m["pass"] and m["expected_edges_per_arm"] == trials * repeats
                  and len(rows) == trials * 2,
        "true_edge_p95_at_most_one_frame_slower": old is not None and new is not None
                  and new < 100 and new <= old + 16.7,
        "zero_hidden_commits": bool(rows) and all(r.get("hidden_commits") == 0 for r in rows),
        "quiet_search": bool(rows) and all("quiet_search" in r for r in rows),
        "full_visible_idle_windows": bool(rows) and all(
            r.get("visible_idle", {}).get("observed_seconds", 0) >= 10 for r in rows),
        "unchanged_hidden_home_search_pixels": len(stable) == 6 * trials
                  and all(v.get("passes_budget") is True for v in stable),
    }
    evidence[lane] = {"gate": gate, "old_edge_p95_ms": old, "new_edge_p95_ms": new,
                      "residency": residency, "delta_candidate_minus_control": delta,
                      "pass": all(gate.values())}
(root/"release-gates.json").write_text(json.dumps(evidence, indent=2) + "\n")
if not all(v["pass"] for v in evidence.values()):
    print(json.dumps(evidence, indent=2), file=sys.stderr)
    raise SystemExit(1)
PYVAL
    ;;
  rgb)
    python3 -B scripts/ui_classic_same_minute.py "${common[@]}" --tray "$fixture/gridlines_tray" \
      --baseline "$base" --candidate "$candidate" --start-proof --out "$out/exact-rgb" || status=1
    ;;
  active-preview)
    python3 -B scripts/bench_classic_preview_ab.py "${common[@]}" --preview-target "$fixture/live-preview-target" \
      --baseline "$base" --candidate "$candidate" --out "$out/active-preview" --blocks 4 --profile-threads || status=1
    ;;
  features)
    python3 -B scripts/ui_classic_feature_parity.py "${common[@]}" --tray "$fixture/gridlines_tray" \
      --config "$out/features.json" --ime-peer "$tools/ime-peer" --preview-target "$fixture/live-preview-target" \
      --out "$out/features" --cases ime notifications tray preview preview-static || status=1
    for scale in 1.0 1.25; do
      python3 -B scripts/ui_classic_pinned_drag.py "${common[@]}" --cli "$candidate" \
        --scale "$scale" --out "$out/pinned-$scale" || status=1
    done
    python3 -B - "$out" "$fixture" <<'PY' || status=1
import json
from pathlib import Path
from types import SimpleNamespace
import sys
sys.path.insert(0,"scripts")
import bench_classic_parity as parity
import bench_github
bench_github.hosted_only()
root, helpers = map(Path, sys.argv[1:])
cfg = json.loads((root/"features.json").read_text())["native"]
out = root/"entry"
out.mkdir()
parity.packaged_entry_smoke(SimpleNamespace(out=out, pointer=helpers/"vpointer",
    keyboard=helpers/"vkeyboard", tray=helpers/"gridlines_tray", scale=1.), cfg)
PY
    ;;
  *) exit 2 ;;
esac
exit "$status"
