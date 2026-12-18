# UI-стенд RSHELL

Стенд запускает настоящие меню и бар в отдельном Sway. На вашем рабочем столе
не открываются окна. Внутри только тестовые приложения, Hyprland IPC и трей;
скриншот содержит только эту сессию. Не нужны Hyprland, systemd user, агентский
навык, GPU или доступ к вашей D-Bus.

## Быстрый запуск на NixOS

```sh
nix develop .#ui -c scripts/ui-lab smoke --build --artifacts .ui-artifacts/local
```

Команда соберёт бинарник и тестовые примеры, проверит отрисовку бара, открытие
и закрытие меню, ввод в поиск и тестовый трей. В папке останутся
`desktop.png`, `home.png`, `search.png` и логи. После первой сборки
`--build` можно опустить, пока исходники не менялись.

На Debian/Ubuntu нужен Rust из `rust-toolchain.toml`, Wayland, XKB,
Fontconfig, Freetype, XCB, Mesa Vulkan с Lavapipe, Sway, grim
и dbus-daemon. Список пакетов есть в [CI](../.github/workflows/ci.yml).
Из обычной сессии Linux выполните ту же команду, убрав `nix develop .#ui -c`.

## Пощупать вручную

```sh
nix develop .#ui -c scripts/ui-lab run --size 720x540 --fixture bar-worst \
  --tray-count 8 --bar '{"autohide":true}' --menu '{"scale":1.25}'
```

В появившейся оболочке `rshell-ui>`:

```sh
ui-lab status
ui-lab ptr abs 360 539           # подвести указатель к нижнему краю
ui-lab menu show
ui-lab type Telegram
ui-lab key Escape Down
ui-lab shot /tmp/rshell-lab.png
ui-lab logs                     # лог RSHELL; ui-lab logs sway — лог композитора
exit
```

Для клика: `ui-lab ptr click right`; для прокрутки: `ui-lab ptr scroll 120`;
для перетаскивания: `ptr down left`, `ptr abs X Y`, `ptr up left`.
`shot` принимает `--region 'X,Y WIDTHxHEIGHT'`. `menu` принимает также
`hide`, `toggle`, `peek`, `reload` и `tray-dump`. Фикстуры
`bar-normal`, `bar-worst` и `bar-fullscreen` выбираются при запуске.
Их окна нарисованы в списке задач, а не запущены как настоящие приложения,
поэтому эти фикстуры не проверяют патч Hyprland для живого захвата окон.

## Запустить из скрипта или агента

```sh
nix develop .#ui -c scripts/ui-lab run -- bash -c '
  ui-lab menu show
  sleep 0.3
  ui-lab type Telegram
  ui-lab shot /tmp/rshell-search.png
'
```

Для проверки, которая ждёт появления нужного кадра и возвращает ошибку, а
не просто снимает экран после паузы, используйте `smoke`. Сравнивать
две сборки удобно с `--bin /абсолютный/путь/start-menu` и разными папками
`--artifacts`. Все запущенные стендом службы завершаются при выходе
из команды. Действия питания и команды реальной оболочки заменены
заглушками; это изоляция UI-теста, а не песочница для недоверенного кода.

CI запускает `smoke` на обычном и компактном экране с восьмью значками
трея и автоскрытием. Артефакт **rshell-ui** в GitHub Actions содержит
кадры и логи даже при ошибке. Если окружение запрещает новые Unix-сокеты,
стенд сразу скажет об этом: прогоняйте его в CI или на обычном Linux,
а не подключайте сокет реальной сессии.

В CI зависимости Cargo переиспользуются при неизменных версии компилятора,
системных библиотеках, lockfile, манифестах и workflow. Шаг **Restore Cargo
dependencies** показывает, попали ли в кэш. Сам RSHELL собирается и проходит
проверки заново; новый коммит отменяет устаревший прогон той же ветки.

[Бенчмарк нагрузки](../BENCHMARK.md) и Gridlines остаются отдельными проверками;
стенд не меняет ни их эталон, ни рабочий пакет RSHELL.
