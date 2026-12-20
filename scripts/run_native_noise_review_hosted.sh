#!/usr/bin/env bash
# Standalone diagnostic helper. Call only in a separately authorized hosted job.
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1
base="${BASE_ALIAS:?}"; cand="${CANDIDATE_ALIAS:?}"; f="${HELPERS:?}/release/examples"
pressure="${PRESSURE_TRAY:?}"
out="${OUT:?}"
blocks_preview=${NOISE_PREVIEW_BLOCKS:-20}
blocks_tray=${NOISE_TRAY_BLOCKS:-12}
python3 -B -c 'import sys; sys.path.insert(0,"scripts"); import bench_github; bench_github.hosted_only()'
for exe in sway swaymsg grim dbus-daemon wayland-info busctl; do command -v "$exe" >/dev/null; done
for path in "$base" "$cand" "$f/vpointer" "$f/vkeyboard" "$f/live-preview-target" "$pressure"; do test -x "$path"; done
for path in "$base" "$cand"; do test "${path##*/}" = start-menu; done
if cmp -s "$base" "$cand"; then echo 'The actual A/B binaries must differ.' >&2; exit 1; fi
mkdir -p "$out"
trial_root="$(mktemp -d)"
trap 'rm -rf -- "$trial_root"' EXIT
common=(--baseline "$base" --candidate "$cand" --pointer "$f/vpointer" --keyboard "$f/vkeyboard")
rc=0
lane_arg=${1:-all}
case "$lane_arg" in preview|warm|tray|all) ;; *) echo "choose preview, warm, tray, or all" >&2; exit 2 ;; esac
run() {
  local lane=$1 script=$2; shift 2
  local code=0
  if [[ "$lane_arg" != all && "$lane_arg" != "$lane" ]]; then return 0; fi
  python3 -B "scripts/$script.py" "${common[@]}" --out "$trial_root/$lane" "$@"     > "$trial_root/$lane.log" 2>&1 || code=$?
  printf '%s observed rc=%s (diagnostic, not release)\n' "$lane" "$code"
  if [[ "$code" != 0 ]]; then rc=1; fi
}
run preview run_preview_cold_noise_hosted --preview-target "$f/live-preview-target" --blocks "$blocks_preview"
run warm run_preview_observer_control_hosted --preview-target "$f/live-preview-target" --blocks 2
run tray run_sni_cpu_noise_hosted --tray "$pressure" --blocks "$blocks_tray"
# Only public-safe numeric/scope fields in predeclared JSON shapes, never logs or raw rows.
python3 -B - "$trial_root" "$out" "$lane_arg" <<'PY'
import json
from pathlib import Path
import sys
raw, out = map(Path, sys.argv[1:3])
requested=sys.argv[3]
def load(path):
    return json.loads(path.read_text())
def select(obj, fields):
    return {f: obj[f] for f in fields if f in obj}
summary={}
keys={
 'preview': ('pass','static_rules_pass','stable_preview_pair_rgb_exact','actual_p95_within_original_one_frame_budget',
             'actual_presented_separately','actual_matched_deltas_ms','matched_first_ms','roles'),
 'tray': ('complete','clock_ticks_per_second','n','original_ceiling_scope_hosted_observer',
          'refresh_original_window_delta_median_ms','refresh_original_window_delta_ms',
          'max_pss_delta_mib','max_pss_delta_post_owner_mib','phases','threads_matched_name_delta_ms',
          'original_window_boundary_diff_usec'),
}
for lane in ('preview','warm','tray'):
    if requested not in (lane,'all'):
        continue
    dest=raw/lane
    try:
        comp=load(dest/'comparison.json')
        meta=load(dest/'metadata.json')
    except (OSError,ValueError):
        summary[lane]={'complete':False}
        continue
    info=select(meta, ('scale','paired_blocks_per_comparison','blocks','per_mode',
                      'A/A_same_literal_ELF','A/B_base','A/B_candidate','sway'))
    if lane!='warm':
        clean={}
        for k,v in comp.items():
            row=select(v,keys[lane])
            if "errors" in v:
                row["failed_episode_count"]=len(v["errors"])
            if lane=="preview" and "reasons" in v:
                row["gate_failure_reasons"]=v["reasons"]
            if lane=="tray" and "threads_matched_name_delta_ms" in row:
                allowed_names=("tray","Hyprland","hyprland","classic-preview","rshell-native-s",
                               "async-io","Socket reader","IPC")
                row["threads_matched_name_delta_ms"]={
                    phase:{key:values for key,values in names.items() if key in allowed_names}
                    for phase,names in row["threads_matched_name_delta_ms"].items()}
            clean[k]=row
        comp=clean
    summary[lane]=dict(pins=info,comparisons=comp)
(out/(f'native-noise-{requested}.json')).write_text(json.dumps(
       dict(diagnostic_only=True,release_verdict=None,lanes=summary),indent=2,allow_nan=False)+'\n')
PY
exit "$rc"
