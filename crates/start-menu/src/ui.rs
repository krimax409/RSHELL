//! The Start menu: an application archive in the bar's RhinE language on a
//! wlr-layer-shell surface.
//!
//! `Shell` lives as long as the daemon and owns the catalog and the pins; each time the menu
//! opens a new layer surface is created with a fresh `Menu` view, and it is destroyed on close.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, DragMoveEvent, Entity,
    FocusHandle, Hsla, KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point,
    ScrollHandle, SharedString, Size, Window, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowKind, WindowOptions, anchored, deferred, div, ease_out_quint,
    img, layer_shell::*, point, prelude::*, px, rgba, svg,
};

use crate::apps::{self, AppEntry};
use crate::assets;
use crate::search::{self, SearchRow};
use crate::state::{DropAt, Dragged, Pin, State};
use crate::theme;

// Geometry, in logical pixels.
const PANEL_W: f32 = 640.;
const PANEL_H: f32 = 720.;
const GAP_ABOVE_BAR: f32 = 12.;
/// Opened by Super+D dozens of times a day, so it stays under 200 ms.
const OPEN_ANIMATION: Duration = Duration::from_millis(180);
/// Kept short: the surface still holds the keyboard until it is removed.
const CLOSE_ANIMATION: Duration = Duration::from_millis(120);
/// How far the panel sits below its place when hidden.
const SLIDE: f32 = 18.;
const GRID_COLS: usize = 6;
const PIN_ROWS: usize = 2;
/// A 32 px icon and two 14 px label lines under 12 px of air: 12 + 32 + 6 + 28.
/// Brackets and the marker are drawn over the cell and take no space.
const TILE_H: f32 = 88.;
const TILE_PAD_TOP: f32 = 12.;
const TILE_GAP: f32 = 6.;
/// A tile's width: the panel minus the 32 px side margins, over six columns.
const TILE_W: f32 = (PANEL_W - 64.) / GRID_COLS as f32;
const FOLDER_COLS: usize = 4;
/// A press that moved less than this before release counts as a click, even though
/// GPUI already started a drag (its threshold is 2 px).
const CLICK_SLOP: f64 = 6.;
/// Dragging this close to the list's top or bottom edge scrolls it.
const AUTOSCROLL_EDGE: f32 = 48.;
const AUTOSCROLL_MAX: f32 = 14.;
const ROW_H: f32 = 40.;
const SEARCH_MAX: usize = 40;
const DEFAULT_OPACITY: f32 = 0.78;

/// UI zoom from the config (`"scale"`, 0.75–1.25, default 1; at 1.25 the 720 px panel
/// still fits a 1080p output), as `f32` bits. Applied on top
/// of the output scale, so the panel can be a bit larger on one monitor without changing
/// the monitor's scale for every other window.
static UI_SCALE: AtomicU32 = AtomicU32::new(0x3f80_0000); // 1.0

fn ui_scale() -> f32 {
    f32::from_bits(UI_SCALE.load(Ordering::Relaxed))
}

/// Logical pixels times the UI zoom. Every size in the layout goes through this;
/// scroll offsets and pointer math stay in plain `px`.
fn sp(v: f32) -> Pixels {
    px(v * ui_scale())
}

// The bar's palette is the only source of colour in the menu. These names keep the
// layout code readable; the values themselves live in `theme.rs`.
/// The acrylic ground: near-black at the configured opacity. Hyprland blurs what is
/// behind it (layer rule for namespace `rshell-start-menu`).
fn panel_bg(opacity: f32) -> Hsla {
    theme::ground(opacity)
}
/// A barely darker band, so the footer reads as a separate surface on the acrylic.
fn footer_bg() -> Hsla {
    rgba(0x00000026).into()
}
fn stroke() -> Hsla {
    theme::rule()
}
fn text1() -> Hsla {
    theme::ink()
}
fn text2() -> Hsla {
    theme::ink2()
}
fn text3() -> Hsla {
    theme::ink3()
}
fn hover_bg() -> Hsla {
    theme::hover()
}
fn press_bg() -> Hsla {
    theme::press()
}
fn accent() -> Hsla {
    theme::accent()
}
fn flyout_bg() -> Hsla {
    theme::sheet()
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
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    heap_trim: Option<gpui::Task<()>>,
}

impl Shell {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    pub fn reclaim_heap(&mut self, delay: Duration, cx: &App) {
        let timer = cx.background_executor().timer(delay);
        self.heap_trim = Some(cx.background_spawn(async move {
            timer.await;
            // glibc keeps free pages after rendering. Return whole pages after the
            // compositor and GPUI have had time to release the window's allocations.
            // SAFETY: malloc_trim is thread-safe and takes no pointers.
            unsafe { libc::malloc_trim(0) };
        }));
    }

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
        let scale = config
            .get("scale")
            .and_then(|v| v.as_f64())
            .map(|s| (s as f32).clamp(0.75, 1.25))
            .unwrap_or(1.0);
        UI_SCALE.store(scale.to_bits(), Ordering::Relaxed);
    }

    /// The installed apps; the bar matches window classes against them.
    pub fn catalog(&self) -> Arc<Catalog> {
        self.catalog.clone()
    }

    pub fn new() -> Self {
        Self {
            catalog: Arc::new(Catalog::empty()),
            state: State::load(),
            user: SharedString::default(),
            opacity: DEFAULT_OPACITY,
            menu: None,
            opening: false,
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            heap_trim: None,
        }
    }
}

/// `$XDG_CONFIG_HOME/rshell/start-menu.json`, e.g.
/// `{"user_name": "Krimax", "opacity": 0.75, "scale": 1.08}`.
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
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        drop(s.heap_trim.take());
        s.opening = true;
        s.reload_config();
    });
    crate::bar::menu_state_changed(true, cx);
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
            // An auto-hiding bar reserves no space: keep it uncovered and clickable.
            margin: Some((px(0.), px(0.), px(crate::bar::menu_margin()), px(0.))),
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
        let failed = result.is_err();
        cx.update(|cx| {
            if failed {
                crate::bar::menu_state_changed(false, cx);
            }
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
            .w(sp(1.))
            .h(sp(18.))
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
    /// Up to `GRID_COLS` pins, as indices into [`Menu::pin_views`].
    Pins(Vec<usize>),
    /// Up to `GRID_COLS` app tiles of the "All" grid.
    Tiles(Vec<usize>),
}

impl HomeRow {
    /// The items of a selectable row and how many columns the row is laid out in.
    fn items(&self) -> Option<(&[usize], usize)> {
        match self {
            HomeRow::Pins(items) | HomeRow::Tiles(items) => Some((items, GRID_COLS)),
            _ => None,
        }
    }
}

/// A pin resolved against the catalog. Apps that are no longer installed are skipped.
#[derive(Clone)]
enum PinView {
    App(usize),
    Folder { key: String, name: SharedString, apps: Vec<usize> },
}

/// What the keyboard selection or a click activates.
enum Picked {
    App(usize),
    Folder(usize),
}

/// The value carried by a drag.
#[derive(Clone)]
struct DragItem {
    what: Dragged,
    /// For the preview: the app, or a folder's apps.
    apps: Vec<usize>,
    folder_name: Option<SharedString>,
    from_folder: bool,
}

/// Where a drop would land, and what to draw for it.
#[derive(Clone, PartialEq)]
struct DropHint {
    at: DropAt,
    mark: Mark,
    /// The hovered target; the hint is dropped when the pointer leaves it.
    bounds: Bounds<Pixels>,
}

#[derive(Clone, Copy, PartialEq)]
enum Mark {
    /// A bar at the left or right edge of pin `v`.
    Before(usize),
    After(usize),
    /// Pin `v` highlighted: the app joins it in a folder.
    Into(usize),
    End,
    FolderBefore(usize),
    FolderAfter(usize),
}

/// The tile that follows the pointer during a drag.
struct DragPreview {
    item: DragItem,
    catalog: Arc<Catalog>,
}

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let (glyph, label) = match &self.item.folder_name {
            Some(name) => (Menu::folder_glyph(&self.item.apps, &self.catalog), name.clone()),
            None => {
                let app = &self.catalog.apps[self.item.apps[0]];
                (Menu::app_icon(app, 32.), app.name.clone().into())
            }
        };
        div()
            .w(sp(TILE_W))
            .h(sp(TILE_H))
            .flex()
            .flex_col()
            .items_center()
            .pt(sp(TILE_PAD_TOP))
            .gap(sp(TILE_GAP))
            .bg(theme::sheet())
            .border_1()
            .border_color(theme::rule_strong())
            .opacity(0.92)
            .font_family(theme::MONO)
            .text_color(text1())
            .child(glyph)
            .child(Menu::tile_label(label))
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
    /// The open folder, as an index into [`Menu::pin_views`].
    open_folder: Option<usize>,
    /// Keyboard selection inside the open folder.
    folder_sel: Option<usize>,
    /// The folder name being edited.
    renaming: Option<String>,
    drop_hint: Option<DropHint>,
    /// Where the left button went down on a tile, to tell a click from a drag.
    press: Option<Point<Pixels>>,
    /// Edge autoscroll speed during a drag, px per tick; positive scrolls up.
    autoscroll: f32,
    autoscroll_running: bool,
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
        // Development aid for screenshots: START_MENU_PREVIEW=power|context|folder|search.
        let preview = std::env::var("START_MENU_PREVIEW").unwrap_or_default();
        let preview_query = if preview == "search" { "brave".to_string() } else { String::new() };
        let preview_results = if preview_query.is_empty() {
            Vec::new()
        } else {
            let mut results = search::search(&shell.read(cx).catalog.rows, &preview_query);
            results.truncate(SEARCH_MAX);
            results
        };
        Self {
            power_open: preview == "power",
            context_menu: (preview == "context").then(|| (0, point(px(1100.), px(860.)))),
            shell,
            focus,
            caret: cx.new(Caret::new),
            query: preview_query,
            results: preview_results,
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
            open_folder: (preview == "folder").then_some(0),
            folder_sel: (preview == "folder").then_some(0),
            renaming: None,
            drop_hint: None,
            press: None,
            autoscroll: 0.,
            autoscroll_running: false,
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
        crate::bar::menu_state_changed(false, cx);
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
            shell.update(cx, |s, _cx| {
                if s.menu == me {
                    s.menu = None;
                    #[cfg(all(target_os = "linux", target_env = "gnu"))]
                    s.reclaim_heap(Duration::from_millis(400), _cx);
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
        crate::bar::menu_state_changed(true, cx);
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
        // Typing searches; an open folder gives way.
        self.open_folder = None;
        self.folder_sel = None;
        self.refresh_results(cx);
        cx.notify();
    }

    fn pin_views(&self, cx: &App) -> Vec<PinView> {
        let shell = self.shell.read(cx);
        let known = |id: &String| shell.catalog.by_id.get(id).copied();
        shell
            .state
            .pinned
            .iter()
            .filter_map(|pin| match pin {
                Pin::App(id) => known(id).map(PinView::App),
                Pin::Folder { name, apps } => {
                    let apps: Vec<usize> = apps.iter().filter_map(known).collect();
                    let key = shell.catalog.apps.get(*apps.first()?)?.id.clone();
                    Some(PinView::Folder { key, name: name.clone().into(), apps })
                }
            })
            .collect()
    }

    /// The home page as one continuous list: pinned, then every app.
    fn home_rows(&self, cx: &App) -> Vec<HomeRow> {
        let catalog = self.catalog(cx);
        let n_pins = self.pin_views(cx).len();
        let mut rows = vec![HomeRow::Gap(12.), HomeRow::Header(Section::Pinned)];
        if n_pins == 0 {
            rows.push(HomeRow::Hint("Перетащите сюда приложение или закрепите его через правый клик."));
        } else {
            let shown = if self.pins_expanded { n_pins } else { n_pins.min(GRID_COLS * PIN_ROWS) };
            let pins: Vec<usize> = (0..shown).collect();
            rows.extend(pins.chunks(GRID_COLS).map(|c| HomeRow::Pins(c.to_vec())));
        }
        rows.push(HomeRow::Gap(18.));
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

    fn activate(&mut self, picked: Picked, keyboard: bool, window: &mut Window, cx: &mut Context<Self>) {
        match picked {
            Picked::App(i) => self.launch(i, window, cx),
            Picked::Folder(v) => self.open_folder(v, keyboard, cx),
        }
    }

    fn open_folder(&mut self, v: usize, keyboard: bool, cx: &mut Context<Self>) {
        self.open_folder = Some(v);
        self.folder_sel = keyboard.then_some(0);
        self.renaming = None;
        self.context_menu = None;
        self.power_open = false;
        cx.notify();
    }

    /// Closes the open folder, keeping a name being edited.
    fn close_folder(&mut self, cx: &mut Context<Self>) {
        self.commit_rename(cx);
        self.open_folder = None;
        self.folder_sel = None;
        cx.notify();
    }

    fn folder_key(&self, cx: &App) -> Option<String> {
        match self.pin_views(cx).into_iter().nth(self.open_folder?)? {
            PinView::Folder { key, .. } => Some(key),
            PinView::App(_) => None,
        }
    }

    fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.renaming.take() else { return };
        let Some(key) = self.folder_key(cx) else { return };
        self.shell.update(cx, |s, cx| {
            s.state.rename_folder(&key, &name);
            s.state.save();
            cx.notify();
        });
    }

    /// Ends a drag: a press that barely moved is a click, otherwise apply the drop hint.
    fn finish_drag(&mut self, item: &DragItem, window: &mut Window, cx: &mut Context<Self>) {
        let hint = self.drop_hint.take();
        self.autoscroll = 0.;
        let press = self.press.take();
        cx.notify();
        if press.is_some_and(|p| (window.mouse_position() - p).magnitude() < CLICK_SLOP) {
            let picked = match &item.what {
                Dragged::App(_) => Picked::App(item.apps[0]),
                Dragged::Folder(key) => {
                    let views = self.pin_views(cx);
                    let Some(v) = views
                        .iter()
                        .position(|p| matches!(p, PinView::Folder { key: k, .. } if k == key))
                    else {
                        return;
                    };
                    Picked::Folder(v)
                }
            };
            self.activate(picked, false, window, cx);
            return;
        }
        let Some(hint) = hint else { return };
        let changed = self.shell.update(cx, |s, cx| {
            let changed = s.state.apply_drop(&item.what, &hint.at);
            if changed {
                s.state.save();
                cx.notify();
            }
            changed
        });
        if changed {
            self.home_sel = None;
            // The open folder's index may now point at another pin.
            if self.open_folder.is_some() && !matches!(hint.at, DropAt::InFolder { .. }) {
                self.open_folder = None;
                self.folder_sel = None;
            }
        }
    }

    fn set_hint(&mut self, hint: Option<DropHint>, cx: &mut Context<Self>) {
        if self.drop_hint != hint {
            self.drop_hint = hint;
            cx.notify();
        }
    }

    /// The drop zones of pin `v`: an app's left and right quarters place it before or
    /// after, its middle makes or fills a folder; a folder only goes before or after.
    fn pin_hint(&self, v: usize, pin: &PinView, item: &DragItem, ev: &DragMoveEvent<DragItem>, cx: &App) -> Option<DropHint> {
        let catalog = self.catalog(cx);
        let key = match pin {
            PinView::App(i) => catalog.apps[*i].id.clone(),
            PinView::Folder { key, .. } => key.clone(),
        };
        let frac = (ev.event.position.x - ev.bounds.left()) / ev.bounds.size.width;
        let holds_dragged = match (pin, &item.what) {
            (PinView::App(_), Dragged::App(id)) => *id == key,
            (PinView::Folder { apps, .. }, Dragged::App(id)) => apps.iter().any(|&a| catalog.apps[a].id == *id),
            (PinView::Folder { key: k, .. }, Dragged::Folder(f)) => k == f,
            (PinView::App(_), Dragged::Folder(_)) => false,
        };
        let (at, mark) = match &item.what {
            Dragged::App(_) if frac < 0.25 => (DropAt::Before(key), Mark::Before(v)),
            Dragged::App(_) if frac > 0.75 => (DropAt::After(key), Mark::After(v)),
            Dragged::App(_) => (DropAt::Into(key), Mark::Into(v)),
            Dragged::Folder(_) if frac < 0.5 => (DropAt::Before(key), Mark::Before(v)),
            Dragged::Folder(_) => (DropAt::After(key), Mark::After(v)),
        };
        // Onto itself, or into the folder it already is in: nothing to show.
        let pointless = holds_dragged
            && (matches!(pin, PinView::App(_))
                || matches!(item.what, Dragged::Folder(_))
                || matches!(mark, Mark::Into(_)));
        (!pointless).then_some(DropHint { at, mark, bounds: ev.bounds })
    }

    /// Tracks the pointer during a drag: drops a hint the pointer left, and scrolls the
    /// list near its edges.
    fn track_drag(&mut self, ev: &DragMoveEvent<DragItem>, cx: &mut Context<Self>) {
        let pos = ev.event.position;
        if self.drop_hint.as_ref().is_some_and(|h| !h.bounds.contains(&pos)) {
            self.set_hint(None, cx);
        }
        let list = self.scroll.bounds();
        let speed = if self.open_folder.is_some() || !self.query.is_empty() || pos.x < list.left() || pos.x > list.right() {
            0.
        } else if pos.y < list.top() + px(AUTOSCROLL_EDGE) {
            AUTOSCROLL_MAX * ((list.top() + px(AUTOSCROLL_EDGE) - pos.y) / px(AUTOSCROLL_EDGE)).min(1.)
        } else if pos.y > list.bottom() - px(AUTOSCROLL_EDGE) {
            -AUTOSCROLL_MAX * ((pos.y - (list.bottom() - px(AUTOSCROLL_EDGE))) / px(AUTOSCROLL_EDGE)).min(1.)
        } else {
            0.
        };
        self.autoscroll = speed;
        if speed != 0. && !self.autoscroll_running {
            self.autoscroll_running = true;
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(16)).await;
                    let more = this.update(cx, |menu, cx| {
                        if menu.autoscroll == 0. || !cx.has_active_drag() {
                            menu.autoscroll_running = false;
                            return false;
                        }
                        let mut offset = menu.scroll.offset();
                        offset.y = (offset.y + px(menu.autoscroll)).min(px(0.)).max(-menu.scroll.max_offset().y);
                        menu.scroll.set_offset(offset);
                        // Hints hold stale bounds once the list moved under the pointer.
                        menu.drop_hint = None;
                        cx.notify();
                        true
                    });
                    if !matches!(more, Ok(true)) {
                        break;
                    }
                }
            })
            .detach();
        }
    }

    /// What the keyboard selection points at, if anything.
    fn picked(&self, cx: &App) -> Option<Picked> {
        if !self.query.is_empty() {
            return self.results.get(self.sel).copied().map(Picked::App);
        }
        if let Some(v) = self.open_folder {
            let PinView::Folder { apps, .. } = self.pin_views(cx).into_iter().nth(v)? else { return None };
            return apps.get(self.folder_sel?).copied().map(Picked::App);
        }
        let (r, c) = self.home_sel?;
        let rows = self.home_rows(cx);
        let row = rows.get(r)?;
        let item = *row.items()?.0.get(c)?;
        Some(match row {
            HomeRow::Pins(_) => match self.pin_views(cx).into_iter().nth(item)? {
                PinView::App(i) => Picked::App(i),
                PinView::Folder { .. } => Picked::Folder(item),
            },
            _ => Picked::App(item),
        })
    }

    fn move_selection(&mut self, key: &str, cx: &mut Context<Self>) {
        if let Some(v) = self.open_folder {
            let n = match self.pin_views(cx).into_iter().nth(v) {
                Some(PinView::Folder { apps, .. }) => apps.len(),
                _ => 0,
            };
            if n == 0 {
                return;
            }
            let Some(s) = self.folder_sel else {
                self.folder_sel = Some(0);
                return;
            };
            self.folder_sel = Some(match key {
                "left" => s.saturating_sub(1),
                "right" => (s + 1).min(n - 1),
                "up" if s >= FOLDER_COLS => s - FOLDER_COLS,
                "down" if s + FOLDER_COLS < n => s + FOLDER_COLS,
                _ => s,
            });
            return;
        }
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
        if ks.key == "escape" && cx.has_active_drag() {
            cx.stop_active_drag(window);
            self.drop_hint = None;
            self.autoscroll = 0.;
            self.press = None;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if let Some(name) = self.renaming.as_mut() {
            match ks.key.as_str() {
                "enter" => self.commit_rename(cx),
                "escape" => self.renaming = None,
                "backspace" if m.control => name.clear(),
                "backspace" => {
                    name.pop();
                }
                _ if m.control || m.alt || m.platform || m.function => {}
                _ => {
                    let typed = if ks.key == "space" { Some(" ".to_string()) } else { ks.key_char.clone() };
                    if let Some(text) = typed.filter(|t| !t.chars().any(char::is_control))
                        && name.chars().count() < 40
                    {
                        name.push_str(&text);
                    }
                }
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        match ks.key.as_str() {
            "escape" => {
                if self.context_menu.take().is_some() || std::mem::take(&mut self.power_open) {
                } else if self.open_folder.is_some() {
                    self.close_folder(cx);
                } else if !self.query.is_empty() {
                    self.set_query(String::new(), cx);
                } else {
                    self.close(window, cx);
                    return;
                }
            }
            "enter" => {
                if let Some(picked) = self.picked(cx) {
                    self.activate(picked, true, window, cx);
                    if self.closing {
                        return;
                    }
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
            Some(path) => img(crate::raster::file(path.clone(), size * ui_scale()))
                .size(sp(size))
                .flex_none()
                .into_any_element(),
            None => svg()
                .path(assets::APP)
                .size(sp(size))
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

    /// The archive masthead: an inverted START tab, then the surface name, with the
    /// local index on the right. The tab is what makes the menu the active surface.
    fn render_header(&self) -> AnyElement {
        div()
            .h(sp(44.))
            .flex_none()
            .px(sp(32.))
            .flex()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(stroke())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(sp(14.))
                    .child(
                        div()
                            .relative()
                            .h(sp(22.))
                            .px(sp(9.))
                            .flex()
                            .items_center()
                            .bg(theme::paper())
                            .child(theme::tracked("START", 9., 1.2, gpui::FontWeight::SEMIBOLD, theme::on_paper()))
                            .child(theme::marker(sp(4.).into())),
                    )
                    .child(theme::tracked("ARCHIVE", 9., 1.5, gpui::FontWeight::NORMAL, text3())),
            )
            .child(theme::tracked("LOCAL INDEX", 8., 1.2, gpui::FontWeight::NORMAL, text3()))
            .into_any_element()
    }

    /// A terminal command line, not a Windows search pill: a FIND cell, a prompt glyph,
    /// the query and the number of matches on the right.
    fn render_search_box(&self, cx: &App) -> AnyElement {
        // One caret at a time: while a folder is renamed, it blinks there.
        let caret = self.renaming.is_none().then(|| self.caret.clone());
        let text: AnyElement = if self.query.is_empty() {
            div()
                .flex()
                .items_center()
                .children(caret)
                .child(div().ml(sp(2.)).text_color(text3()).child("Поиск приложений"))
                .into_any_element()
        } else {
            div()
                .flex()
                .items_center()
                .min_w_0()
                .child(div().text_color(text1()).whitespace_nowrap().child(self.query.clone()))
                .children(caret)
                .into_any_element()
        };
        let count = if self.query.is_empty() { self.catalog(cx).apps.len() } else { self.results.len() };
        div()
            .mx(sp(32.))
            .mt(sp(16.))
            .h(sp(38.))
            .flex()
            .flex_none()
            .items_center()
            .bg(rgba(0x0000002e))
            .border_1()
            .border_color(theme::rule_strong())
            .child(
                div()
                    .w(sp(70.))
                    .h_full()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_r_1()
                    .border_color(stroke())
                    .child(theme::tracked("FIND", 9., 1.2, gpui::FontWeight::MEDIUM, text3())),
            )
            .child(div().w(sp(12.)).flex_none())
            .child(div().text_size(sp(13.)).text_color(accent()).child(">"))
            .child(div().ml(sp(7.)).flex_1().min_w_0().text_size(sp(13.)).child(text))
            .child(div().pr(sp(12.)).child(theme::tracked(&format!("{count:02}"), 8., 1.2, gpui::FontWeight::NORMAL, text3())))
            .into_any_element()
    }



    fn pill_button(
        id: &'static str,
        label: &'static str,
        icon: &'static str,
        icon_first: bool,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let icon_el = svg().path(icon).size(sp(9.)).flex_none().text_color(text2());
        let label_el = theme::tracked(label, 9., 1.0, gpui::FontWeight::NORMAL, text2());
        let mut el = div()
            .id(id)
            .h(sp(21.))
            .px(sp(7.))
            .flex()
            .items_center()
            .gap(sp(4.))
            .border_1()
            .border_color(stroke())
            .hover(|s| s.bg(hover_bg()).border_color(theme::rule_strong()))
            .active(|s| s.bg(press_bg()))
            .on_click(on_click);
        if icon_first {
            el = el.child(icon_el).child(label_el);
        } else {
            el = el.child(label_el).child(icon_el);
        }
        el.into_any_element()
    }

    /// A tile's name: up to two mono lines, so "Discord Canary" or "Brave Web Browser"
    /// stay readable. 14 px lines keep two of them inside `TILE_H`.
    fn tile_label(label: SharedString) -> gpui::Div {
        div()
            .w_full()
            .px(sp(4.))
            .text_size(sp(11.))
            .line_height(sp(14.))
            .text_center()
            .line_clamp(2)
            .text_ellipsis()
            .child(label)
    }

    /// The common look of a grid tile: a faint archive number, glyph, then the name.
    /// The keyboard selection is four corner brackets and an orange marker; hover only
    /// tints the cell, so the grid does not turn into a field of boxes.
    fn tile_frame(id: impl Into<gpui::ElementId>, selected: bool, ordinal: usize, glyph: AnyElement, label: SharedString) -> gpui::Stateful<gpui::Div> {
        let mut frame = div()
            .id(id)
            .relative()
            .w(sp(TILE_W))
            .h(sp(TILE_H))
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .pt(sp(TILE_PAD_TOP))
            .gap(sp(TILE_GAP))
            .when(selected, |d| d.bg(hover_bg()))
            .hover(|s| s.bg(hover_bg()))
            // Only the fill changes on press: fading the whole tile made the icon look disabled.
            .active(|s| s.bg(press_bg()))
            .child(
                div()
                    .absolute()
                    .left(sp(7.))
                    .top(sp(5.))
                    .text_size(sp(8.))
                    .text_color(if selected { accent() } else { text3() })
                    .child(format!("{ordinal:02}")),
            )
            .child(glyph)
            .child(Self::tile_label(label).text_color(text1()));
        if selected {
            frame = frame
                .children(theme::brackets(text1(), sp(7.).into(), sp(1.).into()))
                .child(theme::marker(sp(4.).into()));
        }
        frame
    }

    /// Up to four app icons in a square frame, like an archive folder. 32 px,
    /// the size of an app icon, so labels line up.
    fn folder_glyph(apps: &[usize], catalog: &Catalog) -> AnyElement {
        let mini = |k: usize| match apps.get(k) {
            Some(&i) => Self::app_icon(&catalog.apps[i], 12.),
            None => div().size(sp(12.)).into_any_element(),
        };
        div()
            .size(sp(32.))
            .p(sp(3.))
            .flex()
            .flex_col()
            .justify_between()
            .bg(rgba(0x00000040))
            .border_1()
            .border_color(theme::rule_strong())
            .child(div().flex().justify_between().child(mini(0)).child(mini(1)))
            .child(div().flex().justify_between().child(mini(2)).child(mini(3)))
            .into_any_element()
    }

    fn press_listener(cx: &mut Context<Self>) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
        cx.listener(|menu: &mut Menu, ev: &MouseDownEvent, _, _| menu.press = Some(ev.position))
    }

    fn drag_preview(
        catalog: Arc<Catalog>,
    ) -> impl Fn(&DragItem, Point<Pixels>, &mut Window, &mut App) -> Entity<DragPreview> + 'static {
        move |item, _, _, cx| cx.new(|_| DragPreview { item: item.clone(), catalog: catalog.clone() })
    }

    fn app_drag(i: usize, app: &AppEntry, from_folder: bool) -> DragItem {
        DragItem { what: Dragged::App(app.id.clone()), apps: vec![i], folder_name: None, from_folder }
    }

    /// An accent bar on one edge of a tile: where a dragged pin would land.
    fn drop_bar(left: bool) -> AnyElement {
        div()
            .absolute()
            .top(sp(10.))
            .when(left, |d| d.left(sp(-3.)))
            .when(!left, |d| d.right(sp(-3.)))
            .w(sp(3.))
            .h(sp(TILE_H - 20.))
            .bg(accent())
            .into_any_element()
    }

    /// A tile of the "All" grid: click launches, drag pins.
    fn tile(&self, r: usize, c: usize, i: usize, catalog: &Arc<Catalog>, cx: &mut Context<Self>) -> AnyElement {
        let app = &catalog.apps[i];
        let selected = self.home_sel == Some((r, c));
        Self::tile_frame(("tile", r * GRID_COLS + c), selected, i + 1, Self::app_icon(app, 32.), app.name.clone().into())
            .on_click(Self::launch_listener(i, cx))
            .on_mouse_down(MouseButton::Left, Self::press_listener(cx))
            .on_mouse_down(MouseButton::Right, Self::context_listener(i, cx))
            .on_drag(Self::app_drag(i, app, false), Self::drag_preview(catalog.clone()))
            .into_any_element()
    }

    /// A pinned app or folder: click launches or opens, drag reorders or groups.
    fn pin_tile(&self, r: usize, c: usize, v: usize, pin: &PinView, catalog: &Arc<Catalog>, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.home_sel == Some((r, c));
        let mark = self.drop_hint.as_ref().map(|h| h.mark);
        let (glyph, label, item) = match pin {
            PinView::App(i) => {
                let app = &catalog.apps[*i];
                (Self::app_icon(app, 32.), app.name.clone().into(), Self::app_drag(*i, app, false))
            }
            PinView::Folder { key, name, apps } => (
                Self::folder_glyph(apps, catalog),
                name.clone(),
                DragItem {
                    what: Dragged::Folder(key.clone()),
                    apps: apps.clone(),
                    folder_name: Some(name.clone()),
                    from_folder: false,
                },
            ),
        };
        let view = pin.clone();
        let mut tile = Self::tile_frame(("pin", v), selected, v + 1, glyph, label)
            .when(mark == Some(Mark::Into(v)), |d| d.bg(rgba(0x60cdff1f)).border_color(accent()))
            .when(mark == Some(Mark::Before(v)), |d| d.child(Self::drop_bar(true)))
            .when(mark == Some(Mark::After(v)), |d| d.child(Self::drop_bar(false)))
            .on_mouse_down(MouseButton::Left, Self::press_listener(cx))
            .on_drag(item, Self::drag_preview(catalog.clone()))
            .on_drag_move(cx.listener(move |menu, ev: &DragMoveEvent<DragItem>, _, cx| {
                let pos = ev.event.position;
                if menu.open_folder.is_some() || !ev.bounds.contains(&pos) || !menu.scroll.bounds().contains(&pos) {
                    return;
                }
                let hint = menu.pin_hint(v, &view, ev.drag(cx), ev, cx);
                menu.set_hint(hint, cx);
            }));
        tile = match pin {
            PinView::App(i) => tile
                .on_click(Self::launch_listener(*i, cx))
                .on_mouse_down(MouseButton::Right, Self::context_listener(*i, cx)),
            PinView::Folder { .. } => tile.on_click(cx.listener(move |menu, _, _, cx| menu.open_folder(v, false, cx))),
        };
        tile.into_any_element()
    }

    /// The rest of the last pinned row, and the empty pinned section: drop to append.
    fn end_zone(&self, el: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        el.on_drag_move(cx.listener(|menu, ev: &DragMoveEvent<DragItem>, _, cx| {
            let pos = ev.event.position;
            if menu.open_folder.is_some() || !ev.bounds.contains(&pos) || !menu.scroll.bounds().contains(&pos) {
                return;
            }
            menu.set_hint(Some(DropHint { at: DropAt::End, mark: Mark::End, bounds: ev.bounds }), cx);
        }))
    }

    /// One scroll surface: the pinned shelf, then the whole application index.
    fn render_home(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let catalog = self.catalog(cx);
        let rows = self.home_rows(cx);
        let pins = self.pin_views(cx);
        let n_pinned = pins.len();
        let n_apps = catalog.apps.len();
        let end_marked = self.drop_hint.as_ref().is_some_and(|h| h.mark == Mark::End);

        let mut children: Vec<AnyElement> = Vec::with_capacity(rows.len());
        for (r, row) in rows.iter().enumerate() {
            let el = match row {
                HomeRow::Gap(h) => div().h(sp(*h)).flex_none().into_any_element(),
                // Only the empty pinned section has a hint; it takes drops.
                HomeRow::Hint(text) => self
                    .end_zone(
                        div()
                            .mx(sp(32.))
                            .px(sp(14.))
                            .py(sp(14.))
                            .flex_none()
                            .border_1()
                            .border_color(if end_marked { accent() } else { stroke() })
                            .text_size(sp(11.))
                            .text_color(text3())
                            .child(*text),
                        cx,
                    )
                    .into_any_element(),
                HomeRow::Pins(items) => {
                    let last_row = items.last() == Some(&(n_pinned - 1)) && items.len() < GRID_COLS;
                    let filler = last_row.then(|| {
                        self.end_zone(div().relative().flex_1().h(sp(TILE_H)), cx)
                            .when(end_marked, |d| d.child(Self::drop_bar(true)))
                    });
                    div()
                        .mx(sp(32.))
                        .flex()
                        .flex_none()
                        .children(items.iter().enumerate().map(|(c, &v)| self.pin_tile(r, c, v, &pins[v], &catalog, cx)))
                        .children(filler)
                        .into_any_element()
                }
                HomeRow::Header(section) => {
                    let (number, title, count, button): (&'static str, &'static str, usize, Option<AnyElement>) = match section {
                        Section::Pinned => (
                            "01",
                            "PINNED",
                            n_pinned,
                            (n_pinned > GRID_COLS * PIN_ROWS).then(|| {
                                let expanded = self.pins_expanded;
                                Self::pill_button(
                                    "pins-more",
                                    if expanded { "LESS" } else { "ALL" },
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
                        Section::All => ("02", "ALL APPLICATIONS", n_apps, None),
                    };
                    div()
                        .px(sp(32.))
                        .h(sp(30.))
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(stroke())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(sp(9.))
                                .child(div().text_size(sp(8.)).text_color(text3()).child(number))
                                .child(div().w(sp(14.)).h(sp(1.)).bg(theme::rule_strong()))
                                .child(theme::tracked(title, 9., 1.3, gpui::FontWeight::MEDIUM, text2())),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(sp(10.))
                                .child(div().text_size(sp(8.)).text_color(text3()).child(format!("{count:02}")))
                                .children(button),
                        )
                        .into_any_element()
                }
                HomeRow::Tiles(apps) => div()
                    .mx(sp(32.))
                    .flex()
                    .flex_none()
                    .children(apps.iter().enumerate().map(|(c, &i)| self.tile(r, c, i, &catalog, cx)))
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
                .flex()
                .flex_col()
                .flex_1()
                .px(sp(32.))
                .pt(sp(25.))
                .gap(sp(10.))
                .child(theme::tracked("NO MATCHES", 9., 1.3, gpui::FontWeight::MEDIUM, text3()))
                .child(
                    div()
                        .text_size(sp(12.))
                        .text_color(text2())
                        .child(format!("Ничего не найдено по запросу «{}»", self.query.trim())),
                )
                .into_any_element();
        }
        let sel = self.sel.min(self.results.len() - 1);
        let best = self.results[0];

        let row = |pos: usize, i: usize, big: bool, cx: &mut Context<Self>| {
            let app = &catalog.apps[i];
            let selected = pos == sel;
            let mut row = div()
                .id(("result", pos))
                .relative()
                .h(sp(if big { 60. } else { ROW_H }))
                .px(sp(9.))
                .flex()
                .flex_none()
                .items_center()
                .gap(sp(9.))
                .when(selected, |d| d.bg(hover_bg()))
                .hover(|s| s.bg(hover_bg()))
                .active(|s| s.bg(press_bg()))
                .on_click(Self::launch_listener(i, cx))
                .on_mouse_down(MouseButton::Right, Self::context_listener(i, cx))
                .child(
                    div()
                        .w(sp(17.))
                        .flex_none()
                        .text_size(sp(8.))
                        .text_color(if selected { accent() } else { text3() })
                        .child(format!("{:02}", pos + 1)),
                )
                .child(Self::app_icon(app, if big { 30. } else { 22. }))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(sp(if big { 12. } else { 11. }))
                                .when(big, |d| d.font_weight(gpui::FontWeight::MEDIUM))
                                .truncate()
                                .child(app.name.clone()),
                        ),
                );
            if selected {
                row = row.children(theme::brackets(text1(), sp(6.).into(), sp(1.).into()));
            }
            row
        };

        let caption = |text: &'static str| {
            div()
                .h(sp(25.))
                .px(sp(9.))
                .flex()
                .items_center()
                .border_b_1()
                .border_color(stroke())
                .child(theme::tracked(text, 9., 1.3, gpui::FontWeight::MEDIUM, text3()))
        };

        let rest: Vec<_> = self.results[1..]
            .iter()
            .enumerate()
            .map(|(k, &i)| row(k + 1, i, false, cx))
            .collect();
        let left = div()
            .id("results")
            .w(sp(272.))
            .flex_none()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .child(caption("BEST MATCH"))
            .child(row(0, best, true, cx))
            .when(!rest.is_empty(), |d| d.child(caption("APPLICATIONS")).children(rest));

        let chosen = self.results[sel];
        let app = &catalog.apps[chosen];
        let pinned = self.shell.read(cx).state.is_pinned(&app.id);
        let action = |id: &'static str, number: usize, icon: &'static str, label: &'static str| {
            div()
                .id(id)
                .h(sp(34.))
                .px(sp(8.))
                .flex()
                .items_center()
                .gap(sp(9.))
                .border_1()
                .border_color(gpui::transparent_black())
                .text_size(sp(11.))
                .hover(|s| s.bg(hover_bg()).border_color(accent()))
                .active(|s| s.bg(press_bg()).border_color(accent()))
                .child(div().w(sp(16.)).flex_none().text_size(sp(8.)).text_color(text3()).child(format!("{number:02}")))
                .child(svg().path(icon).size(sp(13.)).flex_none().text_color(text2()))
                .child(label)
        };
        let preview = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .bg(rgba(0x00000026))
            .border_1()
            .border_color(theme::rule_strong())
            .child(Self::flyout_header("APPLICATION", "PREVIEW"))
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .items_center()
                    .pt(sp(24.))
                    .pb(sp(18.))
                    .gap(sp(9.))
                    .child(Self::app_icon(app, 56.))
                    .child(
                        div()
                            .px(sp(14.))
                            .text_size(sp(13.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_center()
                            .child(app.name.clone()),
                    )
                    .child(theme::tracked("APPLICATION", 8., 1.2, gpui::FontWeight::NORMAL, text3())),
            )
            .child(div().h(sp(1.)).bg(stroke()))
            .child(
                div()
                    .p(sp(7.))
                    .flex()
                    .flex_col()
                    .child(action("open", 1, assets::OPEN, "Открыть").on_click(Self::launch_listener(chosen, cx)))
                    .child(
                        action(
                            "pin",
                            2,
                            if pinned { assets::UNPIN } else { assets::PIN },
                            if pinned { "Открепить от начального экрана" } else { "Закрепить на начальном экране" },
                        )
                        .on_click(cx.listener(move |menu, _, _, cx| menu.toggle_pin(chosen, cx))),
                    ),
            )
            .when_some(app.comment.clone(), |d, comment| {
                d.child(
                    div()
                        .px(sp(12.))
                        .pt(sp(2.))
                        .text_size(sp(10.))
                        .text_color(text3())
                        .line_clamp(3)
                        .child(comment),
                )
            })
            .child(
                div()
                    .mt_auto()
                    .h(sp(32.))
                    .px(sp(12.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(sp(10.))
                    .border_t_1()
                    .border_color(stroke())
                    .child(theme::tracked("ENTRY", 8., 1.2, gpui::FontWeight::NORMAL, text3()))
                    .child(div().min_w_0().truncate().text_size(sp(9.)).text_color(text3()).child(app.id.clone())),
            );

        div()
            .flex()
            .flex_1()
            .min_h_0()
            .gap(sp(14.))
            .px(sp(32.))
            .pt(sp(14.))
            .pb(sp(16.))
            .child(left)
            .child(preview)
            .into_any_element()
    }

    fn render_footer(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let user = self.shell.read(cx).user.clone();
        let initial: String = user.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
        div()
            .h(sp(56.))
            .flex_none()
            .px(sp(32.))
            .flex()
            .items_center()
            .justify_between()
            .bg(footer_bg())
            .border_t_1()
            .border_color(stroke())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(sp(10.))
                    .child(
                        div()
                            .size(sp(26.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(theme::paper())
                            .text_color(theme::on_paper())
                            .text_size(sp(11.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(initial),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(sp(1.))
                            .child(theme::tracked("SESSION", 9., 1.2, gpui::FontWeight::NORMAL, text3()))
                            .child(div().text_size(sp(11.)).text_color(text1()).child(user)),
                    ),
            )
            .child(
                div()
                    .id("power")
                    .relative()
                    .h(sp(28.))
                    .px(sp(8.))
                    .flex()
                    .items_center()
                    .gap(sp(7.))
                    .border_1()
                    .border_color(if self.power_open { accent() } else { stroke() })
                    .when(self.power_open, |d| d.bg(hover_bg()))
                    .hover(|s| s.bg(hover_bg()).border_color(theme::rule_strong()))
                    .active(|s| s.bg(press_bg()))
                    .on_click(cx.listener(|menu, _, _, cx| {
                        menu.power_open = !menu.power_open;
                        menu.context_menu = None;
                        cx.notify();
                    }))
                    .child(svg().path(assets::POWER).size(sp(12.)).flex_none().text_color(if self.power_open { accent() } else { text2() }))
                    .child(theme::tracked("POWER", 9., 1.1, gpui::FontWeight::NORMAL, text2()))
                    .when(self.power_open, |d| d.child(theme::marker(sp(4.).into()))),
            )
            .into_any_element()
    }

    fn flyout() -> gpui::Stateful<gpui::Div> {
        div()
            .id("flyout")
            .occlude()
            .flex()
            .flex_col()
            .bg(flyout_bg())
            .border_1()
            .border_color(theme::rule_strong())
            .text_size(sp(12.))
    }

    /// A popup masthead, the bar's inverse paper strip: a name on the left, a short
    /// tag on the right. Every flyout and the folder use it, so they read as siblings.
    fn flyout_header(name: impl Into<SharedString>, tag: &str) -> AnyElement {
        div()
            .h(sp(28.))
            .px(sp(11.))
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(sp(12.))
            .bg(theme::paper())
            .text_color(theme::on_paper())
            .child(div().min_w_0().truncate().text_size(sp(11.)).font_weight(gpui::FontWeight::MEDIUM).child(name.into()))
            .child(theme::tracked(tag, 9., 1.1, gpui::FontWeight::NORMAL, theme::on_paper()))
            .into_any_element()
    }

    fn flyout_item(id: impl Into<gpui::ElementId>, number: usize, icon: &'static str, label: &'static str) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .mx(sp(4.))
            .mb(sp(2.))
            .h(sp(32.))
            .px(sp(7.))
            .flex()
            .items_center()
            .gap(sp(9.))
            .border_1()
            .border_color(gpui::transparent_black())
            .hover(|s| s.bg(hover_bg()).border_color(accent()))
            .active(|s| s.bg(press_bg()).border_color(accent()))
            .child(div().w(sp(16.)).flex_none().text_size(sp(8.)).text_color(text3()).child(format!("{number:02}")))
            // flex_none: a long label ("Открепить от начального экрана") squeezed the glyph to a dot.
            .child(svg().path(icon).size(sp(13.)).flex_none().text_color(text2()))
            .child(div().whitespace_nowrap().child(label))
    }

    /// The open folder over the panel: a name you can click to edit, and its apps.
    /// Dragging an app past the folder's edge closes it, so the app can go anywhere.
    fn render_folder(&mut self, v: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let catalog = self.catalog(cx);
        let PinView::Folder { name, apps, .. } = self.pin_views(cx).into_iter().nth(v)? else { return None };
        let mark = self.drop_hint.as_ref().map(|h| h.mark);

        let title: AnyElement = match &self.renaming {
            Some(text) => div()
                .h(sp(30.))
                .px(sp(8.))
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(0x0000003a))
                .border_1()
                .border_color(accent())
                .text_size(sp(11.))
                .child(div().whitespace_nowrap().child(text.clone()))
                .child(self.caret.clone())
                .into_any_element(),
            None => div()
                .id("folder-name")
                .h(sp(30.))
                .px(sp(8.))
                .flex()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(hover_bg()))
                .text_size(sp(11.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .child(div().truncate().child(name.clone()))
                .on_click(cx.listener(move |menu, _, _, cx| {
                    menu.renaming = Some(name.to_string());
                    cx.notify();
                }))
                .into_any_element(),
        };

        let tiles: Vec<AnyElement> = apps
            .iter()
            .enumerate()
            .map(|(k, &i)| {
                let app = &catalog.apps[i];
                let id = app.id.clone();
                Self::tile_frame(("folder-tile", k), self.folder_sel == Some(k), k + 1, Self::app_icon(app, 32.), app.name.clone().into())
                    .when(mark == Some(Mark::FolderBefore(k)), |d| d.child(Self::drop_bar(true)))
                    .when(mark == Some(Mark::FolderAfter(k)), |d| d.child(Self::drop_bar(false)))
                    .on_click(Self::launch_listener(i, cx))
                    .on_mouse_down(MouseButton::Left, Self::press_listener(cx))
                    .on_mouse_down(MouseButton::Right, Self::context_listener(i, cx))
                    .on_drag(Self::app_drag(i, app, true), Self::drag_preview(catalog.clone()))
                    .on_drag_move(cx.listener(move |menu, ev: &DragMoveEvent<DragItem>, _, cx| {
                        let pos = ev.event.position;
                        if menu.open_folder.is_none() || !ev.bounds.contains(&pos) {
                            return;
                        }
                        let item = ev.drag(cx);
                        let hint = match &item.what {
                            Dragged::App(dragged) if item.from_folder && *dragged != id => {
                                let after = (pos.x - ev.bounds.left()) / ev.bounds.size.width >= 0.5;
                                Some(DropHint {
                                    at: DropAt::InFolder { target: id.clone(), after },
                                    mark: if after { Mark::FolderAfter(k) } else { Mark::FolderBefore(k) },
                                    bounds: ev.bounds,
                                })
                            }
                            _ => None,
                        };
                        menu.set_hint(hint, cx);
                    }))
                    .into_any_element()
            })
            .collect();
        let mut grid = Vec::new();
        let mut tiles = tiles.into_iter().peekable();
        while tiles.peek().is_some() {
            grid.push(div().flex().children(tiles.by_ref().take(FOLDER_COLS)));
        }

        let folder = div()
            .id("folder")
            .occlude()
            .w(sp(FOLDER_COLS as f32 * TILE_W + 32.))
            .flex()
            .flex_col()
            .bg(flyout_bg())
            .border_1()
            .border_color(theme::rule_strong())
            .text_size(sp(11.))
            .child(Self::flyout_header("FOLDER", &format!("{:02}", v + 1)))
            .child(
                div()
                    .h(sp(36.))
                    .px(sp(12.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_b_1()
                    .border_color(stroke())
                    .child(title),
            )
            .child(div().p(sp(16.)).flex().flex_col().children(grid))
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.stop_propagation()))
            // Occluding elements hide the root from drops, so they take drops themselves.
            .on_drop(cx.listener(|menu, item: &DragItem, window, cx| menu.finish_drag(item, window, cx)))
            .on_drag_move(cx.listener(|menu, ev: &DragMoveEvent<DragItem>, _, cx| {
                if ev.drag(cx).from_folder && menu.open_folder.is_some() && !ev.bounds.contains(&ev.event.position) {
                    menu.drop_hint = None;
                    menu.close_folder(cx);
                }
            }));

        // A light scrim over the rest of the panel; a click on it closes the folder.
        Some(
            div()
                .id("folder-scrim")
                .absolute()
                .top(sp(0.))
                .left(sp(0.))
                .size_full()
                .occlude()
                .flex()
                .flex_col()
                .items_center()
                .pt(sp(100.))
                .bg(rgba(0x00000066))
                .on_drop(cx.listener(|menu, item: &DragItem, window, cx| menu.finish_drag(item, window, cx)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|menu, _, _, cx| {
                        if menu.context_menu.take().is_none() {
                            menu.close_folder(cx);
                        }
                        cx.notify();
                    }),
                )
                .child(folder)
                .into_any_element(),
        )
    }

    fn render_power_flyout(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let items = PowerAction::ALL.into_iter().enumerate().map(|(k, action)| {
            Self::flyout_item(("power-action", k), k + 1, action.icon(), action.label())
                .on_click(cx.listener(move |menu, _, window, cx| menu.run_power(action, window, cx)))
        });
        div()
            .absolute()
            .right(sp(32.))
            .bottom(sp(58.))
            .w(sp(232.))
            .child(
                Self::flyout()
                    .on_mouse_down_out(cx.listener(|menu, _, _, cx| {
                        menu.power_open = false;
                        cx.notify();
                    }))
                    .child(Self::flyout_header("SYSTEM", "PWR"))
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
        let app = catalog.apps.get(index);
        let pinned = app.is_some_and(|a| self.shell.read(cx).state.is_pinned(&a.id));
        let name = app.map(|a| a.name.clone()).unwrap_or_default();
        deferred(
            anchored().position(position).snap_to_window().child(
                div().min_w(sp(268.)).opacity(shown).child(
                    Self::flyout()
                        .on_mouse_down_out(cx.listener(|menu, _, _, cx| {
                            menu.context_menu = None;
                            cx.notify();
                        }))
                        .child(Self::flyout_header(name, "APP"))
                        .child(
                            Self::flyout_item("ctx-open", 1, assets::OPEN, "Открыть")
                                .on_click(Self::launch_listener(index, cx)),
                        )
                        .child(
                            Self::flyout_item(
                                "ctx-pin",
                                2,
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
        // Text without an explicit size and line heights follow the same zoom.
        window.set_rem_size(sp(16.));

        let body: AnyElement = if !self.query.is_empty() {
            self.render_search(cx).into_any_element()
        } else {
            self.render_home(cx).into_any_element()
        };
        let folder = match self.open_folder {
            Some(v) if self.query.is_empty() => self.render_folder(v, cx),
            _ => None,
        };
        if self.open_folder.is_some() && folder.is_none() {
            // The folder went away (its apps were uninstalled or moved out).
            self.open_folder = None;
            self.folder_sel = None;
            self.renaming = None;
        }
        let power = self.power_open.then(|| self.render_power_flyout(cx));
        let context = self
            .context_menu
            .map(|(index, position)| self.render_context_menu(index, position, shown, cx));

        let panel = div()
            .relative()
            .w(sp(PANEL_W))
            .h(sp(PANEL_H))
            .flex()
            .flex_col()
            .bg(panel_bg(self.shell.read(cx).opacity))
            .border_1()
            .border_color(theme::rule_strong())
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
            .child(self.render_header())
            .child(self.render_search_box(cx))
            .child(body)
            .child(self.render_footer(cx))
            .children(folder)
            .children(power)
            // The registration marks sit just inside the frame, over the surface but under
            // the flyouts that are anchored outside it.
            .child(theme::crosshair(sp(11.), sp(11.), theme::rule_strong()))
            .child(theme::crosshair(sp(PANEL_W - 11.), sp(11.), theme::rule_strong()))
            .child(theme::crosshair(sp(11.), sp(PANEL_H - 11.), theme::rule_strong()))
            .child(theme::crosshair(sp(PANEL_W - 11.), sp(PANEL_H - 11.), theme::rule_strong()))
            // The panel slides up and fades in (180 ms); closing runs the same path back
            // down in 120 ms. Both decelerate, so the close is mostly gone in ~40 ms.
            .opacity(shown)
            .top(sp((1. - shown) * SLIDE));

        div()
            .id("root")
            .track_focus(&self.focus)
            .key_context("StartMenu")
            .on_key_down(cx.listener(Self::on_key))
            .on_drag_move(cx.listener(|menu, ev: &DragMoveEvent<DragItem>, _, cx| menu.track_drag(ev, cx)))
            // The overlay covers the whole output, so every drag ends here.
            .on_drop(cx.listener(|menu, item: &DragItem, window, cx| menu.finish_drag(item, window, cx)))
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
            .pb(sp(GAP_ABOVE_BAR))
            .font_family(theme::MONO)
            .text_color(text1())
            .child(panel)
            .children(context)
    }
}
