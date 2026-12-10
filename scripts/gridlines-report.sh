#!/usr/bin/env bash
# Measure a gridlines-capture.sh folder and write report.txt and labelled view/*.png.
# Usage: scripts/gridlines-report.sh OUTDIR (exit 1 for misses, exit 2 for errors)
set -euo pipefail
cd "$(dirname "$0")/.."
out=$(realpath -e -- "${1:?OUTDIR}")
view=$out/view
mkdir -p "$view"
G=scripts/gridlines.py
M=$(nix build --no-link --print-out-paths 'nixpkgs#imagemagick^out')/bin/magick
[[ -x $M ]] || exit 2

caption() {
  local img=$1 title=$2 legend=$3
  "$M" -background "#141820" -fill "#eef1f7" -font DejaVu-Sans -pointsize 19 -gravity west \
    label:"$title" "$img" -fill "#b9c4d2" -pointsize 14 label:"$legend" -append -bordercolor "#141820" -border 12 "$img"
}
bar_key="Красный: ось бара · синий: шаг ячеек · голубой +: центр массы
Янтарный: границы рисунка · зелёный: поля плашки · лиловый: линия текста
Пурпурный: возможный дробный край · красная рамка: промах"
list_key="Красный: линия текста · синий: рамка / оси значков / правая граница
Янтарный: границы нарисованных пикселей"
state_key="Синие линии: границы проверки · янтарный: ожидаемое изменение · красный: промах"
: > "$out/report.txt"
failed=0
run() {
  local name=$1 title=$2 legend=$3 rc=0
  shift 3
  printf "\n===== %s =====\n" "$title" >> "$out/report.txt"
  python3 "$G" "$@" --out "$view/$name.png" >> "$out/report.txt" || rc=$?
  if ((rc > 1)); then exit 2; fi
  if ((rc)); then failed=1; title="$title · есть промах"; fi
  caption "$view/$name.png" "$title" "$legend"
}

run bar-left "Бар / Рабочие столы · шаг 31 px" "$bar_key" bar "$out/bar.png" --crop 0,0,390,40 --pitch 1:3:31
run bar-centre "Бар / Окна · шаг 44 px" "$bar_key" bar "$out/bar.png" --crop 1100,0,380,40 --pitch 1:6:44
run bar-right "Бар / Трей · направляющие через 28 px" "$bar_key" bar "$out/bar.png" --crop 2160,0,400,40 --pitch 0:3:28:16
run bar-compact "Бар / Нагруженный сценарий · экран 1440 px" "$bar_key" bar "$out/compact.png" --scale 1
run tray-eight "Трей / 8 значков · шаг 28 px" "$bar_key" bar "$out/states/tray-eight.png" --crop 2020,0,540,40 --pitch 0:8:28:16
run drawer "Попап / Скрытые значки" "$list_key" list "$out/drawer.png" --crop popup --popup-lines --scale 2
run tray-menu "Попап / Меню значка" "$list_key" list "$out/tray-menu.png" --crop popup --popup-lines --scale 2
run task-menu "Попап / Меню окна" "$list_key" list "$out/task-menu.png" --crop popup --popup-lines --scale 2
run bar-menu "Попап / Меню бара" "$list_key" list "$out/bar-menu.png" --crop popup --popup-lines --scale 2
run start "Пуск / Основной экран · масштаб 1.0" "$list_key" list "$out/start.png" --crop 91,129,638,718 --thresh 30 --start-lines 1 --scale 1
run start-108 "Пуск / Основной экран · масштаб 1.08" "$list_key" list "$out/start-108.png" --crop 65,70,688,774 --thresh 30 --start-lines 1.08 --scale 1

compare() {
  local variant=$1 label=$2 left=$3 right=$4 base=${5:-$out/bar.png}
  run "stable-$variant" "$label" "$state_key" stable "$base" "$out/states/$variant.png" --vary "$left" "$right" --scale 1
}
compare time "Время / 00:00 → 23:59" 2400 2500
compare seconds "Время / 00:00 → 23:59:59" 2400 2500
compare layout-en "Раскладка / RU → EN" 2277 2349
compare notification "Уведомление / Без точки → с точкой" 2363 2397
compare long-title "Заголовок / btop → длинное имя окна" 220 700
compare tray-eight "Трей / 1 → 8 значков; крайний остаётся на месте" 2020 2230 "$out/states/tray-one.png"
printf "\nОтчёт: %s\nКадры: %s\n" "$out/report.txt" "$view"
exit "$failed"
