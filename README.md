# RSHELL

Лёгкие куски десктоп-оболочки на Rust для Hyprland — замена noctalia по частям.
UI на [GPUI Fast](https://github.com/longbridge/gpui-fast) (форк GPUI из Zed с retained-рендером),
окна — `wlr-layer-shell`.

## start-menu

Меню «Пуск» и нижний бар в стиле RhinE — архивный терминал: моноширинный Geist Mono,
монохром с одним оранжевым акцентом, острые углы и волосяные линии ([DESIGN.md](DESIGN.md)).

- Одна прокручиваемая лента в Windows-подобной раскладке: «Закреплённые» (два ряда,
  «Показать все»), затем «Все» — сетка всех приложений с архивными номерами.
- Поиск с первого нажатия клавиши; список «BEST MATCH» + досье приложения с действиями.
  Понимает запрос в неправильной раскладке (`еуд`, набранное в русской раскладке, находит Telegram).
- Клавиатура: стрелки (между разделами тоже), PageUp/PageDown, Home/End, Enter — запустить,
  Tab — к «Все» и обратно, Esc — закрыть меню/очистить поиск, Ctrl+Backspace — стереть запрос.
- ПКМ по приложению — «Закрепить/Открепить». Кнопка питания — блокировка, сон, выход,
  перезагрузка, выключение.
- Окно — прозрачный полноэкранный overlay (без зоны бара) с `keyboard_interactivity: exclusive`:
  клик мимо панели закрывает меню, а `follow_mouse = 1` не уводит фокус, когда курсор
  проходит над другим окном (с `on_demand` меню закрывалось от простого наведения).
- Приложения запускаются в своём systemd scope `app-<id>-<rand>.scope`, как и в старом
  Quickshell-меню, поэтому drop-in'ы для `app-<id>-.scope.d` продолжают работать.
- Состояние: `~/.local/state/rshell/start-menu.json`. При первом запуске импортирует
  закрепления и историю из `~/.local/state/win11-start-menu/state.json`.
- Настройка: `~/.config/rshell/start-menu.json`, например `{"user_name": "Krimax", "opacity": 0.78}`
  (прозрачность панели 0.55–1, масштаб 0.75–1.25; перечитывается при каждом открытии).

Первый запуск становится демоном (каталог приложений и шрифты остаются в памяти, поэтому
меню открывается мгновенно); следующие вызовы передают команду через сокет
`$XDG_RUNTIME_DIR/rshell-start-menu-$WAYLAND_DISPLAY.sock`:

```sh
start-menu            # toggle; если демона нет — запускает его и открывает меню
start-menu show|hide|toggle|quit
start-menu daemon     # запустить демон без открытия меню (для автозапуска)
```

### Hyprland

В `configs/hyprland/hyprland.lua` (nixos-config):

```lua
-- автозапуск демона (внутри существующего hl.on("hyprland.start", ...))
hl.exec_cmd("start-menu daemon")
-- клавиша вместо Quickshell-меню
key("D", "Открыть меню Пуск", exec("start-menu toggle"))
```

Фон «акриловый»: панель полупрозрачная, размывает Hyprland по layer rule для namespace
`rshell-start-menu` (`blur = true, ignore_alpha = 0.5`).

Заметки для агентов (архитектура, проверки, как обновлять систему) — [AGENTS.md](AGENTS.md).

### Память и GPU

GPUI создаёт и Vulkan-, и GL-контекст, а загрузчики по умолчанию подтягивают драйверы
всех видеокарт (на этом ПК — NVIDIA + AMD). Если Hyprland рисует на iGPU AMD, оставьте
процессу только Mesa — это почти вдвое уменьшает память:

```sh
VK_DRIVER_FILES=/run/opengl-driver/share/vulkan/icd.d/radeon_icd.x86_64.json \
__EGL_VENDOR_LIBRARY_FILENAMES=/run/opengl-driver/share/glvnd/egl_vendor.d/50_mesa.json \
start-menu daemon
```

Замеры на этом ПК (release, 2560×1440, демон):

| | RSS | PSS | открытие (toggle → окно на экране) |
|---|---|---|---|
| все драйверы | 183 MiB | 92 MiB | ≈30 мс |
| только Mesa (RADV) | 103 MiB | 61 MiB | ≈30–45 мс |
| старое Quickshell-меню | 231 MiB | 113 MiB | — |

CPU в простое (меню открыто, мигает курсор, и меню скрыто) — 0–1 тик за 4 с.

Известное: после 35 открытий RSS вырос на ~7 МиБ — надо проверить, утечка это или кэши.
`START_MENU_DEBUG=1` печатает время загрузки каталога и события фокуса;
`START_MENU_PREVIEW=power|context` открывает меню с развёрнутым флайаутом (для скриншотов).

## Сборка

```sh
nix build            # ./result/bin/start-menu (обёрнут LD_LIBRARY_PATH для Vulkan/Wayland)
nix develop          # Rust 1.100 (нужен GPUI Fast 0.1.22) + библиотеки
cargo run -p start-menu
cargo test
```

GPUI Fast закреплён точно (`=0.1.22`): форк до 1.0 и меняет API между релизами.
