//! Classic panel scene, entirely in panel-local logical pixels.
#![allow(clippy::too_many_arguments)] // Drawing helpers keep painter, clip, and source explicit.
use crate::classic_motion::{Visual, color_mix, faded, glow};
use crate::{
    classic_folder_edit::FolderTitle,
    classic_geometry::{
        ACCENT, Canvas, Color, INK, INK2, INK3, ON_PAPER, RULE, Rect, STRONG, TILE_HEIGHT,
        TILE_WIDTH, ground,
    },
    classic_menu_model::{
        ClassicMenu, FOLDER_COLS, HOME_COLS, Item, Row, ScrollTarget, Section, View,
    },
    classic_painter::{Align, Painter},
    classic_text::Weight,
    native_catalog::Catalog,
    state::Pin,
};
use std::borrow::Cow;

const PANEL: Rect = Rect::new(0., 0., 640., 720.);
const HOME: Rect = Rect::new(1., 99., 638., 564.);
const SEARCH_LIST: Rect = Rect::new(33., 113., 272., 534.);
const SEARCH_FIELD: Rect = Rect::new(33., 53., 574., 46.);
const CARD: Rect = Rect::new(319., 113., 288., 534.);
const FOLDER_TOP: f32 = 100.;
pub(crate) const FOLDER_TITLE: Rect = Rect::new(124., 129., 392., 36.);
const FOLDER_TILE_TOP: f32 = FOLDER_TOP + 81.;
const FOLDER_BODY_MAX: f32 = 720. - FOLDER_TILE_TOP - 17.;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MenuHit {
    Item(Item),
    PinTile(Item),
    PinEnd,
    Pin(usize),
    Power,
    Expand,
    DismissFolder,
    FolderTitle,
    SearchField,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ContextAction {
    Open,
    Pin,
}

pub(crate) struct MenuContext {
    pub app_id: String,
    rect: Rect,
    pub selected: Option<ContextAction>,
}

impl MenuContext {
    pub fn new(app_id: String, x: f64, y: f64, keyboard: bool) -> Self {
        const WIDTH: f32 = 268.;
        const HEIGHT: f32 = 100.;
        // The menu keeps focus on its existing input surface. Clamp the flyout
        // inside its raster even when the last visible tile is near a corner.
        let x = (x as f32).clamp(1., PANEL.w - WIDTH - 1.);
        let y = (y as f32).clamp(1., PANEL.h - HEIGHT - 1.);
        Self {
            app_id,
            rect: Rect::new(x, y, WIDTH, HEIGHT),
            selected: keyboard.then_some(ContextAction::Open),
        }
    }

    fn row(&self, action: ContextAction) -> Rect {
        let i = usize::from(action == ContextAction::Pin);
        Rect::new(self.rect.x + 5., self.rect.y + 29. + 34. * i as f32, self.rect.w - 10., 32.)
    }

    pub fn at(&self, x: f64, y: f64) -> Option<(ContextAction, Rect)> {
        [ContextAction::Open, ContextAction::Pin].into_iter().find_map(|action| {
            let r = self.row(action);
            r.contains(x, y).then_some((action, r))
        })
    }

    pub fn step(&mut self, up: bool) {
        self.selected = Some(match self.selected {
            Some(ContextAction::Open) => ContextAction::Pin,
            Some(ContextAction::Pin) => ContextAction::Open,
            None if up => ContextAction::Pin,
            None => ContextAction::Open,
        });
    }
}

pub(crate) fn paint_context(
    p: &mut Painter, c: &mut Canvas, cat: &Catalog, context: &MenuContext, visual: Visual,
) {
    let Some(app) = cat.entries().iter().find(|app| app.id == context.app_id) else { return };
    let r = context.rect;
    c.fill(r, [15, 15, 15, 245]);
    c.frame(r, 1., STRONG);
    let title = p.ellipsis(c, bounded(&app.name), r.w - 54., 11., Weight::Medium, 0.);
    sheet_header(p, c, Rect::new(r.x + 1., r.y + 1., r.w - 2., 28.), &title, "APP");
    let pinned = cat.pins().iter().any(|pin| match pin {
        Pin::App(id) => id == &app.id,
        Pin::Folder { apps, .. } => apps.contains(&app.id),
    });
    let (pin_icon, pin_text) = if pinned {
        ("icons/unpin.svg", "Открепить от начального экрана")
    } else {
        ("icons/pin.svg", "Закрепить на начальном экране")
    };
    for (action, n, glyph, name) in [
        (ContextAction::Open, "01", "icons/open.svg", "Открыть"),
        (ContextAction::Pin, "02", pin_icon, pin_text),
    ] {
        let r = context.row(action);
        let selected = context.selected == Some(action);
        c.fill(r, visual.background(r, selected));
        c.frame(r, 1., if selected { ACCENT } else { faded(ACCENT, visual.level(r)) });
        label(p, c, Rect::new(r.x + 8., r.y, 16., r.h), Align::Left, n,
            8., Weight::Regular, INK3, 0.);
        p.glyph(c, Rect::new(r.x + 33., r.mid_y() - 6.5, 13., 13.), glyph, INK2);
        let text = short(p, c, name, r.w - 63., 11.);
        label(p, c, Rect::new(r.x + 55., r.y, r.w - 63., r.h), Align::Left,
            &text, 11., Weight::Regular, INK, 0.);
    }
}

#[derive(Clone, Copy)]
pub(crate) struct MenuStyle<'a> {
    pub user: &'a str,
    pub tint: Option<f32>,
    pub caret: bool,
    pub folder_title: Option<FolderTitle<'a>>,
    pub visual: Visual,
}

#[derive(Default)]
pub(crate) struct ScrollState {
    home: f32,
    search: f32,
    folder: f32,
}
fn height(row: Row) -> f32 {
    match row {
        Row::Gap(h) => f32::from(h),
        Row::Header(_) => 30.,
        Row::EndZone => 18.,
        Row::EmptyPins => 44.,
        Row::Pins { .. } | Row::Apps { .. } => TILE_HEIGHT,
    }
}
fn home_total(menu: &ClassicMenu) -> f32 {
    menu.home_rows().iter().map(|r| height(*r)).sum()
}
fn search_total(menu: &ClassicMenu) -> f32 {
    match menu.results().len() {
        0 => 0.,
        1 => 85.,
        n => 110. + 40. * (n - 1) as f32,
    }
}
fn folder_total(menu: &ClassicMenu) -> f32 {
    menu.folder_items().len().div_ceil(FOLDER_COLS) as f32 * TILE_HEIGHT
}
fn clamp_offset(offset: f32, total: f32, available: f32) -> f32 {
    offset.clamp(0., (total - available).max(0.))
}
fn reveal(offset: f32, top: f32, height: f32, room: f32) -> f32 {
    if top < offset {
        top
    } else if top + height > offset + room {
        top + height - room
    } else {
        offset
    }
}
impl ScrollState {
    pub fn apply(&mut self, menu: &ClassicMenu, target: ScrollTarget) {
        match target {
            ScrollTarget::Top => match menu.view() {
                View::Home => self.home = 0.,
                View::Search => self.search = 0.,
                View::Folder(_) => self.folder = 0.,
            },
            ScrollTarget::HomeRow(index) => {
                let rows = menu.home_rows();
                if let Some(row) = rows.get(index).copied() {
                    let y = rows[..index].iter().map(|r| height(*r)).sum();
                    self.home = if let Row::Header(Section::All) = row {
                        y
                    } else {
                        reveal(self.home, y, height(row), HOME.h)
                    };
                }
            }
            ScrollTarget::SearchRow(index) if index >= 3 => {
                self.search = reveal(
                    self.search,
                    110. + 40. * (index - 3) as f32,
                    40.,
                    SEARCH_LIST.h,
                );
            }
            ScrollTarget::SearchRow(_) => self.search = 0.,
            ScrollTarget::FolderRow(index) => {
                self.folder = reveal(
                    self.folder,
                    TILE_HEIGHT * index as f32,
                    TILE_HEIGHT,
                    FOLDER_BODY_MAX,
                );
            }
        }
        self.limit(menu);
    }
    /// Positive logical delta scrolls towards later content.
    pub fn wheel(&mut self, menu: &ClassicMenu, delta: f32) {
        if !delta.is_finite() {
            return;
        }
        match menu.view() {
            View::Home => self.home += delta,
            View::Search => self.search += delta,
            View::Folder(_) => self.folder += delta,
        }
        self.limit(menu);
    }
    pub fn drag_scroll_delta(&self, menu: &ClassicMenu, x: f64, y: f64) -> f32 {
        const EDGE: f32 = 48.;
        const MAX_STEP: f32 = 14.;
        if menu.view() != View::Home || !HOME.contains(x, y) {
            return 0.;
        }
        let y = y as f32;
        let above = (HOME.y + EDGE - y).max(0.);
        let below = (y - (HOME.bottom() - EDGE)).max(0.);
        let current = clamp_offset(self.home, home_total(menu), HOME.h);
        let next = clamp_offset(current + (below - above) * MAX_STEP / EDGE, home_total(menu), HOME.h);
        next - current
    }

    fn limit(&mut self, menu: &ClassicMenu) {
        self.home = clamp_offset(self.home, home_total(menu), HOME.h);
        self.search = clamp_offset(self.search, search_total(menu), SEARCH_LIST.h);
        self.folder = clamp_offset(self.folder, folder_total(menu), FOLDER_BODY_MAX);
    }
}

fn label(
    p: &mut Painter,
    c: &mut Canvas,
    r: Rect,
    a: Align,
    t: &str,
    size: f32,
    w: Weight,
    color: Color,
    track: f32,
) {
    if c.painting(r) {
        p.label(c, r, a, t, size, w, color, track);
    }
}
fn line(c: &mut Canvas, x: f32, y: f32, w: f32) {
    c.fill(Rect::new(x, y, w, 1.), RULE);
}
pub(crate) const FOCUS_RULE: Rect = Rect::new(33., 53., 574., 1.);
fn hit(hits: &mut Vec<(Rect, MenuHit)>, c: &Canvas, r: Rect, event: MenuHit) {
    let r = r.intersection(c.clip);
    if r.w > 0. && r.h > 0. {
        hits.push((r, event));
    }
}
fn icon(p: &mut Painter, c: &mut Canvas, r: Rect, catalog: &Catalog, index: usize) {
    if !c.painting(r) {
        return;
    }
    if let Some(path) = catalog
        .entries()
        .get(index)
        .and_then(|a| a.icon_path.as_deref())
    {
        p.app_icon(c, r, Some(path));
    } else {
        p.glyph(c, r, "icons/app.svg", INK2);
    }
}
fn bounded(text: &str) -> &str {
    text.char_indices()
        .nth(512)
        .map_or(text, |(at, _)| &text[..at])
}
fn short<'a>(p: &mut Painter, c: &Canvas, t: &'a str, w: f32, size: f32) -> Cow<'a, str> {
    let t = bounded(t);
    if p.measure(c, t, size, Weight::Regular, 0.) <= w {
        return Cow::Borrowed(t);
    }
    let ellipsis = p.measure(c, "…", size, Weight::Regular, 0.);
    let mut end = 0;
    for (i, ch) in t.char_indices() {
        let next = i + ch.len_utf8();
        if p.measure(c, &t[..next], size, Weight::Regular, 0.) + ellipsis > w {
            break;
        }
        end = next;
    }
    Cow::Owned(format!("{}…", t[..end].trim_end()))
}
fn tile_text(p: &mut Painter, c: &mut Canvas, r: Rect, name: &str) {
    if !c.painting(Rect::new(r.x, r.y + 52., r.w, 28.)) {
        return;
    }
    let name = bounded(name);
    let w = r.w - 8.;
    let mut end = 0;
    let mut word = 0;
    for (i, ch) in name.char_indices() {
        let next = i + ch.len_utf8();
        if p.measure(c, &name[..next], 11., Weight::Regular, 0.) > w {
            break;
        }
        end = next;
        if ch.is_whitespace() {
            word = i;
        }
    }
    if end < name.len() && word > 0 {
        end = word;
    }
    label(
        p,
        c,
        Rect::new(r.x + 4., r.y + 52., w, 14.),
        Align::Center,
        name[..end].trim_end(),
        11.,
        Weight::Regular,
        INK,
        0.,
    );
    if end < name.len() {
        let second = short(p, c, name[end..].trim_start(), w, 11.);
        label(
            p,
            c,
            Rect::new(r.x + 4., r.y + 66., w, 14.),
            Align::Center,
            &second,
            11.,
            Weight::Regular,
            INK,
            0.,
        );
    }
}
fn folder_glyph(p: &mut Painter, c: &mut Canvas, catalog: &Catalog, r: Rect, apps: &[String]) {
    if !r.intersects(c.clip) {
        return;
    }
    c.fill(r, [0, 0, 0, 64]);
    c.frame(r, 1., STRONG);
    for (i, index) in apps
        .iter()
        .filter_map(|id| catalog.entries().iter().position(|a| &a.id == id))
        .take(4)
        .enumerate()
    {
        icon(
            p,
            c,
            Rect::new(
                r.x + 4. + 13. * (i % 2) as f32,
                r.y + 4. + 13. * (i / 2) as f32,
                11.,
                11.,
            ),
            catalog,
            index,
        );
    }
}
fn tile(
    p: &mut Painter,
    c: &mut Canvas,
    catalog: &Catalog,
    r: Rect,
    item: Item,
    ordinal: usize,
    selected: bool,
    style: &MenuStyle<'_>,
) {
    c.fill(r, style.visual.background(r, selected));
    if ordinal != 0 {
        let number = format!("{ordinal:02}");
        label(
            p,
            c,
            Rect::new(r.x + 8., r.y + 8., 24., 10.),
            Align::Left,
            &number,
            8.,
            Weight::Regular,
            if selected { ACCENT } else { INK3 },
            0.,
        );
    }
    let image = Rect::new(r.mid_x() - 16., r.y + 13., 32., 32.);
    let name = match item {
        Item::App(index) => {
            icon(p, c, image, catalog, index);
            catalog.entries().get(index).map(|a| a.name.as_str())
        }
        Item::Folder(index) => match catalog.pins().get(index) {
            Some(Pin::Folder { name, apps }) => {
                folder_glyph(p, c, catalog, image, apps);
                Some(name.as_str())
            }
            _ => None,
        },
    };
    if let Some(name) = name {
        tile_text(p, c, r, name);
    }
    if selected {
        c.brackets(r, 7., 1., INK);
        c.fill(Rect::new(r.right() - 6., r.y + 2., 4., 4.), ACCENT);
    }
}

fn band(
    p: &mut Painter,
    c: &mut Canvas,
    menu: &ClassicMenu,
    catalog: &Catalog,
    style: &MenuStyle<'_>,
) -> f32 {
    line(c, 1., 44., 638.);
    let tag = Rect::new(33., 11., 52., 22.);
    c.fill(tag, INK);
    label(
        p,
        c,
        tag,
        Align::Center,
        "START",
        9.,
        Weight::Semibold,
        ON_PAPER,
        1.2,
    );
    c.fill(Rect::new(tag.right() - 2., tag.y - 2., 4., 4.), ACCENT);
    label(
        p,
        c,
        Rect::new(99., 11., 120., 22.),
        Align::Left,
        "ARCHIVE",
        9.,
        Weight::Regular,
        INK3,
        1.5,
    );
    label(
        p,
        c,
        Rect::new(460., 11., 147., 22.),
        Align::Right,
        "LOCAL INDEX",
        8.,
        Weight::Regular,
        INK3,
        1.2,
    );

    let search = SEARCH_FIELD;
    c.fill(search, [0, 0, 0, 58]);
    c.frame(search, 1., ACCENT);
    glow(c, FOCUS_RULE, style.visual.pulse());
    p.glyph(
        c,
        Rect::new(45., 66.5, 19., 19.),
        "icons/search.svg",
        if menu.query().is_empty() {
            INK2
        } else {
            ACCENT
        },
    );
    let count = if menu.query().is_empty() {
        catalog.entries().len()
    } else {
        menu.results().len()
    };
    let count = format!("{count:02}");
    let cw = p.measure(c, &count, 9., Weight::Regular, 1.1);
    let count_rect = Rect::new(595. - cw, 53., cw, 46.);
    let field = Rect::new(75., 53., count_rect.x - 91., 46.);
    let clip = c.clip;
    c.clip = clip.intersection(field);
    let advance = p.label(
        c,
        field,
        Align::Left,
        bounded(menu.query()),
        15.,
        Weight::Regular,
        INK,
        0.,
    );
    let (advance, cursor_hidden) = if menu.preedit().is_empty() {
        (advance, false)
    } else {
        let x = (field.x + advance).min(field.right() - 1.);
        let composition = Rect::new(x, field.y, field.right() - x, field.h);
        let composed = p.label(
            c,
            composition,
            Align::Left,
            bounded(menu.preedit()),
            15.,
            Weight::Regular,
            ACCENT,
            0.,
        );
        c.fill(Rect::new(x, 86., composed.min(composition.w), 1.), ACCENT);
        let prefix = menu.preedit_caret().and_then(|i| menu.preedit().get(..i));
        let cursor_advance = prefix.map_or(composed, |prefix| {
            if prefix.len() == menu.preedit().len() {
                composed
            } else {
                p.measure(c, prefix, 15., Weight::Regular, 0.)
            }
        });
        (x - field.x + cursor_advance, prefix.is_none())
    };
    c.clip = clip;
    let caret_x = (field.x + advance).min(field.right() - 1.);
    if style.caret && !cursor_hidden {
        c.fill(Rect::new(caret_x, 67., 1., 18.), INK);
    }
    if !menu.query().is_empty() {
        label(
            p,
            c,
            count_rect,
            Align::Right,
            &count,
            9.,
            Weight::Regular,
            INK2,
            1.1,
        );
    }
    caret_x
}

fn footer(p: &mut Painter, c: &mut Canvas, style: &MenuStyle<'_>, hits: &mut Vec<(Rect, MenuHit)>) {
    c.fill(Rect::new(1., 663., 638., 56.), [0, 0, 0, 38]);
    line(c, 1., 663., 638.);
    c.fill(Rect::new(33., 678., 26., 26.), INK);
    let initial = style
        .user
        .chars()
        .next()
        .map(|ch| ch.to_uppercase().collect::<String>())
        .unwrap_or_default();
    label(
        p,
        c,
        Rect::new(33., 678., 26., 26.),
        Align::Center,
        &initial,
        11.,
        Weight::Semibold,
        ON_PAPER,
        0.,
    );
    label(
        p,
        c,
        Rect::new(69., 678., 280., 11.),
        Align::Left,
        "SESSION",
        9.,
        Weight::Regular,
        INK3,
        1.2,
    );
    label(
        p,
        c,
        Rect::new(69., 689., 280., 15.),
        Align::Left,
        bounded(style.user),
        11.,
        Weight::Regular,
        INK,
        0.,
    );
    let r = Rect::new(536., 677., 71., 28.);
    c.fill(r, style.visual.background(r, false));
    c.frame(r, 1., color_mix(RULE, STRONG, style.visual.level(r)));
    p.glyph(c, Rect::new(545., 685., 12., 12.), "icons/power.svg", INK2);
    label(
        p,
        c,
        Rect::new(564., 677., 36., 28.),
        Align::Left,
        "POWER",
        9.,
        Weight::Regular,
        INK2,
        1.1,
    );
    hit(hits, c, r, MenuHit::Power);
}

fn home_rows(m: &ClassicMenu, scroll: &ScrollState) -> impl Iterator<Item = (usize, Row, Rect)> {
    let y = HOME.y - clamp_offset(scroll.home, home_total(m), HOME.h);
    m.home_rows().iter().copied().enumerate().scan(y, |y, (index, row)| {
        let r = Rect::new(HOME.x, *y, HOME.w, height(row));
        *y += r.h;
        (r.y < HOME.bottom()).then_some((index, row, r))
    })
}

fn home_tile(y: f32, col: usize) -> Rect {
    Rect::new(33. + TILE_WIDTH * col as f32, y, TILE_WIDTH, TILE_HEIGHT)
}

fn home_pin_end(y: f32, h: f32, len: usize) -> Rect {
    let x = 33. + len as f32 * TILE_WIDTH;
    Rect::new(x, y, 607. - x, h)
}

pub(crate) fn folder_bounds(m: &ClassicMenu) -> Rect {
    Rect::new(112., FOLDER_TOP, 416., 98. + folder_total(m).min(FOLDER_BODY_MAX))
}

fn folder_body(m: &ClassicMenu) -> Rect {
    let rect = folder_bounds(m);
    Rect::new(rect.x + 16., FOLDER_TILE_TOP, rect.w - 32., rect.h - 98.)
}

fn folder_tile(viewport: Rect, offset: f32, i: usize) -> Rect {
    Rect::new(
        viewport.x + TILE_WIDTH * (i % FOLDER_COLS) as f32,
        viewport.y + TILE_HEIGHT * (i / FOLDER_COLS) as f32 - offset,
        TILE_WIDTH, TILE_HEIGHT,
    )
}

// Input targets use the current layout, not the last submitted frame's hit
// list. Autoscroll or leaving a folder may move targets before a same-batch
// button release; the layout below is also used by the painter.
pub(crate) fn drag_target(
    m: &ClassicMenu, scroll: &ScrollState, x: f64, y: f64,
) -> Option<(Rect, MenuHit)> {
    match m.view() {
        View::Home if HOME.contains(x, y) => {
            let (index, row, r) = home_rows(m, scroll).find(|(_, _, rect)| rect.contains(x, y))?;
            let active = match row {
                Row::Pins { len, .. } => {
                    for col in 0..len {
                        let tile = home_tile(r.y, col);
                        if tile.contains(x, y) {
                            return Some((tile.intersection(HOME), MenuHit::PinTile(m.home_item(index, col)?)));
                        }
                    }
                    home_pin_end(r.y, r.h, len)
                }
                Row::EmptyPins | Row::EndZone => home_pin_end(r.y, r.h, 0),
                _ => return None,
            };
            active.contains(x, y).then_some((active.intersection(HOME), MenuHit::PinEnd))
        }
        View::Folder(_) => {
            let body = folder_body(m);
            if !body.contains(x, y) {
                return None;
            }
            let offset = clamp_offset(scroll.folder, folder_total(m), body.h);
            let row = ((y as f32 - body.y + offset) / TILE_HEIGHT) as usize;
            let col = ((x as f32 - body.x) / TILE_WIDTH) as usize;
            let n = row * FOLDER_COLS + col;
            let index = *m.folder_items().get(n)?;
            Some((folder_tile(body, offset, n).intersection(body), MenuHit::Item(Item::App(index))))
        }
        _ => None,
    }
}

pub(crate) fn drag_ghost_rect(x: f64, y: f64) -> Option<Rect> {
    if !PANEL.contains(x, y) {
        return None;
    }
    // Offset from the cursor so the insertion marker remains visible.
    let x = x as f32 + 10.;
    let y = y as f32 + 10.;
    Some(Rect::new(
        if x + TILE_WIDTH <= PANEL.right() { x } else { x - TILE_WIDTH - 20. },
        if y + TILE_HEIGHT <= PANEL.bottom() { y } else { y - TILE_HEIGHT - 20. },
        TILE_WIDTH, TILE_HEIGHT,
    ))
}

pub(crate) fn paint_drag_ghost(
    p: &mut Painter, c: &mut Canvas, cat: &Catalog, r: Rect, item: Item, style: &MenuStyle<'_>,
) {
    c.fill(r, [15, 15, 15, 238]);
    c.frame(r, 1., STRONG);
    tile(p, c, cat, r, item, 0, false, &MenuStyle { visual: Visual::default(), ..*style });
}

fn home(
    p: &mut Painter,
    c: &mut Canvas,
    m: &ClassicMenu,
    cat: &Catalog,
    scroll: &ScrollState,
    s: &MenuStyle<'_>,
    hits: &mut Vec<(Rect, MenuHit)>,
) {
    let clip = c.clip;
    c.clip = clip.intersection(HOME);
    for (index, row, r) in home_rows(m, scroll) {
        if !r.intersects(c.clip) {
            continue;
        }
        match row {
            Row::Header(section) => {
                let (number, text, count) = match section {
                    Section::Pinned => (
                        "01",
                        "PINNED",
                        cat.pins()
                            .iter()
                            .filter(|pin| match pin {
                                Pin::App(id) => cat.entries().iter().any(|a| &a.id == id),
                                Pin::Folder { apps, .. } => apps
                                    .iter()
                                    .any(|id| cat.entries().iter().any(|a| &a.id == id)),
                            })
                            .count(),
                    ),
                    Section::All => ("02", "ALL APPLICATIONS", cat.entries().len()),
                };
                label(
                    p,
                    c,
                    Rect::new(33., r.y, 12., 30.),
                    Align::Left,
                    number,
                    8.,
                    Weight::Regular,
                    INK3,
                    0.,
                );
                c.fill(Rect::new(54., r.mid_y(), 14., 1.), STRONG);
                label(
                    p,
                    c,
                    Rect::new(77., r.y, 270., 30.),
                    Align::Left,
                    text,
                    9.,
                    Weight::Medium,
                    INK2,
                    1.3,
                );
                let mut right = 607.;
                if section == Section::Pinned && count > 12 {
                    let expanded = m
                        .home_rows()
                        .iter()
                        .map(|r| match r {
                            Row::Pins { len, .. } => *len,
                            _ => 0,
                        })
                        .sum::<usize>()
                        > 12;
                    let button = Rect::new(554., r.y + 4.5, 53., 21.);
                    c.fill(button, s.visual.background(button, false));
                    c.frame(button, 1., RULE);
                    label(
                        p,
                        c,
                        Rect::new(561., button.y, 29., 21.),
                        Align::Left,
                        if expanded { "LESS" } else { "ALL" },
                        9.,
                        Weight::Regular,
                        INK2,
                        1.,
                    );
                    p.glyph(
                        c,
                        Rect::new(590., button.y + 6., 9., 9.),
                        if expanded {
                            "icons/chevron-up.svg"
                        } else {
                            "icons/chevron-down.svg"
                        },
                        INK2,
                    );
                    hit(hits, c, button, MenuHit::Expand);
                    right = 544.;
                }
                label(
                    p,
                    c,
                    Rect::new(right - 50., r.y, 50., 30.),
                    Align::Right,
                    &format!("{count:02}"),
                    8.,
                    Weight::Regular,
                    INK3,
                    0.,
                );
                line(c, 1., r.bottom() - 1., 638.);
            }
            Row::EmptyPins => {
                let inset = home_pin_end(r.y, r.h, 0);
                c.frame(inset, 1., RULE);
                hit(hits, c, inset, MenuHit::PinEnd);
                label(
                    p,
                    c,
                    Rect::new(48., r.y, 545., r.h),
                    Align::Left,
                    "Перетащите сюда приложение или закрепите его через правый клик.",
                    11.,
                    Weight::Regular,
                    INK3,
                    0.,
                );
            }
            Row::Pins { start, len } | Row::Apps { start, len } => {
                for col in 0..len {
                    if let Some(item) = m.home_item(index, col) {
                        let r = home_tile(r.y, col);
                        tile(
                            p,
                            c,
                            cat,
                            r,
                            item,
                            start + col + 1,
                            m.home_selection() == Some((index, col)),
                            s,
                        );
                        hit(
                            hits,
                            c,
                            r,
                            if matches!(row, Row::Pins { .. }) {
                                MenuHit::PinTile(item)
                            } else {
                                MenuHit::Item(item)
                            },
                        );
                    }
                }
                if matches!(row, Row::Pins { .. }) && len < HOME_COLS {
                    hit(hits, c, home_pin_end(r.y, r.h, len), MenuHit::PinEnd);
                }
            }
            Row::EndZone => hit(hits, c, home_pin_end(r.y, r.h, 0), MenuHit::PinEnd),
            Row::Gap(_) => {}
        }
    }
    c.clip = clip;
}

fn sheet_header(p: &mut Painter, c: &mut Canvas, r: Rect, name: &str, tag: &str) {
    c.fill(r, INK);
    label(
        p,
        c,
        Rect::new(r.x + 11., r.y, r.w - 22., r.h),
        Align::Left,
        name,
        11.,
        Weight::Medium,
        ON_PAPER,
        0.,
    );
    label(
        p,
        c,
        Rect::new(r.x + 11., r.y, r.w - 22., r.h),
        Align::Right,
        tag,
        9.,
        Weight::Regular,
        ON_PAPER,
        1.1,
    );
}

fn search_row(
    p: &mut Painter,
    c: &mut Canvas,
    cat: &Catalog,
    r: Rect,
    index: usize,
    pos: usize,
    selected: bool,
    s: &MenuStyle<'_>,
    hits: &mut Vec<(Rect, MenuHit)>,
) {
    if !r.intersects(c.clip) {
        return;
    }
    let Some(app) = cat.entries().get(index) else {
        return;
    };
    let big = pos == 0;
    c.fill(r, s.visual.background(r, selected));
    label(
        p,
        c,
        Rect::new(r.x + 9., r.y, 17., r.h),
        Align::Left,
        &format!("{:02}", pos + 1),
        8.,
        Weight::Regular,
        if selected { ACCENT } else { INK3 },
        0.,
    );
    let side = if big { 30. } else { 22. };
    icon(
        p,
        c,
        Rect::new(r.x + 35., r.mid_y() - side / 2., side, side),
        cat,
        index,
    );
    let text = Rect::new(r.x + 44. + side, r.y, r.w - 53. - side, r.h);
    let name = short(p, c, &app.name, text.w, if big { 13. } else { 11. });
    label(
        p,
        c,
        text,
        Align::Left,
        &name,
        if big { 13. } else { 11. },
        if big { Weight::Medium } else { Weight::Regular },
        INK,
        0.,
    );
    if selected {
        c.brackets(r, 6., 1., INK);
    }
    hit(hits, c, r, MenuHit::Item(Item::App(index)));
}
fn caption(p: &mut Painter, c: &mut Canvas, r: Rect, text: &str) {
    if !r.intersects(c.clip) {
        return;
    }
    label(
        p,
        c,
        Rect::new(r.x + 9., r.y, r.w - 18., r.h),
        Align::Left,
        text,
        9.,
        Weight::Medium,
        INK3,
        1.3,
    );
    line(c, r.x, r.bottom() - 1., r.w);
}
fn preview_card(
    p: &mut Painter,
    c: &mut Canvas,
    cat: &Catalog,
    index: usize,
    s: &MenuStyle<'_>,
    hits: &mut Vec<(Rect, MenuHit)>,
) {
    let Some(app) = cat.entries().get(index) else {
        return;
    };
    c.fill(CARD, [0, 0, 0, 38]);
    c.frame(CARD, 1., STRONG);
    sheet_header(
        p,
        c,
        Rect::new(CARD.x + 1., CARD.y + 1., CARD.w - 2., 28.),
        "APPLICATION",
        "PREVIEW",
    );
    icon(
        p,
        c,
        Rect::new(CARD.mid_x() - 28., 166., 56., 56.),
        cat,
        index,
    );
    let name = short(p, c, &app.name, CARD.w - 28., 13.);
    label(
        p,
        c,
        Rect::new(CARD.x + 14., 233., CARD.w - 28., 18.),
        Align::Center,
        &name,
        13.,
        Weight::Medium,
        INK,
        0.,
    );
    label(
        p,
        c,
        Rect::new(CARD.x + 14., 260., CARD.w - 28., 12.),
        Align::Center,
        "APPLICATION",
        8.,
        Weight::Regular,
        INK3,
        1.2,
    );
    line(c, CARD.x + 1., 289., CARD.w - 2.);
    let pinned = cat.pins().iter().any(|pin| match pin {
        Pin::App(id) => id == &app.id,
        Pin::Folder { apps, .. } => apps.contains(&app.id),
    });
    let second = (
        if pinned {
            "icons/unpin.svg"
        } else {
            "icons/pin.svg"
        },
        if pinned {
            "Открепить от начального экрана"
        } else {
            "Закрепить на начальном экране"
        },
    );
    for (i, (glyph, name, event)) in [
        ("icons/open.svg", "Открыть", MenuHit::Item(Item::App(index))),
        (second.0, second.1, MenuHit::Pin(index)),
    ]
    .into_iter()
    .enumerate()
    {
        let r = Rect::new(CARD.x + 8., 297. + 34. * i as f32, CARD.w - 16., 34.);
        c.fill(r, s.visual.background(r, false));
        c.frame(r, 1., faded(ACCENT, s.visual.level(r)));
        label(
            p,
            c,
            Rect::new(r.x + 9., r.y, 16., r.h),
            Align::Left,
            if i == 0 { "01" } else { "02" },
            8.,
            Weight::Regular,
            INK3,
            0.,
        );
        p.glyph(
            c,
            Rect::new(r.x + 34., r.mid_y() - 6.5, 13., 13.),
            glyph,
            INK2,
        );
        let text = short(p, c, name, r.w - 65., 11.);
        label(
            p,
            c,
            Rect::new(r.x + 56., r.y, r.w - 65., r.h),
            Align::Left,
            &text,
            11.,
            Weight::Regular,
            INK,
            0.,
        );
        hit(hits, c, r, event);
    }
    if let Some(comment) = &app.comment {
        let width = CARD.w - 26.;
        let mut rest = bounded(comment);
        for row in 0..3 {
            if rest.is_empty() {
                break;
            }
            let mut end = 0;
            let mut last_space = 0;
            for (i, ch) in rest.char_indices() {
                let next = i + ch.len_utf8();
                if ch == '\n' || p.measure(c, &rest[..next], 10., Weight::Regular, 0.) > width {
                    break;
                }
                end = next;
                if ch.is_whitespace() {
                    last_space = i;
                }
            }
            if end < rest.len() && last_space > 0 {
                end = last_space;
            }
            let text = if row == 2 {
                short(p, c, rest, width, 10.)
            } else {
                Cow::Borrowed(rest[..end].trim_end())
            };
            label(
                p,
                c,
                Rect::new(CARD.x + 13., 364. + 14. * row as f32, width, 14.),
                Align::Left,
                &text,
                10.,
                Weight::Regular,
                INK3,
                0.,
            );
            if end == 0 {
                break;
            }
            rest = rest[end..].trim_start();
        }
    }
    let y = CARD.bottom() - 33.;
    line(c, CARD.x + 1., y, CARD.w - 2.);
    label(
        p,
        c,
        Rect::new(CARD.x + 13., y, 55., 32.),
        Align::Left,
        "ENTRY",
        8.,
        Weight::Regular,
        INK3,
        1.2,
    );
    let id = short(p, c, &app.id, CARD.w - 77., 9.);
    label(
        p,
        c,
        Rect::new(CARD.x + 64., y, CARD.w - 77., 32.),
        Align::Right,
        &id,
        9.,
        Weight::Regular,
        INK3,
        0.,
    );
}

fn search(
    p: &mut Painter,
    c: &mut Canvas,
    m: &ClassicMenu,
    cat: &Catalog,
    scroll: &ScrollState,
    s: &MenuStyle<'_>,
    hits: &mut Vec<(Rect, MenuHit)>,
) {
    let results = m.results();
    if results.is_empty() {
        label(
            p,
            c,
            Rect::new(33., 124., 574., 13.),
            Align::Left,
            "NO MATCHES",
            9.,
            Weight::Medium,
            INK3,
            1.3,
        );
        let text = format!(
            "Ничего не найдено по запросу «{}»",
            bounded(m.query().trim())
        );
        let text = short(p, c, &text, 574., 12.);
        label(
            p,
            c,
            Rect::new(33., 146., 574., 18.),
            Align::Left,
            &text,
            12.,
            Weight::Regular,
            INK2,
            0.,
        );
        return;
    }
    let clip = c.clip;
    c.clip = clip.intersection(SEARCH_LIST);
    let y = SEARCH_LIST.y - clamp_offset(scroll.search, search_total(m), SEARCH_LIST.h);
    let selected = m.search_selection().unwrap_or(0);
    caption(
        p,
        c,
        Rect::new(SEARCH_LIST.x, y, SEARCH_LIST.w, 25.),
        "BEST MATCH",
    );
    search_row(
        p,
        c,
        cat,
        Rect::new(SEARCH_LIST.x, y + 25., SEARCH_LIST.w, 60.),
        results[0],
        0,
        selected == 0,
        s,
        hits,
    );
    if results.len() > 1 {
        caption(
            p,
            c,
            Rect::new(SEARCH_LIST.x, y + 85., SEARCH_LIST.w, 25.),
            "APPLICATIONS",
        );
    }
    let first =
        (((SEARCH_LIST.y - (y + 110.)) / 40.).floor().max(0.) as usize + 1).min(results.len());
    for (pos, &index) in results.iter().enumerate().skip(first) {
        let r = Rect::new(
            SEARCH_LIST.x,
            y + 110. + 40. * (pos - 1) as f32,
            SEARCH_LIST.w,
            40.,
        );
        if r.y >= SEARCH_LIST.bottom() {
            break;
        }
        search_row(p, c, cat, r, index, pos, selected == pos, s, hits);
    }
    c.clip = clip;
    preview_card(p, c, cat, results[selected], s, hits);
}

fn folder_rename(p: &mut Painter, c: &mut Canvas<'_>, edit: FolderTitle<'_>) -> f32 {
    let r = FOLDER_TITLE;
    let edge = if edit.refused { [233, 122, 114, 255] } else { ACCENT };
    c.fill(r, [27, 24, 21, 255]);
    c.frame(r, 1., if edit.focused { edge } else { RULE });
    let text = if edit.preedit.is_empty() {
        Cow::Borrowed(edit.text)
    } else {
        Cow::Owned(format!("{}{}", edit.text, edit.preedit))
    };
    let fitted = p.ellipsis(c, &text, r.w - 8., 11., Weight::Medium, 0.);
    let width = p.label(c, r, Align::Center, &fitted, 11., Weight::Medium, INK, 0.);
    let left = r.mid_x() - width * 0.5;
    let caret = if edit.preedit.is_empty() {
        Some(edit.text.len())
    } else {
        edit.preedit_caret.map(|i| edit.text.len() + i)
    };
    let x = caret.filter(|i| *i <= fitted.len() && fitted.is_char_boundary(*i))
        .map_or(left + width, |n| left + p.measure(c, &fitted[..n], 11., Weight::Medium, 0.))
        .clamp(r.x + 2., r.right() - 3.);
    if edit.focused && caret.is_some() {
        c.fill(Rect::new(x, r.mid_y() - 7., 1., 14.), edge);
    }
    if edit.refused {
        label(p, c, Rect::new(r.x, r.bottom() + 2., r.w, 12.),
              Align::Right, "NOT SAVED", 9., Weight::Semibold, edge, 0.);
    }
    x
}

fn folder(
    p: &mut Painter,
    c: &mut Canvas,
    m: &ClassicMenu,
    cat: &Catalog,
    scroll: &ScrollState,
    s: &MenuStyle<'_>,
    hits: &mut Vec<(Rect, MenuHit)>,
    pin: usize,
) -> Option<f32> {
    let Some(Pin::Folder { name, .. }) = cat.pins().get(pin) else {
        return None;
    };
    let rect = folder_bounds(m);
    c.fill(PANEL, [0, 0, 0, 102]);
    hits.clear();
    for area in [
        Rect::new(0., 0., 640., rect.y),
        Rect::new(0., rect.bottom(), 640., 720. - rect.bottom()),
        Rect::new(0., rect.y, rect.x, rect.h),
        Rect::new(rect.right(), rect.y, 640. - rect.right(), rect.h),
    ] {
        hit(hits, c, area, MenuHit::DismissFolder);
    }
    c.fill(rect, [15, 15, 15, 245]);
    c.frame(rect, 1., STRONG);
    let ordinal = cat.pins()[..pin]
        .iter()
        .filter(|pin| match pin {
            Pin::App(id) => cat.entries().iter().any(|a| &a.id == id),
            Pin::Folder { apps, .. } => apps
                .iter()
                .any(|id| cat.entries().iter().any(|a| &a.id == id)),
        })
        .count()
        + 1;
    sheet_header(
        p,
        c,
        Rect::new(rect.x + 1., rect.y + 1., rect.w - 2., 28.),
        if s.folder_title.is_some() { "EDIT NAME" } else { "FOLDER" },
        &format!("{ordinal:02}"),
    );
    let caret = if let Some(edit) = s.folder_title {
        Some(folder_rename(p, c, edit))
    } else {
        label(p, c, FOLDER_TITLE, Align::Center, bounded(name), 11., Weight::Medium, INK, 0.);
        None
    };
    hit(hits, c, FOLDER_TITLE, MenuHit::FolderTitle);
    line(c, rect.x + 1., rect.y + 64., rect.w - 2.);
    let clip = c.clip;
    let viewport = folder_body(m);
    c.clip = clip.intersection(viewport);
    let offset = clamp_offset(scroll.folder, folder_total(m), viewport.h);
    let first = (offset / TILE_HEIGHT).floor() as usize * FOLDER_COLS;
    for (i, &index) in m.folder_items().iter().enumerate().skip(first) {
        let r = folder_tile(viewport, offset, i);
        if r.y >= viewport.bottom() {
            break;
        }
        let item = Item::App(index);
        tile(
            p,
            c,
            cat,
            r,
            item,
            i + 1,
            m.folder_selection() == Some(i),
            s,
        );
        hit(hits, c, r, MenuHit::Item(item));
    }
    c.clip = clip;
    caret
}

/// Paint one panel-local native surface. Only clipped-in cells are drawn and can
/// create hit regions or request asynchronous icons.
pub(crate) fn paint(
    p: &mut Painter,
    c: &mut Canvas,
    menu: &ClassicMenu,
    catalog: &Catalog,
    scroll: &ScrollState,
    style: MenuStyle<'_>,
) -> (Vec<(Rect, MenuHit)>, f32) {
    let mut hits = Vec::new();
    if let Some(opacity) = style.tint {
        c.fill(PANEL, ground(opacity));
    }
    c.frame(PANEL, 1., STRONG);
    let mut caret_x = band(p, c, menu, catalog, &style);
    if !matches!(menu.view(), View::Folder(_)) {
        hit(&mut hits, c, SEARCH_FIELD, MenuHit::SearchField);
    }
    match menu.view() {
        View::Search => search(p, c, menu, catalog, scroll, &style, &mut hits),
        View::Home => home(p, c, menu, catalog, scroll, &style, &mut hits),
        View::Folder(_) => {
            // Occluded underlying controls remain visible through the scrim.
            let unhovered = MenuStyle {
                visual: Visual::default(),
                ..style
            };
            home(p, c, menu, catalog, scroll, &unhovered, &mut hits);
        }
    }
    footer(p, c, &style, &mut hits);
    if let View::Folder(pin) = menu.view()
        && let Some(x) = folder(p, c, menu, catalog, scroll, &style, &mut hits, pin)
    {
        caret_x = x;
    }
    for (x, y) in [(11., 11.), (629., 11.), (11., 709.), (629., 709.)] {
        c.crosshair(x, y, STRONG);
    }
    (hits, caret_x)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{apps::AppEntry, classic_menu_model::Key};
    use std::path::PathBuf;

    fn fixture() -> Catalog {
        Catalog::fixture(
            (0..1000)
                .map(|i| AppEntry {
                    id: format!("item-{i}"),
                    name: format!("Application {i:04}"),
                    icon_path: Some(PathBuf::from(format!("/fixture/{i}.svg"))),
                    ..Default::default()
                })
                .collect(),
            vec![Pin::Folder {
                name: "Папка".to_owned(),
                apps: vec!["item-1".to_owned(), "item-2".to_owned()],
            }],
        )
    }
    fn style() -> MenuStyle<'static> {
        MenuStyle {
            user: "Виктор",
            tint: Some(0.78),
            folder_title: None,
            caret: false,
            visual: Visual::default(),
        }
    }

    #[test]
    fn drag_geometry_has_real_pinned_targets_and_bounds_the_ghost() {
        let cat = fixture();
        let m = ClassicMenu::new(&cat);
        let scroll = ScrollState::default();
        assert!(drag_target(&m, &scroll, 155., 154.).is_some());
        assert!(drag_target(&m, &scroll, 10., 50.).is_none());
        assert!(drag_target(&m, &scroll, 160., 670.).is_none());
        assert_eq!(scroll.drag_scroll_delta(&m, 500., 664.), 0.);
        let corner = drag_ghost_rect(639., 719.).unwrap();
        assert!(corner.right() <= PANEL.right() && corner.bottom() <= PANEL.bottom());
        assert!(drag_ghost_rect(641., 400.).is_none());
    }

    #[test]
    fn context_flyout_has_two_distinct_rows_even_at_bottom_right() {
        let mut ctx = MenuContext::new("stable-id".into(), 639., 719., false);
        assert!(ctx.rect.right() < PANEL.right());
        assert!(ctx.rect.bottom() < PANEL.bottom());
        assert!(ctx.at(f64::from(ctx.rect.x + 10.), f64::from(ctx.rect.y + 12.)).is_none());
        let open = ctx.row(ContextAction::Open);
        let pin = ctx.row(ContextAction::Pin);
        assert_eq!(ctx.at(f64::from(open.mid_x()), f64::from(open.mid_y())), Some((ContextAction::Open, open)));
        assert_eq!(ctx.at(f64::from(pin.mid_x()), f64::from(pin.mid_y())), Some((ContextAction::Pin, pin)));
        assert!(ctx.at(2., 2.).is_none());
        ctx.step(true);
        assert_eq!(ctx.selected, Some(ContextAction::Pin));
        ctx.step(false);
        assert_eq!(ctx.selected, Some(ContextAction::Open));
        assert_eq!(MenuContext::new("stable-id".into(), 0., 0., true).selected, Some(ContextAction::Open));
    }

    #[test]
    fn layer_tint_is_not_drawn_again_on_the_foreground() {
        let catalog = fixture();
        let menu = ClassicMenu::new(&catalog);
        let sample = |tint| {
            let mut data = vec![0; 640 * 720 * 4];
            let mut canvas = Canvas::new(&mut data, 640, 720, 640., 720.).unwrap();
            let (hits, _) = paint(
                &mut Painter::new(), &mut canvas, &menu, &catalog, &ScrollState::default(),
                MenuStyle { tint, ..style() },
            );
            let offset = (339 * 640 + 4) * 4;
            (data[offset..offset + 4].to_vec(), hits)
        };
        let (stock, stock_hits) = sample(Some(0.70));
        let (foreground, foreground_hits) = sample(None);
        assert_eq!(stock, [8, 8, 8, 179]);
        assert_eq!(foreground, [0; 4]);
        assert_eq!(foreground_hits, stock_hits);
    }

    #[test]
    fn empty_search_is_blank_except_for_a_solid_opt_in_caret() {
        let catalog = fixture();
        let menu = ClassicMenu::new(&catalog);
        let render = |caret| {
            let mut data = vec![0; 640 * 720 * 4];
            let mut canvas = Canvas::new(&mut data, 640, 720, 640., 720.).unwrap();
            let (hits, _) = paint(
                &mut Painter::new(),
                &mut canvas,
                &menu,
                &catalog,
                &ScrollState::default(),
                MenuStyle { caret, ..style() },
            );
            assert!(hits.contains(&(SEARCH_FIELD, MenuHit::SearchField)));
            data
        };
        let empty = render(false);
        let clicked = render(true);
        assert_eq!(clicked, render(true));
        let pixel = |x: usize, y: usize| (y * 640 + x) * 4;
        for y in 67..85 {
            for x in 75..595 {
                let i = pixel(x, y);
                assert_eq!(&empty[i..i + 4], &empty[pixel(76, y)..pixel(76, y) + 4]);
                assert_eq!(empty[i..i + 4] != clicked[i..i + 4], x == 75);
            }
        }
    }

    #[test]
    fn only_visible_rows_issue_icons_or_hits_and_end_reveals_final_tile() {
        let catalog = fixture();
        let mut menu = ClassicMenu::new(&catalog);
        let mut scroll = ScrollState::default();
        let mut painter = Painter::new();
        let mut data = vec![0; 640 * 720 * 4];
        let mut c = Canvas::new(&mut data, 640, 720, 640., 720.).unwrap();
        let (hits, _) = paint(&mut painter, &mut c, &menu, &catalog, &scroll, style());
        assert!(
            hits.iter()
                .all(|(r, h)| !matches!(h, MenuHit::Item(_)) || r.intersection(HOME) == *r)
        );
        assert!(
            hits.iter()
                .filter(|(_, h)| matches!(h, MenuHit::Item(_)))
                .count()
                < 60
        );
        let requests = painter.take_requests();
        assert!(!requests.is_empty() && requests.len() < 60);
        assert!(
            requests
                .iter()
                .all(|r| r.path.as_path() != std::path::Path::new("/fixture/999.svg"))
        );
        menu.key(&catalog, Key::End);
        let target = menu.take_scroll_target().unwrap();
        scroll.apply(&menu, target);
        let (hits, _) = paint(&mut painter, &mut c, &menu, &catalog, &scroll, style());
        assert!(
            hits.iter()
                .any(|(r, h)| *h == MenuHit::Item(Item::App(999)) && r.intersection(HOME) == *r)
        );
    }

    #[test]
    fn selected_search_card_actions_and_folder_scrim_do_not_overlap() {
        let catalog = fixture();
        let mut menu = ClassicMenu::new(&catalog);
        let scroll = ScrollState::default();
        let mut painter = Painter::new();
        let mut data = vec![0; 640 * 720 * 4];
        let mut c = Canvas::new(&mut data, 640, 720, 640., 720.).unwrap();
        menu.key(&catalog, Key::Text("application".into()));
        menu.key(&catalog, Key::Down);
        let (hits, _) = paint(&mut painter, &mut c, &menu, &catalog, &scroll, style());
        assert!(
            hits.iter()
                .any(|(r, h)| *h == MenuHit::Pin(1) && CARD.intersects(*r))
        );
        let opens = hits
            .iter()
            .filter(|(r, h)| *h == MenuHit::Item(Item::App(1)) && CARD.intersects(*r))
            .count();
        assert_eq!(opens, 1);
        menu.key(&catalog, Key::Escape);
        menu.activate(&catalog, Item::Folder(0));
        let (hits, _) = paint(&mut painter, &mut c, &menu, &catalog, &scroll, style());
        let items: Vec<_> = hits
            .iter()
            .filter(|(_, h)| matches!(h, MenuHit::Item(_)))
            .collect();
        assert_eq!(items.len(), 2);
        for (r, _) in items {
            assert!(
                hits.iter()
                    .filter(|(_, h)| *h == MenuHit::DismissFolder)
                    .all(|(d, _)| !d.intersects(*r))
            );
        }
        assert!(!hits.iter().any(|(_, h)| *h == MenuHit::Power));
    }
}
