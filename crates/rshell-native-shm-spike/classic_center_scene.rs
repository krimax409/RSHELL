//! Classic control-center painting and logical input geometry; no I/O or timers.
use crate::{
    classic_audio as audio,
    classic_geometry::{self as g, Canvas, Color, Rect},
    classic_painter::{Align, Painter},
    classic_system::{self as sys, Model, TaskId, TaskRow},
    classic_text::Weight,
};

use rshell_tray_core::{media, media_state::Command};

const PAD: f32 = 18.;
const ROW: f32 = 28.;
const BODY: f32 = 97.;
const CARD: Color = [0x19, 0x19, 0x18, 255];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Tab {
    #[default]
    System,
    Tasks,
    Media,
    Audio,
    Power,
}

impl Tab {
    pub const ALL: [Self; 5] = [
        Self::System,
        Self::Tasks,
        Self::Media,
        Self::Audio,
        Self::Power,
    ];

    pub fn sampler(self) -> Option<sys::Tab> {
        match self {
            Self::System => Some(sys::Tab::System),
            Self::Tasks => Some(sys::Tab::Tasks),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Tasks => "Tasks",
            Self::Media => "Media",
            Self::Audio => "Audio",
            Self::Power => "Power",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Sort {
    Name,
    Pid,
    #[default]
    Cpu,
    Memory,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    AudioRefresh,
    Audio {
        kind: audio::Kind,
        index: usize,
        action: audio::Action,
    },
    MediaSelect(usize),
    MediaControl {
        index: usize,
        command: Command,
    },
    PowerChoose(PowerIntent),
    PowerConfirm(PowerIntent),
    PowerCancel,

    Tab(Tab),
    Sort(Sort),
    Task(TaskId),
}

impl Target {
    pub fn lab_action(self) -> Option<String> {
        let power = |intent| match intent {
            PowerIntent::Sleep => "sleep",
            PowerIntent::Restart => "restart",
            PowerIntent::Shutdown => "shutdown",
        };
        let command = |command| match command {
            Command::PlayPause => "play-pause",
            Command::Next => "next",
            Command::Previous => "previous",
        };
        Some(match self {
            Self::Tab(tab) => format!("tab-{}", tab.label().to_ascii_lowercase()),
            Self::Task(_) | Self::Sort(_) => return None,
            Self::AudioRefresh => "audio-refresh".into(),
            Self::Audio {
                kind,
                index,
                action,
            } => {
                let kind = match kind {
                    audio::Kind::Output => "output",
                    audio::Kind::Input => "input",
                    audio::Kind::Playback => "playback",
                };
                let verb = match action {
                    audio::Action::Default => "default".into(),
                    audio::Action::SetMute(true) => "mute".into(),
                    audio::Action::SetMute(false) => "unmute".into(),
                    audio::Action::SetVolume(n) => format!("volume-{n}"),
                };
                format!("audio-{kind}-{index}-{verb}")
            }
            Self::MediaSelect(i) => format!("media-select-{i}"),
            Self::MediaControl {
                index,
                command: request,
            } => format!("media-{index}-{}", command(request)),
            Self::PowerChoose(intent) => format!("power-choose-{}", power(intent)),
            Self::PowerConfirm(intent) => format!("power-confirm-{}", power(intent)),
            Self::PowerCancel => "power-cancel".into(),
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PowerIntent {
    Sleep,
    Restart,
    Shutdown,
}

impl PowerIntent {
    const ALL: [Self; 3] = [Self::Sleep, Self::Restart, Self::Shutdown];

    fn label(self) -> &'static str {
        match self {
            Self::Sleep => "Sleep",
            Self::Restart => "Restart",
            Self::Shutdown => "Shut down",
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Extras<'a> {
    pub audio: Option<&'a audio::Snapshot>,
    pub audio_loading: bool,
    pub audio_refresh: bool,
    pub audio_error: Option<audio::Error>,
    pub media: Option<&'a media::Snapshot>,
    pub media_loading: bool,
    /// Only advertise actions the integration can currently request.
    pub power_available: &'a [PowerIntent],
    pub power_confirm: Option<PowerIntent>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct View {
    pub tab: Tab,
    pub loading: bool,
    pub sort: Sort,
    pub descending: bool,
    pub scroll: f32,
    pub selected: Option<TaskId>,
    pub focus: Option<Target>,
    pub hover: Option<Target>,
}

#[derive(Clone, Debug)]
pub(crate) struct Layout {
    pub viewport: Rect,
    /// Clipped in logical (not physical) px and independent of the damage region.
    pub hits: Vec<(Rect, Target)>,
    pub max_scroll: f32,
}

impl Layout {
    pub fn hit(&self, x: f64, y: f64) -> Option<Target> {
        self.hits
            .iter()
            .find(|(r, _)| r.contains(x, y))
            .map(|(_, t)| *t)
    }

    fn push(&mut self, r: Rect, bounds: Rect, target: Target) {
        let r = r.intersection(bounds);
        if r.w > 0. && r.h > 0. {
            self.hits.push((r, target));
        }
    }
}

pub(crate) fn preferred_size() -> (u32, u32) {
    (560, 470)
}

fn label(
    p: &mut Painter,
    c: &mut Canvas<'_>,
    r: Rect,
    text: &str,
    size: f32,
    bold: bool,
    ink: Color,
) {
    if !c.painting(r) {
        return;
    }
    let weight = if bold {
        Weight::Semibold
    } else {
        Weight::Regular
    };
    let text = p.ellipsis(c, text, r.w, size, weight, 0.);
    p.label(c, r, Align::Left, &text, size, weight, ink, 0.);
}

fn field(
    p: &mut Painter,
    c: &mut Canvas<'_>,
    layout: &mut Layout,
    v: View,
    bounds: Rect,
    r: Rect,
    t: Target,
    name: &str,
    active: bool,
) {
    let r = r.intersection(bounds);
    layout.push(r, bounds, t);
    if active || v.hover == Some(t) {
        c.fill(r, g::HOVER);
    }
    if v.focus == Some(t) {
        c.frame(r, 1., g::ACCENT);
    } else if active {
        c.fill(Rect::new(r.x, r.bottom() - 2., r.w, 2.), g::ACCENT);
    }
    label(
        p,
        c,
        Rect::new(r.x + 7., r.y, (r.w - 14.).max(0.), r.h),
        name,
        12.,
        active,
        g::INK,
    );
}

fn status(loading: bool) -> &'static str {
    if loading {
        "Sampling…"
    } else {
        "Unavailable"
    }
}

fn percent(x: Option<f32>, loading: bool) -> String {
    x.filter(|x| x.is_finite())
        .map_or_else(|| status(loading).into(), |x| format!("{x:.1}%"))
}

fn bytes(n: u64) -> String {
    if n >= 1 << 30 {
        format!("{:.2} GiB", n as f64 / (1u64 << 30) as f64)
    } else {
        format!("{:.1} MiB", n as f64 / (1u64 << 20) as f64)
    }
}

fn card(p: &mut Painter, c: &mut Canvas<'_>, r: Rect, title: &str, value: &str, detail: &str) {
    c.fill(r, CARD);
    c.frame(r, 1., g::RULE);
    let at = |dy, h| Rect::new(r.x + 10., r.y + dy, (r.w - 20.).max(0.), h).intersection(r);
    label(p, c, at(7., 17.), title, 11., true, g::INK2);
    label(p, c, at(25., 27.), value, 18., true, g::INK);
    label(p, c, at(53., 17.), detail, 11., false, g::INK2);
}

fn system(p: &mut Painter, c: &mut Canvas<'_>, body: Rect, m: &Model, v: View) {
    let gap = 8.;
    let w = ((body.w - gap) / 2.).max(0.);
    let at = |col: u8, row: u8| {
        Rect::new(
            body.x + f32::from(col) * (w + gap),
            body.y + f32::from(row) * (78. + gap),
            w,
            78.,
        )
        .intersection(body)
    };
    let cpu_detail = if m.per_core.is_empty() {
        "Per-core data unavailable".into()
    } else {
        format!("{} logical CPUs sampled", m.per_core.len())
    };
    let mem_detail = m.memory.map_or_else(
        || "No memory sample".into(),
        |mem| format!("{} / {}", bytes(mem.used_bytes), bytes(mem.total_bytes)),
    );
    let hottest = m.temperatures.iter().max_by_key(|s| s.milli_c);
    let temp_value = hottest.map_or_else(
        || status(v.loading).into(),
        |s| format!("{:.1} °C", s.milli_c as f64 / 1000.),
    );
    let temp_detail = hottest.map_or_else(
        || "No readable hwmon sensor".into(),
        |s| format!("{} · {}", s.chip, s.label),
    );
    let hw_value = if m.per_core.is_empty() {
        status(v.loading).into()
    } else {
        format!("{} logical CPUs", m.per_core.len())
    };
    let hw_detail = m.cpu_model.as_deref().map_or_else(
        || format!("{} readable temperature sensors", m.temperatures.len()),
        str::to_owned,
    );
    card(
        p,
        c,
        at(0, 0),
        "CPU load",
        &percent(m.cpu_percent, v.loading),
        &cpu_detail,
    );
    card(
        p,
        c,
        at(1, 0),
        "Memory used",
        &percent(m.memory.map(|x| x.percent()), v.loading),
        &mem_detail,
    );
    card(
        p,
        c,
        at(0, 1),
        "Highest temperature",
        &temp_value,
        &temp_detail,
    );
    card(p, c, at(1, 1), "Hardware observed", &hw_value, &hw_detail);
    let title = Rect::new(body.x, body.y + 174., body.w, 22.).intersection(body);
    label(
        p,
        c,
        title,
        "History · CPU / Memory · last 60 samples",
        12.,
        true,
        g::INK,
    );
    let chart =
        Rect::new(body.x, body.y + 201., body.w, (body.h - 201.).max(0.)).intersection(body);
    c.fill(chart, CARD);
    c.frame(chart, 1., g::RULE);
    if chart.h < 10. {
        return;
    }
    let plot = Rect::new(
        chart.x + 5.,
        chart.y + 5.,
        (chart.w - 10.).max(0.),
        chart.h - 10.,
    );
    let dx = plot.w / 60.;
    // Oldest slot on the left; missing samples are gaps, not zeros. The model
    // owns the bounded ring, and painting visits at most 60 elements.
    for (i, point) in m.graph.iter().rev().take(60).enumerate() {
        let x = plot.right() - (1 + i) as f32 * dx;
        for (j, value, ink) in [
            (0., point.cpu_percent, g::ACCENT),
            (0.5, point.memory_percent, g::INK2),
        ] {
            if let Some(value) = value.filter(|x| x.is_finite()) {
                let h = value.clamp(0., 100.) * plot.h / 100.;
                c.fill(
                    Rect::new(x + j * dx, plot.bottom() - h, dx * 0.44, h).intersection(plot),
                    ink,
                );
            }
        }
    }
    if m.graph.is_empty() {
        label(p, c, plot, "No history yet", 11., false, g::INK2);
    }
}

/// Sort the model's bounded sample, with unavailable measurements always last
/// and stable PID+start-time tie-breaking across polling updates.
pub(crate) fn ordered(m: &Model, sort: Sort, descending: bool) -> Vec<&TaskRow> {
    use std::cmp::Ordering::*;
    fn metric<T>(
        a: Option<T>,
        b: Option<T>,
        reverse: bool,
        cmp: impl FnOnce(T, T) -> std::cmp::Ordering,
    ) -> std::cmp::Ordering {
        match (a, b) {
            (Some(a), Some(b)) if reverse => cmp(b, a),
            (Some(a), Some(b)) => cmp(a, b),
            (None, Some(_)) => Greater,
            (Some(_), None) => Less,
            _ => Equal,
        }
    }
    let mut rows: Vec<_> = m.tasks.iter().collect();
    rows.sort_unstable_by(|a, b| {
        let str_cmp = |a: &TaskRow, b: &TaskRow| {
            a.name
                .bytes()
                .map(|x| x.to_ascii_lowercase())
                .cmp(b.name.bytes().map(|x| x.to_ascii_lowercase()))
        };
        let order = match sort {
            Sort::Name => metric(Some(*a), Some(*b), descending, str_cmp),
            Sort::Pid => metric(Some(a.id.pid), Some(b.id.pid), descending, |a, b| a.cmp(&b)),
            Sort::Cpu => metric(
                a.cpu_percent.filter(|x| x.is_finite()),
                b.cpu_percent.filter(|x| x.is_finite()),
                descending,
                |a, b| a.total_cmp(&b),
            ),
            Sort::Memory => metric(a.rss_bytes, b.rss_bytes, descending, |a, b| a.cmp(&b)),
        };
        order.then_with(|| (a.id.pid, a.id.start_time).cmp(&(b.id.pid, b.id.start_time)))
    });
    rows
}

fn table(p: &mut Painter, c: &mut Canvas<'_>, layout: &mut Layout, body: Rect, m: &Model, v: View) {
    let hdr = Rect::new(body.x, body.y, body.w, ROW).intersection(body);
    let view =
        Rect::new(body.x, body.y + ROW, body.w, (body.h - 2. * ROW).max(0.)).intersection(body);
    layout.viewport = view;
    c.fill(view, CARD);
    let columns = [
        (0., 0.46, "Process", Sort::Name),
        (0.46, 0.16, "PID", Sort::Pid),
        (0.62, 0.18, "CPU", Sort::Cpu),
        (0.80, 0.20, "RSS", Sort::Memory),
    ];
    for (left, width, name, sort) in columns {
        let r = Rect::new(hdr.x + hdr.w * left, hdr.y, hdr.w * width, hdr.h);
        let tag = if v.sort == sort {
            format!("{name} {}", if v.descending { "↓" } else { "↑" })
        } else {
            name.into()
        };
        field(
            p,
            c,
            layout,
            v,
            hdr,
            r,
            Target::Sort(sort),
            &tag,
            v.sort == sort,
        );
    }
    let rows = ordered(m, v.sort, v.descending);
    layout.max_scroll = (rows.len() as f32 * ROW - view.h).max(0.);
    let scroll = if v.scroll.is_finite() {
        v.scroll.clamp(0., layout.max_scroll)
    } else {
        0.
    };
    let start = (scroll / ROW).floor() as usize;
    let end = if view.h > 0. {
        ((scroll + view.h) / ROW).ceil() as usize
    } else {
        start
    };
    for (i, row) in rows.iter().enumerate().take(end).skip(start) {
        let r = Rect::new(body.x, view.y + i as f32 * ROW - scroll, view.w, ROW);
        let hit = r.intersection(view);
        let t = Target::Task(row.id);
        layout.push(hit, view, t);
        if !c.painting(hit) {
            continue;
        }
        if v.selected == Some(row.id) || v.hover == Some(t) {
            c.fill(hit, g::HOVER);
        }
        if v.focus == Some(t) {
            c.frame(hit, 1., g::ACCENT);
        }
        let edge = Rect::new(r.x, r.bottom() - 1., r.w, 1.).intersection(view);
        c.fill(edge, g::RULE);
        let texts = [
            row.name.clone(),
            row.id.pid.to_string(),
            row.cpu_percent
                .filter(|x| x.is_finite())
                .map_or_else(|| "—".into(), |x| format!("{x:.1}%")),
            row.rss_bytes.map_or_else(|| "—".into(), bytes),
        ];
        let old_clip = c.clip;
        c.clip = c.clip.intersection(view);
        for ((left, width, _, _), text) in columns.into_iter().zip(texts) {
            let cell = Rect::new(r.x + r.w * left + 7., r.y, (r.w * width - 14.).max(0.), r.h);
            label(p, c, cell, &text, 12., false, g::INK);
        }
        c.clip = old_clip;
    }
    let note = if !m.tasks_available {
        status(v.loading).into()
    } else {
        format!(
            "{} sampled process rows{}",
            rows.len(),
            if m.tasks_truncated {
                " · limited sample"
            } else {
                ""
            }
        )
    };
    let foot = Rect::new(body.x, view.bottom(), body.w, ROW).intersection(body);
    label(p, c, foot, &note, 11., false, g::INK2);
}

// Paint and hit-test through the same clip. Disabled controls are deliberately
// absent from Layout.hits; a controller can tab over the targets it receives.
fn control(
    p: &mut Painter,
    c: &mut Canvas<'_>,
    l: &mut Layout,
    v: View,
    clip: Rect,
    r: Rect,
    target: Option<Target>,
    name: &str,
) {
    let hit = r.intersection(clip);
    if hit.w <= 0. || hit.h <= 0. {
        return;
    }
    if let Some(t) = target {
        l.push(hit, clip, t);
    }
    let old = c.clip;
    c.clip = c.clip.intersection(clip);
    c.fill(
        r,
        if target.is_some() && (target == v.hover || target == v.focus) {
            g::PRESS
        } else {
            CARD
        },
    );
    c.frame(
        r,
        1.,
        if target.is_some() && target == v.focus {
            g::ACCENT
        } else {
            g::RULE
        },
    );
    label(
        p,
        c,
        Rect::new(r.x + 7., r.y, (r.w - 14.).max(0.), r.h),
        name,
        12.,
        false,
        if target.is_some() { g::INK } else { g::INK3 },
    );
    c.clip = old;
}

fn absence(
    p: &mut Painter,
    c: &mut Canvas<'_>,
    body: Rect,
    title: &str,
    value: &str,
    detail: &str,
) {
    card(
        p,
        c,
        Rect::new(body.x, body.y, body.w, 78.).intersection(body),
        title,
        value,
        detail,
    );
}

fn scroll(l: &mut Layout, v: View, bounds: Rect, extent: f32) -> f32 {
    l.viewport = bounds;
    l.max_scroll = (extent - bounds.h).max(0.);
    if v.scroll.is_finite() {
        v.scroll.clamp(0., l.max_scroll)
    } else {
        0.
    }
}

fn audio_page(
    p: &mut Painter,
    c: &mut Canvas<'_>,
    l: &mut Layout,
    body: Rect,
    v: View,
    e: Extras<'_>,
) {
    let refresh = Rect::new(body.right() - 112., body.y, 112., 25.);
    control(
        p,
        c,
        l,
        v,
        body,
        refresh,
        (e.audio_refresh && !e.audio_loading).then_some(Target::AudioRefresh),
        "Refresh",
    );
    let body = Rect::new(body.x, body.y + 32., body.w, (body.h - 32.).max(0.));
    let Some(s) = e.audio else {
        let value = if e.audio_loading {
            "Loading…"
        } else {
            "Unavailable"
        };
        let detail = match e.audio_error {
            Some(audio::Error::Timeout) => "The audio server did not respond.",
            Some(audio::Error::Stale) => "The audio devices changed. Refreshing…",
            Some(_) => "Could not read the audio server.",
            None if e.audio_loading => "Reading devices and playback applications.",
            None => "No audio backend is connected.",
        };
        absence(p, c, body, "Audio", value, detail);
        return;
    };
    let groups = [
        (audio::Kind::Output, "Outputs", &s.outputs),
        (audio::Kind::Input, "Inputs", &s.inputs),
        (audio::Kind::Playback, "Playback applications", &s.playback),
    ];
    const HEADER: f32 = 22.;
    const AUDIO_ROW: f32 = 48.;
    let view = body;
    let extent = groups
        .iter()
        .map(|(_, _, rows)| HEADER + AUDIO_ROW * rows.len().max(1) as f32 + 5.)
        .sum();
    let mut y = view.y - scroll(l, v, view, extent);
    let writes = !e.audio_loading && e.audio_error.is_none();
    for (kind, title, rows) in groups {
        let head = Rect::new(view.x, y, view.w, HEADER).intersection(view);
        label(p, c, head, title, 12., true, g::INK2);
        y += HEADER;
        if rows.is_empty() {
            label(
                p,
                c,
                Rect::new(view.x, y, view.w, AUDIO_ROW).intersection(view),
                "None detected",
                12.,
                false,
                g::INK2,
            );
            y += AUDIO_ROW;
        }
        let start = ((view.y - y) / AUDIO_ROW).floor().max(0.) as usize;
        let end = ((view.bottom() - y) / AUDIO_ROW).ceil().max(0.) as usize;
        for (index, row) in rows.iter().enumerate().take(end).skip(start) {
            let r = Rect::new(view.x, y + index as f32 * AUDIO_ROW, view.w, AUDIO_ROW);
            let clipped = r.intersection(view);
            c.fill(clipped, CARD);
            let target = |action| {
                (writes && row.allows(action)).then_some(Target::Audio {
                    kind,
                    index,
                    action,
                })
            };
            label(
                p,
                c,
                Rect::new(r.x + 7., r.y, (r.w - 14.).max(0.), 20.).intersection(view),
                &row.label,
                12.,
                true,
                g::INK,
            );
            let step = r.w / 5.;
            let cell = |i: u8| {
                Rect::new(
                    r.x + f32::from(i) * step,
                    r.y + 20.,
                    (step - 2.).max(0.),
                    25.,
                )
            };
            let volume = row
                .volume_percent
                .map_or_else(|| "No volume".into(), |n| format!("{n}%"));
            label(
                p,
                c,
                cell(0).intersection(view),
                &volume,
                12.,
                false,
                g::INK2,
            );
            let lower = row
                .volume_percent
                .filter(|n| *n > 0)
                .and_then(|n| target(audio::Action::SetVolume(n.saturating_sub(5).min(100) as u8)));
            let raise = row
                .volume_percent
                .filter(|n| *n < 100)
                .and_then(|n| target(audio::Action::SetVolume(n.saturating_add(5).min(100) as u8)));
            let mute = row.muted.and_then(|m| target(audio::Action::SetMute(!m)));
            let def = (!row.is_default)
                .then(|| target(audio::Action::Default))
                .flatten();
            control(
                p,
                c,
                l,
                v,
                view,
                cell(1),
                lower,
                if row.volume_percent.is_some_and(|n| n > 105) {
                    "Set to 100%"
                } else {
                    "− 5%"
                },
            );
            control(p, c, l, v, view, cell(2), raise, "+ 5%");
            control(
                p,
                c,
                l,
                v,
                view,
                cell(3),
                mute,
                match row.muted {
                    Some(true) => "Unmute",
                    Some(false) => "Mute",
                    None => "Mute unknown",
                },
            );
            if kind != audio::Kind::Playback {
                control(
                    p,
                    c,
                    l,
                    v,
                    view,
                    cell(4),
                    def,
                    if row.is_default {
                        "Default"
                    } else {
                        "Set default"
                    },
                );
            }
        }
        y += AUDIO_ROW * rows.len() as f32 + 5.;
    }
}

fn media_page(
    p: &mut Painter,
    c: &mut Canvas<'_>,
    l: &mut Layout,
    body: Rect,
    v: View,
    e: Extras<'_>,
) {
    let Some(s) = e.media.filter(|s| s.status == media::Status::Ready) else {
        let loading =
            e.media_loading || e.media.is_some_and(|s| s.status == media::Status::Loading);
        absence(
            p,
            c,
            body,
            "Media",
            if loading { "Loading…" } else { "Unavailable" },
            if loading {
                "Discovering MPRIS players."
            } else {
                "MPRIS data is not available."
            },
        );
        return;
    };
    let Some((index, player)) = s
        .players
        .iter()
        .enumerate()
        .find(|(_, player)| Some(&player.key) == s.selected.as_ref())
    else {
        absence(
            p,
            c,
            body,
            "Media",
            if s.players.is_empty() {
                "No players"
            } else {
                "No player selected"
            },
            "MPRIS",
        );
        // Even when no player is selected, keep the list usable.
        player_list(p, c, l, body, v, s, e.media_loading);
        return;
    };
    let name = if player.state.title.is_empty() {
        "Track title unavailable"
    } else {
        &player.state.title
    };
    let artist = if player.state.artist.is_empty() {
        "Artist unavailable"
    } else {
        &player.state.artist
    };
    absence(
        p,
        c,
        body,
        if player.state.playing {
            "Playing"
        } else {
            "Not playing"
        },
        name,
        artist,
    );
    for (slot, (command, text)) in [
        (Command::Previous, "Previous"),
        (
            Command::PlayPause,
            if player.state.playing {
                "Pause"
            } else {
                "Play"
            },
        ),
        (Command::Next, "Next"),
    ]
    .into_iter()
    .enumerate()
    {
        let w = body.w / 3.;
        let target = (!e.media_loading && player.available(command))
            .then_some(Target::MediaControl { index, command });
        control(
            p,
            c,
            l,
            v,
            body,
            Rect::new(
                body.x + slot as f32 * w,
                body.y + 86.,
                (w - 4.).max(0.),
                29.,
            ),
            target,
            text,
        );
    }
    player_list(p, c, l, body, v, s, e.media_loading);
}

fn player_list(
    p: &mut Painter,
    c: &mut Canvas<'_>,
    l: &mut Layout,
    body: Rect,
    v: View,
    s: &media::Snapshot,
    busy: bool,
) {
    if s.players.is_empty() {
        return;
    }
    label(
        p,
        c,
        Rect::new(body.x, body.y + 122., body.w, 22.).intersection(body),
        "Players",
        12.,
        true,
        g::INK2,
    );
    let view = Rect::new(body.x, body.y + 148., body.w, (body.h - 148.).max(0.)).intersection(body);
    let off = scroll(l, v, view, s.players.len() as f32 * ROW);
    let first = (off / ROW).floor() as usize;
    let end = ((off + view.h) / ROW).ceil() as usize;
    for (index, player) in s.players.iter().enumerate().take(end).skip(first) {
        let r = Rect::new(view.x, view.y + index as f32 * ROW - off, view.w, ROW - 2.);
        let name = player
            .key
            .bus_name
            .strip_prefix("org.mpris.MediaPlayer2.")
            .unwrap_or(&player.key.bus_name);
        let selected = Some(&player.key) == s.selected.as_ref();
        let name = if selected {
            format!("Active · {name}")
        } else {
            name.into()
        };
        control(
            p,
            c,
            l,
            v,
            view,
            r,
            (!busy && !selected).then_some(Target::MediaSelect(index)),
            &name,
        );
    }
}

fn power_page(
    p: &mut Painter,
    c: &mut Canvas<'_>,
    l: &mut Layout,
    body: Rect,
    v: View,
    e: Extras<'_>,
) {
    if let Some(intent) = e.power_confirm {
        let allowed = e.power_available.contains(&intent);
        absence(
            p,
            c,
            body,
            "Power",
            intent.label(),
            if allowed {
                "Confirm to proceed. Save your open work first."
            } else {
                "This action is no longer available."
            },
        );
        let w = body.w / 2.;
        control(
            p,
            c,
            l,
            v,
            body,
            Rect::new(body.x, body.y + 101., (w - 4.).max(0.), 31.),
            Some(Target::PowerCancel),
            "Cancel",
        );
        control(
            p,
            c,
            l,
            v,
            body,
            Rect::new(body.x + w, body.y + 101., w, 31.),
            allowed.then_some(Target::PowerConfirm(intent)),
            intent.label(),
        );
    } else {
        absence(
            p,
            c,
            body,
            "Power",
            "Session actions",
            "Each action requires confirmation.",
        );
        for (i, intent) in PowerIntent::ALL.into_iter().enumerate() {
            control(
                p,
                c,
                l,
                v,
                body,
                // Every first-stage hit stays in the left half. A
                // repeated click at the same coordinate can never confirm.
                Rect::new(
                    body.x,
                    body.y + 88. + i as f32 * 36.,
                    (body.w / 2. - 4.).max(0.),
                    31.,
                ),
                e.power_available
                    .contains(&intent)
                    .then_some(Target::PowerChoose(intent)),
                intent.label(),
            );
        }
    }
}

pub(crate) fn paint(
    p: &mut Painter,
    c: &mut Canvas<'_>,
    bounds: Rect,
    m: &Model,
    v: View,
) -> Layout {
    paint_with_extras(p, c, bounds, m, v, Extras::default())
}

pub(crate) fn paint_with_extras(
    p: &mut Painter,
    c: &mut Canvas<'_>,
    bounds: Rect,
    m: &Model,
    v: View,
    extras: Extras<'_>,
) -> Layout {
    c.fill(bounds, g::ground(1.));
    c.frame(bounds, 1., g::RULE);
    let body = Rect::new(
        bounds.x + PAD,
        bounds.y + BODY,
        (bounds.w - 2. * PAD).max(0.),
        (bounds.h - BODY - PAD).max(0.),
    )
    .intersection(bounds);
    let mut layout = Layout {
        viewport: body,
        hits: Vec::new(),
        max_scroll: 0.,
    };
    let header = Rect::new(body.x, bounds.y + 9., body.w, 38.).intersection(bounds);
    label(p, c, header, "Control center", 22., true, g::INK);
    let tabs = Rect::new(body.x, bounds.y + 55., body.w, 29.).intersection(bounds);
    let width = tabs.w / Tab::ALL.len() as f32;
    for (i, tab) in Tab::ALL.into_iter().enumerate() {
        let r = Rect::new(tabs.x + width * i as f32, tabs.y, width, tabs.h);
        field(
            p,
            c,
            &mut layout,
            v,
            tabs,
            r,
            Target::Tab(tab),
            tab.label(),
            v.tab == tab,
        );
    }
    match v.tab {
        Tab::System => system(p, c, body, m, v),
        Tab::Tasks => table(p, c, &mut layout, body, m, v),
        Tab::Media => media_page(p, c, &mut layout, body, v, extras),
        Tab::Audio => audio_page(p, c, &mut layout, body, v, extras),
        Tab::Power => power_page(p, c, &mut layout, body, v, extras),
    }
    layout
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classic_system::{GraphPoint, Memory, Temperature};

    fn dimensions() -> Rect {
        let (w, h) = preferred_size();
        Rect::new(0., 0., w as f32, h as f32)
    }

    fn tasks() -> Model {
        let mut m = Model::default();
        for n in 1..=64 {
            m.tasks.push(TaskRow {
                id: TaskId {
                    pid: n,
                    start_time: n as u64 + 42,
                },
                name: format!("worker-{n:03}"),
                cpu_percent: (n != 64).then_some(n as f32),
                rss_bytes: (n != 2).then_some((100 - n as u64) << 20),
            });
        }
        m.tasks_available = true;
        m
    }

    #[test]
    fn table_pointer_regions_are_fractional_scroll_clipped_and_logical() {
        let bounds = dimensions();
        let m = tasks();
        let v = View {
            tab: Tab::Tasks,
            scroll: 15.5,
            ..View::default()
        };
        let draw = |w: u32, h: u32| {
            let mut px = vec![0; (w * h * 4) as usize];
            let mut c = Canvas::new(&mut px, w, h, bounds.w, bounds.h).unwrap();
            paint(&mut Painter::new(), &mut c, bounds, &m, v)
        };
        let a = draw(560, 470);
        let b = draw(700, 588);
        assert!(a.max_scroll > 0.);
        assert_eq!(a.hits, b.hits);
        assert_eq!(a.hit(25., 70.), Some(Target::Tab(Tab::System)));
        assert_eq!(a.hit(25., 108.), Some(Target::Sort(Sort::Name)));
        let hits: Vec<_> = a
            .hits
            .iter()
            .filter(|(_, t)| matches!(t, Target::Task(_)))
            .collect();
        assert!(hits.len() < 15);
        assert_eq!(hits[0].0.h, ROW - 15.5);
        assert!(hits.iter().all(|(r, _)| r.intersection(a.viewport) == *r));
        assert_eq!(a.hit(25., a.viewport.bottom().into()), None);
    }

    #[test]
    fn measured_values_sort_in_either_direction_and_missing_values_are_last() {
        let m = tasks();
        for descending in [false, true] {
            let rows = ordered(&m, Sort::Cpu, descending);
            assert_eq!(rows.last().unwrap().id.pid, 64);
            assert_eq!(rows[0].id.pid, if descending { 63 } else { 1 });
            assert_eq!(
                ordered(&m, Sort::Memory, descending).last().unwrap().id.pid,
                2
            );
        }
    }

    #[test]
    fn system_history_changes_pixels_only_in_damage_and_unsupported_tabs_are_not_sampled() {
        let bounds = dimensions();
        let mut m = Model::default();
        m.cpu_percent = Some(41.);
        m.memory = Some(Memory {
            used_bytes: 4096,
            total_bytes: 8192,
        });
        m.temperatures.push(Temperature {
            chip: "k10temp".into(),
            label: "Tctl".into(),
            milli_c: 49800,
        });
        let mut px = vec![0; 560 * 470 * 4];
        let mut painter = Painter::new();
        let v = View::default();
        paint(
            &mut painter,
            &mut Canvas::new(&mut px, 560, 470, 560., 470.).unwrap(),
            bounds,
            &m,
            v,
        );
        let before = px.clone();
        let damage = Rect::new(18., 298., 524., 154.);
        m.graph.push_back(GraphPoint {
            cpu_percent: Some(50.),
            memory_percent: None,
        });
        {
            let mut c = Canvas::new(&mut px, 560, 470, 560., 470.).unwrap();
            c.restrict_damage(damage);
            paint(&mut painter, &mut c, bounds, &m, v);
        }
        let mut changed = 0;
        for (i, (a, b)) in before.chunks_exact(4).zip(px.chunks_exact(4)).enumerate() {
            if a != b {
                assert!(damage.contains((i % 560) as f64, (i / 560) as f64));
                changed += 1;
            }
        }
        assert!(changed > 20);
        for tab in [Tab::Audio, Tab::Media, Tab::Power] {
            assert!(tab.sampler().is_none());
        }
    }

    fn extra_layout(tab: Tab, extras: Extras<'_>) -> Layout {
        let bounds = dimensions();
        let mut px = vec![0; 560 * 470 * 4];
        let mut c = Canvas::new(&mut px, 560, 470, 560., 470.).unwrap();
        paint_with_extras(
            &mut Painter::new(),
            &mut c,
            bounds,
            &Model::default(),
            View {
                tab,
                ..View::default()
            },
            extras,
        )
    }

    fn extra_hits(tab: Tab, extras: Extras<'_>) -> Vec<Target> {
        extra_layout(tab, extras)
            .hits
            .into_iter()
            .map(|(_, target)| target)
            .collect()
    }

    #[test]
    fn power_requires_confirm_and_revoked_permission_leaves_cancel_only() {
        let mut extras = Extras {
            power_available: &[PowerIntent::Sleep, PowerIntent::Restart],
            ..Extras::default()
        };
        let initial = extra_hits(Tab::Power, extras);
        assert!(initial.contains(&Target::PowerChoose(PowerIntent::Sleep)));
        assert!(!initial.contains(&Target::PowerChoose(PowerIntent::Shutdown)));
        assert!(
            !initial
                .iter()
                .any(|t| matches!(t, Target::PowerConfirm(_) | Target::PowerCancel))
        );
        let initial_layout = extra_layout(Tab::Power, extras);
        extras.power_confirm = Some(PowerIntent::Sleep);
        let confirm_rect = extra_layout(Tab::Power, extras)
            .hits
            .into_iter()
            .find_map(|(r, t)| matches!(t, Target::PowerConfirm(_)).then_some(r))
            .unwrap();
        assert!(
            initial_layout
                .hits
                .iter()
                .all(|(r, t)| !matches!(t, Target::PowerChoose(_)) || !r.intersects(confirm_rect))
        );
        let confirm = extra_hits(Tab::Power, extras);
        assert!(confirm.contains(&Target::PowerConfirm(PowerIntent::Sleep)));
        assert!(confirm.contains(&Target::PowerCancel));
        assert!(!confirm.iter().any(|t| matches!(t, Target::PowerChoose(_))));
        extras.power_available = &[];
        let revoked = extra_hits(Tab::Power, extras);
        assert!(!revoked.contains(&Target::PowerConfirm(PowerIntent::Sleep)));
        assert!(revoked.contains(&Target::PowerCancel));
    }

    #[test]
    fn mpris_targets_follow_selection_capabilities_and_loading() {
        let first = media::PlayerKey {
            bus_name: "org.mpris.MediaPlayer2.first".into(),
            owner: ":1.77".into(),
        };
        let second = media::PlayerKey {
            bus_name: "org.mpris.MediaPlayer2.second".into(),
            owner: ":1.78".into(),
        };
        let mut s = media::Snapshot {
            generation: 2,
            status: media::Status::Ready,
            selected: Some(first.clone()),
            players: vec![
                media::Player {
                    key: first,
                    state: rshell_tray_core::media_state::State {
                        title: "Real title".into(),
                        artist: "Real artist".into(),
                        playing: true,
                        can_play: true,
                        can_next: true,
                        ..Default::default()
                    },
                    can_control: true,
                },
                media::Player {
                    key: second,
                    state: Default::default(),
                    can_control: false,
                },
            ],
        };
        let hits = extra_hits(
            Tab::Media,
            Extras {
                media: Some(&s),
                ..Extras::default()
            },
        );
        assert!(hits.contains(&Target::MediaSelect(1)));
        assert!(hits.contains(&Target::MediaControl {
            index: 0,
            command: Command::Next
        }));
        assert!(!hits.contains(&Target::MediaControl {
            index: 0,
            command: Command::PlayPause
        }));
        assert!(!hits.contains(&Target::MediaControl {
            index: 0,
            command: Command::Previous
        }));
        s.players[0].state.can_pause = true;
        let hits = extra_hits(
            Tab::Media,
            Extras {
                media: Some(&s),
                ..Extras::default()
            },
        );
        assert!(hits.contains(&Target::MediaControl {
            index: 0,
            command: Command::PlayPause
        }));
        let loading = extra_hits(
            Tab::Media,
            Extras {
                media: Some(&s),
                media_loading: true,
                ..Extras::default()
            },
        );
        assert!(loading.iter().all(|t| matches!(t, Target::Tab(_))));
    }

    #[test]
    fn audio_targets_only_in_ready_snapshot_and_never_default_playback() {
        let snapshot = audio::scene_fixture();
        let target = |kind, action| Target::Audio {
            kind,
            index: 0,
            action,
        };
        let hits = extra_hits(
            Tab::Audio,
            Extras {
                audio: Some(&snapshot),
                ..Extras::default()
            },
        );
        assert!(hits.contains(&target(audio::Kind::Output, audio::Action::Default)));
        assert!(hits.contains(&target(audio::Kind::Output, audio::Action::SetVolume(25))));
        assert!(hits.contains(&target(audio::Kind::Output, audio::Action::SetMute(true))));
        assert!(!hits.contains(&target(audio::Kind::Playback, audio::Action::Default)));
        assert!(hits.contains(&target(audio::Kind::Playback, audio::Action::SetVolume(25))));
        let loading = extra_hits(
            Tab::Audio,
            Extras {
                audio: Some(&snapshot),
                audio_loading: true,
                ..Extras::default()
            },
        );
        assert!(loading.iter().all(|t| matches!(t, Target::Tab(_))));
    }
}
