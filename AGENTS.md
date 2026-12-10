# RSHELL — заметки для агентов

Лёгкие куски десктоп-оболочки на Rust, которые по одному заменяют noctalia/Quickshell на
машине владельца (NixOS, Hyprland, хост `pc`). Сейчас здесь один компонент:
`start-menu` — меню «Пуск» в стиле Windows 11 на GPUI Fast.

Пользователь сидит в этой же графической сессии. Всё, что открывает окна, двигает курсор
или шлёт клавиши, происходит у него на экране. Делайте такие проверки короткими и
возвращайте всё как было.

## Где что лежит

| Что | Где |
|---|---|
| Исходники меню | `crates/start-menu/src/` |
| Сборка, dev-shell, Rust 1.100 | `flake.nix`, `rust-toolchain.toml` |
| Подключение к системе | `~/src/nixos-config-pc` (см. «Как изменения попадают в систему») |
| Конфиг пользователя | `~/.config/rshell/start-menu.json`: `{"user_name": "Krimax", "opacity": 0.78}` |
| Закрепления и история | `~/.local/state/rshell/start-menu.json` (`version: 2`, `pinned`, `recent`) |
| Сокет демона | `$XDG_RUNTIME_DIR/rshell-start-menu-$WAYLAND_DISPLAY.sock` |

Файлы `crates/start-menu/src/`:

- `main.rs` — CLI и запуск демона. Команды: `toggle` (по умолчанию), `show`, `hide`, `quit`,
  `daemon`. Если демона нет, `toggle`/`show` сами становятся демоном. `daemon` **заменяет**
  уже работающий демон: шлёт ему `quit`, ждёт, пока освободится сокет, и садится на его место.
  Так обновление через Home Manager подхватывается само.
- `ipc.rs` — Unix-сокет, одна команда текстом на соединение.
- `ui.rs` — всё про интерфейс:
  - `Shell` живёт всё время работы демона: каталог приложений, состояние, конфиг.
  - `Menu` — вид одного открытия меню. Окно создаётся при каждом открытии и уничтожается
    при закрытии.
- `apps.rs` — разбор `.desktop` по XDG и поля `Exec` с field codes. Запуск идёт через
  `systemd-run --user --scope … app-<id>-<rand>.scope`, чтобы работали drop-in'ы
  `app-<id>-.scope.d` из nixos-config.
- `icons.rs` — свой поиск иконок по теме (GTK-тема → `Inherits` → hicolor → pixmaps).
- `search.rs` — ранжирование. Запрос, набранный в русской раскладке, тоже ищется в
  английской: «еуд» находит «Telegram».
- `state.rs` — закрепления и история. При первом запуске импортирует
  `~/.local/state/win11-start-menu/state.json` от старого Quickshell-меню.
- `assets.rs` — встроенные SVG-глифы. Внутри `r#"..."#` нельзя писать `"#000"`, поэтому
  макрос использует `r##"..."##`.

## Архитектура и почему она такая

- **Окно.** Это прозрачный полноэкранный layer-shell overlay: namespace `rshell-start-menu`,
  `Layer::Overlay`, привязка ко всем четырём краям, размер 0×0. Exclusive zone бара он
  уважает, поэтому бар остаётся кликабельным. `keyboard_interactivity: Exclusive`. Сама
  панель 640×720 рисуется по центру внизу. Клик мимо панели (`on_mouse_down_out`) закрывает
  меню.
  - **Не возвращайте маленькое окно с `OnDemand`.** У пользователя в Hyprland
    `follow_mouse = 1`, и меню закрывалось, как только курсор проходил над другим окном.
- **Демон не должен завершаться.** Нужен `.with_quit_mode(QuitMode::Explicit)`: по
  умолчанию на Linux GPUI завершает процесс, когда закрыто последнее окно.
- **Главная страница — одна прокручиваемая лента**, как в новом «Пуске» Windows 11:
  закреплённые (2 ряда + «Показать все»), затем «Все» сеткой. Секцию «Рекомендуем»
  владелец попросил убрать. `recent` в состоянии по-прежнему пишется, но нигде не показывается.
  - `Menu::home_rows()` строит список `HomeRow`. Каждая строка — прямой потомок
    скролл-контейнера, поэтому индекс строки равен индексу элемента в
    `ScrollHandle::scroll_to_item`.
  - Навигация стрелками использует ту же модель: `home_sel = (row, col)`.
- **Сетку плиток собирайте явными рядами.** Шесть плиток шириной `relative(1/6)` с
  `flex_wrap` из-за округления переносятся по пять в ряд.
- **Баг ретейн-режима GPUI Fast.** Без внешней инвалидации на экране может остаться
  промежуточный кадр анимации появления, и панель остаётся полупрозрачной. Поэтому в
  `Menu::new` стоит `notify()` после `OPEN_ANIMATION`. Не удаляйте его.
- **Появление и исчезновение** — одна величина `Menu::fade` (0…1, `ease_out_quint`):
  открытие 240 мс, закрытие 120 мс, сдвиг на 18 px вниз. Новая цель стартует с текущего
  значения, поэтому закрытие посреди открытия и `toggle` посреди закрытия не дёргаются:
  второе разворачивает ту же панель обратно. Окно уничтожается таймером по окончании
  затухания (с проверкой `fade_gen`). На время затухания `set_input_region(Some(&[]))`
  пропускает мышь насквозь. Клавиатуру сменить нельзя: GPUI не даёт менять
  `keyboard_interactivity`. Поэтому клавиши ~120 мс игнорируются, и закрытие держим коротким.
  `START_MENU_NO_ANIM` и `reduce_motion` выключают обе анимации.
- **Мигающий курсор — отдельная сущность** `Caret`, чтобы мигание перерисовывало только его.
- **Акрил.** Цвет панели `#202020` с прозрачностью `opacity` из конфига (0.55–1, по
  умолчанию 0.78). Размывает Hyprland по layer rule (см. ниже), сам GPUI blur здесь не
  делает. Конфиг перечитывается при каждом открытии.
- **Каталог** перечитывается в фоне после каждого открытия, около 25 мс для 65 приложений.
  Крейт `freedesktop-icons` убран: он тратил 1.3 с.

## Сборка и проверки

Cargo работает только внутри `nix develop`: там Rust 1.100 (GPUI Fast 0.1.22 не
собирается на 1.99 из nixpkgs) и `LD_LIBRARY_PATH` для Vulkan, Wayland и xkbcommon. Вне
dev-shell бинарник падает с «The wayland library could not be loaded».

```sh
nix develop -c cargo build
nix develop -c cargo test        # exec-парсер, имена systemd-юнитов, поиск
nix develop -c cargo clippy      # держим без предупреждений
nix build                        # ./result/bin/start-menu — обёрнут LD_LIBRARY_PATH
```

GPUI Fast закреплён точно (`=0.1.22`). Форк ещё не дошёл до 1.0 и ломает API между
релизами. Обновлять его отдельной задачей, читая release notes. Особенности API этой версии:

- `App::open_window` асинхронный и возвращает `Task<Result<WindowHandle>>`.
- `cx.new(...)` у `&mut App` требует `use gpui::AppContext as _`.
- `AsyncApp::update` возвращает значение, а не `Result`.

## Как проверять вживую

Отладочные переменные:

- `START_MENU_DEBUG=1` печатает время загрузки каталога, события фокуса и координаты кликов
  мимо панели.
- `START_MENU_PREVIEW=power|context` открывает меню сразу с флайаутом питания или с
  контекстным меню. Нужно для скриншотов.

**Ловушка.** Если уже работает демон (служба или временный юнит), то
`./target/debug/start-menu` не запускает ваш код, а только отправляет `toggle` старому
демону. Сначала остановите его:

```sh
systemctl --user stop rshell-start-menu.service rshell-start-menu-interim.service
nix develop -c ./target/debug/start-menu            # ваш код; quit — закрыть
systemctl --user start rshell-start-menu.service      # вернуть как было
```

Скриншоты и клавиши:

- **Скриншот панели.** На мониторе 2560×1440 с баром 40 px:
  `grim -g "936,644 688x756" out.png`. Цвет пикселей удобно проверять через
  `grim -t ppm` и разбор PPM в python: PIL на машине нет.
- **Клавиши** шлёт `$(nix build --no-link --print-out-paths nixpkgs#wtype)/bin/wtype`
  (`-k Down`, `-k Escape`, текст). Набор кириллицы через wtype меняет раскладку и сбивал меню.
- **Не кликайте через `wlrctl`.** Его клики уходили в другие координаты, в окна
  пользователя. Мышь проверяет пользователь руками.
- **Хуже всего проверены** клики, правый клик и колесо прокрутки.

Замеры release-сборки на `pc` (только Mesa):

| Показатель | Значение |
|---|---|
| Память | RSS ≈ 103 MiB, PSS ≈ 61 MiB |
| Открытие (`toggle`) | ≈ 30 мс |
| Холодный старт | 130–260 мс |
| CPU в простое | ≈ 0 |

Со всеми драйверами память ≈ 183/92 MiB: GPUI поднимает и Vulkan, и GL, а в процесс
грузятся libnvidia-* и libLLVM. Известное: после 35 открытий RSS вырос примерно на 7 MiB,
причину не искали.

## Как изменения попадают в систему

Цепочка от правки до работающей системы:

1. **Коммит в RSHELL** (ветка `main`). `nixos-config` подтягивает репозиторий как
   `git+file:///home/k/PROJECTS/RSHELL` и видит **только закоммиченное**. Незакоммиченные
   правки в системную сборку не попадут.
2. **Обновить ссылку в `~/src/nixos-config-pc`.** Затем проверить, что сборка проходит:
   ```sh
   nix flake update rshell     # меняет только запись rshell во flake.lock
   nixos-rebuild build --flake .#pc
   ```
   Это можно делать без sudo.
3. **`switch` выполняет пользователь** (`nfs` = `sudo nixos-rebuild switch …`). У агента
   sudo требует пароль, а запросы на повышение прав в сессии выключены. Не коммитьте в
   nixos-config без просьбы: там обычно лежат чужие незакоммиченные правки. Новые файлы
   добавляйте только через `git add -N`: flake видит только отслеживаемые файлы.
4. **После `switch`** Home Manager перезапустит `rshell-start-menu.service`. Новый демон
   заменит старый сам (см. `daemon` выше).

Чтобы показать новую версию до `switch`, запустите её временным юнитом. Потом служба
заменит его сама:

```sh
systemd-run --user --unit=rshell-start-menu-interim --collect \
  -E VK_DRIVER_FILES=/run/opengl-driver/share/vulkan/icd.d/radeon_icd.x86_64.json \
  -E __EGL_VENDOR_LIBRARY_FILENAMES=/run/opengl-driver/share/glvnd/egl_vendor.d/50_mesa.json \
  "$(readlink -f result)/bin/start-menu" daemon
```

`flake.nix` собирает пакет только из `Cargo.*`, `crates/` и `rust-toolchain.toml`. Поэтому
правки документации не меняют store path, и для них `nix flake update rshell` не нужен.

### Что меню затрагивает в nixos-config

- `flake.nix` — вход `rshell` (`inputs.nixpkgs.follows = "nixpkgs"`).
- `modules/home/rshell-start-menu.nix` — пакет и user-служба `start-menu daemon`. На
  `systemName == "pc"` служба оставляет процессу только Mesa (`VK_DRIVER_FILES`,
  `__EGL_VENDOR_LIBRARY_FILENAMES`): Hyprland там рисует на iGPU AMD.
- `configs/hyprland/hyprland.lua`:
  - `Super+D` → `start-menu toggle`;
  - `decoration.blur` включён;
  - layer rule `rshell-start-menu-acrylic` (`blur`, `ignore_alpha = 0.5`, `no_anim`);
  - window rule `no-window-blur`: окна выглядят как раньше, размывается только меню.
- `configs/hyprland/noctalia/config.toml` — кнопка бара; `configs/niri/common.kdl` — `Mod+D`.
- `modules/core/memory.nix` — `start-menu` в `--avoid` у earlyoom.
- Старое Quickshell-меню (`configs/quickshell/win11-start-menu/`, его тесты) больше не
  подключено и оставлено для истории.
- **Ноутбук.** Вход `git+file` есть только на `pc`. На ноутбуке, где нет
  `~/PROJECTS/RSHELL`, сборка не найдёт его, пока репозиторий не выложен на GitHub и URL
  не заменён.

## Чего пока нет

- Ползунков яркости мониторов и списка горячих клавиш: в старом меню они были.
- Перетаскивания закреплённых.
- Поиска по файлам и настройкам.
- IME-композиции. Ввод идёт по `key_char`.
- Выбора монитора: меню открывается на мониторе в фокусе.
