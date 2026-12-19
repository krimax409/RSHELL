//! Classic bar scene. Painting and hit-testing share the same logical rectangles.
use crate::classic_motion::{Visual, color_mix, faded, glow};
use crate::{
    apps::AppEntry,
    classic_bar_data::{BarSettings, BarSnapshot, Clock},
    classic_geometry::{self as g, BarPlacement, Canvas, Color, Rect},
    classic_painter::{Align, Painter},
    classic_text::Weight,
};
use rshell_tray_core::TrayPixels;
use std::{path::Path, sync::Arc};

const START_GLYPH: &str = "icons/bar-start.svg";
const BELL_GLYPH: &str = "icons/bar-bell.svg";
const BELL_OFF_GLYPH: &str = "icons/bar-bell-off.svg";
const PANEL_GLYPH: &str = "icons/bar-panel.svg";
const CHEVRON_GLYPH: &str = "icons/chevron-up.svg";
const PAPER_HOVER: Color = [255; 4];
const URGENT: Color = [0xff, 0x6b, 0x1a, 31];

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum BarHit {
    Start,
    Workspace(i64),
    Task(String),
    TasksDrawer(Vec<String>),
    Layouts,
    Tray(usize),
    TrayDrawer(Vec<usize>),
    Notifications,
    Clock,
    Panel,
}

pub(crate) struct TrayCell<'a> {
    /// Index in the caller's immutable SNI frame, not its visible order.
    pub index: usize,
    /// The stock persisted tray id (item id, or title when the id is empty).
    pub id: &'a str,
    pub label: &'a str,
    pub pixels: Option<&'a Arc<TrayPixels>>,
    pub path: Option<&'a Path>,
    pub passive: bool,
    pub attention: bool,
}

pub(crate) struct BarFrame<'a> {
    pub snapshot: &'a BarSnapshot,
    pub output: &'a str,
    pub clock: &'a Clock,
    pub settings: &'a BarSettings,
    pub apps: &'a [AppEntry],
    pub tray: &'a [TrayCell<'a>],
    pub menu_open: bool,
    pub visual: Visual,
    pub external_actions: bool,
}

type Hits = Vec<(Rect, BarHit)>;

fn target(hits: &mut Hits, bounds: Rect, clip: Rect, hit: BarHit) {
    let bounds = bounds.intersection(clip);
    if bounds.w > 0. && bounds.h > 0. {
        hits.push((bounds, hit));
    }
}

pub(crate) fn reveal_rule(width: f32) -> Rect {
    let w = width.min(216.);
    Rect::new((width - w) * 0.5, 0., w, 1.)
}

fn centered(cell: Rect, side: f32) -> Rect {
    Rect::new(
        cell.mid_x() - side / 2.,
        cell.mid_y() - side / 2.,
        side,
        side,
    )
}

fn marker(canvas: &mut Canvas<'_>, cell: Rect, side: f32) {
    canvas.fill(
        Rect::new(cell.right() - side / 2., cell.y - side / 2., side, side),
        g::ACCENT,
    );
}

fn monogram(label: &str) -> String {
    let short: String = label
        .chars()
        .filter(|c| c.is_alphanumeric())
        .take(2)
        .collect();
    if short.is_empty() {
        "··".into()
    } else {
        short.to_uppercase()
    }
}

fn tracked(text: &str) -> String {
    text.to_uppercase()
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.into();
    }
    let mut s: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    s.push('…');
    s
}

fn app_for_class<'a>(apps: &'a [AppEntry], class: &str) -> Option<&'a AppEntry> {
    if class.is_empty() {
        return None;
    }
    let lower = class.to_lowercase();
    apps.iter()
        .find(|app| app.id == class || app.id == lower)
        .or_else(|| {
            apps.iter().find(|app| {
                app.wm_class
                    .as_deref()
                    .is_some_and(|w| w.eq_ignore_ascii_case(class))
            })
        })
        .or_else(|| {
            apps.iter().find(|app| {
                let id = app.id.to_lowercase();
                id.strip_suffix(&lower)
                    .is_some_and(|prefix| prefix.ends_with('.'))
                    || lower
                        .strip_suffix(&id)
                        .is_some_and(|prefix| prefix.ends_with('.'))
            })
        })
        .or_else(|| {
            apps.iter().find(|app| {
                app.exec
                    .first()
                    .and_then(|e| Path::new(e).file_name())
                    .is_some_and(|f| f.to_string_lossy().eq_ignore_ascii_case(class))
            })
        })
        .or_else(|| apps.iter().find(|app| app.name.eq_ignore_ascii_case(class)))
}

fn class_name(class: &str) -> &str {
    class.rsplit('.').next().unwrap_or(class)
}

fn tray_parts<'a>(
    tray: &'a [TrayCell<'a>],
    settings: &BarSettings,
    slots: usize,
) -> (Vec<&'a TrayCell<'a>>, Vec<&'a TrayCell<'a>>) {
    let active = tray.iter().filter(|cell| !cell.passive);
    let hidden = |cell: &TrayCell<'_>| settings.tray_hidden.iter().any(|id| id == cell.id);
    let count = active.clone().count();
    let configured = active.clone().filter(|cell| hidden(cell)).count();
    let needs_drawer = configured > 0 || count > slots;
    let capacity = count
        .saturating_sub(configured)
        .min(slots.saturating_sub(usize::from(needs_drawer)));
    let mut inline = Vec::with_capacity(capacity);
    let mut drawer = Vec::with_capacity(count - capacity);
    for cell in active {
        if inline.len() < capacity && !hidden(cell) {
            inline.push(cell);
        } else {
            drawer.push(cell);
        }
    }
    (inline, drawer)
}

pub(crate) fn paint_bar(
    canvas: &mut Canvas<'_>,
    painter: &mut Painter,
    frame: BarFrame<'_>,
) -> Hits {
    let width = canvas.width as f32 / canvas.sx;
    let h = g::BAR_HEIGHT as f32;
    let whole = canvas.clip.intersection(Rect::new(0., 0., width, h));
    let old_clip = canvas.clip;
    canvas.clip = whole;
    let damage = canvas.pixels(whole);
    for y in damage.y..damage.y + damage.h {
        let start = y * canvas.stride + damage.x * 4;
        canvas.bytes[start..start + damage.w * 4].fill(0);
    }
    canvas.fill(whole, g::ground(frame.settings.opacity));
    canvas.fill(Rect::new(0., 0., width, 1.), g::RULE);
    glow(canvas, reveal_rule(width), frame.visual.pulse());
    let output = frame.snapshot.output_info(frame.output);
    let tasks: Vec<_> = output
        .as_ref()
        .map(|o| o.tasks(frame.snapshot).collect())
        .unwrap_or_default();
    let p = BarPlacement::fit(
        width.round() as u32,
        tasks.len(),
        frame.snapshot.hypr.layouts.len(),
    );
    let mut hits = Vec::new();

    let left_clip = whole.intersection(Rect::new(0., 0., p.start.x, h));
    canvas.clip = left_clip;
    if let Some(output) = output.as_ref() {
        let active = output.monitor.active_workspace.id;
        let ids = output.workspaces(frame.snapshot);
        let tabs = g::fit_tabs(&ids, active, p.workspace_room);
        let mut x = 28.;
        if tabs.overflow
            && let Some(previous) = tabs.visible.start.checked_sub(1)
        {
            let r = Rect::new(x, 9., 16., 22.);
            let hit = r.intersection(left_clip);
            let on = frame.visual.level(hit);
            canvas.fill(r, frame.visual.background(hit, false));
            painter.label(
                canvas,
                r,
                Align::Center,
                "…",
                11.,
                Weight::Regular,
                color_mix(g::INK2, g::INK, on),
                0.,
            );
            target(&mut hits, r, left_clip, BarHit::Workspace(ids[previous]));
            x += 18.;
        }
        for &id in &ids[tabs.visible.clone()] {
            let r = Rect::new(x, 9., g::workspace_width(id).min(p.workspace_room), 22.);
            if id == active {
                canvas.fill(r, g::INK);
            } else {
                canvas.fill(r, frame.visual.background(r.intersection(left_clip), false));
            }
            // The stock tracked digits use individual line cells. Keep the
            // ink offset separate from the active pill and its hit target.
            painter.label(
                canvas,
                Rect::new(r.x - 1., r.y + 1., r.w, r.h),
                Align::Center,
                &format!("{id:02}"),
                11.,
                Weight::Medium,
                if id == active { g::ON_PAPER } else { g::INK2 },
                1.,
            );
            if id == active {
                marker(canvas, r, 5.);
            }
            target(&mut hits, r, left_clip, BarHit::Workspace(id));
            x += r.w + 2.;
        }
        if tabs.overflow
            && let Some(&next) = ids.get(tabs.visible.end)
        {
            let r = Rect::new(x, 9., 16., 22.);
            let hit = r.intersection(left_clip);
            let on = frame.visual.level(hit);
            canvas.fill(r, frame.visual.background(hit, false));
            painter.label(
                canvas,
                r,
                Align::Center,
                "…",
                11.,
                Weight::Regular,
                color_mix(g::INK2, g::INK, on),
                0.,
            );
            target(&mut hits, r, left_clip, BarHit::Workspace(next));
        }
        if !p.minimal && p.workspace_room - tabs.width >= 130. {
            let line = 28. + tabs.width + 14.;
            canvas.fill(Rect::new(line, 12., 1., 16.), g::RULE);
            canvas.fill(Rect::new(line + 15., 19., 10., 2.), g::INK2);
            let focused = frame.snapshot.hypr.clients.iter().find(|c| {
                c.address == frame.snapshot.hypr.active_window && c.monitor == output.monitor.id
            });
            let (class, title) = if let Some(c) = focused {
                let class = if c.class.is_empty() {
                    &c.initial_class
                } else {
                    &c.class
                };
                let name = app_for_class(frame.apps, class)
                    .map_or_else(|| class_name(class), |app| app.name.as_str());
                (name, c.title.as_str())
            } else {
                ("DESKTOP", &output.monitor.name[..])
            };
            let name = tracked(&truncate(class, 18));
            let x = line + 33.;
            let w = painter.measure(canvas, &name, 10., Weight::Semibold, 1.4);
            painter.label(
                canvas,
                Rect::new(x, 0., w, h),
                Align::Left,
                &name,
                10.,
                Weight::Semibold,
                g::INK,
                1.4,
            );
            let dot = x + w + 8.;
            let dot_width = painter.measure(canvas, "·", 10., Weight::Regular, 0.);
            painter.label(
                canvas,
                Rect::new(dot, 0., dot_width, h),
                Align::Center,
                "·",
                10.,
                Weight::Regular,
                g::INK3,
                0.,
            );
            let x = dot + dot_width + 8.;
            let room = (left_clip.right() - x).clamp(0., 460.);
            if room > 0. {
                let bounded_title = truncate(title, 512);
                let text = painter.ellipsis(canvas, &bounded_title, room, 11., Weight::Regular, 0.);
                painter.label(
                    canvas,
                    Rect::new(x, 0., room, h),
                    Align::Left,
                    &text,
                    11.,
                    Weight::Regular,
                    g::INK2,
                    0.,
                );
            }
        }
    }

    canvas.clip = whole;
    canvas.fill(
        p.start,
        color_mix(g::INK, PAPER_HOVER, frame.visual.level(p.start)),
    );
    // Confirm a short click without flashing/dimming the actual START plate.
    canvas.brackets(
        p.start,
        4.,
        3.,
        faded(g::ON_PAPER, frame.visual.press(p.start) / 3),
    );
    painter.glyph(canvas, centered(p.start, 14.), START_GLYPH, g::ON_PAPER);
    if frame.menu_open {
        marker(canvas, p.start, 6.);
    }
    target(&mut hits, p.start, whole, BarHit::Start);
    let mut x = p.tasks_left;
    for client in tasks.iter().take(p.direct_tasks) {
        let cell = Rect::new(x, 0., g::TASK_CELL, h);
        let icon = centered(cell, 22.);
        let active = frame.snapshot.hypr.active_window == client.address;
        let urgent = frame.snapshot.urgent.contains(&client.address);
        let hover = frame.visual.level(cell);
        if urgent && !active {
            canvas.fill(cell, faded(URGENT, 255 - hover));
        }
        canvas.fill(cell, frame.visual.background(cell, active));
        if active {
            canvas.brackets(cell, 5., 4., g::INK);
        } else if hover != 0 {
            canvas.brackets(cell, 5., 4., faded(g::INK3, hover));
        }
        let class = if client.class.is_empty() {
            &client.initial_class
        } else {
            &client.class
        };
        let app = app_for_class(frame.apps, class);
        if let Some(path) = app.and_then(|a| a.icon_path.as_deref()) {
            painter.app_icon(canvas, icon, Some(path));
        } else {
            canvas.frame(icon, 1., g::STRONG);
            let name = app.map_or_else(|| class_name(class), |a| a.name.as_str());
            painter.label(
                canvas,
                Rect::new(icon.x, icon.y + 1., icon.w, icon.h),
                Align::Center,
                &monogram(name),
                9.,
                Weight::Semibold,
                g::INK2,
                0.5,
            );
        }
        let iw = if urgent || active { 14. } else { 4. };
        canvas.fill(
            Rect::new(cell.mid_x() - iw / 2., h - 5., iw, 2.),
            if urgent || active { g::ACCENT } else { g::INK3 },
        );
        target(&mut hits, cell, whole, BarHit::Task(client.address.clone()));
        x += g::TASK_CELL;
    }
    if p.overflow_tasks > 0 {
        let omitted = &tasks[p.direct_tasks..];
        let cell = Rect::new(x, 0., g::TASK_CELL, h);
        let active = omitted
            .iter()
            .any(|c| c.address == frame.snapshot.hypr.active_window);
        let urgent = omitted
            .iter()
            .any(|c| frame.snapshot.urgent.contains(&c.address));
        canvas.fill(cell, frame.visual.background(cell, active));
        if active {
            canvas.brackets(cell, 5., 4., g::INK);
        }
        painter.label(
            canvas,
            Rect::new(cell.x, cell.y + 1., cell.w, cell.h),
            Align::Center,
            &format!("+{}", omitted.len()),
            11.,
            Weight::Semibold,
            if urgent || active { g::ACCENT } else { g::INK2 },
            0.6,
        );
        target(
            &mut hits,
            cell,
            whole,
            BarHit::TasksDrawer(omitted.iter().map(|c| c.address.clone()).collect()),
        );
        x += g::TASK_CELL;
    }

    let right_clip = whole.intersection(Rect::new(x, 0., (width - x).max(0.), h));
    canvas.clip = right_clip;
    paint_right(canvas, painter, &frame, p, &mut hits);
    canvas.clip = whole;
    canvas.crosshair(10., h / 2., g::INK3);
    canvas.crosshair(width - 10., h / 2., g::INK3);
    canvas.clip = old_clip;
    hits
}

fn paint_right(
    canvas: &mut Canvas<'_>,
    painter: &mut Painter,
    f: &BarFrame<'_>,
    p: BarPlacement,
    hits: &mut Hits,
) {
    let h = g::BAR_HEIGHT as f32;
    let clip = canvas.clip;
    let (inline, drawer) = tray_parts(f.tray, f.settings, p.tray_slots);
    let cells = inline.len() + usize::from(!drawer.is_empty());
    let tw = painter.measure(canvas, &f.clock.time, 13., Weight::Medium, 0.);
    let date_letters = f.clock.date.chars().count();
    let date_untracked = painter.measure(canvas, &f.clock.date, 8.5, Weight::Medium, 0.);
    let nominal_cell = painter.measure(canvas, "0", 8.5, Weight::Medium, 0.).ceil();
    let date_gaps = date_letters.saturating_sub(1) as f32;
    // In the stock clock each tracked glyph is its own layout cell. Retain
    // shaped kerning elsewhere; distribute those rounded mono cells here.
    let dw = (nominal_cell * date_letters as f32 + 1.2 * date_gaps).max(date_untracked);
    let date_tracking = if date_gaps > 0. {
        (dw - date_untracked) / date_gaps
    } else {
        0.
    };
    let inner = tw.max(dw);
    // The shaped tracked run is slightly wider than the stock flex cells.
    // Keep the 10 px right inset and adjust only the leading allocation.
    const CLOCK_LEADING: f32 = 8.5;
    const CLOCK_TRAILING: f32 = 10.;
    let clock_w = inner + CLOCK_LEADING + CLOCK_TRAILING;
    let current = f.snapshot.current_layout();
    let mut codes: Vec<_> = if p.minimal {
        Vec::new()
    } else {
        f.snapshot.layout_codes().collect()
    };
    if p.compact && !current.is_empty() {
        codes = vec![current.clone()];
    } else if p.compact {
        codes.truncate(1);
    } else if codes.is_empty() && !current.is_empty() && !p.minimal {
        codes.push(current.clone());
    }
    let widths: Vec<_> = codes
        .iter()
        .map(|code| 22. + painter.measure(canvas, code, 10., Weight::Semibold, 1.))
        .collect();
    let layout_w = 2. + widths.iter().sum::<f32>();
    let mut right = canvas.width as f32 / canvas.sx - 18.;
    let center_end =
        p.tasks_left + (p.direct_tasks + usize::from(p.overflow_tasks > 0)) as f32 * g::TASK_CELL;
    let room = (right - center_end).max(0.);
    let natural = cells as f32 * g::TRAY_CELL + layout_w + clock_w + 104.;
    // Only the two six-pixel flank spacers shrink in the stock flex row.
    let spacer = (6. - 0.5 * (natural - room).max(0.)).max(0.);
    let reserve = |r: &mut f32, w: f32| {
        let here = Rect::new(*r - w, 0., w, h);
        *r -= w + 4.;
        here
    };
    if !p.minimal {
        let cell = reserve(&mut right, 34.);
        if f.external_actions {
            canvas.fill(cell, f.visual.background(cell.intersection(clip), false));
            painter.glyph(canvas, centered(cell, 16.), PANEL_GLYPH, g::INK2);
            target(hits, cell, clip, BarHit::Panel);
        }
    }
    let cell = reserve(&mut right, clock_w);
    if f.external_actions {
        canvas.fill(cell, f.visual.background(cell.intersection(clip), false));
        target(hits, cell, clip, BarHit::Clock);
    }
    let top = (h - 14. - 2. - 10.5) / 2.;
    painter.label(
        canvas,
        Rect::new(cell.x + CLOCK_LEADING, top, inner, 14.),
        Align::Right,
        &f.clock.time,
        13.,
        Weight::Medium,
        g::INK,
        0.,
    );
    painter.label(
        canvas,
        Rect::new(cell.x + CLOCK_LEADING, top + 16., inner, 10.5),
        Align::Right,
        &f.clock.date,
        8.5,
        Weight::Medium,
        g::INK2,
        date_tracking,
    );
    if !p.minimal {
        let cell = reserve(&mut right, 34.);
        {
            let n = f.snapshot.notifications;
            if f.external_actions {
                canvas.fill(cell, f.visual.background(cell.intersection(clip), false));
            }
            let (icon, color) = if n.dnd == Some(true) {
                (BELL_OFF_GLYPH, g::INK3)
            } else {
                (BELL_GLYPH, g::INK2)
            };
            painter.glyph(canvas, centered(cell, 16.), icon, color);
            if n.unread > 0 && n.dnd != Some(true) {
                let badge = Rect::new(cell.right() - 19., 4., 17., 11.);
                let score = if n.unread == 100 {
                    "99+".into()
                } else {
                    n.unread.to_string()
                };
                canvas.fill(badge, g::ACCENT);
                painter.label(
                    canvas,
                    badge,
                    Align::Center,
                    &score,
                    8.,
                    Weight::Medium,
                    [20, 20, 20, 255],
                    0.,
                );
            }
            if f.external_actions {
                target(hits, cell, clip, BarHit::Notifications);
            }
        }
        reserve(&mut right, spacer);
        if !codes.is_empty() {
            let outer = reserve(&mut right, layout_w);
            let row = Rect::new(outer.x, 9., outer.w, 22.);
            canvas.frame(
                row,
                1.,
                color_mix(g::RULE, g::STRONG, f.visual.level(row.intersection(clip))),
            );
            target(hits, row, clip, BarHit::Layouts);
            let mut x = row.x + 1.;
            for (code, w) in codes.iter().zip(widths) {
                let on = *code == current;
                let cell = Rect::new(x, 10., w, 20.);
                if on {
                    canvas.fill(cell, g::INK);
                }
                let square = Rect::new(x + 6., 17.5, 5., 5.);
                if on {
                    canvas.fill(square, g::ACCENT);
                } else {
                    canvas.frame(square, 1., g::INK3);
                }
                painter.label(
                    canvas,
                    Rect::new(x + 16., cell.y, w - 22., cell.h),
                    Align::Left,
                    code,
                    10.,
                    Weight::Semibold,
                    if on { g::ON_PAPER } else { g::INK3 },
                    1.,
                );
                x += w;
            }
        } else {
            reserve(&mut right, 2.);
        }
        reserve(&mut right, spacer);
    }
    let mut x = right - cells as f32 * g::TRAY_CELL;
    for entry in inline {
        let cell = Rect::new(x, 0., g::TRAY_CELL, h);
        canvas.fill(cell, f.visual.background(cell.intersection(clip), false));
        let icon = centered(cell, 16.);
        if let Some(pixels) = entry.pixels {
            painter.tray_icon(canvas, icon, pixels);
        } else if let Some(path) = entry.path {
            painter.app_icon(canvas, icon, Some(path));
        } else if !entry.label.is_empty() {
            painter.label(
                canvas,
                cell,
                Align::Center,
                &monogram(entry.label),
                8.,
                Weight::Semibold,
                g::INK2,
                0.4,
            );
        }
        if entry.attention {
            canvas.fill(Rect::new(x + 12., h - 10., 4., 4.), g::ACCENT);
        }
        target(hits, cell, clip, BarHit::Tray(entry.index));
        x += g::TRAY_CELL;
    }
    if !drawer.is_empty() {
        let cell = Rect::new(x, 0., g::TRAY_CELL, h);
        canvas.fill(cell, f.visual.background(cell.intersection(clip), false));
        painter.glyph(canvas, centered(cell, 12.), CHEVRON_GLYPH, g::INK2);
        if drawer.iter().any(|entry| entry.attention) {
            canvas.fill(Rect::new(cell.mid_x() - 2., h - 10., 4., 4.), g::ACCENT);
        }
        target(
            hits,
            cell,
            clip,
            BarHit::TrayDrawer(drawer.iter().map(|entry| entry.index).collect()),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn honors_tray_order_passive_and_configured_drawer_with_same_indices() {
        let settings = BarSettings {
            tray_hidden: vec!["hidden".into()],
            ..Default::default()
        };
        let tray = ["one", "hidden", "inactive", "four"]
            .into_iter()
            .enumerate()
            .map(|(index, id)| TrayCell {
                index,
                id,
                label: id,
                pixels: None,
                path: None,
                passive: id == "inactive",
                attention: false,
            })
            .collect::<Vec<_>>();
        let (inline, drawer) = tray_parts(&tray, &settings, 2);
        assert_eq!(inline.iter().map(|x| x.index).collect::<Vec<_>>(), [0]);
        assert_eq!(drawer.iter().map(|x| x.index).collect::<Vec<_>>(), [1, 3]);
        let (inline, drawer) = tray_parts(&tray, &settings, 4);
        assert_eq!(inline.iter().map(|x| x.index).collect::<Vec<_>>(), [0, 3]);
        assert_eq!(drawer.iter().map(|x| x.index).collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn clipped_controls_never_receive_an_outside_hit() {
        let mut hits = Vec::new();
        target(
            &mut hits,
            Rect::new(0., 0., 40., 40.),
            Rect::new(25., 0., 100., 40.),
            BarHit::Tray(9),
        );
        target(
            &mut hits,
            Rect::new(0., 0., 20., 40.),
            Rect::new(25., 0., 100., 40.),
            BarHit::Tray(3),
        );
        assert_eq!(hits, [(Rect::new(25., 0., 15., 40.), BarHit::Tray(9))]);
    }

    #[test]
    fn task_app_matching_uses_real_app_metadata_not_title_placeholders() {
        let apps = [
            AppEntry {
                id: "org.example.notes".into(),
                name: "Notes".into(),
                ..Default::default()
            },
            AppEntry {
                id: "term".into(),
                wm_class: Some("XTerm".into()),
                ..Default::default()
            },
        ];
        assert_eq!(
            app_for_class(&apps, "Notes").unwrap().id,
            "org.example.notes"
        );
        assert_eq!(app_for_class(&apps, "xterm").unwrap().id, "term");
        assert!(app_for_class(&apps, "").is_none());
    }
}
