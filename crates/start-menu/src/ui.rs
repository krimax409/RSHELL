//! The Start menu: an application archive in the bar's RhinE language on a
//! wlr-layer-shell surface.
//!
//! `Shell` lives as long as the daemon and owns the catalog and the pins; each time the menu
//! opens a new layer surface is created with a fresh `Menu` view, and it is destroyed on close.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, DragMoveEvent, Entity,
    FocusHandle, Hsla, KeyDownEvent, MouseButton, MouseDownEvent, Pixels, Point,
    ScrollHandle, SharedString, Size, Window, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowKind, WindowOptions, anchored, deferred, div,
    img, layer_shell::*, point, prelude::*, px, rgba, svg,
};

use crate::apps::{self, AppEntry};
use crate::assets;
use crate::search::{self, SearchRow};
use crate::state::{DropAt, Dragged, Pin, State};
use crate::theme;

mod layouts;
mod presentation;
use layouts::{Layout, TileSpec, TileStyle};
use presentation::TileContent;

// Geometry, in logical pixels.
const GAP_ABOVE_BAR: f32 = 12.;
/// A 32 px icon and two 14 px label lines under 12 px of air: 12 + 32 + 6 + 28.
/// Brackets and the marker are drawn over the cell and take no space.
const TILE_H: f32 = 88.;
const TILE_PAD_TOP: f32 = 12.;
const TILE_GAP: f32 = 6.;
/// Classic tile width, also used in the shared folder and drag preview.
const TILE_W: f32 = 96.;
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
static CONFIGURED_SCALE: AtomicU32 = AtomicU32::new(0x3f80_0000); // 1.0
// Effective scale of the single open menu (clamped to its output).
static UI_SCALE: AtomicU32 = AtomicU32::new(0x3f80_0000); // 1.0

fn ui_scale() -> f32 {
    f32::from_bits(UI_SCALE.load(Ordering::Relaxed))
}

/// Logical pixels times the UI zoom. Every size in the layout goes through this;
/// scroll offsets and pointer math stay in plain `px`.
fn sp(v: f32) -> Pixels {
    px(v * ui_scale())
}

/// A tracked label whose size and spacing follow the menu's UI zoom. Bar, popup and
/// preview labels keep calling `theme::tracked` unscaled.
fn tracked(text: &str, size: f32, tracking: f32, weight: gpui::FontWeight, color: Hsla) -> gpui::Div {
    theme::tracked_scaled(text, size, tracking, weight, color, ui_scale())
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

/// The desired visibility of the menu, bumped whenever that intent changes, and the
/// generation of an in-flight `open_window`. Async completions compare against this so a
/// late finish cannot open a menu that was hidden meanwhile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct VisibilityState {
    desired: bool,
    generation: u64,
    opening: Option<u64>,
}

impl VisibilityState {
    /// Records the desired visibility. Repeating the current intent is idempotent and
    /// returns the same generation.
    fn set_desired(&mut self, desired: bool) -> u64 {
        if self.desired != desired {
            self.desired = desired;
            self.generation = self.generation.wrapping_add(1);
        }
        self.generation
    }

    /// Flips the desired visibility and returns the new desired state.
    fn toggle(&mut self) -> bool {
        let desired = !self.desired;
        self.set_desired(desired);
        desired
    }

    /// Starts an open request unless one is already in flight.
    fn begin_open(&mut self) -> Option<u64> {
        if self.opening.is_some() {
            return None;
        }
        self.opening = Some(self.generation);
        self.opening
    }

    /// Clears the in-flight open if this completion belongs to it.
    fn finish_open(&mut self, generation: u64) -> bool {
        if self.opening == Some(generation) {
            self.opening = None;
            true
        } else {
            false
        }
    }

    /// Clears a failed open request. Only drop the pending intent when this failure
    /// still belongs to the current desired state; a newer show after a hide keeps its
    /// intent and is retried by the caller.
    fn open_failed(&mut self, generation: u64) {
        let was_current = self.opening == Some(generation);
        self.finish_open(generation);
        if was_current && self.generation == generation {
            self.desired = false;
            self.generation = self.generation.wrapping_add(1);
        }
    }
}

pub struct Shell {
    catalog: Arc<Catalog>,
    state: State,
    user: SharedString,
    /// Panel tint opacity, 0..1.
    opacity: f32,
    layout: Layout,
    menu: Option<WindowHandle<Menu>>,
    visibility: VisibilityState,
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
        self.layout = Layout::parse(config.get("layout").and_then(|v| v.as_str()));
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
        CONFIGURED_SCALE.store(scale.to_bits(), Ordering::Relaxed);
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
            layout: Layout::Classic,
            menu: None,
            visibility: VisibilityState::default(),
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
    // Register the show intent before the background task starts, so a hide arriving
    // while the catalog loads can cancel it.
    let show_generation = if then_show {
        Some(shell.update(cx, |s, _| s.visibility.set_desired(true)))
    } else {
        None
    };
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
            if let Some(generation) = show_generation {
                let still_wanted = {
                    let s = shell.read(cx);
                    s.visibility.desired && s.visibility.generation == generation
                };
                if still_wanted {
                    show(&shell, cx);
                }
            }
        });
    })
    .detach();
}

/// The live menu window, if any. Clears a handle whose surface is already gone.
fn current(shell: &Entity<Shell>, cx: &mut App) -> Option<WindowHandle<Menu>> {
    let handle = shell.read(cx).menu?;
    match handle.update(cx, |_, _, _| ()) {
        Ok(()) => Some(handle),
        Err(_) => {
            shell.update(cx, |s, _| {
                s.menu = None;
                s.visibility.opening = None;
                s.visibility.set_desired(false);
            });
            None
        }
    }
}

pub fn toggle(shell: &Entity<Shell>, cx: &mut App) {
    let show_now = shell.update(cx, |s, _| s.visibility.toggle());
    if show_now {
        show(shell, cx);
    } else {
        hide(shell, cx);
    }
}

pub fn hide(shell: &Entity<Shell>, cx: &mut App) {
    let pending_open = shell.update(cx, |s, _| {
        s.visibility.set_desired(false);
        s.visibility.opening.is_some()
    });
    if let Some(handle) = current(shell, cx) {
        let _ = handle.update(cx, |menu, window, cx| menu.close(window, cx));
    }
    // If the window has not appeared yet, release the bar hold at once; the late
    // completion will close the fresh surface instead of showing it.
    if pending_open {
        crate::bar::menu_state_changed(false, cx);
    }
}

pub fn show(shell: &Entity<Shell>, cx: &mut App) {
    if current(shell, cx).is_some() {
        shell.update(cx, |s, _| {
            s.visibility.set_desired(true);
        });
        return;
    }
    let was_desired = shell.read(cx).visibility.desired;
    let started = shell.update(cx, |s, _| {
        s.visibility.set_desired(true);
        if s.visibility.opening.is_some() {
            return None;
        }
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        drop(s.heap_trim.take());
        s.reload_config();
        s.visibility.begin_open()
    });
    let Some(request_generation) = started else {
        // An open is already in flight; restore the bar hold if this show follows a hide.
        if !was_desired {
            crate::bar::menu_state_changed(true, cx);
        }
        return;
    };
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
            let mut outcome: Option<(WindowHandle<Menu>, bool)> = None;
            shell.update(cx, |s, _| {
                let current_open = s.visibility.finish_open(request_generation);
                match result {
                    Ok(handle) => {
                        if current_open && s.visibility.desired && s.menu.is_none() {
                            s.menu = Some(handle);
                        } else if s.menu.is_none() && !s.visibility.desired {
                            // Hidden while opening: close the fresh surface, but remember its
                            // handle so the deferred close clears the slot.
                            s.menu = Some(handle);
                            outcome = Some((handle, true));
                        } else {
                            // Another window is already present, or this completion is stale.
                            outcome = Some((handle, false));
                        }
                    }
                    Err(err) => {
                        s.visibility.open_failed(request_generation);
                        eprintln!("start-menu: cannot open the layer surface: {err:#}");
                    }
                }
            });
            if let Some((handle, close_normally)) = outcome {
                if close_normally {
                    let closed = handle
                        .update(cx, |menu, window, cx| menu.close(window, cx))
                        .is_ok();
                    if !closed {
                        shell.update(cx, |s, _| {
                            if s.menu == Some(handle) {
                                s.menu = None;
                                s.visibility.opening = None;
                                s.visibility.set_desired(false);
                            }
                        });
                        crate::bar::menu_state_changed(false, cx);
                    }
                } else {
                    let _ = handle.update(cx, |_, window, _| {
                        window.remove_window();
                    });
                }
            }
            if failed {
                let retry = {
                    let s = shell.read(cx);
                    s.visibility.desired && s.menu.is_none() && s.visibility.opening.is_none()
                };
                if retry {
                    show(&shell, cx);
                }
            }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Section {
    Pinned,
    All,
}

/// One row of the scrolling home page. Rows are the direct children of the scroll
/// container, so a row index is also the `ScrollHandle` item index.
#[derive(Clone, Debug, PartialEq)]
enum HomeRow {
    Gap(f32),
    Header(Section),
    Hint(&'static str),
    /// Pins, as indices into [`Menu::pin_views`], and the row's column capacity.
    Pins(Vec<usize>, usize),
    /// App indices and the row's column capacity.
    Tiles(Vec<usize>, usize),
    Letter(String),
    /// A full-width trailing strip that accepts a drop after the last pin. Used when
    /// the last pinned row is complete and has no free cell left for the end target.
    EndZone(f32),
}

impl HomeRow {
    /// The items of a selectable row and how many columns the row is laid out in.
    fn items(&self) -> Option<(&[usize], usize)> {
        match self {
            HomeRow::Pins(items, cols) | HomeRow::Tiles(items, cols) => Some((items, *cols)),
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

/// What the keyboard selection or a click activates, named by a stable app id or
/// folder key instead of a catalog/pin index.
enum Picked {
    App(String),
    Folder(String),
}

/// Resolves the stored pins against the catalog. A folder's key is its first stored app
/// id, even if that app is no longer installed, so the key stays stable across reloads.
fn resolve_pin_views(catalog: &Catalog, state: &State) -> Vec<PinView> {
    state
        .pinned
        .iter()
        .filter_map(|pin| match pin {
            Pin::App(id) => catalog.by_id.get(id).copied().map(PinView::App),
            Pin::Folder { name, apps } => {
                let resolved: Vec<usize> =
                    apps.iter().filter_map(|id| catalog.by_id.get(id).copied()).collect();
                if resolved.is_empty() {
                    return None;
                }
                let key = apps.first()?.clone();
                Some(PinView::Folder { key, name: name.clone().into(), apps: resolved })
            }
        })
        .collect()
}

/// The canonical key (first stored app id) of the folder containing `key`.
fn folder_key_containing(state: &State, key: &str) -> Option<String> {
    state.pinned.iter().find_map(|pin| match pin {
        Pin::Folder { apps, .. } if apps.iter().any(|app| app == key) => apps.first().cloned(),
        _ => None,
    })
}

/// The canonical key of the folder containing `key` if at least one of its apps is installed.
fn visible_folder_key(catalog: &Catalog, state: &State, key: &str) -> Option<String> {
    state.pinned.iter().find_map(|pin| match pin {
        Pin::Folder { apps, .. } if apps.iter().any(|app| app == key) => {
            if apps.iter().any(|app| catalog.by_id.contains_key(app)) {
                apps.first().cloned()
            } else {
                None
            }
        }
        _ => None,
    })
}

/// Keeps the selected item across a list change: by stable id when it is still present,
/// otherwise clamps the previous index into the new range.
fn normalize_selection(previous: usize, selected_id: Option<&str>, new_ids: &[&str]) -> usize {
    if let Some(id) = selected_id
        && let Some(position) = new_ids.iter().position(|candidate| *candidate == id)
    {
        return position;
    }
    previous.min(new_ids.len().saturating_sub(1))
}

/// A label for the letter groups in the index. Neither a header nor a gap is selectable.
fn index_letter(name: &str) -> String {
    name.chars().next().filter(|c| c.is_alphabetic())
        .map_or_else(|| "#".into(), |c| c.to_uppercase().collect())
}

/// One row model for every layout: input, painting and drop targets agree on positions.
fn home_rows_for(catalog: &Catalog, state: &State, pins_expanded: bool, layout: Layout) -> Vec<HomeRow> {
    let spec = layout.spec();
    let n_pins = resolve_pin_views(catalog, state).len();
    let mut rows = vec![HomeRow::Gap(if layout == Layout::Classic { 12. } else { 8. }), HomeRow::Header(Section::Pinned)];
    let mut full_pins = false;
    if n_pins == 0 {
        rows.push(HomeRow::Hint("Перетащите сюда приложение или закрепите его через правый клик."));
    } else {
        let shown = if pins_expanded { n_pins } else { n_pins.min(spec.pins * spec.pin_rows) };
        let pins: Vec<usize> = (0..shown).collect();
        rows.extend(pins.chunks(spec.pins).map(|c| HomeRow::Pins(c.to_vec(), spec.pins)));
        full_pins = shown > 0 && shown.is_multiple_of(spec.pins);
    }
    // A complete last pinned row has no spare cell for dropping at the end.
    rows.push(if full_pins { HomeRow::EndZone(18.) } else { HomeRow::Gap(18.) });
    rows.push(HomeRow::Header(Section::All));
    if layout.alphabetic() {
        let mut previous = String::new();
        for (i, app) in catalog.apps.iter().enumerate() {
            let letter = index_letter(&app.name);
            if letter != previous {
                rows.push(HomeRow::Letter(letter.clone()));
                previous = letter;
            }
            rows.push(HomeRow::Tiles(vec![i], 1));
        }
    } else {
        let all: Vec<usize> = (0..catalog.apps.len()).collect();
        rows.extend(all.chunks(spec.apps).map(|c| HomeRow::Tiles(c.to_vec(), spec.apps)));
    }
    rows.push(HomeRow::Gap(16.));
    rows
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

    fn needs_confirmation(self) -> bool {
        matches!(self, Self::SignOut | Self::Restart | Self::Shutdown)
    }

    fn command(self, session: Option<&str>) -> Vec<String> {
        // Never terminate every session of the user. If the graphical session
        // was not exported, logind will resolve "self" or refuse the request.
        let session = session.filter(|s| !s.is_empty()).unwrap_or("self");
        let args: &[&str] = match self {
            Self::Lock => &["loginctl", "--", "lock-session", session],
            Self::Sleep => &["systemctl", "suspend"],
            Self::SignOut => &["loginctl", "--", "terminate-session", session],
            Self::Restart => &["systemctl", "reboot"],
            Self::Shutdown => &["systemctl", "poweroff"],
        };
        args.iter().map(|arg| (*arg).into()).collect()
    }
}

#[derive(Clone, Copy)]
enum DragScroll {
    Apps,
    Pins,
    Folder,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PowerView {
    Actions,
    Confirm(PowerAction),
}

pub struct Menu {
    shell: Entity<Shell>,
    layout: Layout,
    focus: FocusHandle,
    caret: Entity<Caret>,
    query: String,
    /// Search results as stable app ids in ranked order.
    results: Vec<String>,
    /// Selected search result.
    sel: usize,
    /// Keyboard selection on the home page as (row, column); `None` until an arrow key.
    home_sel: Option<(usize, usize)>,
    scroll: ScrollHandle,
    pin_scroll: ScrollHandle,
    search_scroll: ScrollHandle,
    folder_scroll: Option<ScrollHandle>,
    pins_expanded: bool,
    power: Option<PowerView>,
    /// The right-clicked app's stable id and the flyout position.
    context_menu: Option<(String, Point<Pixels>)>,
    was_active: bool,
    /// Set once the window has been removed.
    closing: bool,
    /// The open folder, identified by its stable [`PinView`] folder key.
    open_folder: Option<String>,
    /// Keyboard selection inside the open folder, by stable app id.
    folder_sel: Option<String>,
    /// The folder name being edited.
    renaming: Option<String>,
    drop_hint: Option<DropHint>,
    /// Where the left button went down on a tile, to tell a click from a drag.
    press: Option<Point<Pixels>>,
    /// Edge autoscroll speed during a drag, px per tick; positive scrolls up.
    autoscroll: f32,
    drag_scroll: DragScroll,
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
        // Development aid for screenshots: START_MENU_PREVIEW=power|context|folder|search.
        let preview = std::env::var("START_MENU_PREVIEW").unwrap_or_default();
        let preview_query = if preview == "search" { "brave".to_string() } else { String::new() };
        let (preview_results, preview_folder, preview_context) = {
            let shell = shell.read(cx);
            let preview_results: Vec<String> = if preview_query.is_empty() {
                Vec::new()
            } else {
                let mut indices = search::search(&shell.catalog.rows, &preview_query);
                indices.truncate(SEARCH_MAX);
                indices
                    .into_iter()
                    .filter_map(|i| shell.catalog.apps.get(i).map(|app| app.id.clone()))
                    .collect()
            };
            let preview_folder = (preview == "folder")
                .then(|| {
                    resolve_pin_views(&shell.catalog, &shell.state).into_iter().find_map(|view| match view {
                        PinView::Folder { key, apps, .. } => Some((
                            key,
                            apps.first()
                                .and_then(|&i| shell.catalog.apps.get(i))
                                .map(|app| app.id.clone()),
                        )),
                        PinView::App(_) => None,
                    })
                })
                .flatten();
            let preview_context = (preview == "context")
                .then(|| shell.catalog.apps.first().map(|app| app.id.clone()))
                .flatten()
                .map(|id| (id, point(px(1100.), px(860.))));
            (preview_results, preview_folder, preview_context)
        };
        let preview_folder_key = preview_folder.as_ref().map(|(key, _)| key.clone());
        let preview_folder_sel = preview_folder.and_then(|(_, first)| first);
        let layout = shell.read(cx).layout;
        Self {
            power: (preview == "power").then_some(PowerView::Actions),
            context_menu: preview_context,
            layout,
            shell,
            focus,
            caret: cx.new(Caret::new),
            query: preview_query,
            results: preview_results,
            sel: 0,
            home_sel: None,
            scroll: ScrollHandle::new(),
            pin_scroll: ScrollHandle::new(),
            search_scroll: ScrollHandle::new(),
            folder_scroll: (layout != Layout::Classic).then(ScrollHandle::new),
            pins_expanded: false,
            was_active: false,
            closing: false,

            open_folder: preview_folder_key,
            folder_sel: preview_folder_sel,
            renaming: None,
            drop_hint: None,
            press: None,
            autoscroll: 0.,
            drag_scroll: DragScroll::Apps,
            autoscroll_running: false,
        }
    }

    fn catalog(&self, cx: &App) -> Arc<Catalog> {
        self.shell.read(cx).catalog.clone()
    }

    /// Destroys the surface at once. The menu has no open or close animation: it is
    /// opened by a keyboard shortcut dozens of times a day, and animation there reads
    /// as delay.
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        // A folder name still being edited is committed on every close path
        // (click outside, escape/deactivation, launch) before the view goes away.
        self.commit_rename(cx);
        self.shell.update(cx, |s, _| {
            s.visibility.set_desired(false);
        });
        self.closing = true;
        crate::bar::menu_state_changed(false, cx);
        self.remove(window, cx);
    }

    fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let me = window.window_handle().downcast::<Menu>();
        window.remove_window();
        let shell = self.shell.clone();
        cx.defer(move |cx| {
            shell.update(cx, |s, _cx| {
                if s.menu == me {
                    s.menu = None;
                    s.visibility.opening = None;
                    s.visibility.set_desired(false);
                    #[cfg(all(target_os = "linux", target_env = "gnu"))]
                    s.reclaim_heap(Duration::from_millis(400), _cx);
                }
            })
        });
    }


    fn refresh_results(&mut self, cx: &mut Context<Self>) {
        let catalog = self.catalog(cx);
        let selected_id = self.results.get(self.sel).cloned();
        let new_results: Vec<String> = search::search(&catalog.rows, &self.query)
            .into_iter()
            .take(SEARCH_MAX)
            .filter_map(|index| catalog.apps.get(index).map(|app| app.id.clone()))
            .collect();
        let result_ids: Vec<&str> = new_results.iter().map(String::as_str).collect();
        self.sel = normalize_selection(self.sel, selected_id.as_deref(), &result_ids);
        self.results = new_results;

        // Drop a context menu whose app left the catalog; otherwise it re-resolves by id.
        let stale_context = self
            .context_menu
            .as_ref()
            .is_some_and(|(id, _)| !catalog.by_id.contains_key(id));
        if stale_context {
            self.context_menu = None;
        }

        // Re-resolve the open folder by its stable key and normalize its selection.
        if self.open_folder.is_some() {
            let resolved = self.resolved_open_folder(cx);
            match resolved {
                Some((_, PinView::Folder { apps, .. })) => {
                    let folder_ids: Vec<String> = apps
                        .iter()
                        .filter_map(|&index| catalog.apps.get(index))
                        .map(|app| app.id.clone())
                        .collect();
                    let ids: Vec<&str> = folder_ids.iter().map(String::as_str).collect();
                    let selected = self.folder_sel.clone();
                    if let Some(selected) = selected.as_deref() {
                        let position = normalize_selection(0, Some(selected), &ids);
                        self.folder_sel = folder_ids.get(position).cloned();
                    }
                }
                Some(_) => {}
                None => {
                    // The folder vanished or became invisible: commit a typed name if
                    // possible, then clear the folder state safely.
                    self.commit_rename(cx);
                    self.open_folder = None;
                    self.folder_sel = None;
                    self.renaming = None;
                }
            }
        }

        if let Some((row, col)) = self.home_sel {
            let rows = self.home_rows(cx);
            let valid = rows
                .get(row)
                .and_then(HomeRow::items)
                .is_some_and(|(items, _)| col < items.len());
            if !valid {
                self.home_sel = None;
            }
        }
    }

    fn set_query(&mut self, query: String, cx: &mut Context<Self>) {
        // Commit any folder rename before leaving the folder view.
        self.commit_rename(cx);
        self.query = query;
        self.search_scroll.set_offset(point(px(0.), px(0.)));
        self.results.clear();
        self.sel = 0;
        self.power = None;
        self.context_menu = None;
        // Typing searches; an open folder gives way.
        self.open_folder = None;
        self.folder_sel = None;
        self.renaming = None;
        self.refresh_results(cx);
        cx.notify();
    }

    fn pin_views(&self, cx: &App) -> Vec<PinView> {
        let shell = self.shell.read(cx);
        resolve_pin_views(&shell.catalog, &shell.state)
    }

    /// The home page as one continuous list: pinned, then every app.
    fn home_rows(&self, cx: &App) -> Vec<HomeRow> {
        let shell = self.shell.read(cx);
        home_rows_for(&shell.catalog, &shell.state, self.pins_expanded, self.layout)
    }

    fn all_header_row(rows: &[HomeRow]) -> Option<usize> {
        rows.iter().position(|r| matches!(r, HomeRow::Header(Section::All)))
    }

    fn pinned_scroll(&self) -> &ScrollHandle {
        if self.layout.side_by_side() { &self.pin_scroll } else { &self.scroll }
    }

    /// The keyboard keeps one logical row space. Folio maps it onto two independently
    /// scrolling panes, and all other layouts use one direct row-to-scroll mapping.
    fn reveal_home_row(&self, rows: &[HomeRow], row: usize, top: bool) {
        let (scroll, local_row) = match Self::all_header_row(rows) {
            Some(split) if self.layout.side_by_side() && row >= split => (&self.scroll, row - split),
            Some(_) if self.layout.side_by_side() => (&self.pin_scroll, row),
            _ => (&self.scroll, row),
        };
        if top {
            scroll.scroll_to_top_of_item(local_row);
        } else {
            scroll.scroll_to_item(local_row);
        }
    }

    fn reset_home_scroll(&self) {
        self.scroll.set_offset(point(px(0.), px(0.)));
        if self.layout.side_by_side() {
            self.pin_scroll.set_offset(point(px(0.), px(0.)));
        }
    }

    fn launch(&mut self, app_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let catalog = self.catalog(cx);
        let Some(&index) = catalog.by_id.get(app_id) else { return };
        let Some(app) = catalog.apps.get(index) else { return };
        self.commit_rename(cx);
        apps::launch(app);
        let id = app.id.clone();
        self.shell.update(cx, |s, _| {
            s.state.record_launch(&id);
            s.state.save();
        });
        self.close(window, cx);
    }

    fn toggle_pin(&mut self, app_id: &str, cx: &mut Context<Self>) {
        let catalog = self.catalog(cx);
        if !catalog.by_id.contains_key(app_id) {
            return;
        }
        let id = app_id.to_string();
        self.shell.update(cx, |s, cx| {
            s.state.toggle_pin(&id);
            s.state.save();
            cx.notify();
        });
        self.context_menu = None;
        self.home_sel = None;
        cx.notify();
    }

    fn request_power(&mut self, action: PowerAction, window: &mut Window, cx: &mut Context<Self>) {
        if self.power != Some(PowerView::Actions) {
            return;
        }
        if action.needs_confirmation() {
            self.power = Some(PowerView::Confirm(action));
            cx.notify();
        } else {
            self.run_power(action, window, cx);
        }
    }

    fn run_power(&mut self, action: PowerAction, window: &mut Window, cx: &mut Context<Self>) {
        let session = std::env::var("XDG_SESSION_ID").ok();
        let argv = action.command(session.as_deref());
        cx.background_spawn(async move {
            // These utilities don't need a transient scope. Unlike app launch,
            // a power request is never retried, even when it reports failure.
            let result = std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .env_remove("LD_LIBRARY_PATH")
                .status();
            match result {
                Ok(status) if status.success() => {}
                Ok(status) => eprintln!("start-menu: {} ({status})", action.label()),
                Err(err) => eprintln!("start-menu: {}: {err}", action.label()),
            }
        }).detach();
        self.close(window, cx);
    }

    fn activate(&mut self, picked: Picked, keyboard: bool, window: &mut Window, cx: &mut Context<Self>) {
        match picked {
            Picked::App(id) => self.launch(&id, window, cx),
            Picked::Folder(key) => self.open_folder_key(&key, keyboard, cx),
        }
    }

    fn open_folder_key(&mut self, key: &str, keyboard: bool, cx: &mut Context<Self>) {
        let current_key = {
            let shell = self.shell.read(cx);
            visible_folder_key(&shell.catalog, &shell.state, key)
        };
        let Some(current_key) = current_key else { return };
        self.commit_rename(cx);
        let catalog = self.catalog(cx);
        let views = self.pin_views(cx);
        let first_id = views.iter().find_map(|view| match view {
            PinView::Folder { key, apps, .. } if key == &current_key => apps
                .first()
                .and_then(|&index| catalog.apps.get(index))
                .map(|app| app.id.clone()),
            _ => None,
        });
        if let Some(scroll) = &self.folder_scroll {
            scroll.set_offset(point(px(0.), px(0.)));
        }
        self.open_folder = Some(current_key);
        self.folder_sel = if keyboard { first_id } else { None };
        self.renaming = None;
        self.context_menu = None;
        self.power = None;
        cx.notify();
    }

    /// Closes the open folder, keeping a name being edited.
    fn close_folder(&mut self, cx: &mut Context<Self>) {
        self.commit_rename(cx);
        self.open_folder = None;
        self.folder_sel = None;
        cx.notify();
    }

    /// Resolves the open folder by its stable key: the current pin-view index and view.
    fn resolved_open_folder(&self, cx: &App) -> Option<(usize, PinView)> {
        let stored = self.open_folder.as_deref()?;
        let shell = self.shell.read(cx);
        let key = visible_folder_key(&shell.catalog, &shell.state, stored)?;
        let views = resolve_pin_views(&shell.catalog, &shell.state);
        let index = views.iter().position(|view| match view {
            PinView::Folder { key: candidate, .. } => candidate == &key,
            PinView::App(_) => false,
        })?;
        let view = views.into_iter().nth(index)?;
        Some((index, view))
    }

    fn folder_key(&self, cx: &App) -> Option<String> {
        let stored = self.open_folder.as_deref()?;
        let shell = self.shell.read(cx);
        folder_key_containing(&shell.state, stored)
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
                Dragged::App(id) => Picked::App(id.clone()),
                Dragged::Folder(key) => Picked::Folder(key.clone()),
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
            // A drop outside the open folder closes it; inside, the stable key survives
            // and refresh_results normalizes the selected app.
            if self.open_folder.is_some() && !matches!(hint.at, DropAt::InFolder { .. }) {
                self.commit_rename(cx);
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
        let frac = if self.layout.side_by_side() {
            (ev.event.position.y - ev.bounds.top()) / ev.bounds.size.height
        } else {
            (ev.event.position.x - ev.bounds.left()) / ev.bounds.size.width
        };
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

    fn drag_scroll_handle(&self) -> Option<&ScrollHandle> {
        match self.drag_scroll {
            DragScroll::Apps => Some(&self.scroll),
            DragScroll::Pins => Some(&self.pin_scroll),
            DragScroll::Folder => self.folder_scroll.as_ref().filter(|_| self.open_folder.is_some()),
        }
    }

    /// Tracks the pointer during a drag: drops a hint the pointer left, and scrolls the
    /// list near its edges.
    fn track_drag(&mut self, ev: &DragMoveEvent<DragItem>, cx: &mut Context<Self>) {
        let pos = ev.event.position;
        if self.drop_hint.as_ref().is_some_and(|h| !h.bounds.contains(&pos)) {
            self.set_hint(None, cx);
        }
        self.drag_scroll = if self.open_folder.is_some() {
            DragScroll::Folder
        } else if self.layout.side_by_side()
            && pos.x >= self.pin_scroll.bounds().left() && pos.x <= self.pin_scroll.bounds().right()
        {
            DragScroll::Pins
        } else {
            DragScroll::Apps
        };
        let list = self.drag_scroll_handle().map(ScrollHandle::bounds).unwrap_or_default();
        let can_scroll = self.query.is_empty()
            && self.drag_scroll_handle().is_some_and(|scroll| scroll.max_offset().y > px(0.))
            && (!matches!(self.drag_scroll, DragScroll::Folder) || list.contains(&pos));
        let speed = if !can_scroll || pos.x < list.left() || pos.x > list.right() {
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
                        let Some(scroll) = menu.drag_scroll_handle() else {
                            menu.autoscroll_running = false;
                            return false;
                        };
                        let mut offset = scroll.offset();
                        offset.y = (offset.y + px(menu.autoscroll)).min(px(0.)).max(-scroll.max_offset().y);
                        scroll.set_offset(offset);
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
        let catalog = self.catalog(cx);
        if !self.query.is_empty() {
            return self.results.get(self.sel).cloned().map(Picked::App);
        }
        if self.open_folder.is_some() {
            let (_, view) = self.resolved_open_folder(cx)?;
            let PinView::Folder { apps, .. } = view else { return None };
            let selected = self.folder_sel.as_deref()?;
            let app = apps
                .iter()
                .filter_map(|&index| catalog.apps.get(index))
                .find(|app| app.id.as_str() == selected)?;
            return Some(Picked::App(app.id.clone()));
        }
        let (r, c) = self.home_sel?;
        let rows = self.home_rows(cx);
        let row = rows.get(r)?;
        let item = *row.items()?.0.get(c)?;
        Some(match row {
            HomeRow::Pins(..) => match self.pin_views(cx).into_iter().nth(item)? {
                PinView::App(index) => Picked::App(catalog.apps.get(index)?.id.clone()),
                PinView::Folder { key, .. } => Picked::Folder(key),
            },
            _ => Picked::App(catalog.apps.get(item)?.id.clone()),
        })
    }

    fn move_selection(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.open_folder.is_some() {
            let resolved = self.resolved_open_folder(cx);
            let Some((_, PinView::Folder { apps, .. })) = resolved else { return };
            let n = apps.len();
            if n == 0 {
                return;
            }
            let catalog = self.catalog(cx);
            let current = self.folder_sel.as_deref().and_then(|id| {
                apps.iter()
                    .position(|&index| catalog.apps.get(index).is_some_and(|app| app.id.as_str() == id))
            });
            let Some(s) = current else {
                self.folder_sel = apps
                    .first()
                    .and_then(|&index| catalog.apps.get(index))
                    .map(|app| app.id.clone());
                if let Some(scroll) = &self.folder_scroll {
                    scroll.scroll_to_top_of_item(0);
                }
                return;
            };
            let next = match key {
                "left" => s.saturating_sub(1),
                "right" => (s + 1).min(n - 1),
                "up" if s >= FOLDER_COLS => s - FOLDER_COLS,
                "down" if s + FOLDER_COLS < n => s + FOLDER_COLS,
                _ => s,
            };
            self.folder_sel = apps
                .get(next)
                .and_then(|&index| catalog.apps.get(index))
                .map(|app| app.id.clone());
            if let Some(scroll) = &self.folder_scroll {
                scroll.scroll_to_item(next / FOLDER_COLS);
            }
            return;
        }
        if !self.query.is_empty() {
            let n = self.results.len();
            if n == 0 {
                return;
            }
            let cur = self.sel.min(n - 1);
            self.sel = match key {
                "up" => cur.saturating_sub(1),
                "down" => (cur + 1).min(n - 1),
                "pageup" => cur.saturating_sub(8),
                "pagedown" => (cur + 8).min(n - 1),
                _ => cur,
            };
            self.reveal_search_selection();
            return;
        }

        let rows = self.home_rows(cx);
        let current = self
            .home_sel
            .filter(|(r, c)| rows.get(*r).and_then(HomeRow::items).is_some_and(|(items, _)| *c < items.len()));
        let Some((r, c)) = current else {
            self.home_sel = next_item_row(&rows, 0, 1).map(|r| (r, 0));
            self.reset_home_scroll();
            return;
        };
        let (items, cols) = rows[r].items().unwrap();
        let pane = if self.layout.side_by_side() { Self::all_header_row(&rows) } else { None };
        let vertical = |row: usize, step: isize, times: usize| {
            let mut target = row;
            for _ in 0..times {
                match next_item_row(&rows, target as isize + step, step) {
                    Some(t) if !pane.is_some_and(|split| (t < split) != (row < split)) => target = t,
                    _ => break,
                }
            }
            target
        };
        let (nr, nc) = match key {
            "right" if pane.is_some_and(|split| r < split) => (
                next_item_row(&rows, pane.unwrap() as isize + 1, 1).unwrap_or(r), 0
            ),
            "left" if c == 0 && pane.is_some_and(|split| r > split) => (
                next_item_row(&rows, 0, 1).filter(|&t| t < pane.unwrap()).unwrap_or(r), 0
            ),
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
        let follows_title = nr > 0 && matches!(rows[nr - 1], HomeRow::Header(_) | HomeRow::Letter(_));
        if follows_title && next_item_row(&rows, 0, 1) == Some(nr) {
            self.pinned_scroll().set_offset(point(px(0.), px(0.)));
        } else {
            self.reveal_home_row(&rows, if follows_title && key == "up" { nr - 1 } else { nr }, false);
        }
    }

    fn reveal_search_selection(&self) {
        if self.sel == 0 {
            self.search_scroll.set_offset(point(px(0.), px(0.)));
        } else {
            // BEST MATCH, result 0, APPLICATIONS, then results 1 and onward.
            self.search_scroll.scroll_to_item(self.sel + 2);
        }
    }

    /// Tab: jump to "All", and back to the top.
    fn jump_to_all(&mut self, cx: &mut Context<Self>) {
        let rows = self.home_rows(cx);
        let Some(all) = Self::all_header_row(&rows) else { return };
        let at_all = self.home_sel.is_some_and(|(row, _)| row > all);
        if at_all {
            self.pinned_scroll().set_offset(point(px(0.), px(0.)));
            self.home_sel = next_item_row(&rows, 0, 1)
                .filter(|&row| row < all)
                .map(|row| (row, 0));
        } else {
            self.reveal_home_row(&rows, all, true);
            self.home_sel = next_item_row(&rows, all as isize + 1, 1).map(|row| (row, 0));
        }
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
        // Flyouts are mouse-driven. Don't operate the app behind a flyout via Enter.
        if self.context_menu.is_some() || self.power.is_some() {
            if ks.key == "escape" {
                self.context_menu = None;
                self.power = match self.power {
                    Some(PowerView::Confirm(_)) => Some(PowerView::Actions),
                    _ => None,
                };
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        match ks.key.as_str() {
            "escape" => {
                if self.open_folder.is_some() {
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
            "home" | "end" if !self.query.is_empty() => {
                self.sel = if ks.key == "home" { 0 } else { self.results.len().saturating_sub(1) };
                self.reveal_search_selection();
            }
            "home" | "end" if self.open_folder.is_none() => {
                let rows = self.home_rows(cx);
                if ks.key == "home" {
                    self.reset_home_scroll();
                    self.home_sel = next_item_row(&rows, 0, 1).map(|row| (row, 0));
                } else {
                    self.scroll.scroll_to_bottom();
                    self.home_sel = next_item_row(&rows, rows.len() as isize - 1, -1)
                        .and_then(|row| rows[row].items().map(|(items, _)| (row, items.len() - 1)));
                }
            }
            "tab" if self.query.is_empty() && self.open_folder.is_none() => self.jump_to_all(cx),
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

    /// Right click opens the context menu for the app with this stable id.
    fn context_listener(
        app_id: String,
        cx: &mut Context<Self>,
    ) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
        cx.listener(move |menu: &mut Menu, ev: &MouseDownEvent, _, cx| {
            menu.power = None;
            menu.context_menu = Some((app_id.clone(), ev.position));
            cx.stop_propagation();
            cx.notify();
        })
    }

    fn launch_listener(
        app_id: String,
        cx: &mut Context<Self>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        cx.listener(move |menu: &mut Menu, _: &ClickEvent, window, cx| {
            menu.launch(&app_id, window, cx)
        })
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
                            .child(tracked("START", 9., 1.2, gpui::FontWeight::SEMIBOLD, theme::on_paper()))
                            .child(theme::marker(sp(4.).into())),
                    )
                    .child(tracked("ARCHIVE", 9., 1.5, gpui::FontWeight::NORMAL, text3())),
            )
            .child(tracked("LOCAL INDEX", 8., 1.2, gpui::FontWeight::NORMAL, text3()))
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
                .child(div().ml(sp(2.)).text_color(text2()).child("Поиск приложений"))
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
                    .child(tracked("FIND", 9., 1.2, gpui::FontWeight::MEDIUM, text2())),
            )
            .child(div().w(sp(12.)).flex_none())
            .child(div().text_size(sp(13.)).text_color(accent()).child(">"))
            .child(div().ml(sp(7.)).flex_1().min_w_0().text_size(sp(13.)).child(text))
            .child(div().pr(sp(12.)).child(tracked(&format!("{count:02}"), 8., 1.2, gpui::FontWeight::NORMAL, text3())))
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
        let label_el = tracked(label, 9., 1.0, gpui::FontWeight::NORMAL, text2());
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
            // The frame is always reserved so a drop target's accent border does not
            // shift the tile's contents; outside a drag it is transparent.
            .border_1()
            .border_color(gpui::transparent_black())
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
        Self::folder_glyph_at(apps, catalog, 32.)
    }

    fn folder_glyph_at(apps: &[usize], catalog: &Catalog, size: f32) -> AnyElement {
        let mini_size = size * 0.375;
        let mini = |k: usize| match apps.get(k) {
            Some(&i) => Self::app_icon(&catalog.apps[i], mini_size),
            None => div().size(sp(mini_size)).into_any_element(),
        };
        div()
            .size(sp(size))
            .flex_none()
            .p(sp(size * 0.09375))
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

    fn pin_drop_bar(&self, before: bool) -> AnyElement {
        let spec = self.layout.tile(Section::Pinned);
        if self.layout == Layout::Folio {
            return div()
                .absolute().left(sp(5.)).right(sp(5.)).h(sp(2.))
                .when(before, |d| d.top(sp(-1.)))
                .when(!before, |d| d.bottom(sp(-1.)))
                .bg(accent())
                .into_any_element();
        }
        if self.layout == Layout::Classic {
            return Self::drop_bar(before);
        }
        div()
            .absolute().top(sp(6.)).h(sp(spec.height - 12.)).w(sp(2.))
            .when(before, |d| d.left(sp(-1.)))
            .when(!before, |d| d.right(sp(-1.)))
            .bg(accent())
            .into_any_element()
    }

    /// A tile of the "All" grid: click launches, drag pins.
    fn tile(&self, r: usize, c: usize, i: usize, catalog: &Arc<Catalog>, cx: &mut Context<Self>) -> AnyElement {
        let app = &catalog.apps[i];
        let selected = self.home_sel == Some((r, c));
        let spec = self.layout.tile(Section::All);
        let detail = if spec.style == TileStyle::Directory {
            app.generic_name.clone().or_else(|| app.comment.clone()).map(SharedString::from)
        } else {
            None
        };
        self.home_tile_frame(
            Section::All, ("tile", i), selected, i + 1,
            TileContent { glyph: Self::app_icon(app, spec.icon), label: app.name.clone().into(), detail, folder: false },
        )
            .on_click(Self::launch_listener(app.id.clone(), cx))
            .on_mouse_down(MouseButton::Left, Self::press_listener(cx))
            .on_mouse_down(MouseButton::Right, Self::context_listener(app.id.clone(), cx))
            .on_drag(Self::app_drag(i, app, false), Self::drag_preview(catalog.clone()))
            .into_any_element()
    }

    /// A pinned app or folder: click launches or opens, drag reorders or groups.
    fn pin_tile(&self, r: usize, c: usize, v: usize, pin: &PinView, catalog: &Arc<Catalog>, cx: &mut Context<Self>) -> AnyElement {
        let selected = self.home_sel == Some((r, c));
        let mark = self.drop_hint.as_ref().map(|h| h.mark);
        let icon = self.layout.tile(Section::Pinned).icon;
        let (glyph, label, item) = match pin {
            PinView::App(i) => {
                let app = &catalog.apps[*i];
                (Self::app_icon(app, icon), app.name.clone().into(), Self::app_drag(*i, app, false))
            }
            PinView::Folder { key, name, apps } => (
                Self::folder_glyph_at(apps, catalog, icon),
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
        let mut tile = self.home_tile_frame(
            Section::Pinned, ("pin", v), selected, v + 1,
            TileContent { glyph, label, detail: None, folder: matches!(pin, PinView::Folder { .. }) },
        )
            .when(mark == Some(Mark::Into(v)), |d| d.bg(theme::mark_bg()).border_color(accent()))
            .when(mark == Some(Mark::Before(v)), |d| d.child(self.pin_drop_bar(true)))
            .when(mark == Some(Mark::After(v)), |d| d.child(self.pin_drop_bar(false)))
            .on_mouse_down(MouseButton::Left, Self::press_listener(cx))
            .on_drag(item, Self::drag_preview(catalog.clone()))
            .on_drag_move(cx.listener(move |menu, ev: &DragMoveEvent<DragItem>, _, cx| {
                let pos = ev.event.position;
                if menu.open_folder.is_some() || !ev.bounds.contains(&pos) || !menu.pinned_scroll().bounds().contains(&pos) {
                    return;
                }
                let hint = menu.pin_hint(v, &view, ev.drag(cx), ev, cx);
                menu.set_hint(hint, cx);
            }));
        tile = match pin {
            PinView::App(i) => {
                let app_id = catalog.apps[*i].id.clone();
                tile.on_click(Self::launch_listener(app_id.clone(), cx))
                    .on_mouse_down(MouseButton::Right, Self::context_listener(app_id, cx))
            }
            PinView::Folder { key, .. } => {
                let key = key.clone();
                tile.on_click(cx.listener(move |menu, _, _, cx| menu.open_folder_key(&key, false, cx)))
            }
        };
        tile.into_any_element()
    }

    /// The rest of the last pinned row, and the empty pinned section: drop to append.
    fn end_zone(&self, el: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        el.on_drag_move(cx.listener(|menu, ev: &DragMoveEvent<DragItem>, _, cx| {
            let pos = ev.event.position;
            if menu.open_folder.is_some() || !ev.bounds.contains(&pos) || !menu.pinned_scroll().bounds().contains(&pos) {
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
        let spec = self.layout.spec();
        let classic = self.layout == Layout::Classic;
        let end_marked = self.drop_hint.as_ref().is_some_and(|h| h.mark == Mark::End);

        let mut children: Vec<AnyElement> = Vec::with_capacity(rows.len());
        for (r, row) in rows.iter().enumerate() {
            let el = match row {
                HomeRow::Gap(h) => div().h(sp(*h)).flex_none().into_any_element(),
                HomeRow::EndZone(h) => {
                    let zone = div()
                        .relative()
                        .h(sp(*h))
                        .flex_none()
                        .when(end_marked, |d| {
                            d.child(
                                div()
                                    .absolute()
                                    .left(sp(spec.inset))
                                    .right(sp(spec.inset))
                                    .top(sp(8.))
                                    .h(sp(1.))
                                    .bg(accent()),
                            )
                        });
                    self.end_zone(zone, cx).into_any_element()
                }
                // Only the empty pinned section has a hint; it takes drops.
                HomeRow::Hint(text) => self
                    .end_zone(
                        div()
                            .mx(sp(spec.inset))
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
                HomeRow::Pins(items, cols) => {
                    let last_row = items.last() == Some(&(n_pinned - 1)) && items.len() < *cols;
                    let filler = last_row.then(|| {
                        self.end_zone(div().relative().flex_1().h(sp(self.layout.tile(Section::Pinned).height)), cx)
                            .when(end_marked, |d| d.child(self.pin_drop_bar(true)))
                    });
                    div()
                        .mx(sp(spec.inset))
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
                            if self.layout == Layout::Folio { "FAVORITES" } else { "PINNED" },
                            n_pinned,
                            (n_pinned > spec.pins * spec.pin_rows).then(|| {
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
                        Section::All => (
                            "02", if self.layout == Layout::Index { "A–Z INDEX" } else { "ALL APPLICATIONS" },
                            n_apps, None,
                        ),
                    };
                    if !classic {
                        self.layout_section_header(title, count, button)
                    } else {
                        div()
                        .px(sp(spec.inset))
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
                                .child(tracked(title, 9., 1.3, gpui::FontWeight::MEDIUM, text2())),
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
                }
                HomeRow::Letter(letter) => Self::letter_header(letter, spec.inset),
                HomeRow::Tiles(apps, _) => div()
                    .mx(sp(spec.inset))
                    .flex()
                    .flex_none()
                    .children(apps.iter().enumerate().map(|(c, &i)| self.tile(r, c, i, &catalog, cx)))
                    .into_any_element(),
            };
            children.push(el);
        }

        if self.layout.side_by_side() {
            let all = children.split_off(Self::all_header_row(&rows).expect("all section present"));
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .child(
                    div().id("home-pins").h_full().w(sp(self.layout.rail_width())).flex_none()
                        .flex().flex_col().overflow_y_scroll().track_scroll(&self.pin_scroll)
                        .bg(rgba(0xffffff04)).border_r_1().border_color(theme::rule_strong())
                        .children(children),
                )
                .child(
                    div().id("home-scroll").flex_1().min_w_0().h_full()
                        .flex().flex_col().overflow_y_scroll().track_scroll(&self.scroll)
                        .pt(sp(8.)).children(all),
                )
                .into_any_element()
        } else {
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
    }

    fn render_search(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let catalog = self.catalog(cx);
        let inset = self.layout.spec().inset;
        let classic = self.layout == Layout::Classic;
        let palette = self.layout == Layout::Palette;
        let resolved: Vec<(String, usize)> = self
            .results
            .iter()
            .filter_map(|id| catalog.by_id.get(id).copied().map(|index| (id.clone(), index)))
            .collect();
        if resolved.is_empty() {
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .px(sp(inset))
                .pt(sp(25.))
                .gap(sp(10.))
                .child(tracked("NO MATCHES", 9., 1.3, gpui::FontWeight::MEDIUM, text3()))
                .child(
                    div()
                        .text_size(sp(12.))
                        .text_color(text2())
                        .child(format!("Ничего не найдено по запросу «{}»", self.query.trim())),
                )
                .into_any_element();
        }
        let sel = self.sel.min(resolved.len() - 1);
        let best_id = resolved[0].0.clone();
        let best_index = resolved[0].1;

        let row = |pos: usize, app_id: String, i: usize, big: bool, cx: &mut Context<Self>| {
            let app = &catalog.apps[i];
            let selected = pos == sel;
            let mut row = div()
                .id(("result", pos))
                .relative()
                .h(sp(if big { if classic { 60. } else { 51. } } else { ROW_H }))
                .px(sp(9.))
                .flex()
                .flex_none()
                .items_center()
                .gap(sp(9.))
                .when(selected, |d| d.bg(if palette { theme::paper() } else { hover_bg() }))
                .hover(move |s| s.bg(if palette && selected { theme::paper() } else { hover_bg() }))
                .active(|s| s.bg(press_bg()))
                .on_click(Self::launch_listener(app_id.clone(), cx))
                .on_mouse_down(MouseButton::Right, Self::context_listener(app_id, cx))
                .child(
                    div()
                        .w(sp(17.))
                        .flex_none()
                        .text_size(sp(8.))
                        .text_color(if selected && palette { theme::on_paper() } else if selected { accent() } else { text3() })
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
                                .when(selected && palette, |d| d.text_color(theme::on_paper()))
                                .truncate()
                                .child(app.name.clone()),
                        ),
                );
            if selected {
                if palette {
                    row = row.child(div().absolute().left_0().top_0().bottom_0().w(sp(3.)).bg(accent()));
                } else {
                    row = row.children(theme::brackets(text1(), sp(6.).into(), sp(1.).into()));
                }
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
                .child(tracked(text, 9., 1.3, gpui::FontWeight::MEDIUM, text3()))
        };

        let rest: Vec<_> = resolved[1..]
            .iter()
            .enumerate()
            .map(|(k, (id, i))| row(k + 1, id.clone(), *i, false, cx))
            .collect();
        let results_width = match self.layout {
            Layout::Classic => 272.,
            Layout::Palette => 0.,
            Layout::Index => 224.,
            Layout::Deck => 305.,
            Layout::Folio => self.layout.rail_width(),
        };
        let left = div()
            .id("results")
            .when(palette, |d| d.flex_1().min_h_0())
            .when(!palette, |d| d.w(sp(results_width)).flex_none())
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(&self.search_scroll)
            .child(caption("BEST MATCH"))
            .child(row(0, best_id, best_index, true, cx))
            .when(!rest.is_empty(), |d| d.child(caption("APPLICATIONS")).children(rest));

        let chosen_id = resolved[sel].0.clone();
        let chosen_index = resolved[sel].1;
        let app = &catalog.apps[chosen_index];
        let pinned = self.shell.read(cx).state.is_pinned(&app.id);
        let action = |id: &'static str, number: usize, icon: &'static str, label: &'static str| {
            div()
                .id(id)
                .h(sp(if classic { 34. } else { 30. }))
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
                .child(div().min_w_0().truncate().child(label))
        };
        let pin_label = match (classic, pinned) {
            (true, true) => "Открепить от начального экрана",
            (true, false) => "Закрепить на начальном экране",
            (false, true) => "Открепить",
            (false, false) => "Закрепить",
        };
        let pin_icon = if pinned { assets::UNPIN } else { assets::PIN };
        let pin = action("pin", 2, pin_icon, pin_label).on_click({
            let pin_id = chosen_id.clone();
            cx.listener(move |menu, _, _, cx| menu.toggle_pin(&pin_id, cx))
        });
        let open = action("open", 1, assets::OPEN, "Открыть")
            .on_click(Self::launch_listener(chosen_id, cx));
        if palette {
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .px(sp(inset))
                .pt(sp(5.))
                .pb(sp(8.))
                .child(left)
                .child(
                    div()
                        .mt(sp(8.))
                        .px(sp(7.))
                        .py(sp(4.))
                        .h(sp(44.))
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(sp(6.))
                        .border_t_1()
                        .border_color(theme::rule_strong())
                        .child(Self::app_icon(app, 22.))
                        .child(div().min_w_0().flex_1().truncate().text_size(sp(11.)).child(app.name.clone()))
                        .child(open.flex_none())
                        .child(pin.flex_none()),
                )
                .into_any_element();
        }
        let preview = div()
            .id("search-dossier")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .when(!classic, |d| d.overflow_y_scroll())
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
                    .flex_none()
                    .pt(sp(if classic { 24. } else { 13. }))
                    .pb(sp(if classic { 18. } else { 11. }))
                    .gap(sp(if classic { 9. } else { 5. }))
                    .child(Self::app_icon(app, if classic { 56. } else { 44. }))
                    .child(
                        div()
                            .px(sp(14.))
                            .text_size(sp(13.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_center()
                            .child(app.name.clone()),
                    )
                    .when(classic, |d| d.child(tracked("APPLICATION", 8., 1.2, gpui::FontWeight::NORMAL, text3()))),
            )
            .child(div().h(sp(1.)).bg(stroke()))
            .child(div().p(sp(7.)).flex().flex_none().flex_col().child(open).child(pin))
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
                    .h(sp(if classic { 32. } else { 26. }))
                    .flex_none()
                    .px(sp(12.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(sp(10.))
                    .border_t_1()
                    .border_color(stroke())
                    .child(tracked("ENTRY", 8., 1.2, gpui::FontWeight::NORMAL, text3()))
                    .child(div().min_w_0().truncate().text_size(sp(9.)).text_color(text3()).child(app.id.clone())),
            );

        div()
            .flex()
            .flex_1()
            .min_h_0()
            .gap(sp(14.))
            .px(sp(inset))
            .pt(sp(14.))
            .pb(sp(16.))
            .child(left)
            .child(preview)
            .into_any_element()
    }

    fn render_footer(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let spec = self.layout.spec();
        let user = self.shell.read(cx).user.clone();
        let initial: String = user.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
        div()
            .h(sp(spec.footer))
            .flex_none()
            .px(sp(spec.inset))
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
                            .child(tracked("SESSION", 9., 1.2, gpui::FontWeight::NORMAL, text3()))
                            .child(div().text_size(sp(11.)).text_color(text1()).truncate().child(user)),
                    ),
            )
            .when(self.layout == Layout::Palette, |d| {
                d.child(
                    div().flex_none().mx(sp(9.)).flex().gap(sp(13.)).items_center()
                        .children([("↑↓", "выбор"), ("Enter", "открыть"), ("Esc", "назад")].into_iter().map(|(key, action)| {
                            div().flex().items_center().gap(sp(4.)).text_size(sp(9.))
                                .child(div().text_color(text1()).child(key))
                                .child(div().text_color(text2()).child(action))
                        })),
                )
            })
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
                    .border_color(if self.power.is_some() { accent() } else { stroke() })
                    .when(self.power.is_some(), |d| d.bg(hover_bg()))
                    .hover(|s| s.bg(hover_bg()).border_color(theme::rule_strong()))
                    .active(|s| s.bg(press_bg()))
                    .on_click(cx.listener(|menu, _, _, cx| {
                        menu.power = menu.power.is_none().then_some(PowerView::Actions);
                        menu.context_menu = None;
                        cx.notify();
                    }))
                    .child(svg().path(assets::POWER).size(sp(12.)).flex_none().text_color(if self.power.is_some() { accent() } else { text2() }))
                    .child(tracked("POWER", 9., 1.1, gpui::FontWeight::NORMAL, text2()))
                    .when(self.power.is_some(), |d| d.child(theme::marker(sp(4.).into()))),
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
            .child(tracked(tag, 9., 1.1, gpui::FontWeight::NORMAL, theme::on_paper()))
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
    fn render_folder(&mut self, panel_height: f32, cx: &mut Context<Self>) -> Option<AnyElement> {
        let catalog = self.catalog(cx);
        let (v, view) = self.resolved_open_folder(cx)?;
        let PinView::Folder { name, apps, .. } = view else { return None };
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
                let selected = self.folder_sel.as_deref() == Some(id.as_str());
                Self::tile_frame(("folder-tile", k), selected, k + 1, Self::app_icon(app, 32.), app.name.clone().into())
                    .when(mark == Some(Mark::FolderBefore(k)), |d| d.child(Self::drop_bar(true)))
                    .when(mark == Some(Mark::FolderAfter(k)), |d| d.child(Self::drop_bar(false)))
                    .on_click(Self::launch_listener(id.clone(), cx))
                    .on_mouse_down(MouseButton::Left, Self::press_listener(cx))
                    .on_mouse_down(MouseButton::Right, Self::context_listener(id.clone(), cx))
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
            grid.push(div().flex().flex_none().children(tiles.by_ref().take(FOLDER_COLS)));
        }

        let (grid, top) = match &self.folder_scroll {
            Some(scroll) => (
                div().id("folder-grid").p(sp(15.)).min_h_0().flex().flex_col()
                    .overflow_y_scroll().track_scroll(scroll).children(grid).into_any_element(),
                (panel_height * 0.12).min(100.),
            ),
            None => (div().p(sp(16.)).flex().flex_col().children(grid).into_any_element(), 100.),
        };
        let folder = div()
            .id("folder")
            .occlude()
            .w(sp(FOLDER_COLS as f32 * TILE_W + 32.))
            .when(self.folder_scroll.is_some(), |d| {
                d.max_h(sp(panel_height - top - 14.)).flex_none()
            })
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
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_b_1()
                    .border_color(stroke())
                    .child(title),
            )
            .child(grid)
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
                .pt(sp(top))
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

    fn render_power_flyout(&mut self, view: PowerView, cx: &mut Context<Self>) -> AnyElement {
        let contents = match view {
            PowerView::Actions => Self::flyout()
                .child(Self::flyout_header("SYSTEM", "PWR"))
                .children(PowerAction::ALL.into_iter().enumerate().map(|(index, action)| {
                    Self::flyout_item(("power-action", index), index + 1, action.icon(), action.label())
                        .on_click(cx.listener(move |menu, _, window, cx| {
                            menu.request_power(action, window, cx);
                        }))
                })),
            PowerView::Confirm(action) => Self::flyout()
                .child(Self::flyout_header(action.label(), "PWR"))
                .child(
                    div()
                        .px(sp(11.))
                        .py(sp(10.))
                        .text_size(sp(11.))
                        .text_color(text2())
                        .child("Сохраните открытые документы."),
                )
                .child(Self::flyout_item("power-cancel", 1, assets::BAR_BACK, "Назад")
                    .on_click(cx.listener(|menu, _, _, cx| {
                        menu.power = Some(PowerView::Actions);
                        cx.notify();
                    })))
                .child(Self::flyout_item("power-confirm", 2, assets::BAR_CHECK, "Подтвердить")
                    .border_color(accent())
                    .on_click(cx.listener(move |menu, _, window, cx| {
                        if menu.power == Some(PowerView::Confirm(action)) {
                            menu.run_power(action, window, cx);
                        }
                    }))),
        };
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .id("power-overlay")
                    .occlude()
                    .bg(rgba(0x00000042))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|menu, _, _, cx| {
                            menu.power = None;
                            cx.notify();
                        }),
                    ),
            )
            .child(div().absolute()
                .right(sp(self.layout.spec().inset)).bottom(sp(self.layout.spec().footer + 2.))
                .w(sp(248.)).child(contents))
            .into_any_element()
    }

    fn render_context_menu(
        &mut self,
        app_id: &str,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let catalog = self.catalog(cx);
        let Some(&index) = catalog.by_id.get(app_id) else {
            return div().into_any_element();
        };
        let app = &catalog.apps[index];
        let pinned = self.shell.read(cx).state.is_pinned(&app.id);
        let name = app.name.clone();
        deferred(
            anchored().position(position).snap_to_window().child(
                div().min_w(sp(268.)).child(
                    Self::flyout()
                        .on_mouse_down_out(cx.listener(|menu, _, _, cx| {
                            menu.context_menu = None;
                            cx.notify();
                        }))
                        .child(Self::flyout_header(name, "APP"))
                        .child(
                            Self::flyout_item("ctx-open", 1, assets::OPEN, "Открыть")
                                .on_click(Self::launch_listener(app_id.to_string(), cx)),
                        )
                        .child(
                            Self::flyout_item(
                                "ctx-pin",
                                2,
                                if pinned { assets::UNPIN } else { assets::PIN },
                                if pinned { "Открепить от начального экрана" } else { "Закрепить на начальном экране" },
                            )
                            .on_click({
                                let id = app_id.to_string();
                                cx.listener(move |menu, _, _, cx| menu.toggle_pin(&id, cx))
                            }),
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
        let viewport = window.viewport_size();
        let bar_margin = px(crate::bar::menu_margin());
        let requested = f32::from_bits(CONFIGURED_SCALE.load(Ordering::Relaxed));
        let (scale, fitted_height) = self.layout.fit(
            requested, f32::from(viewport.width), f32::from(viewport.height), f32::from(bar_margin),
        );
        let height = self.layout.content_height(fitted_height, (!self.query.is_empty()).then_some(self.results.len()));
        let spec = self.layout.spec();
        UI_SCALE.store(scale.to_bits(), Ordering::Relaxed);

        // Text without an explicit size and line heights follow the same zoom.
        window.set_rem_size(sp(16.));

        let body: AnyElement = if !self.query.is_empty() {
            self.render_search(cx).into_any_element()
        } else {
            self.render_home(cx).into_any_element()
        };
        let folder = match self.open_folder {
            Some(_) if self.query.is_empty() => self.render_folder(height, cx),
            _ => None,
        };
        if self.open_folder.is_some() && folder.is_none() {
            // The folder went away (its apps were uninstalled or moved out).
            self.commit_rename(cx);
            self.open_folder = None;
            self.folder_sel = None;
            self.renaming = None;
        }
        let power = self.power.map(|view| self.render_power_flyout(view, cx));
        let context = self
            .context_menu
            .clone()
            .map(|(id, position)| self.render_context_menu(&id, position, cx));

        let panel = div()
            .relative()
            .w(sp(spec.width))
            .h(sp(height))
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
            .child(self.layout_header(cx))
            .child(self.layout_search_box(cx))
            .child(body)
            .child(self.render_footer(cx))
            .children(folder)
            .children(power)
            // The registration marks sit just inside the frame, over the surface but under
            // the flyouts that are anchored outside it.
            .child(theme::crosshair(sp(11.), sp(11.), theme::rule_strong()))
            .child(theme::crosshair(sp(spec.width - 11.), sp(11.), theme::rule_strong()))
            .child(theme::crosshair(sp(11.), sp(height - 11.), theme::rule_strong()))
            .child(theme::crosshair(sp(spec.width - 11.), sp(height - 11.), theme::rule_strong()));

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
            .when(self.layout == Layout::Index, |d| d.items_start().pl(sp(8.)))
            .when(self.layout != Layout::Index, |d| d.items_center())
            .when(self.layout == Layout::Palette, |d| {
                // Center the normal panel once; a short result list shrinks from the
                // bottom so the cursor and input stay fixed while you type.
                let spare = viewport.height - bar_margin - sp(fitted_height + GAP_ABOVE_BAR);
                d.justify_start().pt(spare.max(px(0.)) / 2.)
            })
            .when(self.layout != Layout::Palette, |d| d.justify_end())
            // The bar's height is panel padding when auto-hide removes its exclusive
            // zone; a layer-shell bottom margin makes Hyprland center the full-anchored
            // overlay vertically instead, pushing the panel down into the bar.
            .pb(sp(GAP_ABOVE_BAR) + bar_margin)
            .font_family(theme::MONO)
            .text_color(text1())
            .child(panel)
            .children(context)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_commands_target_the_current_session_and_confirm_destructive_choices() {
        assert_eq!(
            PowerAction::SignOut.command(Some("c42")),
            ["loginctl", "--", "terminate-session", "c42"],
        );
        assert_eq!(PowerAction::Lock.command(None), ["loginctl", "--", "lock-session", "self"]);
        assert_eq!(PowerAction::Restart.command(None), ["systemctl", "reboot"]);
        assert_eq!(PowerAction::Shutdown.command(None), ["systemctl", "poweroff"]);
        assert!(PowerAction::SignOut.needs_confirmation());
        assert!(PowerAction::Restart.needs_confirmation());
        assert!(PowerAction::Shutdown.needs_confirmation());
        assert!(!PowerAction::Sleep.needs_confirmation());
    }

    #[test]
    fn fit_keeps_panel_inside_the_configured_output() {
        assert_eq!(Layout::Classic.fit(1.25, 1920., 1080., 40.), (1.25, 720.));
        assert_eq!(Layout::Classic.fit(1., 0., 0., 40.), (1., 720.));
        for layout in [Layout::Classic, Layout::Palette, Layout::Index, Layout::Deck, Layout::Folio] {
            for (width, height) in [(720., 540.), (480., 360.)] {
                let (zoom, panel_h) = layout.fit(1.25, width, height, 40.);
                assert!(layout.spec().width * zoom + 15.99 * zoom <= width);
                assert!((panel_h + GAP_ABOVE_BAR) * zoom + 40. <= height);
                assert!(panel_h + 0.01 >= layout.spec().min_height);
            }
        }
        assert_eq!(Layout::Palette.fit(1., 720., 500., 0.).0, 1.);
        assert_eq!(Layout::Index.fit(1., 720., 500., 0.).0, 1.);
    }

    fn app(id: &str) -> AppEntry {
        AppEntry { id: id.to_string(), name: id.to_string(), ..Default::default() }
    }

    fn catalog(ids: &[&str]) -> Catalog {
        let apps: Vec<AppEntry> = ids.iter().map(|id| app(id)).collect();
        let rows = apps.iter().map(SearchRow::new).collect();
        let by_id = ids.iter().enumerate().map(|(i, id)| (id.to_string(), i)).collect();
        Catalog { apps, rows, by_id }
    }

    fn state(pinned: Vec<Pin>) -> State {
        State { version: 3, pinned, recent: Vec::new() }
    }

    #[test]
    fn layout_is_opt_in_and_keeps_all_catalog_entries() {
        assert_eq!(Layout::parse(None), Layout::Classic);
        assert_eq!(Layout::parse(Some("unknown")), Layout::Classic);
        let catalog = catalog(&["Android", "Ark", "Browser", "Telegram", "Ёж"]);
        let state = state(vec![Pin::App("Browser".into()), Pin::App("Telegram".into())]);
        for (setting, layout) in [("classic", Layout::Classic), ("palette", Layout::Palette),
                                 ("index", Layout::Index), ("deck", Layout::Deck), ("folio", Layout::Folio)] {
            assert_eq!(Layout::parse(Some(setting)), layout);
            let rows = home_rows_for(&catalog, &state, true, layout);
            let mut pins = Vec::new();
            let mut apps = Vec::new();
            for row in rows {
                match row {
                    HomeRow::Pins(items, cols) => { assert!(items.len() <= cols); pins.extend(items); }
                    HomeRow::Tiles(items, cols) => { assert!(items.len() <= cols); apps.extend(items); }
                    _ => assert!(row.items().is_none()),
                }
            }
            assert_eq!(pins, [0, 1]);
            assert_eq!(apps, [0, 1, 2, 3, 4]);
        }
        let rows = home_rows_for(&catalog, &state, false, Layout::Index);
        let letters: Vec<_> = rows.iter().filter_map(|row| match row {
            HomeRow::Letter(letter) => Some(letter.as_str()),
            _ => None,
        }).collect();
        assert_eq!(letters, ["A", "B", "T", "Ё"]);
        assert!(Layout::Palette.content_height(466., Some(1)) < 466.);
        assert_eq!(Layout::Palette.content_height(466., None), 466.);
    }

    #[test]
    fn visibility_is_idempotent_and_toggles_desired_state() {
        let mut vis = VisibilityState::default();
        assert_eq!(vis.set_desired(true), 1);
        assert_eq!(vis.set_desired(true), 1);
        assert!(!vis.toggle());
        assert_eq!(vis.set_desired(false), 2);
        assert_eq!(vis.set_desired(true), 3);
        assert!(!vis.toggle());
        assert!(!vis.desired);
    }

    #[test]
    fn hide_cancels_an_opening_request_and_finish_clears_it() {
        let mut vis = VisibilityState::default();
        vis.set_desired(true);
        let request = vis.begin_open().unwrap();
        assert!(vis.begin_open().is_none());
        vis.set_desired(false);
        assert!(vis.finish_open(request));
        assert_eq!(vis.opening, None);
        assert!(!vis.desired);
        assert!(!vis.finish_open(request));
    }

    #[test]
    fn failed_old_open_keeps_newer_show_intent() {
        let mut vis = VisibilityState::default();
        vis.set_desired(true);
        let old = vis.begin_open().unwrap();
        vis.set_desired(false);
        vis.set_desired(true);
        vis.open_failed(old);
        assert_eq!(vis.opening, None);
        assert!(vis.desired);
    }

    #[test]
    fn pin_views_keep_a_stable_folder_key_and_skip_hidden_folders() {
        let catalog = catalog(&["a", "b", "c"]);
        let state = state(vec![
            Pin::Folder {
                name: "F".into(),
                apps: vec!["missing".into(), "a".into(), "b".into()],
            },
            Pin::App("c".into()),
            Pin::Folder { name: "G".into(), apps: vec!["gone".into()] },
        ]);
        let views = resolve_pin_views(&catalog, &state);
        assert_eq!(views.len(), 2);
        match &views[0] {
            PinView::Folder { key, apps, .. } => {
                assert_eq!(key.as_str(), "missing");
                assert_eq!(apps.as_slice(), &[0, 1]);
            }
            PinView::App(_) => panic!("first pin should be a folder"),
        }
        assert!(matches!(views[1], PinView::App(2)));
        assert_eq!(visible_folder_key(&catalog, &state, "b").as_deref(), Some("missing"));
        assert_eq!(folder_key_containing(&state, "b").as_deref(), Some("missing"));
    }

    #[test]
    fn selection_by_stable_id_and_clamping() {
        assert_eq!(normalize_selection(1, Some("b"), &["c", "a", "b"]), 2);
        assert_eq!(normalize_selection(2, Some("x"), &["c", "a"]), 1);
        assert_eq!(normalize_selection(5, None, &[]), 0);
        assert_eq!(normalize_selection(0, Some("a"), &["a", "b"]), 0);
    }

    fn has_end_zone(rows: &[HomeRow]) -> bool {
        rows.iter().any(|row| matches!(row, HomeRow::EndZone(_)))
    }

    #[test]
    fn end_drop_zone_exists_for_full_pin_rows_including_multiples() {
        let catalog = catalog(&["a", "b", "c", "d", "e", "f"]);
        let mut pins = Vec::new();
        for id in ["a", "b", "c", "d", "e"] {
            pins.push(Pin::App(id.into()));
        }
        let partial = state(pins.clone());
        assert!(!has_end_zone(&home_rows_for(&catalog, &partial, false, Layout::Classic)));

        pins.push(Pin::App("f".into()));
        let six = state(pins.clone());
        let rows = home_rows_for(&catalog, &six, false, Layout::Classic);
        assert!(has_end_zone(&rows));
        assert!(rows.iter().all(|row| !matches!(row, HomeRow::EndZone(_)) || row.items().is_none()));

        for _ in 0..6 {
            pins.push(Pin::App("a".into()));
        }
        let twelve = state(pins.clone());
        assert!(has_end_zone(&home_rows_for(&catalog, &twelve, false, Layout::Classic)));
        pins.push(Pin::App("b".into()));
        let thirteen = state(pins);
        assert!(!has_end_zone(&home_rows_for(&catalog, &thirteen, true, Layout::Classic)));
    }
}
