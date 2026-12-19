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
По умолчанию запускается Native Classic: меню и бар рисуются на CPU и
передаются Wayland через `wl_shm`, без GPUI/WGPU в пакете по умолчанию.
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

## Память и отклик

[Парный CI и сырые данные](https://github.com/krimax409/RSHELL/actions/workflows/classic-parity.yml).
Здесь важны PSS всего дерева процессов в прогретом скрытом простое, отдельно
PSS видимого бара, средний CPU за окно и время от входа на край до предъявления
кадра композитором. В паре обе сборки работают на одной VM; память Sway,
D-Bus-сервиса и наблюдателей в PSS приложения не входит. Это лаборатория
Sway/Pixman, а не аппаратный замер на RTX/Hyprland.

В автоскрытии ожидание на краю по умолчанию **0 мс**. Это отсутствие таймера,
не нулевая задержка самого кадра. Для подавления коротких случайных заходов
можно задать `RSHELL_CLASSIC_EDGE_DWELL_MS=80` при запуске демона.

## В действии

### 01 / Поиск без переключения раскладки

`еуд` → `tel` → Telegram. Результаты появляются при вводе; справа — карточка приложения.
Стрелками выбираете результат, <kbd>Enter</kbd> запускает, <kbd>Esc</kbd> очищает поиск.
Native Classic показывает существующие закрепления и папки. Их редактирование
перетаскиванием пока остаётся в GPUI.

[![По запросу «еуд» в меню RSHELL лучшим совпадением стал Telegram; справа открыта его карточка](docs/showcase/search.webp)](docs/showcase/search.gif)

[▶ Посмотреть ввод в неправильной раскладке · GIF](docs/showcase/search.gif)

### 02 / Рабочий стол и его окна в одном баре

Слева переключаются рабочие столы, в центре — окна текущего стола. Справа —
системный трей, раскладка и часы. Колесо над задачами переключает окна,
правый клик открывает меню окна. Бар можно скрывать до наведения на нижний край.

[![Нижний бар RSHELL: вкладки рабочих столов 01, 02 и 04, кнопка «Пуск», иконки окон и системный трей](docs/showcase/workspaces.webp)](docs/showcase/workspaces.gif)

[▶ Посмотреть переключение рабочих столов · GIF](docs/showcase/workspaces.gif)

<sub>Исторические кадры RSHELL из изолированного GPUI-стенда. Это пример дизайна,
а не снимки текущего Native Classic; приложения и окна в кадре тестовые. <a href="docs/showcase/README.md">Как снято</a>.</sub>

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
  Диапазон прозрачности: 0.55–1, масштаба: 0.75–1.25.
- **Бар** · `~/.config/rshell/bar.json`: `{"autohide":true}`.
  Применить настройки меню и бара: `start-menu reload`.
  Живые превью окон доступны в GPUI: [требования к композитору](LIVE_PREVIEW.md#поведение).

<details>
<summary>Команды, состояние и диагностика</summary>

```text
start-menu             открыть или закрыть меню
start-menu show        открыть меню
start-menu hide        закрыть меню
start-menu peek        ненадолго показать скрытый бар
start-menu reload      перечитать настройки бара
start-menu quit        остановить демон
```

Native Classic читает существующие закрепления и историю
из `~/.local/state/rshell/start-menu.json` и умеет читать старый формат
`~/.local/state/win11-start-menu/state.json`. Он не перезаписывает
повреждённые, управляемые и несовместимые файлы. Приложения запускаются в
отдельных scope через `systemd-run --user`, когда пользовательский systemd доступен.

Диагностика `tray-dump` и настройки Vulkan/EGL относятся к явному пакету
GPUI; см. [методику замеров](BENCHMARK.md).

</details>

### Возврат к GPUI

Из той же сессии сначала остановите текущий демон командой `start-menu quit`,
затем явно запустите прежний пакет:

```sh
nix run github:krimax409/RSHELL#gpui -- daemon
```

В постоянном профиле или user-service выберите пакет `#gpui` вместо
`#default`; не держите два демона на одном сокете. На Native Classic пока
нет живых превью, live unread/DND, IME/Compose, полного клавиатурного меню
трея и перетаскивания закреплений. Основное меню, поиск, переключение окон
и обычные действия трея остаются нативными. Списки контекстных пунктов
трея и их подуровни доступны указателем там, где их отдаёт приложение.

## Разработка

RSHELL написан на Rust. По умолчанию работает Native Classic с `wl_shm`
и `wlr-layer-shell`, а [GPUI Fast](https://github.com/longbridge/gpui-fast)
сохраняется в отдельном пакете. Визуальный язык взят у
[RhinE](https://github.com/ericzhang12111-cell/RhinE): Geist Mono, тонкие линии и
оранжевый маркер выбора. Подробнее — в [дизайн-документе](DESIGN.md).

```sh
nix develop
cargo test --locked --workspace --all-targets
```

[UI-стенд](docs/ui-lab.md) · [Ревью и проверки](docs/review.md) ·
[Бенчмарки](BENCHMARK.md) · [Живые превью](LIVE_PREVIEW.md)
