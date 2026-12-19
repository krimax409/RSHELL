//! Renderer-neutral Classic bar popups. The caller owns typed actions, popup lifecycle,
//! placement/serials and scrolling intent; the scene receives only the actual viewport.
use crate::{
    classic_geometry::{self as g, Canvas, Color, Rect},
    classic_painter::{Align, Painter},
    classic_text::Weight,
};
use rshell_tray_core::TrayPixels;
use std::{path::Path, sync::Arc};

const ROW_H: f32 = 30.;
const SEP_H: f32 = 9.;
const HEADER_H: f32 = 26.;
const PAD: f32 = 4.;
const TEXT_X: f32 = 12.;
const MAX_H: f32 = 720.;
const CHAR_W: f32 = 7.3;
const BOUNDARY: f32 = 1.;
const SHEET: Color = [0x0f, 0x0f, 0x0f, 0xf5];
const CHEVRON_RIGHT: &str = "icons/chevron-right.svg";

pub(crate) enum PopupGlyph<'a> {
    None,
    Svg(&'static str),
    File(&'a Path),
    Tray(&'a Arc<TrayPixels>),
}

pub(crate) struct PopupItem<'a, T> {
    pub label: &'a str,
    pub enabled: bool,
    pub check: Option<bool>,
    pub glyph: PopupGlyph<'a>,
    pub submenu: bool,
    /// The caller can attach an arbitrary real typed action, including a submenu path.
    pub primary: Option<&'a T>,
    pub secondary: Option<&'a T>,
}

pub(crate) enum PopupEntry<'a, T> {
    Item(PopupItem<'a, T>),
    Separator,
}

impl<T> PopupEntry<'_, T> {
    fn height(&self) -> f32 {
        match self {
            Self::Item(_) => ROW_H,
            Self::Separator => SEP_H,
        }
    }

    fn is_enabled(&self) -> bool {
        matches!(self, Self::Item(item) if item.enabled)
    }
}

pub(crate) struct PopupMenu<'a, T> {
    pub title: &'a str,
    pub tag: &'a str,
    pub entries: &'a [PopupEntry<'a, T>],
}

pub(crate) struct PopupHit<'a, T> {
    pub index: usize,
    /// Pointer hitbox, clipped to the scroll viewport and actual raster window.
    pub rect: Rect,
    /// Original row bounds before clipping, for submenu anchoring.
    pub full_rect: Rect,
    pub primary: Option<&'a T>,
    pub secondary: Option<&'a T>,
}

fn natural_height<T>(entries: &[PopupEntry<'_, T>]) -> f32 {
    HEADER_H + PAD * 2. + entries.iter().map(PopupEntry::height).sum::<f32>()
}

/// Preferred Wayland surface logical size, before compositor constraints.
pub(crate) fn preferred_size<T>(menu: &PopupMenu<'_, T>) -> (u32, u32) {
    // At 50 characters the width already saturates. Do not count unbounded
    // external SNI text just to choose the same output width.
    let chars = |s: &str| s.chars().take(50).count();
    let longest = menu
        .entries
        .iter()
        .filter_map(|row| match row {
            PopupEntry::Item(row) => Some(chars(row.label)),
            PopupEntry::Separator => None,
        })
        .max()
        .unwrap_or(0)
        .max(chars(menu.title) + chars(menu.tag) + 4);
    let width = (longest as f32 * CHAR_W + 96.).clamp(220., 460.).round() as u32;
    (
        width,
        natural_height(menu.entries).min(MAX_H).round() as u32,
    )
}

fn header_rect(bounds: Rect) -> Rect {
    Rect::new(
        bounds.x + BOUNDARY,
        bounds.y + BOUNDARY,
        (bounds.w - 2. * BOUNDARY).max(0.),
        HEADER_H.min((bounds.h - 2. * BOUNDARY).max(0.)),
    )
}

fn viewport(bounds: Rect) -> Rect {
    let y = header_rect(bounds).bottom();
    Rect::new(
        bounds.x + PAD,
        y,
        (bounds.w - 2. * PAD).max(0.),
        (bounds.bottom() - BOUNDARY - y).max(0.),
    )
}

pub(crate) fn clamp_scroll<T>(menu: &PopupMenu<'_, T>, bounds: Rect, scroll: f32) -> f32 {
    let max = (natural_height(menu.entries) - bounds.h).max(0.);
    if scroll.is_finite() {
        scroll.clamp(0., max)
    } else {
        0.
    }
}

pub(crate) fn step_enabled<T>(
    menu: &PopupMenu<'_, T>,
    current: Option<usize>,
    dir: i32,
) -> Option<usize> {
    let n = menu.entries.len();
    let current = current.filter(|i| *i < n);
    if n == 0 {
        return None;
    }
    let down = dir >= 0;
    let mut i = current.map_or(if down { n - 1 } else { 0 }, |i| i);
    for _ in 0..n {
        i = if down {
            if i + 1 == n { 0 } else { i + 1 }
        } else if i == 0 {
            n - 1
        } else {
            i - 1
        };
        if menu.entries[i].is_enabled() {
            return Some(i);
        }
    }
    None
}

/// Scroll just enough to expose the selected row while preserving the fixed masthead.
pub(crate) fn reveal_index<T>(
    menu: &PopupMenu<'_, T>,
    bounds: Rect,
    scroll: f32,
    index: usize,
) -> f32 {
    let scroll = clamp_scroll(menu, bounds, scroll);
    let Some(entry) = menu.entries.get(index) else {
        return scroll;
    };
    let clip = viewport(bounds);
    if clip.h <= 0. {
        return scroll;
    }
    let y = bounds.y
        + HEADER_H
        + PAD
        + menu.entries[..index]
            .iter()
            .map(PopupEntry::height)
            .sum::<f32>();
    let top = y - scroll;
    let bottom = top + entry.height();
    let next = if top < clip.y || entry.height() >= clip.h {
        y - clip.y
    } else if bottom > clip.bottom() {
        y + entry.height() - clip.bottom()
    } else {
        scroll
    };
    clamp_scroll(menu, bounds, next)
}

fn segment(r: Rect, x: f32, w: f32) -> Rect {
    Rect::new(x, r.y, w.max(0.), r.h)
}

fn centered(r: Rect, x: f32, side: f32) -> Rect {
    Rect::new(x, r.mid_y() - side * 0.5, side, side)
}

fn bounded_text(text: &str, chars: usize) -> &str {
    text.char_indices()
        .nth(chars)
        .map_or(text, |(i, _)| &text[..i])
}

fn paint_header<T>(
    c: &mut Canvas<'_>,
    painter: &mut Painter,
    bounds: Rect,
    menu: &PopupMenu<'_, T>,
) {
    let r = header_rect(bounds);
    if !r.intersects(c.clip) {
        return;
    }
    c.fill(r, g::INK);
    let inner = segment(r, r.x + TEXT_X, r.w - 2. * TEXT_X);
    let title = bounded_text(menu.title, 100).to_uppercase();
    let tag = bounded_text(menu.tag, 100).to_uppercase();
    let title_w = painter.measure(c, &title, 9.5, Weight::Semibold, 1.4);
    let tag_w = painter.measure(c, &tag, 9.5, Weight::Semibold, 1.2);
    let gap: f32 = if title.is_empty() || tag.is_empty() {
        0.
    } else {
        8.
    };
    let avail = (inner.w - gap).max(0.);
    let trailing = if title_w + tag_w <= avail {
        tag_w
    } else {
        tag_w.min(avail * 0.5 + (avail * 0.5 - title_w).max(0.))
    };
    let leading = (avail - trailing).max(0.);
    let title = painter.ellipsis(c, &title, leading, 9.5, Weight::Semibold, 1.4);
    let tag = painter.ellipsis(c, &tag, trailing, 9.5, Weight::Semibold, 1.2);
    painter.label(
        c,
        segment(inner, inner.x, leading),
        Align::Left,
        &title,
        9.5,
        Weight::Semibold,
        g::ON_PAPER,
        1.4,
    );
    painter.label(
        c,
        segment(inner, inner.right() - trailing, trailing),
        Align::Right,
        &tag,
        9.5,
        Weight::Semibold,
        g::ON_PAPER,
        1.2,
    );
}

fn paint_item<T>(
    c: &mut Canvas<'_>,
    painter: &mut Painter,
    r: Rect,
    row: &PopupItem<'_, T>,
    number: usize,
    hot: bool,
) {
    if hot {
        c.frame(r, 1., g::ACCENT);
    }
    let index_color = if hot { g::ACCENT } else { g::INK3 };
    let number = format!("{number:02}");
    let w = painter.measure(c, &number, 10., Weight::Medium, 0.6);
    let x = r.x + 9.;
    painter.label(
        c,
        segment(r, x, w),
        Align::Left,
        &number,
        10.,
        Weight::Medium,
        index_color,
        0.6,
    );
    let x = x + w + 10.;
    let glyph = centered(r, x, 14.);
    match &row.glyph {
        PopupGlyph::None => {}
        PopupGlyph::Svg(path) => painter.glyph(c, glyph, path, g::INK2),
        PopupGlyph::File(path) => painter.app_icon(c, glyph, Some(path)),
        PopupGlyph::Tray(pixels) => painter.tray_icon(c, glyph, pixels),
    }
    let mut right = r.right() - 9.;
    if row.submenu {
        right -= 12.;
        painter.glyph(c, centered(r, right, 12.), CHEVRON_RIGHT, g::INK2);
        right -= 10.;
    }
    if let Some(checked) = row.check {
        right -= 7.;
        let toggle = centered(r, right, 7.);
        if checked {
            c.fill(toggle, g::ACCENT);
        } else {
            c.frame(toggle, 1., g::INK3);
        }
        right -= 10.;
    }
    let x = x + 24.;
    let w = (right - x).max(0.);
    if w > 0. {
        let label = painter.ellipsis(c, bounded_text(row.label, 512), w, 12., Weight::Regular, 0.);
        painter.label(
            c,
            segment(r, x, w),
            Align::Left,
            &label,
            12.,
            Weight::Regular,
            if row.enabled { g::INK } else { g::INK3 },
            0.,
        );
    }
}

/// Paint only visible rows. The provided canvas should contain the background the
/// caller wants the translucent sheet composited over (zero for a separate SHM popup).
pub(crate) fn paint_popup<'a, T>(
    canvas: &mut Canvas<'_>,
    painter: &mut Painter,
    bounds: Rect,
    menu: &PopupMenu<'a, T>,
    scroll: f32,
    hovered: Option<usize>,
) -> Vec<PopupHit<'a, T>> {
    let old = canvas.clip;
    let popup_clip = old.intersection(bounds);
    if popup_clip.w <= 0. || popup_clip.h <= 0. {
        return Vec::new();
    }
    canvas.clip = popup_clip;
    canvas.fill(bounds, SHEET);
    canvas.frame(bounds, 1., g::STRONG);
    paint_header(canvas, painter, bounds, menu);

    let list = viewport(bounds);
    canvas.clip = popup_clip.intersection(list);
    let mut y = bounds.y + HEADER_H + PAD - clamp_scroll(menu, bounds, scroll);
    let mut number = 0;
    let mut hits = Vec::new();
    for (i, entry) in menu.entries.iter().enumerate() {
        if y >= canvas.clip.bottom() {
            break;
        }
        let h = entry.height();
        let r = Rect::new(list.x, y, list.w, h);
        y += h;
        if matches!(entry, PopupEntry::Item(_)) {
            number += 1;
        }
        if !r.intersects(canvas.clip) {
            continue;
        }
        match entry {
            PopupEntry::Separator => canvas.fill(
                Rect::new(r.x + 8., r.mid_y() - 0.5, (r.w - 16.).max(0.), 1.),
                g::RULE,
            ),
            PopupEntry::Item(row) => {
                paint_item(
                    canvas,
                    painter,
                    r,
                    row,
                    number,
                    row.enabled && hovered == Some(i),
                );
                if row.enabled && (row.primary.is_some() || row.secondary.is_some()) {
                    hits.push(PopupHit {
                        index: i,
                        rect: r.intersection(canvas.clip),
                        full_rect: r,
                        primary: row.primary,
                        secondary: row.secondary,
                    });
                }
            }
        }
    }
    canvas.clip = old;
    hits
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row<'a>(label: &'a str, enabled: bool, action: &'a i32) -> PopupEntry<'a, i32> {
        PopupEntry::Item(PopupItem {
            label,
            enabled,
            check: None,
            glyph: PopupGlyph::None,
            submenu: false,
            primary: Some(action),
            secondary: None,
        })
    }

    #[test]
    fn stock_size_clamps_both_extremes() {
        let action = 1;
        let entries = [
            row("First", true, &action),
            PopupEntry::Separator,
            row("Second", false, &action),
        ];
        let menu = PopupMenu {
            title: "Window",
            tag: "KITTY",
            entries: &entries,
        };
        assert_eq!(preferred_size(&menu), (220, 103));
        let long = (0..100)
            .map(|_| {
                row(
                    "abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyz",
                    true,
                    &action,
                )
            })
            .collect::<Vec<_>>();
        let menu = PopupMenu {
            entries: &long,
            ..menu
        };
        assert_eq!(preferred_size(&menu), (460, 720));
    }

    #[test]
    fn keyboard_skips_disabled_and_separators_and_keeps_entry_identity() {
        let action = 1;
        let entries = [
            row("First", true, &action),
            PopupEntry::Separator,
            row("Disabled", false, &action),
            row("Last", true, &action),
        ];
        let menu = PopupMenu {
            title: "Tray",
            tag: "02",
            entries: &entries,
        };
        assert_eq!(step_enabled(&menu, None, 1), Some(0));
        assert_eq!(step_enabled(&menu, None, -1), Some(3));
        assert_eq!(step_enabled(&menu, Some(0), 1), Some(3));
        assert_eq!(step_enabled(&menu, Some(3), 1), Some(0));
    }

    #[test]
    fn reveal_preserves_header_and_cannot_overscroll_compact_window() {
        let action = 2;
        let entries = (0..20)
            .map(|_| row("Actual item", true, &action))
            .collect::<Vec<_>>();
        let menu = PopupMenu {
            title: "Windows",
            tag: "20",
            entries: &entries,
        };
        let r = Rect::new(40., 100., 220., 96.);
        assert_eq!(viewport(r), Rect::new(44., 127., 212., 68.));
        assert_eq!(clamp_scroll(&menu, r, f32::NAN), 0.);
        assert_eq!(clamp_scroll(&menu, r, 1e6), 538.);
        assert_eq!(reveal_index(&menu, r, 0., 0), 0.);
        assert_eq!(reveal_index(&menu, r, 0., 19), 535.);
        assert_eq!(reveal_index(&menu, r, 535., 0), 3.);
    }
}
