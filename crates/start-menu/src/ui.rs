//! The Start menu: a Windows 11 style panel on a wlr-layer-shell surface.
//!
//! `Shell` lives as long as the daemon and owns the catalog and the pins; each time the menu
//! opens a new layer surface is created with a fresh `Menu` view, and it is destroyed on close.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, BoxShadow, ClickEvent, Context, Entity,
    FocusHandle, Hsla, ImageSource, KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point,
    ScrollHandle, SharedString, Size, Window, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowKind, WindowOptions, anchored, deferred, div, ease_out_quint,
    img, layer_shell::*, point, prelude::*, px, relative, rgb, rgba, svg,
};

use crate::apps::{self, AppEntry};
use crate::assets;
use crate::search::{self, SearchRow};
use crate::state::State;

// Geometry, in logical pixels.
const PANEL_W: f32 = 640.;
const PANEL_H: f32 = 720.;
const GAP_ABOVE_BAR: f32 = 12.;
const OPEN_ANIMATION: Duration = Duration::from_millis(240);
/// Kept short: the surface still holds the keyboard until it is removed.
const CLOSE_ANIMATION: Duration = Duration::from_millis(120);
/// How far the panel sits below its place when hidden.
const SLIDE: f32 = 18.;
const GRID_COLS: usize = 6;
const PIN_ROWS: usize = 2;
const TILE_H: f32 = 84.;
const ROW_H: f32 = 40.;
const SEARCH_MAX: usize = 40;
const DEFAULT_OPACITY: f32 = 0.78;

// Windows 11 dark palette.
/// The acrylic tint: Windows 11's #202020 at the configured opacity. Hyprland blurs
/// what is behind it (layer rule for namespace `rshell-start-menu`).
fn panel_bg(opacity: f32) -> Hsla {
    gpui::Rgba { r: 0x20 as f32 / 255., g: 0x20 as f32 / 255., b: 0x20 as f32 / 255., a: opacity }.into()
}
/// A darker band over the tint, so the footer reads as a separate surface.
fn footer_bg() -> Hsla {
    rgba(0x00000033).into()
}
fn stroke() -> Hsla {
    rgba(0xffffff14).into()
}
fn text1() -> Hsla {
    rgb(0xffffff).into()
}
fn text2() -> Hsla {
    rgba(0xffffffc8).into()
}
fn text3() -> Hsla {
    rgba(0xffffff8a).into()
}
fn hover_bg() -> Hsla {
    rgba(0xffffff0f).into()
}
fn press_bg() -> Hsla {
    rgba(0xffffff0a).into()
}
fn subtle_fill() -> Hsla {
    rgba(0xffffff0b).into()
}
fn accent() -> Hsla {
    rgb(0x60cdff).into()
}
fn flyout_bg() -> Hsla {
    rgba(0x2c2c2cfa).into()
}

pub struct Catalog {
    pub apps: Vec<AppEntry>,
    pub rows: Vec<SearchRow>,
    pub by_id: HashMap<String, usize>,
}

impl Catalog {
    pub fn load() -> Self {
        let mut apps = apps::load_apps();
        apps::resolve_icons(&mut apps);
        let rows = apps.iter().map(SearchRow::new).collect();
        let by_id = apps.iter().enumerate().map(|(i, a)| (a.id.clone(), i)).collect();
        Self { apps, rows, by_id }
    }

    fn empty() -> Self {
        Self { apps: Vec::new(), rows: Vec::new(), by_id: HashMap::new() }
    }
}

pub struct Shell {
    catalog: Arc<Catalog>,
    state: State,
    user: SharedString,
    /// Panel tint opacity, 0..1.
    opacity: f32,
    menu: Option<WindowHandle<Menu>>,
    opening: bool,
}

impl Shell {
    /// Re-read on every open, so edits apply without restarting the daemon.
    fn reload_config(&mut self) {
        let config = config_file();
        self.user = config
            .get("user_name")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(system_user_name)
            .into();
        self.opacity = config
            .get("opacity")
            .and_then(|v| v.as_f64())
            .map(|o| (o as f32).clamp(0.55, 1.0))
            .unwrap_or(DEFAULT_OPACITY);
    }

    pub fn new() -> Self {
        Self {
            catalog: Arc::new(Catalog::empty()),
            state: State::load(),
            user: SharedString::default(),
            opacity: DEFAULT_OPACITY,
            menu: None,
            opening: false,
        }
    }
}

/// `$XDG_CONFIG_HOME/rshell/start-menu.json`, e.g. `{"user_name": "Krimax", "opacity": 0.75}`.
fn config_file() -> serde_json::Value {
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"));
    std::fs::read_to_string(config_home.join("rshell/start-menu.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(serde_json::Value::Null)
}

/// The GECOS full name from /etc/passwd, otherwise `$USER`.
fn system_user_name() -> String {
    let user = std::env::var("USER").unwrap_or_else(|_| "user".into());
    // Prefer the GECOS full name from /etc/passwd.
    std::fs::read_to_string("/etc/passwd")
        .ok()
        .and_then(|passwd| {
            passwd.lines().find_map(|line| {
                let f: Vec<&str> = line.split(':').collect();
                (f.first() == Some(&user.as_str()))
                    .then(|| f.get(4).and_then(|g| g.split(',').next()).unwrap_or("").to_string())
            })
        })
        .filter(|n| !n.trim().is_empty())
        .unwrap_or(user)
}

/// Reloads the catalog on a background thread, then shows the menu if `then_show`.
pub fn reload_catalog(shell: &Entity<Shell>, then_show: bool, cx: &mut App) {
    let shell = shell.clone();
    let task = cx.background_spawn(async move {
        let t = std::time::Instant::now();
        let catalog = Catalog::load();
        if std::env::var_os("START_MENU_DEBUG").is_some() {
            eprintln!("catalog: {} apps in {:?}", catalog.apps.len(), t.elapsed());
        }
        catalog
    });
    cx.spawn(async move |cx| {
        let catalog = Arc::new(task.await);
        cx.update(|cx| {
            shell.update(cx, |s, cx| {
                s.catalog = catalog;
                cx.notify();
            });
            if then_show {
                show(&shell, cx);
            }
        });
    })
    .detach();
}

/// The menu window, if any, and whether it is playing its close animation.
fn current(shell: &Entity<Shell>, cx: &mut App) -> Option<(WindowHandle<Menu>, bool)> {
    let handle = shell.read(cx).menu?;
    match handle.update(cx, |menu, _, _| menu.closing) {
        Ok(closing) => Some((handle, closing)),
        Err(_) => {
            shell.update(cx, |s, _| s.menu = None);
            None
        }
    }
}

pub fn toggle(shell: &Entity<Shell>, cx: &mut App) {
    if matches!(current(shell, cx), Some((_, false))) {
        hide(shell, cx);
    } else {
        show(shell, cx);
    }
}

pub fn hide(shell: &Entity<Shell>, cx: &mut App) {
    if let Some((handle, false)) = current(shell, cx) {
        let _ = handle.update(cx, |menu, window, cx| menu.close(window, cx));
    }
}

pub fn show(shell: &Entity<Shell>, cx: &mut App) {
    match current(shell, cx) {
        Some((_, false)) => return,
        // Shown again while closing: turn the same panel around from where it is.
        Some((handle, true)) => {
            shell.update(cx, |s, _| s.reload_config());
            let _ = handle.update(cx, |menu, window, cx| menu.reopen(window, cx));
            return;
        }
        None => {}
    }
    if shell.read(cx).opening {
        return;
    }
    shell.update(cx, |s, _| {
        s.opening = true;
        s.reload_config();
    });
    // A full-screen transparent overlay (minus the bar's exclusive zone) with exclusive
    // keyboard focus: a click outside the panel closes the menu, and with Hyprland's
    // follow_mouse the pointer passing over a window cannot steal focus and close it.
    // Size 0x0 with all four anchors lets the compositor size the surface.
    let options = WindowOptions {
        titlebar: None,
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(0.), px(0.)),
            size: Size::new(px(0.), px(0.)),
        })),
        app_id: Some("rshell-start-menu".into()),
        window_background: WindowBackgroundAppearance::Transparent,
        kind: WindowKind::LayerShell(LayerShellOptions {
            namespace: "rshell-start-menu".into(),
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
            keyboard_interactivity: KeyboardInteractivity::Exclusive,
            ..Default::default()
        }),
        focus: true,
        show: true,
        is_resizable: false,
        ..Default::default()
    };
    let shell_for_view = shell.clone();
    let task = cx.open_window(options, move |window, cx| {
        cx.new(|cx| Menu::new(shell_for_view, window, cx))
    });
    let shell = shell.clone();
    cx.spawn(async move |cx| {
        let result = task.await;
        cx.update(|cx| {
            shell.update(cx, |s, _| {
                s.opening = false;
                match result {
                    Ok(handle) => s.menu = Some(handle),
                    Err(err) => eprintln!("start-menu: cannot open the layer surface: {err:#}"),
                }
            })
        });
        // Pick up newly installed or removed apps for the next frames.
        cx.update(|cx| reload_catalog(&shell, false, cx));
    })
    .detach();
}

/// The blinking text caret; a view of its own so a blink redraws only this element.
struct Caret {
    on: bool,
}

impl Caret {
    fn new(cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(530)).await;
                let alive = this.update(cx, |caret, cx| {
                    caret.on = !caret.on;
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
        Self { on: true }
    }
}

impl Render for Caret {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(1.))
            .h(px(18.))
            .bg(if self.on { text1() } else { gpui::transparent_black() })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Pinned,
    All,
}

/// One row of the scrolling home page. Rows are the direct children of the scroll
/// container, so a row index is also the `ScrollHandle` item index.
#[derive(Clone)]
enum HomeRow {
    Gap(f32),
    Header(Section),
    Hint(&'static str),
    /// Up to `GRID_COLS` app tiles (pinned apps or the "All" grid).
    Tiles(Vec<usize>),
}

impl HomeRow {
    /// The apps in a selectable row and how many columns the row is laid out in.
    fn items(&self) -> Option<(&[usize], usize)> {
        match self {
            HomeRow::Tiles(apps) => Some((apps, GRID_COLS)),
            _ => None,
        }
    }
}

fn next_item_row(rows: &[HomeRow], from: isize, step: isize) -> Option<usize> {
    let mut i = from;
    while i >= 0 && (i as usize) < rows.len() {
        if rows[i as usize].items().is_some() {
            return Some(i as usize);
        }
        i += step;
    }
    None
}

#[derive(Clone, Copy)]
enum PowerAction {
    Lock,
    Sleep,
    SignOut,
    Restart,
    Shutdown,
}

impl PowerAction {
    const ALL: [PowerAction; 5] = [Self::Lock, Self::Sleep, Self::SignOut, Self::Restart, Self::Shutdown];

    fn label(self) -> &'static str {
        match self {
            Self::Lock => "Заблокировать",
            Self::Sleep => "Спящий режим",
            Self::SignOut => "Выйти",
            Self::Restart => "Перезагрузка",
            Self::Shutdown => "Завершение работы",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Lock => assets::LOCK,
            Self::Sleep => assets::SLEEP,
            Self::SignOut => assets::SIGN_OUT,
            Self::Restart => assets::RESTART,
            Self::Shutdown => assets::POWER,
        }
    }

    fn command(self) -> Vec<String> {
        let user = std::env::var("USER").unwrap_or_default();
        let v: Vec<&str> = match self {
            Self::Lock => vec!["loginctl", "lock-session"],
            Self::Sleep => vec!["systemctl", "suspend"],
            Self::SignOut => vec!["loginctl", "terminate-user", &user],
            Self::Restart => vec!["loginctl", "reboot"],
            Self::Shutdown => vec!["loginctl", "poweroff"],
        };
        v.into_iter().map(String::from).collect()
    }
}

/// The panel's visibility, 0 hidden to 1 shown, easing from `from` to `to`. Retargeting
/// starts from the current value, so closing mid-open (or reopening mid-close) never jumps.
struct Fade {
    from: f32,
    to: f32,
    /// Set on the first frame drawn, so the window's creation time is not part of it.
    start: Option<Instant>,
    duration: Duration,
}

impl Fade {
    fn value(&self, now: Instant) -> f32 {
        let Some(start) = self.start else { return self.from };
        if self.duration.is_zero() {
            return self.to;
        }
        let t = (now.saturating_duration_since(start).as_secs_f32() / self.duration.as_secs_f32()).min(1.);
        self.from + (self.to - self.from) * ease_out_quint()(t)
    }

    fn running(&self, now: Instant) -> bool {
        self.start.is_none_or(|start| now < start + self.duration)
    }
}

fn motion_off(cx: &App) -> bool {
    cx.reduce_motion() || std::env::var_os("START_MENU_NO_ANIM").is_some()
}

pub struct Menu {
    shell: Entity<Shell>,
    focus: FocusHandle,
    caret: Entity<Caret>,
    query: String,
    results: Vec<usize>,
    /// Selected search result.
    sel: usize,
    /// Keyboard selection on the home page as (row, column); `None` until an arrow key.
    home_sel: Option<(usize, usize)>,
    scroll: ScrollHandle,
    pins_expanded: bool,
    power_open: bool,
    context_menu: Option<(usize, Point<Pixels>)>,
    was_active: bool,
    closing: bool,
    fade: Fade,
    /// Bumped on every close and reopen, so a stale close timer does nothing.
    fade_gen: u64,
}

impl Menu {
    fn new(shell: Entity<Shell>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        cx.observe_window_activation(window, |menu, window, cx| {
            if std::env::var_os("START_MENU_DEBUG").is_some() {
                eprintln!("activation: {}", window.is_window_active());
            }
            if window.is_window_active() {
                menu.was_active = true;
            } else if menu.was_active {
                menu.close(window, cx);
            }
        })
        .detach();
        cx.observe(&shell, |menu, _, cx| {
            menu.refresh_results(cx);
            cx.notify();
        })
        .detach();
        // GPUI Fast's retained mode can keep the last in-flight animation frame (panel at
        // partial opacity) when nothing else invalidates the view; repaint once it ends.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(OPEN_ANIMATION + Duration::from_millis(40)).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        // Development aid for screenshots: START_MENU_PREVIEW=power|context.
        let preview = std::env::var("START_MENU_PREVIEW").unwrap_or_default();
        Self {
            power_open: preview == "power",
            context_menu: (preview == "context").then(|| (0, point(px(1100.), px(860.)))),
            shell,
            focus,
            caret: cx.new(Caret::new),
            query: String::new(),
            results: Vec::new(),
            sel: 0,
            home_sel: None,
            scroll: ScrollHandle::new(),
            pins_expanded: false,
            was_active: false,
            closing: false,
            fade: Fade {
                from: 0.,
                to: 1.,
                start: None,
                duration: if motion_off(cx) { Duration::ZERO } else { OPEN_ANIMATION },
            },
            fade_gen: 0,
        }
    }

    fn catalog(&self, cx: &App) -> Arc<Catalog> {
        self.shell.read(cx).catalog.clone()
    }

    /// Eases the panel toward `to`. The duration is scaled by the distance left, so a
    /// reversal mid-way takes only as long as the way back.
    fn fade_to(&mut self, to: f32, full: Duration, cx: &mut Context<Self>) -> Duration {
        let now = Instant::now();
        let from = self.fade.value(now);
        let duration = if motion_off(cx) { Duration::ZERO } else { full.mul_f32((to - from).abs()) };
        self.fade = Fade { from, to, start: Some(now), duration };
        self.fade_gen += 1;
        cx.notify();
        duration
    }

    /// Fades the panel out, then destroys the surface. Pointer input passes through at
    /// once; the keyboard stays with the surface until it is gone (the layer-shell
    /// interactivity cannot be changed from GPUI), and keys are ignored meanwhile.
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.closing = true;
        window.set_input_region(Some(&[]));
        let duration = self.fade_to(0., CLOSE_ANIMATION, cx);
        let generation = self.fade_gen;
        cx.spawn_in(window, async move |this, cx| {
            if !duration.is_zero() {
                cx.background_executor().timer(duration).await;
            }
            let _ = this.update_in(cx, |menu, window, cx| {
                if menu.closing && menu.fade_gen == generation {
                    menu.remove(window, cx);
                }
            });
        })
        .detach();
    }

    fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let me = window.window_handle().downcast::<Menu>();
        window.remove_window();
        let shell = self.shell.clone();
        cx.defer(move |cx| {
            shell.update(cx, |s, _| {
                if s.menu == me {
                    s.menu = None;
                }
            })
        });
    }

    /// Cancels a close in progress: the panel comes back from wherever it faded to.
    fn reopen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.closing {
            return;
        }
        self.closing = false;
        window.set_input_region(None);
        window.focus(&self.focus, cx);
        self.fade_to(1., OPEN_ANIMATION, cx);
    }

    fn refresh_results(&mut self, cx: &App) {
        let catalog = self.catalog(cx);
        self.results = search::search(&catalog.rows, &self.query);
        self.results.truncate(SEARCH_MAX);
    }

    fn set_query(&mut self, query: String, cx: &mut Context<Self>) {
        self.query = query;
        self.sel = 0;
        self.power_open = false;
        self.context_menu = None;
        self.refresh_results(cx);
        cx.notify();
    }

    fn pinned(&self, cx: &App) -> Vec<usize> {
        let shell = self.shell.read(cx);
        shell
            .state
            .pinned
            .iter()
            .filter_map(|id| shell.catalog.by_id.get(id).copied())
            .collect()
    }

    /// The home page as one continuous list: pinned, then every app.
    fn home_rows(&self, cx: &App) -> Vec<HomeRow> {
        let catalog = self.catalog(cx);
        let pinned = self.pinned(cx);
        let mut rows = vec![HomeRow::Gap(18.), HomeRow::Header(Section::Pinned)];
        if pinned.is_empty() {
            rows.push(HomeRow::Hint("Щёлкните приложение правой кнопкой мыши, чтобы закрепить его здесь."));
        } else {
            let shown = if self.pins_expanded { pinned.len() } else { pinned.len().min(GRID_COLS * PIN_ROWS) };
            rows.extend(pinned[..shown].chunks(GRID_COLS).map(|c| HomeRow::Tiles(c.to_vec())));
        }
        rows.push(HomeRow::Gap(14.));
        rows.push(HomeRow::Header(Section::All));
        let all: Vec<usize> = (0..catalog.apps.len()).collect();
        rows.extend(all.chunks(GRID_COLS).map(|c| HomeRow::Tiles(c.to_vec())));
        rows.push(HomeRow::Gap(16.));
        rows
    }

    fn all_header_row(rows: &[HomeRow]) -> Option<usize> {
        rows.iter().position(|r| matches!(r, HomeRow::Header(Section::All)))
    }

    fn launch(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let catalog = self.catalog(cx);
        let Some(app) = catalog.apps.get(index) else { return };
        apps::launch(app);
        let id = app.id.clone();
        self.shell.update(cx, |s, _| {
            s.state.record_launch(&id);
            s.state.save();
        });
        self.close(window, cx);
    }

    fn toggle_pin(&mut self, index: usize, cx: &mut Context<Self>) {
        let catalog = self.catalog(cx);
        let Some(app) = catalog.apps.get(index) else { return };
        let id = app.id.clone();
        self.shell.update(cx, |s, cx| {
            s.state.toggle_pin(&id);
            s.state.save();
            cx.notify();
        });
        self.context_menu = None;
        self.home_sel = None;
        cx.notify();
    }

    fn run_power(&mut self, action: PowerAction, window: &mut Window, cx: &mut Context<Self>) {
        apps::spawn_scoped("start-menu-power", &action.command(), None);
        self.close(window, cx);
    }

    /// The app the keyboard selection points at, if any.
    fn selected_app(&self, cx: &App) -> Option<usize> {
        if !self.query.is_empty() {
            return self.results.get(self.sel).copied();
        }
        let (r, c) = self.home_sel?;
        let rows = self.home_rows(cx);
        rows.get(r)?.items()?.0.get(c).copied()
    }

    fn move_selection(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.query.is_empty() {
            let n = self.results.len();
            if n == 0 {
                return;
            }
            self.sel = match key {
                "up" => self.sel.saturating_sub(1),
                "down" => (self.sel + 1).min(n - 1),
                "pageup" => self.sel.saturating_sub(8),
                "pagedown" => (self.sel + 8).min(n - 1),
                _ => self.sel,
            };
            return;
        }

        let rows = self.home_rows(cx);
        let current = self
            .home_sel
            .filter(|(r, c)| rows.get(*r).and_then(HomeRow::items).is_some_and(|(items, _)| *c < items.len()));
        let Some((r, c)) = current else {
            self.home_sel = next_item_row(&rows, 0, 1).map(|r| (r, 0));
            self.scroll.set_offset(point(px(0.), px(0.)));
            return;
        };
        let (items, cols) = rows[r].items().unwrap();
        let vertical = |row: usize, step: isize, times: usize| {
            let mut target = row;
            for _ in 0..times {
                match next_item_row(&rows, target as isize + step, step) {
                    Some(t) => target = t,
                    None => break,
                }
            }
            target
        };
        let (nr, nc) = match key {
            "left" if c > 0 => (r, c - 1),
            "left" => match next_item_row(&rows, r as isize - 1, -1) {
                Some(p) => (p, rows[p].items().unwrap().0.len() - 1),
                None => (r, c),
            },
            "right" if c + 1 < items.len() => (r, c + 1),
            "right" => match next_item_row(&rows, r as isize + 1, 1) {
                Some(n) => (n, 0),
                None => (r, c),
            },
            "up" | "down" | "pageup" | "pagedown" => {
                let (step, times) = match key {
                    "up" => (-1, 1),
                    "down" => (1, 1),
                    "pageup" => (-1, 5),
                    _ => (1, 5),
                };
                let t = vertical(r, step, times);
                // Keep the horizontal position when moving between 6- and 2-column rows.
                let (titems, tcols) = rows[t].items().unwrap();
                let frac = (c as f32 + 0.5) / cols as f32;
                (t, ((frac * tcols as f32) as usize).min(titems.len() - 1))
            }
            _ => (r, c),
        };
        self.home_sel = Some((nr, nc));
        // Show the section header too when entering a section's first row.
        let first_in_section = nr > 0 && matches!(rows[nr - 1], HomeRow::Header(_));
        if first_in_section && next_item_row(&rows, 0, 1) == Some(nr) {
            self.scroll.set_offset(point(px(0.), px(0.)));
        } else {
            self.scroll.scroll_to_item(if first_in_section && key == "up" { nr - 1 } else { nr });
        }
    }

    /// Tab: jump to "All", and back to the top.
    fn jump_to_all(&mut self, cx: &mut Context<Self>) {
        let rows = self.home_rows(cx);
        let Some(all) = Self::all_header_row(&rows) else { return };
        let at_all = self
            .scroll
            .bounds_for_item(all)
            .is_some_and(|b| (b.top() - self.scroll.bounds().top()).abs() < px(2.));
        if at_all {
            self.scroll.set_offset(point(px(0.), px(0.)));
        } else {
            self.scroll.scroll_to_top_of_item(all);
        }
        self.home_sel = None;
        cx.notify();
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        let ks = &ev.keystroke;
        let m = ks.modifiers;
        match ks.key.as_str() {
            "escape" => {
                if self.context_menu.take().is_some() || std::mem::take(&mut self.power_open) {
                } else if !self.query.is_empty() {
                    self.set_query(String::new(), cx);
                } else {
                    self.close(window, cx);
                    return;
                }
            }
            "enter" => {
                if let Some(i) = self.selected_app(cx) {
                    self.launch(i, window, cx);
                    return;
                }
            }
            "backspace" => {
                let mut q = self.query.clone();
                if m.control {
                    q.clear();
                } else {
                    q.pop();
                }
                self.set_query(q, cx);
            }
            "up" | "down" | "left" | "right" | "pageup" | "pagedown" => {
                self.move_selection(&ks.key, cx);
            }
            "home" if self.query.is_empty() => {
                self.scroll.set_offset(point(px(0.), px(0.)));
                self.home_sel = None;
            }
            "end" if self.query.is_empty() => {
                self.scroll.scroll_to_bottom();
                self.home_sel = None;
            }
            "tab" if self.query.is_empty() => self.jump_to_all(cx),
            _ => {
                if m.control || m.alt || m.platform || m.function {
                    return;
                }
                let typed = if ks.key == "space" {
                    Some(" ".to_string())
                } else {
                    ks.key_char.clone().filter(|c| !c.chars().any(char::is_control))
                };
                if let Some(text) = typed {
                    if text == " " && self.query.is_empty() {
                        return;
                    }
                    let q = format!("{}{}", self.query, text);
                    self.set_query(q, cx);
                }
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    // ---------- rendering ----------

    fn app_icon(app: &AppEntry, size: f32) -> AnyElement {
        match &app.icon_path {
            Some(path) => img(ImageSource::from(path.clone()))
                .size(px(size))
                .flex_none()
                .into_any_element(),
            None => svg()
                .path(assets::APP)
                .size(px(size))
                .flex_none()
                .text_color(text2())
                .into_any_element(),
        }
    }

    /// Right click opens the context menu for app `index`.
    fn context_listener(
        index: usize,
        cx: &mut Context<Self>,
    ) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
        cx.listener(move |menu: &mut Menu, ev: &MouseDownEvent, _, cx| {
            menu.power_open = false;
            menu.context_menu = Some((index, ev.position));
            cx.stop_propagation();
            cx.notify();
        })
    }

    fn launch_listener(
        index: usize,
        cx: &mut Context<Self>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        cx.listener(move |menu: &mut Menu, _: &ClickEvent, window, cx| menu.launch(index, window, cx))
    }

    fn render_search_box(&self) -> AnyElement {
        let text: AnyElement = if self.query.is_empty() {
            div()
                .flex()
                .items_center()
                .child(self.caret.clone())
                .child(div().ml(px(1.)).text_color(text3()).child("Поиск приложений"))
                .into_any_element()
        } else {
            div()
                .flex()
                .items_center()
                .min_w_0()
                .child(div().text_color(text1()).whitespace_nowrap().child(self.query.clone()))
                .child(self.caret.clone())
                .into_any_element()
        };
        div()
            .mx(px(32.))
            .mt(px(28.))
            .h(px(36.))
            .px(px(14.))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .rounded_full()
            .bg(rgba(0x0000003a))
            .border_1()
            .border_color(rgba(0xffffff1a))
            .text_size(px(14.))
            .child(svg().path(assets::SEARCH).size(px(16.)).flex_none().text_color(text2()))
            .child(text)
            .into_any_element()
    }

    fn pill_button(
        id: &'static str,
        label: &'static str,
        icon: &'static str,
        icon_first: bool,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let icon_el = svg().path(icon).size(px(12.)).text_color(text2());
        let mut el = div()
            .id(id)
            .h(px(24.))
            .px(px(10.))
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(px(4.))
            .bg(subtle_fill())
            .border_1()
            .border_color(rgba(0xffffff0d))
            .text_size(px(12.))
            .hover(|s| s.bg(rgba(0xffffff15)))
            .active(|s| s.bg(press_bg()))
            .on_click(on_click);
        if icon_first {
            el = el.child(icon_el).child(label);
        } else {
            el = el.child(label).child(icon_el);
        }
        el.into_any_element()
    }

    fn focus_ring(selected: bool) -> Hsla {
        if selected { rgba(0xffffffe0).into() } else { gpui::transparent_black() }
    }

    fn tile(&self, r: usize, c: usize, i: usize, app: &AppEntry, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.home_sel == Some((r, c));
        div()
            .id(("tile", r * GRID_COLS + c))
            .w(relative(1. / GRID_COLS as f32))
            .h(px(TILE_H))
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .pt(px(14.))
            .gap(px(8.))
            .rounded(px(4.))
            .border_2()
            .border_color(Self::focus_ring(selected))
            .when(selected, |d| d.bg(hover_bg()))
            .hover(|s| s.bg(hover_bg()))
            .active(|s| s.bg(press_bg()).opacity(0.85))
            .on_click(Self::launch_listener(i, cx))
            .on_mouse_down(MouseButton::Right, Self::context_listener(i, cx))
            .child(Self::app_icon(app, 32.))
            .child(
                div()
                    .w_full()
                    .px(px(6.))
                    .text_size(px(12.))
                    .text_center()
                    .text_color(text1())
                    .truncate()
                    .child(app.name.clone()),
            )
            .into_any_element()
    }

    /// One scroll surface, like the 2025 Windows 11 Start: pinned, then all apps.
    fn render_home(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let catalog = self.catalog(cx);
        let rows = self.home_rows(cx);
        let n_pinned = self.pinned(cx).len();
        let n_apps = catalog.apps.len();

        let mut children: Vec<AnyElement> = Vec::with_capacity(rows.len());
        for (r, row) in rows.iter().enumerate() {
            let el = match row {
                HomeRow::Gap(h) => div().h(px(*h)).flex_none().into_any_element(),
                HomeRow::Hint(text) => div()
                    .px(px(52.))
                    .py(px(10.))
                    .flex_none()
                    .text_size(px(12.))
                    .text_color(text3())
                    .child(*text)
                    .into_any_element(),
                HomeRow::Header(section) => {
                    let (title, button): (&'static str, Option<AnyElement>) = match section {
                        Section::Pinned => (
                            "Закреплённые",
                            (n_pinned > GRID_COLS * PIN_ROWS).then(|| {
                                let expanded = self.pins_expanded;
                                Self::pill_button(
                                    "pins-more",
                                    if expanded { "Свернуть" } else { "Показать все" },
                                    if expanded { assets::CHEVRON_UP } else { assets::CHEVRON_DOWN },
                                    false,
                                    cx.listener(|menu, _, _, cx| {
                                        menu.pins_expanded = !menu.pins_expanded;
                                        menu.home_sel = None;
                                        cx.notify();
                                    }),
                                )
                            }),
                        ),
                        Section::All => ("Все", None),
                    };
                    let count = (*section == Section::All)
                        .then(|| div().text_size(px(12.)).text_color(text3()).child(format!("{n_apps}")));
                    div()
                        .px(px(52.))
                        .h(px(32.))
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .items_baseline()
                                .gap(px(8.))
                                .child(div().text_size(px(14.)).font_weight(gpui::FontWeight::SEMIBOLD).child(title))
                                .children(count),
                        )
                        .children(button)
                        .into_any_element()
                }
                HomeRow::Tiles(apps) => div()
                    .mx(px(32.))
                    .flex()
                    .flex_none()
                    .children(
                        apps.iter()
                            .enumerate()
                            .map(|(c, &i)| self.tile(r, c, i, &catalog.apps[i], cx)),
                    )
                    .into_any_element(),
            };
            children.push(el);
        }

        div()
            .id("home-scroll")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .children(children)
            .into_any_element()
    }

    fn render_search(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let catalog = self.catalog(cx);
        if self.results.is_empty() {
            return div()
                .flex_1()
                .px(px(52.))
                .pt(px(28.))
                .text_size(px(13.))
                .text_color(text2())
                .child(format!("Ничего не найдено по запросу «{}»", self.query.trim()))
                .into_any_element();
        }
        let sel = self.sel.min(self.results.len() - 1);
        let best = self.results[0];

        let row = |pos: usize, i: usize, big: bool, cx: &mut Context<Self>| {
            let app = &catalog.apps[i];
            let selected = pos == sel;
            div()
                .id(("result", pos))
                .relative()
                .h(px(if big { 64. } else { ROW_H }))
                .px(px(12.))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(12.))
                .rounded(px(4.))
                .when(selected, |d| d.bg(rgba(0xffffff12)))
                .hover(|s| s.bg(hover_bg()))
                .active(|s| s.bg(press_bg()))
                .on_click(Self::launch_listener(i, cx))
                .on_mouse_down(MouseButton::Right, Self::context_listener(i, cx))
                .when(selected, |d| {
                    d.child(
                        div()
                            .absolute()
                            .left(px(0.))
                            .top(px(if big { 22. } else { 12. }))
                            .w(px(3.))
                            .h(px(16.))
                            .rounded_full()
                            .bg(accent()),
                    )
                })
                .child(Self::app_icon(app, if big { 32. } else { 24. }))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(px(if big { 14. } else { 13. }))
                                .when(big, |d| d.font_weight(gpui::FontWeight::SEMIBOLD))
                                .truncate()
                                .child(app.name.clone()),
                        )
                        .when(big, |d| {
                            d.child(div().text_size(px(12.)).text_color(text3()).child("Приложение"))
                        }),
                )
        };

        let caption = |text: &'static str| {
            div()
                .px(px(12.))
                .pt(px(10.))
                .pb(px(6.))
                .text_size(px(12.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(text2())
                .child(text)
        };

        let rest: Vec<_> = self.results[1..]
            .iter()
            .enumerate()
            .map(|(k, &i)| row(k + 1, i, false, cx))
            .collect();
        let left = div()
            .id("results")
            .w(px(272.))
            .flex_none()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .child(caption("Лучшее соответствие"))
            .child(row(0, best, true, cx))
            .when(!rest.is_empty(), |d| d.child(caption("Приложения")).children(rest));

        let chosen = self.results[sel];
        let app = &catalog.apps[chosen];
        let pinned = self.shell.read(cx).state.is_pinned(&app.id);
        let action = |id: &'static str, icon: &'static str, label: &'static str| {
            div()
                .id(id)
                .h(px(36.))
                .px(px(12.))
                .flex()
                .items_center()
                .gap(px(12.))
                .rounded(px(4.))
                .text_size(px(13.))
                .hover(|s| s.bg(hover_bg()))
                .active(|s| s.bg(press_bg()))
                .child(svg().path(icon).size(px(16.)).text_color(accent()))
                .child(label)
        };
        let preview = div()
            .flex_1()
            .flex()
            .flex_col()
            .rounded(px(8.))
            .bg(subtle_fill())
            .border_1()
            .border_color(rgba(0xffffff0a))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .pt(px(28.))
                    .pb(px(20.))
                    .gap(px(10.))
                    .child(Self::app_icon(app, 64.))
                    .child(
                        div()
                            .px(px(16.))
                            .text_size(px(18.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_center()
                            .child(app.name.clone()),
                    )
                    .child(div().text_size(px(12.)).text_color(text3()).child("Приложение")),
            )
            .child(div().mx(px(16.)).h(px(1.)).bg(stroke()))
            .child(
                div()
                    .p(px(8.))
                    .flex()
                    .flex_col()
                    .child(action("open", assets::OPEN, "Открыть").on_click(Self::launch_listener(chosen, cx)))
                    .child(
                        action(
                            "pin",
                            if pinned { assets::UNPIN } else { assets::PIN },
                            if pinned { "Открепить от начального экрана" } else { "Закрепить на начальном экране" },
                        )
                        .on_click(cx.listener(move |menu, _, _, cx| menu.toggle_pin(chosen, cx))),
                    ),
            )
            .when_some(app.comment.clone(), |d, comment| {
                d.child(
                    div()
                        .px(px(20.))
                        .pt(px(8.))
                        .text_size(px(12.))
                        .text_color(text3())
                        .line_clamp(3)
                        .child(comment),
                )
            });

        div()
            .flex()
            .flex_1()
            .min_h_0()
            .gap(px(12.))
            .px(px(32.))
            .pt(px(16.))
            .pb(px(16.))
            .child(left)
            .child(preview)
            .into_any_element()
    }

    fn render_footer(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let user = self.shell.read(cx).user.clone();
        let initial: String = user.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
        div()
            .h(px(64.))
            .flex_none()
            .px(px(52.))
            .flex()
            .items_center()
            .justify_between()
            .bg(footer_bg())
            .border_t_1()
            .border_color(stroke())
            .child(
                div()
                    .id("user")
                    .h(px(40.))
                    .ml(px(-12.))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .rounded(px(4.))
                    .hover(|s| s.bg(hover_bg()))
                    .child(
                        div()
                            .size(px(32.))
                            .rounded_full()
                            .bg(rgb(0x3a6f8f))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(14.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(initial),
                    )
                    .child(div().text_size(px(12.)).child(user)),
            )
            .child(
                div()
                    .id("power")
                    .size(px(40.))
                    .mr(px(-12.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .when(self.power_open, |d| d.bg(hover_bg()))
                    .hover(|s| s.bg(hover_bg()))
                    .active(|s| s.bg(press_bg()))
                    .on_click(cx.listener(|menu, _, _, cx| {
                        menu.power_open = !menu.power_open;
                        menu.context_menu = None;
                        cx.notify();
                    }))
                    .child(svg().path(assets::POWER).size(px(16.)).text_color(text1())),
            )
            .into_any_element()
    }

    fn flyout() -> gpui::Stateful<gpui::Div> {
        div()
            .id("flyout")
            .occlude()
            .py(px(4.))
            .flex()
            .flex_col()
            .rounded(px(8.))
            .bg(flyout_bg())
            .border_1()
            .border_color(rgba(0xffffff17))
            .shadow(vec![BoxShadow {
                color: rgba(0x00000066).into(),
                offset: point(px(0.), px(8.)),
                blur_radius: px(16.),
                spread_radius: px(0.),
                inset: false,
            }])
            .text_size(px(13.))
    }

    fn flyout_item(id: impl Into<gpui::ElementId>, icon: &'static str, label: &'static str) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .mx(px(4.))
            .h(px(34.))
            .px(px(12.))
            .flex()
            .items_center()
            .gap(px(12.))
            .rounded(px(4.))
            .hover(|s| s.bg(hover_bg()))
            .active(|s| s.bg(press_bg()))
            .child(svg().path(icon).size(px(16.)).text_color(text1()))
            .child(label)
    }

    fn render_power_flyout(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let items = PowerAction::ALL.into_iter().enumerate().map(|(k, action)| {
            Self::flyout_item(("power-action", k), action.icon(), action.label())
                .on_click(cx.listener(move |menu, _, window, cx| menu.run_power(action, window, cx)))
        });
        div()
            .absolute()
            .right(px(40.))
            .bottom(px(60.))
            .w(px(220.))
            .child(
                Self::flyout()
                    .on_mouse_down_out(cx.listener(|menu, _, _, cx| {
                        menu.power_open = false;
                        cx.notify();
                    }))
                    .children(items),
            )
            .into_any_element()
    }

    fn render_context_menu(
        &mut self,
        index: usize,
        position: Point<Pixels>,
        shown: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let catalog = self.catalog(cx);
        let pinned = catalog
            .apps
            .get(index)
            .is_some_and(|a| self.shell.read(cx).state.is_pinned(&a.id));
        deferred(
            anchored().position(position).snap_to_window().child(
                div().w(px(260.)).opacity(shown).child(
                    Self::flyout()
                        .on_mouse_down_out(cx.listener(|menu, _, _, cx| {
                            menu.context_menu = None;
                            cx.notify();
                        }))
                        .child(
                            Self::flyout_item("ctx-open", assets::OPEN, "Открыть")
                                .on_click(Self::launch_listener(index, cx)),
                        )
                        .child(
                            Self::flyout_item(
                                "ctx-pin",
                                if pinned { assets::UNPIN } else { assets::PIN },
                                if pinned { "Открепить от начального экрана" } else { "Закрепить на начальном экране" },
                            )
                            .on_click(cx.listener(move |menu, _, _, cx| menu.toggle_pin(index, cx))),
                        ),
                ),
            ),
        )
        .with_priority(1)
        .into_any_element()
    }
}

impl Render for Menu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        self.fade.start.get_or_insert(now);
        let shown = self.fade.value(now);
        if self.fade.running(now) {
            window.request_animation_frame();
        }

        let body: AnyElement = if !self.query.is_empty() {
            self.render_search(cx).into_any_element()
        } else {
            self.render_home(cx).into_any_element()
        };
        let power = self.power_open.then(|| self.render_power_flyout(cx));
        let context = self
            .context_menu
            .map(|(index, position)| self.render_context_menu(index, position, shown, cx));

        let panel = div()
            .relative()
            .w(px(PANEL_W))
            .h(px(PANEL_H))
            .flex()
            .flex_col()
            .rounded(px(8.))
            .bg(panel_bg(self.shell.read(cx).opacity))
            .border_1()
            .border_color(stroke())
            .shadow(vec![
                BoxShadow {
                    color: rgba(0x00000073).into(),
                    offset: point(px(0.), px(8.)),
                    blur_radius: px(22.),
                    spread_radius: px(0.),
                    inset: false,
                },
            ])
            .overflow_hidden()
            .on_mouse_down_out(cx.listener(|menu, ev: &MouseDownEvent, window, cx| {
                if std::env::var_os("START_MENU_DEBUG").is_some() {
                    eprintln!("mouse down outside panel at {:?} (window pos {:?})", ev.position, window.mouse_position());
                }
                // The first click outside only dismisses an open context menu.
                if menu.context_menu.is_none() {
                    menu.close(window, cx);
                }
            }))
            .child(self.render_search_box())
            .child(body)
            .child(self.render_footer(cx))
            .children(power)
            // Windows 11 "slide up and fade in" (240 ms); closing runs the same path back
            // down in 120 ms. Both decelerate, so the close is mostly gone in ~40 ms.
            .opacity(shown)
            .top(px((1. - shown) * SLIDE));

        div()
            .id("root")
            .track_focus(&self.focus)
            .key_context("StartMenu")
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_move(cx.listener(|menu, _, _, cx| {
                if menu.home_sel.is_some() && menu.query.is_empty() {
                    menu.home_sel = None;
                    cx.notify();
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_end()
            .pb(px(GAP_ABOVE_BAR))
            .font_family("Noto Sans")
            .text_color(text1())
            .child(panel)
            .children(context)
    }
}
