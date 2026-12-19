//! Popup menus and tooltips for the bar: native `xdg_popup`s parented to a bar surface,
//! so the compositor places them, keeps them on screen and dismisses a grabbing popup on
//! a click elsewhere.
//!
//! The look follows RhinE's playlist rows: an inverted header strip with a tag on the
//! right, numbered rows ("01"), and the hovered row framed in a 1 px accent border with
//! its number in accent.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, FocusHandle, FontWeight, ImageSource,
    KeyDownEvent, Pixels, Render, ScrollHandle, SharedString, Size, Window, WindowBackgroundAppearance,
    WindowBounds, WindowKind, WindowOptions, div, img, point, popup::*, prelude::*, px, svg,
};

use crate::assets;
use crate::theme::{self, MONO};

const ROW_H: f32 = 30.;
const SEP_H: f32 = 9.;
/// Upper bound for a popup menu's height. Longer menus scroll below a fixed header.
const MAX_MENU_HEIGHT: f32 = 720.;
const HEADER_H: f32 = 26.;
const PAD: f32 = 4.;
/// Geist Mono advance at 12 px, for sizing the popup before it is laid out.
const CHAR_W: f32 = 7.3;
/// Side of a menu item's icon.
pub const GLYPH: f32 = 14.;
/// Text line of a menu, from the frame: the list inset (`PAD - 1`), a row's 1 px frame and
/// its 8 px padding. The header's title and tag sit on it too (and on the same line from
/// the right), so the strip lines up with the row numbers and the trailing checks.
const TEXT_X: f32 = PAD - 1. + 1. + 8.;

pub type Action = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Clone)]
pub enum Glyph {
    None,
    Svg(&'static str),
    Image(ImageSource),
}

#[derive(Clone)]
pub enum Entry {
    Item {
        label: String,
        enabled: bool,
        /// A checkbox or radio state, drawn as a filled or empty square.
        check: Option<bool>,
        glyph: Glyph,
        action: Action,
        /// Opens a nested popup instead of running `action`.
        submenu: Option<Rc<dyn Fn() -> Menu>>,
        /// Run on a right click, after the menu closes.
        secondary: Option<Action>,
    },
    Separator,
}

impl Entry {
    pub fn item(label: impl Into<String>, action: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        Entry::Item { label: label.into(), enabled: true, check: None, glyph: Glyph::None, action: Rc::new(action), submenu: None, secondary: None }
    }

    pub fn with_glyph(mut self, g: Glyph) -> Self {
        if let Entry::Item { glyph, .. } = &mut self {
            *glyph = g;
        }
        self
    }

    pub fn with_check(mut self, on: Option<bool>) -> Self {
        if let Entry::Item { check, .. } = &mut self {
            *check = on;
        }
        self
    }

    pub fn with_secondary(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        if let Entry::Item { secondary, .. } = &mut self {
            *secondary = Some(Rc::new(f));
        }
        self
    }

    pub fn enabled(mut self, on: bool) -> Self {
        if let Entry::Item { enabled, .. } = &mut self {
            *enabled = on;
        }
        self
    }

    fn height(&self) -> f32 {
        match self {
            Entry::Item { .. } => ROW_H,
            Entry::Separator => SEP_H,
        }
    }
}

#[derive(Clone)]
pub struct Menu {
    /// Left side of the header strip, e.g. "WINDOW".
    pub title: String,
    /// Right side of the header strip, e.g. "KITTY".
    pub tag: String,
    pub entries: Vec<Entry>,
}

impl Menu {
    fn size(&self) -> Size<Pixels> {
        let longest = self
            .entries
            .iter()
            .map(|e| match e {
                Entry::Item { label, .. } => label.chars().count(),
                Entry::Separator => 0,
            })
            .max()
            .unwrap_or(0)
            .max(self.title.chars().count() + self.tag.chars().count() + 4);
        let width = (longest as f32 * CHAR_W + 96.).clamp(220., 460.);
        let height = (HEADER_H + PAD * 2. + self.entries.iter().map(Entry::height).sum::<f32>())
            .min(MAX_MENU_HEIGHT);
        Size::new(px(width.round()), px(height.round()))
    }

    /// The top of entry `index` inside the popup.
    fn entry_top(&self, index: usize) -> f32 {
        HEADER_H + PAD + self.entries[..index].iter().map(Entry::height).sum::<f32>()
    }
}

/// Called once a root menu popup has actually opened, and once it has gone away.
pub type Notify = Rc<dyn Fn(&mut App)>;

#[derive(Clone)]
struct RootHooks {
    opened: Notify,
    closed: Notify,
}

/// Bookkeeping for one popup open request. `hold(true)` is issued before
/// `open_window`; `release` returns it exactly once whether the window opens,
/// fails, or is cancelled in flight.
#[derive(Clone)]
struct Release {
    hold: Hold,
    released: Rc<Cell<bool>>,
}

impl Release {
    fn new(hold: Hold, cx: &mut App) -> Self {
        let released = Rc::new(Cell::new(false));
        hold(true, cx);
        Self { hold, released }
    }

    fn release(&self, cx: &mut App) {
        if !self.released.replace(true) {
            (self.hold)(false, cx);
        }
    }
}

struct PendingEntry {
    id: u64,
    parent: Option<u64>,
    release: Release,
}

struct OpenEntry {
    id: u64,
    handle: AnyWindowHandle,
    parent: Option<u64>,
    root: Option<RootHooks>,
    release: Release,
}

struct PopupState {
    generation: u64,
    next_id: u64,
    open: Vec<OpenEntry>,
    pending: Vec<PendingEntry>,
}

impl PopupState {
    fn new() -> Self {
        Self { generation: 0, next_id: 0, open: Vec::new(), pending: Vec::new() }
    }
}

thread_local! {
    /// In-flight and open menus (submenus included), plus a generation bumped by
    /// `close_all` so delayed `open_window` completions can close stale windows.
    static POPUPS: RefCell<PopupState> = RefCell::new(PopupState::new());
}

pub(crate) fn has_open_or_pending() -> bool {
    POPUPS.with(|state| {
        let state = state.borrow();
        !state.open.is_empty() || !state.pending.is_empty()
    })
}

/// Closes every open menu and cancels every in-flight popup request.
pub fn close_all(cx: &mut App) {
    let (open, pending) = POPUPS.with(|state| {
        let mut state = state.borrow_mut();
        state.generation = state.generation.wrapping_add(1);
        (std::mem::take(&mut state.open), std::mem::take(&mut state.pending))
    });
    for pending in pending {
        pending.release.release(cx);
    }
    for entry in open {
        entry.release.release(cx);
        if let Some(root) = &entry.root {
            (root.closed)(cx);
        }
        let _ = entry.handle.update(cx, |_, window, _| window.remove_window());
    }
}

/// Closes descendants of `parent_id` while leaving the parent menu open. Used when a
/// submenu opens (closing siblings/old submenus) and when a menu closes its children.
fn close_descendants(parent_id: u64, cx: &mut App) {
    let (open, pending) = POPUPS.with(|state| {
        let mut state = state.borrow_mut();
        let mut ids = vec![parent_id];
        loop {
            let mut grew = false;
            for entry in &state.open {
                if let Some(parent) = entry.parent
                    && ids.contains(&parent)
                    && !ids.contains(&entry.id)
                {
                    ids.push(entry.id);
                    grew = true;
                }
            }
            for entry in &state.pending {
                if let Some(parent) = entry.parent
                    && ids.contains(&parent)
                    && !ids.contains(&entry.id)
                {
                    ids.push(entry.id);
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
        let mut removed_open = Vec::new();
        let mut kept_open = Vec::new();
        for entry in std::mem::take(&mut state.open) {
            if entry.id != parent_id && ids.contains(&entry.id) {
                removed_open.push(entry);
            } else {
                kept_open.push(entry);
            }
        }
        state.open = kept_open;
        let mut removed_pending = Vec::new();
        let mut kept_pending = Vec::new();
        for entry in std::mem::take(&mut state.pending) {
            if entry.id != parent_id && ids.contains(&entry.id) {
                removed_pending.push(entry);
            } else {
                kept_pending.push(entry);
            }
        }
        state.pending = kept_pending;
        (removed_open, removed_pending)
    });
    for pending in pending {
        pending.release.release(cx);
    }
    for entry in open {
        entry.release.release(cx);
        if let Some(root) = &entry.root {
            (root.closed)(cx);
        }
        let _ = entry.handle.update(cx, |_, window, _| window.remove_window());
    }
}

/// Called when a popup window is released. Releases its hold exactly once and invokes
/// the root-menu closed hook only for a root popup that was actually opened.
fn finish_released(popup_id: u64, release: &Release, cx: &mut App) {
    let entry = POPUPS.with(|state| {
        let mut state = state.borrow_mut();
        let pos = state.open.iter().position(|e| e.id == popup_id)?;
        Some(state.open.remove(pos))
    });
    release.release(cx);
    if let Some(root) = entry.and_then(|e| e.root) {
        (root.closed)(cx);
    }
}

/// Called with `true` when a grabbing popup opens and `false` when it goes away; the
/// bar stays up meanwhile.
pub type Hold = Rc<dyn Fn(bool, &mut App)>;

/// Opens `menu` above `anchor` (in the parent window's coordinates).
pub fn open_menu(parent: AnyWindowHandle, anchor: Bounds<Pixels>, menu: Menu, hold: Hold, cx: &mut App) {
    close_all(cx);
    open_menu_at(
        parent,
        anchor,
        PopupAnchor::Top,
        PopupGravity::Top,
        point(px(0.), px(-6.)),
        menu,
        hold,
        None,
        None,
        cx,
    );
}

/// Opens a root menu with lifecycle hooks: `opened` runs only after the popup window
/// actually exists, `closed` only if it was opened and now goes away. Nested submenus
/// share `hold` but never call `closed`.
#[allow(clippy::too_many_arguments)]
pub fn open_root_menu(
    parent: AnyWindowHandle,
    anchor: Bounds<Pixels>,
    menu: Menu,
    hold: Hold,
    opened: Notify,
    closed: Notify,
    cx: &mut App,
) {
    close_all(cx);
    open_menu_at(
        parent,
        anchor,
        PopupAnchor::Top,
        PopupGravity::Top,
        point(px(0.), px(-6.)),
        menu,
        hold,
        Some(RootHooks { opened, closed }),
        None,
        cx,
    );
}

#[allow(clippy::too_many_arguments)]
fn open_menu_at(
    parent: AnyWindowHandle,
    anchor_rect: Bounds<Pixels>,
    anchor: PopupAnchor,
    gravity: PopupGravity,
    offset: gpui::Point<Pixels>,
    menu: Menu,
    hold: Hold,
    root: Option<RootHooks>,
    parent_popup: Option<u64>,
    cx: &mut App,
) {
    let size = menu.size();
    let options = WindowOptions {
        titlebar: None,
        window_bounds: Some(WindowBounds::Windowed(Bounds { origin: point(px(0.), px(0.)), size })),
        app_id: Some("rshell-bar".into()),
        window_background: WindowBackgroundAppearance::Transparent,
        kind: WindowKind::AnchoredPopup(PopupOptions {
            parent,
            anchor_rect,
            anchor,
            gravity,
            constraint_adjustment: PopupConstraintAdjustment::SLIDE_X
                | PopupConstraintAdjustment::FLIP_Y
                | PopupConstraintAdjustment::FLIP_X
                | PopupConstraintAdjustment::SLIDE_Y,
            offset,
            grab: true,
        }),
        focus: true,
        show: true,
        is_resizable: false,
        ..Default::default()
    };
    let release = Release::new(hold.clone(), cx);
    let (popup_id, generation) = POPUPS.with(|state| {
        let mut state = state.borrow_mut();
        state.next_id = state.next_id.wrapping_add(1);
        let popup_id = state.next_id;
        let generation = state.generation;
        state.pending.push(PendingEntry { id: popup_id, parent: parent_popup, release: release.clone() });
        (popup_id, generation)
    });
    let hold_for_view = hold;
    let release_for_view = release.clone();
    let task = cx.open_window(options, move |window, cx| {
        cx.new(|cx| MenuView::new(menu, hold_for_view, release_for_view, popup_id, window, cx))
    });
    cx.spawn(async move |cx| match task.await {
        Ok(handle) => {
            cx.update(|cx| {
                let fresh = POPUPS.with(|state| {
                    let mut state = state.borrow_mut();
                    if state.generation != generation {
                        return false;
                    }
                    let Some(pos) = state.pending.iter().position(|p| p.id == popup_id) else {
                        return false;
                    };
                    state.pending.remove(pos);
                    true
                });
                if !fresh {
                    release.release(cx);
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                    return;
                }
                POPUPS.with(|state| {
                    state.borrow_mut().open.push(OpenEntry {
                        id: popup_id,
                        handle: handle.into(),
                        parent: parent_popup,
                        root: root.clone(),
                        release: release.clone(),
                    });
                });
                if let Some(root) = root {
                    (root.opened)(cx);
                }
            });
        }
        Err(err) => {
            cx.update(|cx| {
                POPUPS.with(|state| {
                    state.borrow_mut().pending.retain(|p| p.id != popup_id);
                });
                release.release(cx);
                eprintln!("start-menu: cannot open a popup: {err:#}");
            });
        }
    })
    .detach();
}

pub struct MenuView {
    menu: Menu,
    hovered: Option<usize>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    hold: Hold,
    popup_id: u64,
}

impl MenuView {
    fn new(
        menu: Menu,
        hold: Hold,
        release: Release,
        popup_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        cx.on_release(move |_, cx| finish_released(popup_id, &release, cx))
            .detach();
        Self { menu, hovered: None, focus, scroll: ScrollHandle::new(), hold, popup_id }
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Entry::Item { enabled: true, action, submenu, .. }) = self.menu.entries.get(index).cloned() else { return };
        self.hovered = None;
        if let Some(submenu) = submenu {
            let parent_id = self.popup_id;
            close_descendants(parent_id, cx);
            let width = window.viewport_size().width;
            let top = px(self.menu.entry_top(index)) + self.scroll.offset().y;
            let rect = Bounds { origin: point(px(0.), top), size: Size::new(width, px(ROW_H)) };
            open_menu_at(
                window.window_handle(),
                rect,
                PopupAnchor::TopRight,
                PopupGravity::BottomRight,
                point(px(2.), px(-(HEADER_H + PAD))),
                submenu(),
                self.hold.clone(),
                None,
                Some(parent_id),
                cx,
            );
            cx.notify();
            return;
        }
        close_descendants(self.popup_id, cx);
        window.remove_window();
        action(window, cx);
    }

    fn activate_secondary(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Entry::Item { enabled: true, secondary: Some(action), .. }) = self.menu.entries.get(index).cloned() else { return };
        self.hovered = None;
        close_descendants(self.popup_id, cx);
        window.remove_window();
        action(window, cx);
    }

    fn step(&mut self, dir: isize) {
        self.hovered = next_enabled(&self.menu.entries, self.hovered, dir);
        if let Some(i) = self.hovered {
            self.scroll.scroll_to_item(i);
        }
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev.keystroke.key.as_str() {
            "escape" => {
                self.hovered = None;
                close_descendants(self.popup_id, cx);
                window.remove_window();
            }
            "down" => self.step(1),
            "up" => self.step(-1),
            "right" => {
                if let Some(i) = self.hovered
                    && matches!(self.menu.entries.get(i), Some(Entry::Item { submenu: Some(_), .. }))
                {
                    self.activate(i, window, cx);
                }
            }
            "enter" | "space" => {
                if let Some(i) = self.hovered {
                    self.activate(i, window, cx);
                }
            }
            _ => return,
        }
        cx.notify();
    }
}

fn next_enabled(entries: &[Entry], current: Option<usize>, dir: isize) -> Option<usize> {
    let n = entries.len() as isize;
    let mut i = current.map_or(if dir > 0 { -1 } else { n }, |i| i as isize);
    for _ in 0..n {
        i = (i + dir).rem_euclid(n);
        if matches!(entries[i as usize], Entry::Item { enabled: true, .. }) {
            return Some(i as usize);
        }
    }
    None
}

fn header(title: &str, tag: &str) -> gpui::Div {
    div()
        .h(px(HEADER_H))
        .px(px(TEXT_X))
        .flex()
        .flex_none()
        .items_center()
        .justify_between()
        .bg(theme::paper())
        .child(theme::tracked(title, 9.5, 1.4, FontWeight::SEMIBOLD, theme::on_paper()))
        .child(theme::tracked(tag, 9.5, 1.2, FontWeight::SEMIBOLD, theme::on_paper()))
}

fn sheet() -> gpui::Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .font_family(MONO)
        .bg(theme::sheet())
        .border_1()
        .border_color(theme::rule_strong())
        .overflow_hidden()
}

impl Render for MenuView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = div()
            .id("entries")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .py(px(PAD - 1.))
            .px(px(PAD - 1.));
        let mut number = 0;
        for (i, entry) in self.menu.entries.iter().enumerate() {
            match entry {
                Entry::Separator => {
                    list = list.child(div().h(px(SEP_H)).flex_none().flex().items_center().px(px(8.)).child(div().h(px(1.)).w_full().bg(theme::rule())));
                }
                Entry::Item { label, enabled, check, glyph, submenu, .. } => {
                    number += 1;
                    let hot = *enabled && self.hovered == Some(i);
                    let index_color = if !enabled {
                        theme::ink3()
                    } else if hot {
                        theme::accent()
                    } else {
                        theme::ink3()
                    };
                    let glyph_el: gpui::AnyElement = match glyph {
                        Glyph::None => div().size(px(14.)).into_any_element(),
                        Glyph::Svg(path) => svg().path(*path).size(px(14.)).text_color(theme::ink2()).into_any_element(),
                        Glyph::Image(src) => img(src.clone()).size(px(GLYPH)).into_any_element(),
                    };
                    let check_el = check.map(|on| {
                        if on {
                            div().size(px(7.)).bg(theme::accent())
                        } else {
                            div().size(px(7.)).border_1().border_color(theme::ink3())
                        }
                    });
                    let row = div()
                        .id(("entry", i))
                        .h(px(ROW_H))
                        .flex_none()
                        .px(px(8.))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .border_1()
                        .border_color(if hot { theme::accent() } else { gpui::transparent_black() })
                        .child(theme::tracked(&format!("{number:02}"), 10., 0.6, FontWeight::MEDIUM, index_color))
                        .child(glyph_el)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(12.))
                                .text_color(if *enabled { theme::ink() } else { theme::ink3() })
                                .child(SharedString::from(label.clone())),
                        )
                        .children(check_el)
                        .children(submenu.is_some().then(|| svg().path(assets::CHEVRON_RIGHT).size(px(12.)).text_color(theme::ink2())))
                        .on_hover(cx.listener(move |view, hovered: &bool, _, cx| {
                            if *hovered {
                                if matches!(view.menu.entries.get(i), Some(Entry::Item { enabled: true, .. }))
                                    && view.hovered != Some(i)
                                {
                                    view.hovered = Some(i);
                                    cx.notify();
                                }
                            } else if view.hovered == Some(i) {
                                view.hovered = None;
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(move |view, _, window, cx| view.activate(i, window, cx)))
                        .on_mouse_down(gpui::MouseButton::Right, cx.listener(move |view, _, window, cx| view.activate_secondary(i, window, cx)));
                    list = list.child(row);
                }
            }
        }
        sheet()
            .id("menu")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .child(header(&self.menu.title, &self.menu.tag))
            .child(list)
    }
}

// ---------- tooltips ----------

pub struct Tip {
    title: String,
    tag: String,
}

/// A non-grabbing popup with a window title, above `anchor`.
pub fn open_tip(parent: AnyWindowHandle, anchor: Bounds<Pixels>, title: String, tag: String, cx: &mut App) -> gpui::Task<gpui::Result<gpui::WindowHandle<Tip>>> {
    let chars = title.chars().count().max(tag.chars().count() + 2);
    let width = (chars as f32 * CHAR_W + 26.).clamp(120., 520.);
    let options = WindowOptions {
        titlebar: None,
        window_bounds: Some(WindowBounds::Windowed(Bounds { origin: point(px(0.), px(0.)), size: Size::new(px(width.round()), px(48.)) })),
        app_id: Some("rshell-bar".into()),
        window_background: WindowBackgroundAppearance::Transparent,
        kind: WindowKind::AnchoredPopup(PopupOptions {
            parent,
            anchor_rect: anchor,
            anchor: PopupAnchor::Top,
            gravity: PopupGravity::Top,
            constraint_adjustment: PopupConstraintAdjustment::SLIDE_X | PopupConstraintAdjustment::FLIP_Y,
            offset: point(px(0.), px(-6.)),
            grab: false,
        }),
        focus: false,
        show: true,
        is_resizable: false,
        ..Default::default()
    };
    cx.open_window(options, move |_, cx| cx.new(|_| Tip { title, tag }))
}

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        sheet()
            .justify_center()
            .px(px(10.))
            .gap(px(4.))
            .child(
                div()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(12.))
                    .text_color(theme::ink())
                    .child(SharedString::from(self.title.clone())),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().size(px(5.)).bg(theme::accent()))
                    .child(theme::tracked(&self.tag, 9., 1.2, FontWeight::MEDIUM, theme::ink3())),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(label: &str) -> Entry {
        Entry::Item {
            label: label.to_string(),
            enabled: true,
            check: None,
            glyph: Glyph::None,
            action: Rc::new(|_: &mut Window, _: &mut App| {}),
            submenu: None,
            secondary: None,
        }
    }

    #[test]
    fn keyboard_steps_over_disabled_rows_and_wraps() {
        let entries = [item("First"), Entry::Separator, item("Unavailable").enabled(false), item("Last")];
        assert_eq!(next_enabled(&entries, None, 1), Some(0));
        assert_eq!(next_enabled(&entries, None, -1), Some(3));
        assert_eq!(next_enabled(&entries, Some(0), 1), Some(3));
        assert_eq!(next_enabled(&entries, Some(3), 1), Some(0));
        assert_eq!(next_enabled(&entries[1..3], None, 1), None);
        assert_eq!(next_enabled(&[], None, -1), None);
    }

    #[test]
    fn caps_menu_height() {
        // Many rows and separators cannot order a popup taller than the cap.
        let entries = (0..400)
            .map(|i| {
                if i % 3 == 0 {
                    Entry::Separator
                } else {
                    item(&format!("row {i}"))
                }
            })
            .collect();
        let menu = Menu {
            title: "WINDOW".into(),
            tag: "APP".into(),
            entries,
        };
        let size = menu.size();
        assert_eq!(size.height.as_f32(), MAX_MENU_HEIGHT);
        assert!(size.width.as_f32() <= 460.);

        // Ordinary menus keep their natural height.
        let normal = Menu {
            title: "WINDOW".into(),
            tag: "APP".into(),
            entries: vec![item("one"), item("two")],
        };
        let size = normal.size();
        let expected = (HEADER_H + PAD * 2. + ROW_H * 2.).round();
        assert_eq!(size.height.as_f32(), expected);
        assert!(size.height.as_f32() < MAX_MENU_HEIGHT);
    }
}
