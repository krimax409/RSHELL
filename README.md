<h1 align="center">
  <img src="docs/showcase/rshell.svg" width="1152" alt="RSHELL">
</h1>

<p align="center">
  <strong>Меню приложений и нижний бар для Hyprland.</strong><br>
  Откройте «Пуск» и печатайте. Даже <code>еуд</code> найдёт Telegram, если осталась русская раскладка.
</p>

<p align="center">
  <a href="#быстрый-старт"><strong>Установка</strong></a> ·
  <a href="#в-действии">Демо</a> ·
  <a href="#настройка">Настройка</a> ·
  <a href="docs/README.en.md">English</a>
</p>

[![RSHELL: меню START с закреплёнными приложениями и папкой Design, внизу — бар с рабочими столами, окнами и треем](docs/showcase/desktop.webp)](docs/showcase/desktop.webp)

## Быстрый старт

**Hyprland на x86_64 Linux**, Git и Nix с включёнными `nix-command` и `flakes`.
В терминале внутри сеанса Hyprland:

```sh
nix run github:krimax409/RSHELL -- show
```

Откроются меню и бар. Чтобы впервые попробовать **только меню**, добавьте
`START_MENU_NO_BAR=1` перед командой. Чтобы остановить RSHELL, в другом терминале
запустите ту же команду с `quit` вместо `show`. Системную конфигурацию менять не нужно.

<details>
<summary>Собрать из клона</summary>

```sh
git clone https://github.com/krimax409/RSHELL.git
cd RSHELL
nix build
./result/bin/start-menu show
```

</details>

## В действии

### 01 / Поиск без переключения раскладки

`еуд` → `tel` → Telegram. Результаты появляются при вводе; справа — карточка приложения.
Стрелками выбираете результат, <kbd>Enter</kbd> запускает, <kbd>Esc</kbd> очищает поиск.
На главном экране можно перетаскивать закрепления и собирать их в папки.

[![По запросу «еуд» в меню RSHELL лучшим совпадением стал Telegram; справа открыта его карточка](docs/showcase/search.webp)](docs/showcase/search.gif)

[▶ Посмотреть ввод в неправильной раскладке · GIF](docs/showcase/search.gif)

### 02 / Рабочий стол и его окна в одном баре

Слева переключаются рабочие столы, в центре — окна текущего стола. Справа —
системный трей, раскладка и часы. Колесо над задачами переключает окна,
правый клик открывает меню окна. Бар можно скрывать до наведения на нижний край.

[![Нижний бар RSHELL: вкладки рабочих столов 01, 02 и 04, кнопка «Пуск», иконки окон и системный трей](docs/showcase/workspaces.webp)](docs/showcase/workspaces.gif)

[▶ Посмотреть переключение рабочих столов · GIF](docs/showcase/workspaces.gif)

<sub>Кадры настоящего RSHELL из изолированного GPUI-стенда. Приложения и состояние
окон в кадре — тестовые данные. <a href="docs/showcase/README.md">Как снято</a>.</sub>

## Настройка

RSHELL заменяет меню приложений и бар, а не весь рабочий стол. Остальные части
оболочки (например, уведомления и обои) можно оставить как есть.

### Hyprland

Чтобы установить `start-menu` в профиль Nix, из клона выполните `nix profile install .`.
Затем добавьте в Lua-конфиг Hyprland:

```lua
hl.on("hyprland.start", function()
    hl.exec_cmd("start-menu daemon")
end)

hl.bind("SUPER + D", hl.dsp.exec_cmd("start-menu toggle"))
```

Для одного меню используйте `start-menu daemon --no-bar`. Управление окнами
и рабочими столами в баре рассчитано на Lua API Hyprland 0.57.
Для размытия фона меню задайте в Hyprland правило слоя `rshell-start-menu`
(`blur = true`, `ignore_alpha = 0.5`).

### Меню и бар

- **Меню** · `~/.config/rshell/start-menu.json`: `{"opacity":0.86,"scale":1.05}`.
  Настройки читаются при каждом открытии. Диапазон прозрачности: 0.55–1, масштаба: 0.75–1.25.
- **Бар** · `~/.config/rshell/bar.json`: `{"autohide":true,"live_preview":"auto"}`.
  Применить настройки бара: `start-menu reload`. Превью окон зависит от
  поддержки захвата в композиторе; заэкранным окнам нужен
  [патч Hyprland](LIVE_PREVIEW.md#поведение).

<details>
<summary>Команды, состояние и диагностика</summary>

```text
start-menu             открыть или закрыть меню
start-menu show        открыть меню
start-menu hide        закрыть меню
start-menu peek        ненадолго показать скрытый бар
start-menu reload      перечитать настройки бара
start-menu quit        остановить демон
start-menu tray-dump   вывести содержимое трея
```

Закрепления и история хранятся в `~/.local/state/rshell/start-menu.json`.
При первом запуске RSHELL может импортировать их из
`~/.local/state/win11-start-menu/state.json`. Более старые сборки RSHELL не
перезаписывают состояние, сохранённое более новой версией. Приложения запускаются
в отдельных scope через `systemd-run --user`, когда пользовательский systemd доступен.

Для диагностики используйте `START_MENU_DEBUG=1`. При нескольких GPU и
разных Vulkan/EGL-драйверах смотрите [методику замеров и сценарии](BENCHMARK.md).

</details>

## Разработка

RSHELL написан на Rust, интерфейс работает на [GPUI Fast](https://github.com/longbridge/gpui-fast),
а поверхности — на `wlr-layer-shell`. Визуальный язык взят у
[RhinE](https://github.com/ericzhang12111-cell/RhinE): Geist Mono, тонкие линии и
оранжевый маркер выбора. Подробнее — в [дизайн-документе](DESIGN.md).

```sh
nix develop
cargo test --locked --workspace --all-targets
```

[UI-стенд](docs/ui-lab.md) · [Ревью и проверки](docs/review.md) ·
[Бенчмарки](BENCHMARK.md) · [Живые превью](LIVE_PREVIEW.md) ·
[Как обновить снимки README](docs/launcher-capture.md)

[Превью четырёх вариантов меню в этой ветке](docs/launcher-layouts.md).
