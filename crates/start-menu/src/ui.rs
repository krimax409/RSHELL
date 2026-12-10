//! The Start menu: a Windows 11 style panel on a wlr-layer-shell surface.
//!
//! `Shell` lives as long as the daemon and owns the catalog and the pins; each time the menu
//! opens a new layer surface is created with a fresh `Menu` view, and it is destroyed on close.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, App, Bounds, BoxShadow, ClickEvent, Context, Entity,
    FocusHandle, Hsla, ImageSource, KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point,
    ScrollStrategy, SharedString, Size, UniformListScrollHandle, Window, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowKind, WindowOptions, anchored, deferred, div, ease_out_quint,
    img, layer_shell::*, point, prelude::*, px, relative, rgb, rgba, svg, uniform_list,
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
const GRID_COLS: usize = 6;
const GRID_ROWS: usize = 3;
const TILE_H: f32 = 84.;
const REC_COLS: usize = 2;
const REC_MAX: usize = 6;
const ROW_H: f32 = 40.;
const SEARCH_MAX: usize = 40;

// Windows 11 dark palette.
fn panel_bg() -> Hsla {
    rgba(0x202020ff).into()
}
fn footer_bg() -> Hsla {
    rgba(0x1b1b1bf5).into()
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
    menu: Option<WindowHandle<Menu>>,
    opening: bool,
}

impl Shell {
    pub fn new() -> Self {
        Self {
            catalog: Arc::new(Catalog::empty()),
            state: State::load(),
            user: user_name().into(),
            menu: None,
            opening: false,
        }
    }
}

/// `$XDG_CONFIG_HOME/rshell/start-menu.json` may set `{"user_name": "..."}`;
/// otherwise the GECOS full name, otherwise `$USER`.
fn user_name() -> String {
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"));
    let configured = std::fs::read_to_string(config_home.join("rshell/start-menu.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("user_name")?.as_str().map(String::from))
        .filter(|n| !n.trim().is_empty());
    if let Some(name) = configured {
        return name;
    }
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

fn is_open(shell: &Entity<Shell>, cx: &mut App) -> bool {
    let Some(handle) = shell.read(cx).menu else { return false };
    let alive = handle.update(cx, |menu, _, _| !menu.closing).unwrap_or(false);
    if !alive {
        shell.update(cx, |s, _| s.menu = None);
    }
    alive
}

pub fn toggle(shell: &Entity<Shell>, cx: &mut App) {
    if is_open(shell, cx) {
        hide(shell, cx);
    } else {
        show(shell, cx);
    }
}

pub fn hide(shell: &Entity<Shell>, cx: &mut App) {
    if let Some(handle) = shell.update(cx, |s, _| s.menu.take()) {
        let _ = handle.update(cx, |menu, window, cx| menu.close(window, cx));
    }
}

pub fn show(shell: &Entity<Shell>, cx: &mut App) {
    if is_open(shell, cx) || shell.read(cx).opening {
        return;
    }
    shell.update(cx, |s, _| s.opening = true);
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
enum Page {
    Home,
    AllApps,
}

#[derive(Clone, Copy)]
enum AllRow {
    Letter(char),
    App(usize),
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

pub struct Menu {
    shell: Entity<Shell>,
    focus: FocusHandle,
    caret: Entity<Caret>,
    query: String,
    results: Vec<usize>,
    page: Page,
    /// Keyboard selection in the current page; shown only after arrow keys were used.
    sel: usize,
    keyboard_nav: bool,
    all_rows: Vec<AllRow>,
    all_scroll: UniformListScrollHandle,
    power_open: bool,
    context_menu: Option<(usize, Point<Pixels>)>,
    was_active: bool,
    closing: bool,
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
            page: Page::Home,
            sel: 0,
            keyboard_nav: false,
            all_rows: Vec::new(),
            all_scroll: UniformListScrollHandle::new(),
            was_active: false,
            closing: false,
        }
    }

    fn catalog(&self, cx: &App) -> Arc<Catalog> {
        self.shell.read(cx).catalog.clone()
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.closing = true;
        window.remove_window();
        let shell = self.shell.clone();
        cx.defer(move |cx| shell.update(cx, |s, _| s.menu = None));
    }

    fn refresh_results(&mut self, cx: &App) {
        let catalog = self.catalog(cx);
        self.results = search::search(&catalog.rows, &self.query);
        self.results.truncate(SEARCH_MAX);
        if self.page == Page::AllApps {
            self.build_all_rows(&catalog);
        }
    }

    fn set_query(&mut self, query: String, cx: &mut Context<Self>) {
        self.query = query;
        self.sel = 0;
        self.power_open = false;
        self.context_menu = None;
        self.refresh_results(cx);
        cx.notify();
    }

    fn build_all_rows(&mut self, catalog: &Catalog) {
        self.all_rows.clear();
        let mut letter = None;
        for (i, app) in catalog.apps.iter().enumerate() {
            let first = app
                .name
                .chars()
                .next()
                .map(|c| if c.is_alphabetic() { c.to_uppercase().next().unwrap_or(c) } else { '#' })
                .unwrap_or('#');
            if letter != Some(first) {
                letter = Some(first);
                self.all_rows.push(AllRow::Letter(first));
            }
            self.all_rows.push(AllRow::App(i));
        }
    }

    fn set_page(&mut self, page: Page, cx: &mut Context<Self>) {
        self.page = page;
        self.sel = 0;
        self.power_open = false;
        if page == Page::AllApps {
            let catalog = self.catalog(cx);
            self.build_all_rows(&catalog);
            self.sel = self.first_app_row(0, 1).unwrap_or(0);
            self.all_scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        cx.notify();
    }

    /// Next row index that holds an app, scanning from `from` in direction `step`.
    fn first_app_row(&self, from: usize, step: isize) -> Option<usize> {
        let mut i = from as isize;
        while i >= 0 && (i as usize) < self.all_rows.len() {
            if matches!(self.all_rows[i as usize], AllRow::App(_)) {
                return Some(i as usize);
            }
            i += step;
        }
        None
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

    fn recommended(&self, cx: &App) -> Vec<usize> {
        let shell = self.shell.read(cx);
        shell
            .state
            .recent
            .iter()
            .filter_map(|id| shell.catalog.by_id.get(id).copied())
            .take(REC_MAX)
            .collect()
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
        match self.page {
            Page::AllApps => match self.all_rows.get(self.sel) {
                Some(AllRow::App(i)) => Some(*i),
                _ => None,
            },
            Page::Home => {
                if !self.keyboard_nav {
                    return None;
                }
                let pinned = self.pinned(cx);
                let rec = self.recommended(cx);
                pinned.iter().chain(rec.iter()).nth(self.sel).copied()
            }
        }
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
                _ => self.sel,
            };
            return;
        }
        match self.page {
            Page::AllApps => {
                let next = match key {
                    "up" => self.sel.checked_sub(1).and_then(|i| self.first_app_row(i, -1)),
                    "down" => self.first_app_row(self.sel + 1, 1),
                    "pageup" => self.first_app_row(self.sel.saturating_sub(10), 1),
                    "pagedown" => self
                        .first_app_row((self.sel + 10).min(self.all_rows.len().saturating_sub(1)), -1),
                    _ => None,
                };
                self.keyboard_nav = true;
                if let Some(i) = next {
                    self.sel = i;
                    self.all_scroll.scroll_to_item(i, ScrollStrategy::Center);
                }
            }
            Page::Home => {
                let n_pin = self.pinned(cx).len().min(GRID_COLS * GRID_ROWS);
                let n_rec = self.recommended(cx).len();
                let total = n_pin + n_rec;
                if total == 0 {
                    return;
                }
                if !self.keyboard_nav {
                    self.keyboard_nav = true;
                    self.sel = 0;
                    return;
                }
                let s = self.sel;
                let in_pins = s < n_pin;
                self.sel = match key {
                    "left" => s.saturating_sub(1),
                    "right" => (s + 1).min(total - 1),
                    "down" if in_pins && s + GRID_COLS < n_pin => s + GRID_COLS,
                    "down" if in_pins && n_rec > 0 => n_pin + ((s % GRID_COLS) * REC_COLS / GRID_COLS).min(n_rec - 1),
                    "down" if !in_pins && s + REC_COLS < total => s + REC_COLS,
                    "up" if !in_pins && s >= n_pin + REC_COLS => s - REC_COLS,
                    "up" if !in_pins && n_pin > 0 => {
                        let col = (s - n_pin) % REC_COLS * GRID_COLS / REC_COLS;
                        let last_row = (n_pin - 1) / GRID_COLS * GRID_COLS;
                        (last_row + col).min(n_pin - 1)
                    }
                    "up" if in_pins && s >= GRID_COLS => s - GRID_COLS,
                    _ => s,
                };
            }
        }
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        let m = ks.modifiers;
        match ks.key.as_str() {
            "escape" => {
                if self.context_menu.take().is_some() || std::mem::take(&mut self.power_open) {
                } else if !self.query.is_empty() {
                    self.set_query(String::new(), cx);
                } else if self.page == Page::AllApps {
                    self.set_page(Page::Home, cx);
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
            "tab" if self.query.is_empty() => {
                let next = if self.page == Page::Home { Page::AllApps } else { Page::Home };
                self.set_page(next, cx);
            }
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
            .bg(rgba(0x1c1c1cff))
            .border_1()
            .border_color(rgba(0xffffff1a))
            .text_size(px(14.))
            .child(svg().path(assets::SEARCH).size(px(16.)).flex_none().text_color(text2()))
            .child(text)
            .into_any_element()
    }

    fn section_header(
        title: &'static str,
        button: Option<(&'static str, bool, AnyElement)>,
    ) -> impl IntoElement {
        div()
            .px(px(52.))
            .h(px(32.))
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .child(div().text_size(px(14.)).font_weight(gpui::FontWeight::SEMIBOLD).child(title))
            .children(button.map(|(_, _, el)| el))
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

    fn render_home(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let catalog = self.catalog(cx);
        let pinned = self.pinned(cx);
        let recommended = self.recommended(cx);
        let sel = if self.keyboard_nav { Some(self.sel) } else { None };
        let n_pin_visible = pinned.len().min(GRID_COLS * GRID_ROWS);

        let all_apps = Self::pill_button(
            "all-apps",
            "Все приложения",
            assets::CHEVRON_RIGHT,
            false,
            cx.listener(|menu, _, _, cx| menu.set_page(Page::AllApps, cx)),
        );

        let mut tiles: Vec<_> = pinned.iter().enumerate().map(|(pos, &i)| {
            let app = &catalog.apps[i];
            let selected = sel == Some(pos) && pos < n_pin_visible;
            div()
                .id(("pin", i))
                .w(relative(1. / GRID_COLS as f32))
                .flex_none()
                .h(px(TILE_H))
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
        }).collect();
        // Explicit rows: six 1/6-wide tiles can round past the row width and wrap early.
        let mut rows = Vec::new();
        while !tiles.is_empty() {
            let rest = tiles.split_off(tiles.len().min(GRID_COLS));
            let row: Vec<_> = std::mem::replace(&mut tiles, rest);
            rows.push(div().flex().w_full().children(row));
        }

        let grid = div()
            .id("pinned-grid")
            .mx(px(32.))
            .h(px(TILE_H * GRID_ROWS as f32))
            .flex_none()
            .overflow_y_scroll()
            .child(div().flex().flex_col().children(rows));

        let rec_items = recommended.iter().enumerate().map(|(pos, &i)| {
            let app = &catalog.apps[i];
            let selected = sel == Some(n_pin_visible + pos);
            div()
                .id(("rec", i))
                .w(relative(1. / REC_COLS as f32))
                .h(px(56.))
                .px(px(14.))
                .flex()
                .items_center()
                .gap(px(14.))
                .rounded(px(4.))
                .border_2()
                .border_color(Self::focus_ring(selected))
                .when(selected, |d| d.bg(hover_bg()))
                .hover(|s| s.bg(hover_bg()))
                .active(|s| s.bg(press_bg()))
                .on_click(Self::launch_listener(i, cx))
                .on_mouse_down(MouseButton::Right, Self::context_listener(i, cx))
                .child(Self::app_icon(app, 32.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .child(div().text_size(px(12.)).text_color(text1()).truncate().child(app.name.clone()))
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(text3())
                                .truncate()
                                .child(app.subtitle().to_string()),
                        ),
                )
        });

        let empty_rec = recommended.is_empty().then(|| {
            div()
                .px(px(52.))
                .pt(px(8.))
                .text_size(px(12.))
                .text_color(text3())
                .child("Здесь появятся приложения, которые вы недавно открывали.")
        });

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(div().h(px(24.)))
            .child(Self::section_header("Закреплённые", Some(("all", true, all_apps))))
            .child(div().h(px(6.)))
            .when(pinned.is_empty(), |d| {
                d.child(
                    div()
                        .px(px(52.))
                        .h(px(TILE_H * GRID_ROWS as f32))
                        .text_size(px(12.))
                        .text_color(text3())
                        .child("Щёлкните приложение правой кнопкой, чтобы закрепить его здесь."),
                )
            })
            .when(!pinned.is_empty(), |d| d.child(grid))
            .child(div().h(px(18.)))
            .child(Self::section_header("Рекомендуем", None))
            .child(div().h(px(6.)))
            .child(div().mx(px(32.)).flex().flex_wrap().children(rec_items))
            .children(empty_rec)
            .into_any_element()
    }

    fn render_all_apps(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let back = Self::pill_button(
            "back",
            "Назад",
            assets::CHEVRON_LEFT,
            true,
            cx.listener(|menu, _, _, cx| menu.set_page(Page::Home, cx)),
        );
        let catalog = self.catalog(cx);
        let rows = self.all_rows.clone();
        let sel = self.sel;
        let keyboard = self.keyboard_nav;
        let view = cx.entity();
        let list = uniform_list("all-apps-list", rows.len(), move |range, _window, _cx| {
            range
                .map(|ix| match rows[ix] {
                    AllRow::Letter(c) => div()
                        .id(ix)
                        .h(px(ROW_H))
                        .px(px(14.))
                        .flex()
                        .items_end()
                        .pb(px(8.))
                        .text_size(px(13.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(text2())
                        .child(c.to_string())
                        .into_any_element(),
                    AllRow::App(i) => {
                        let app = &catalog.apps[i];
                        let selected = keyboard && sel == ix;
                        let launch = view.clone();
                        let context = view.clone();
                        div()
                            .id(ix)
                            .h(px(ROW_H))
                            .px(px(14.))
                            .flex()
                            .items_center()
                            .gap(px(14.))
                            .rounded(px(4.))
                            .border_2()
                            .border_color(Menu::focus_ring(selected))
                            .when(selected, |d| d.bg(hover_bg()))
                            .hover(|s| s.bg(hover_bg()))
                            .active(|s| s.bg(press_bg()))
                            .on_click(move |_, window, cx| {
                                launch.update(cx, |menu, cx| menu.launch(i, window, cx))
                            })
                            .on_mouse_down(MouseButton::Right, move |ev, _, cx| {
                                let pos = ev.position;
                                context.update(cx, |menu, cx| {
                                    menu.power_open = false;
                                    menu.context_menu = Some((i, pos));
                                    cx.notify();
                                });
                                cx.stop_propagation();
                            })
                            .child(Self::app_icon(app, 24.))
                            .child(div().text_size(px(13.)).text_color(text1()).truncate().child(app.name.clone()))
                            .into_any_element()
                    }
                })
                .collect::<Vec<_>>()
        })
        .track_scroll(&self.all_scroll)
        .flex_1()
        .min_h_0();

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(div().h(px(24.)))
            .child(Self::section_header("Все приложения", Some(("back", true, back))))
            .child(div().h(px(6.)))
            .child(div().flex().flex_col().flex_1().min_h_0().px(px(38.)).pb(px(8.)).child(list))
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

    fn render_context_menu(&mut self, index: usize, position: Point<Pixels>, cx: &mut Context<Self>) -> AnyElement {
        let catalog = self.catalog(cx);
        let pinned = catalog
            .apps
            .get(index)
            .is_some_and(|a| self.shell.read(cx).state.is_pinned(&a.id));
        deferred(
            anchored().position(position).snap_to_window().child(
                div().w(px(260.)).child(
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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body: AnyElement = if !self.query.is_empty() {
            self.render_search(cx).into_any_element()
        } else if self.page == Page::AllApps {
            self.render_all_apps(cx).into_any_element()
        } else {
            self.render_home(cx).into_any_element()
        };
        let power = self.power_open.then(|| self.render_power_flyout(cx));
        let context = self
            .context_menu
            .map(|(index, position)| self.render_context_menu(index, position, cx));

        let panel = div()
            .relative()
            .w(px(PANEL_W))
            .h(px(PANEL_H))
            .flex()
            .flex_col()
            .rounded(px(8.))
            .bg(panel_bg())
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
            // Windows 11 "slide up and fade in": 18 px over 240 ms, decelerating.
            .with_animation(
                if std::env::var_os("START_MENU_NO_ANIM").is_some() { "open-static" } else { "open" },
                Animation::new(OPEN_ANIMATION).with_easing(ease_out_quint()),
                |panel, t| {
                    if std::env::var_os("START_MENU_NO_ANIM").is_some() {
                        return panel;
                    }
                    panel.opacity(t).top(px((1. - t) * 18.))
                },
            );

        div()
            .id("root")
            .track_focus(&self.focus)
            .key_context("StartMenu")
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_move(cx.listener(|menu, _, _, cx| {
                if menu.keyboard_nav && menu.query.is_empty() && menu.page == Page::Home {
                    menu.keyboard_nav = false;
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
