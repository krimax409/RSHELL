//! Classic control-center painting and logical input geometry; no I/O or timers.
use crate::{
    classic_audio as audio,
    classic_geometry::{self as g, Canvas, Color, Rect},
    classic_painter::{Align, Painter},
    classic_system::{self as sys, Model, TaskId, TaskRow},
    classic_text::Weight,
};

use rshell_tray_core::{media, media_state::Command};

const PAD: f32 = 20.;
const ROW: f32 = 28.;
const BODY: f32 = 68.;
const CENTER_SURFACE: Color = [0x1b, 0x1a, 0x18, 255];
const CENTER_INK: Color = [0xec, 0xeb, 0xe6, 255];
const CENTER_MUTED: Color = [0xb5, 0xae, 0xa2, 255];
const CENTER_RULE: Color = [0x46, 0x41, 0x3a, 255];
const CENTER_FOCUS: Color = [0xf8, 0xe2, 0xcb, 255];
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

/// A single, low-cost plot with a common 0–100 scale. The timestamps are not
/// drawn because the model can skip samples; x represents sample order.
fn metric_graph(
    p: &mut Painter,
    c: &mut Canvas<'_>,
    plot: Rect,
    samples: &std::collections::VecDeque<sys::GraphPoint>,
    metric: impl Fn(&sys::GraphPoint) -> Option<f32>,
    ink: Color,
) {
    if plot.w < 18. || plot.h < 18. {
        return;
    }
    for (fraction, scale) in [(0., "100"), (0.5, "50"), (1., "0")] {
        let y = plot.y + fraction * (plot.h - 1.);
        c.fill(Rect::new(plot.x, y, plot.w, 1.), CENTER_RULE);
        p.label(
            c,
            Rect::new(plot.right() + 6., y - 7., 27., 14.),
            Align::Right,
            scale,
            11.,
            Weight::Medium,
            CENTER_MUTED,
            0.,
        );
    }
    let bottom = plot.bottom() - 3.;
    let right = plot.right() - 2.;
    let intervals = samples.len().min(60).saturating_sub(1).max(1);
    let x_step = (plot.w - 4.) / intervals as f32;
    let mut previous: Option<(f32, f32)> = None;
    let mut observed = false;
    for (i, sample) in samples.iter().rev().take(60).enumerate() {
        let Some(value) = metric(sample).filter(|v| v.is_finite()) else {
            // A failed/unavailable read breaks the path. Do not invent 0%.
            previous = None;
            continue;
        };
        let x = right - x_step * i as f32;
        let y = bottom - value.clamp(0., 100.) * (plot.h - 6.) / 100.;
        let dot = |c: &mut Canvas<'_>, x, y| {
            c.fill(
                Rect::new(x - 0.9, y - 0.9, 1.8, 1.8).intersection(plot),
                ink,
            )
        };
        if let Some((px, py)) = previous {
            let steps = ((px - x).abs().max((py - y).abs()).ceil() as u32).max(1);
            for t in 0..steps {
                let t = t as f32 / steps as f32;
                dot(c, x + (px - x) * t, y + (py - y) * t);
            }
        }
        dot(c, x, y);
        previous = Some((x, y));
        observed = true;
    }
    if !observed {
        label(
            p,
            c,
            Rect::new(plot.x + 8., plot.y + 13., plot.w - 16., plot.h - 26.),
            "No samples yet",
            12.,
            false,
            CENTER_MUTED,
        );
    }
}

fn system(p: &mut Painter, c: &mut Canvas<'_>, body: Rect, m: &Model, v: View) {
    let area = |x, y, w, h| Rect::new(body.x + x, body.y + y, w, h).intersection(body);
    label(
        p,
        c,
        area(0., 0., 200., 28.),
        "System",
        22.,
        true,
        CENTER_INK,
    );
    // Label what is actually on the x axis rather than assuming a perfect
    // wall-clock sampling cadence across pause, close or tab switch.
    let count = match m.graph.len() {
        0 => "History · no samples".into(),
        1 => "History · 1 sample".into(),
        n => format!("History · {n} samples"),
    };
    p.label(
        c,
        area((body.w - 232.).max(0.), 4., 232., 20.),
        Align::Right,
        &count,
        12.,
        Weight::Regular,
        CENTER_MUTED,
        0.,
    );

    let mut metric = |y: f32, title, value: Option<f32>, detail: &str, cpu: bool| {
        let ink = if cpu { g::ACCENT } else { CENTER_INK };
        label(p, c, area(0., y, 184., 20.), title, 14., true, CENTER_INK);
        if let Some(value) = value.filter(|v| v.is_finite()) {
            label(
                p,
                c,
                area(0., y + 22., 184., 32.),
                &format!("{:.1}%", value.clamp(0., 100.)),
                26.,
                true,
                ink,
            );
        } else {
            label(
                p,
                c,
                area(0., y + 23., 184., 27.),
                status(v.loading),
                14.,
                false,
                CENTER_MUTED,
            );
        }
        label(
            p,
            c,
            area(0., y + 53., 188., 16.),
            detail,
            12.,
            false,
            CENTER_MUTED,
        );
        metric_graph(
            p,
            c,
            area(200., y + 8., (body.w - 236.).max(0.), 49.),
            &m.graph,
            |sample| {
                if cpu {
                    sample.cpu_percent
                } else {
                    sample.memory_percent
                }
            },
            ink,
        );
    };
    let memory = m.memory.map_or_else(
        || "No memory data".into(),
        |mem| format!("{} / {}", bytes(mem.used_bytes), bytes(mem.total_bytes)),
    );
    metric(40., "CPU load", m.cpu_percent, "", true);
    metric(
        124.,
        "Memory used",
        m.memory.map(|x| x.percent()),
        &memory,
        false,
    );
    c.fill(area(0., 116., body.w, 1.), CENTER_RULE);
    c.fill(area(0., 200., body.w, 1.), CENTER_RULE);

    label(
        p,
        c,
        area(0., 208., body.w, 24.),
        "Hardware",
        14.,
        true,
        CENTER_INK,
    );
    let columns = (body.w - 16.).max(0.) * 0.61;
    let hardware = m.cpu_model.as_deref().unwrap_or(if v.loading {
        "Detecting processor…"
    } else {
        "Processor model unavailable"
    });
    let logical = match m.per_core.len() {
        0 => "Core count unavailable".into(),
        1 => "1 logical core".into(),
        n => format!("{n} logical cores"),
    };
    label(
        p,
        c,
        area(0., 238., columns, 20.),
        hardware,
        14.,
        true,
        CENTER_INK,
    );
    label(
        p,
        c,
        area(0., 258., columns, 16.),
        &logical,
        12.,
        false,
        CENTER_MUTED,
    );
    let col2 = columns + 16.;
    let col2_w = (body.w - col2).max(0.);
    let hottest = m.temperatures.iter().max_by_key(|s| s.milli_c);
    let temp = hottest.map_or_else(
        || status(v.loading).to_owned(),
        |s| format!("{:.1} °C", f64::from(s.milli_c) / 1000.),
    );
    let sensor = hottest.map_or_else(
        || "No temperature sensor data".into(),
        |s| format!("{} · {}", s.chip, s.label),
    );
    label(
        p,
        c,
        area(col2, 238., col2_w, 20.),
        &temp,
        14.,
        true,
        CENTER_INK,
    );
    label(
        p,
        c,
        area(col2, 258., col2_w, 16.),
        &sensor,
        12.,
        false,
        CENTER_MUTED,
    );

    let visible_gpus = m.gpus.len().min(2);
    let graphics = if m.gpus.len() > visible_gpus {
        format!("Graphics · {} additional", m.gpus.len() - visible_gpus)
    } else {
        "Graphics".into()
    };
    c.fill(area(0., 284., body.w, 1.), CENTER_RULE);
    label(
        p,
        c,
        area(0., 292., body.w, 22.),
        &graphics,
        14.,
        true,
        CENTER_INK,
    );
    if m.gpus.is_empty() {
        label(
            p,
            c,
            area(0., 318., body.w, 20.),
            if v.loading {
                status(true)
            } else {
                "No DRM adapters available"
            },
            12.,
            false,
            CENTER_MUTED,
        );
    }
    for (i, gpu) in m.gpus.iter().take(visible_gpus).enumerate() {
        let y = 316. + i as f32 * 33.;
        let label_w = 182_f32.min(body.w * 0.36);
        label(
            p,
            c,
            area(0., y, label_w, 22.),
            &gpu.label(),
            13.,
            true,
            CENTER_INK,
        );
        let start = label_w + 12.;
        let telemetry_w = (body.w - start).max(0.);
        let unavailable = gpu.load_percent.is_none()
            && gpu.vram_used_bytes.is_none()
            && gpu.vram_total_bytes.is_none()
            && gpu.temp_milli_c.is_none();
        if unavailable {
            label(
                p,
                c,
                area(start, y, telemetry_w, 22.),
                "Driver telemetry unavailable",
                12.,
                false,
                CENTER_MUTED,
            );
            continue;
        }
        let load = gpu
            .load_percent
            .map_or_else(|| "—".into(), |v| format!("{v}%"));
        let temperature = gpu
            .temp_milli_c
            .map_or_else(|| "—".into(), |v| format!("{:.1} °C", f64::from(v) / 1000.));
        let vram = gpu_memory(gpu.vram_used_bytes, gpu.vram_total_bytes);
        // Keep the temperature in its own aligned column: a longer VRAM
        // figure must not turn a valid temperature into a clipped label.
        for (offset, width, text) in [
            (0., telemetry_w * 0.24, format!("Load {load}")),
            (
                telemetry_w * 0.24,
                telemetry_w * 0.53,
                format!("VRAM {vram}"),
            ),
        ] {
            label(
                p,
                c,
                area(start + offset, y, (width - 6.).max(0.), 22.),
                &text,
                12.,
                false,
                CENTER_MUTED,
            );
        }
        p.label(
            c,
            area(start + telemetry_w * 0.77, y, telemetry_w * 0.23, 22.),
            Align::Right,
            &temperature,
            12.,
            Weight::Regular,
            CENTER_MUTED,
            0.,
        );
    }
}

fn gpu_memory(used: Option<u64>, total: Option<u64>) -> String {
    if used.is_none() && total.is_none() {
        return "—".into();
    }
    let use_gib = used.into_iter().chain(total).any(|n| n >= 8 * (1 << 30));
    let metric = |n: Option<u64>| {
        n.map_or_else(
            || "—".into(),
            |n| {
                if use_gib {
                    format!("{:.1}", n as f64 / (1_u64 << 30) as f64)
                } else {
                    format!("{:.0}", n as f64 / (1_u64 << 20) as f64)
                }
            },
        )
    };
    let unit = if use_gib { "GiB" } else { "MiB" };
    format!("{} / {} {unit}", metric(used), metric(total))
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

pub(crate) const TASK_ROW: f32 = 34.;
const TASK_COLUMNS: [(f32, &str, Sort); 4] = [
    (250., "Name", Sort::Name),
    (70., "PID", Sort::Pid),
    (80., "CPU", Sort::Cpu),
    (120., "Memory", Sort::Memory),
];

fn task_text(
    p: &mut Painter,
    c: &mut Canvas<'_>,
    r: Rect,
    text: &str,
    size: f32,
    weight: Weight,
    align: Align,
    color: Color,
) {
    if !c.painting(r) {
        return;
    }
    let text = p.ellipsis(c, text, r.w, size, weight, 0.);
    p.label(c, r, align, &text, size, weight, color, 0.);
}

fn task_columns(r: Rect) -> impl Iterator<Item = (Rect, &'static str, Sort)> {
    let mut left = r.x;
    TASK_COLUMNS.into_iter().map(move |(width, label, sort)| {
        let w = r.w * width / 520.;
        let rect = Rect::new(left, r.y, w, r.h);
        left += w;
        (rect, label, sort)
    })
}

fn task_cell(r: Rect) -> Rect {
    Rect::new(r.x + 8., r.y, (r.w - 16.).max(0.), r.h)
}

fn table(p: &mut Painter, c: &mut Canvas<'_>, layout: &mut Layout, body: Rect, m: &Model, v: View) {
    let title = Rect::new(body.x, body.y, body.w, 28.).intersection(body);
    label(p, c, title, "Tasks", 22., true, CENTER_INK);
    let note = if !m.tasks_available {
        Some(status(v.loading))
    } else if m.tasks.is_empty() {
        Some("No processes")
    } else if m.tasks_truncated {
        Some("Limited sample")
    } else {
        None
    };
    if let Some(note) = note {
        task_text(
            p,
            c,
            Rect::new(title.mid_x(), title.y, title.w / 2., title.h),
            note,
            12.,
            Weight::Regular,
            Align::Right,
            CENTER_MUTED,
        );
    }

    let hdr = Rect::new(body.x, body.y + 35., body.w, 29.).intersection(body);
    let view = Rect::new(
        body.x,
        hdr.bottom(),
        body.w,
        (body.bottom() - hdr.bottom()).max(0.),
    );
    layout.viewport = view;
    c.fill(Rect::new(hdr.x, hdr.bottom() - 1., hdr.w, 1.), CENTER_RULE);
    for (r, name, sort) in task_columns(hdr) {
        let t = Target::Sort(sort);
        layout.push(r, hdr, t);
        if v.hover == Some(t) {
            c.fill(r, g::HOVER);
        }
        let sorted = v.sort == sort;
        let marker = if v.descending { "↓" } else { "↑" };
        let tag = if sorted && sort != Sort::Name {
            format!("{marker}  {name}")
        } else if sorted {
            format!("{name}  {marker}")
        } else {
            name.into()
        };
        task_text(
            p,
            c,
            task_cell(r),
            &tag,
            12.,
            Weight::Semibold,
            if sort == Sort::Name {
                Align::Left
            } else {
                Align::Right
            },
            if sorted { CENTER_INK } else { CENTER_MUTED },
        );
        if v.focus == Some(t) {
            c.frame(r, 2., CENTER_FOCUS);
        }
    }

    let rows = ordered(m, v.sort, v.descending);
    layout.max_scroll = (rows.len() as f32 * TASK_ROW - view.h).max(0.);
    let scroll = if v.scroll.is_finite() {
        v.scroll.clamp(0., layout.max_scroll)
    } else {
        0.
    };
    let start = (scroll / TASK_ROW).floor() as usize;
    let end = if view.h > 0. {
        ((scroll + view.h) / TASK_ROW).ceil() as usize
    } else {
        start
    };
    let clip = c.clip;
    c.clip = c.clip.intersection(view);
    for (i, row) in rows.iter().enumerate().take(end).skip(start) {
        let r = Rect::new(
            view.x,
            view.y + i as f32 * TASK_ROW - scroll,
            view.w,
            TASK_ROW,
        );
        let hit = r.intersection(view);
        let t = Target::Task(row.id);
        layout.push(hit, view, t);
        if !c.painting(hit) {
            continue;
        }
        if v.selected == Some(row.id) || v.hover == Some(t) {
            c.fill(r, g::HOVER);
        }
        c.fill(Rect::new(r.x, r.bottom() - 1., r.w, 1.), CENTER_RULE);
        let usage = row
            .cpu_percent
            .filter(|x| x.is_finite())
            .map(|x| format!("{x:.1}%"));
        let memory = row.rss_bytes.map(bytes);
        let pid = row.id.pid.to_string();
        let values = [
            Some(row.name.as_str()),
            Some(pid.as_str()),
            usage.as_deref(),
            memory.as_deref(),
        ];
        for ((cell, _, sort), value) in task_columns(r).zip(values) {
            task_text(
                p,
                c,
                task_cell(cell),
                value.unwrap_or("—"),
                13.,
                Weight::Regular,
                if sort == Sort::Name {
                    Align::Left
                } else {
                    Align::Right
                },
                if value.is_some() {
                    CENTER_INK
                } else {
                    CENTER_MUTED
                },
            );
        }
        if v.focus == Some(t) {
            c.frame(r, 2., CENTER_FOCUS);
        }
    }
    c.clip = clip;
}

pub(crate) fn tasks_keyboard_scroll(scroll: f32, up: bool, max_scroll: f32) -> f32 {
    (scroll + if up { -TASK_ROW } else { TASK_ROW }).clamp(0., max_scroll)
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

const AUDIO_TEXT: g::Color = CENTER_MUTED;
const AUDIO_MUTED: g::Color = [0xab, 0xa5, 0x9d, 255];
const AUDIO_TRACK: g::Color = [0x75, 0x6e, 0x65, 255];

fn audio_text(
    p: &mut Painter,
    c: &mut Canvas<'_>,
    r: Rect,
    align: Align,
    text: &str,
    size: f32,
    weight: Weight,
    color: g::Color,
) {
    if c.painting(r) {
        let fit = p.ellipsis(c, text, r.w, size, weight, 0.);
        p.label(c, r, align, &fit, size, weight, color, 0.);
    }
}

fn audio_action(
    p: &mut Painter,
    c: &mut Canvas<'_>,
    l: &mut Layout,
    v: View,
    clip: Rect,
    rect: Rect,
    target: Option<Target>,
    name: &str,
    size: f32,
) {
    let hit = rect.intersection(clip);
    if let Some(target) = target.filter(|_| hit.w >= 16. && hit.h >= 16.) {
        l.push(hit, clip, target);
    }
    let old = c.clip;
    c.clip = c.clip.intersection(clip);
    if target.is_some() && target == v.hover {
        c.fill(rect, g::HOVER);
    }
    if target.is_some() && target == v.focus {
        c.frame(rect, 2., CENTER_FOCUS);
    }
    audio_text(
        p,
        c,
        rect,
        Align::Center,
        name,
        size,
        Weight::Medium,
        if target.is_some() {
            CENTER_INK
        } else {
            AUDIO_MUTED
        },
    );
    c.clip = old;
}

fn default_audio_badge(p: &mut Painter, c: &mut Canvas<'_>, badge: Rect) {
    // The existing embedded Geist face has no U+2713. Paint the mark with
    // the same device-independent Canvas geometry rather than a tofu glyph
    // or a new resident fallback font.
    if !c.painting(badge) {
        return;
    }
    let text = "Default";
    let w = p.measure(c, text, 12., Weight::Medium, 0.);
    let x = badge.right() - w - 14.;
    let y = badge.mid_y() - 3.;
    for (dx, dy) in [
        (0., 4.),
        (1., 5.),
        (2., 6.),
        (3., 5.),
        (4., 4.),
        (5., 3.),
        (6., 2.),
        (7., 1.),
        (8., 0.),
    ] {
        c.fill(
            Rect::new(x + dx, y + dy, 1.5, 1.5).intersection(badge),
            g::ACCENT,
        );
    }
    audio_text(
        p,
        c,
        badge,
        Align::Right,
        text,
        12.,
        Weight::Medium,
        g::ACCENT,
    );
}

fn audio_page(
    p: &mut Painter,
    c: &mut Canvas<'_>,
    l: &mut Layout,
    body: Rect,
    v: View,
    e: Extras<'_>,
) {
    if body.w < 228. {
        return;
    }
    audio_text(
        p,
        c,
        Rect::new(body.x, body.y, body.w - 108., 28.),
        Align::Left,
        "Audio",
        22.,
        Weight::Semibold,
        CENTER_INK,
    );
    audio_action(
        p,
        c,
        l,
        v,
        body,
        Rect::new(body.right() - 96., body.y, 96., 28.),
        (e.audio_refresh && !e.audio_loading).then_some(Target::AudioRefresh),
        if e.audio_loading {
            "Refreshing…"
        } else {
            "Refresh"
        },
        12.,
    );
    let view = Rect::new(body.x, body.y + 40., body.w, (body.h - 40.).max(0.));
    let Some(s) = e.audio else {
        let (title, detail) = match e.audio_error {
            Some(audio::Error::Timeout) => {
                ("Audio unavailable", "The audio server did not respond.")
            }
            Some(audio::Error::Stale) => (
                "Devices changed",
                "Refresh to read the current audio devices.",
            ),
            Some(_) => ("Audio unavailable", "Could not read the audio server."),
            None if e.audio_loading => (
                "Loading audio…",
                "Reading devices and playback applications.",
            ),
            None => ("Audio unavailable", "No audio backend is connected."),
        };
        let old = c.clip;
        c.clip = c.clip.intersection(view);
        audio_text(
            p,
            c,
            Rect::new(view.x, view.y, view.w, 20.),
            Align::Left,
            title,
            14.,
            Weight::Semibold,
            CENTER_INK,
        );
        audio_text(
            p,
            c,
            Rect::new(view.x, view.y + 24., view.w, 16.),
            Align::Left,
            detail,
            12.,
            Weight::Regular,
            AUDIO_TEXT,
        );
        c.clip = old;
        return;
    };
    let groups = [
        (
            audio::Kind::Output,
            "Output",
            "No output devices",
            &s.outputs,
        ),
        (audio::Kind::Input, "Input", "No input devices", &s.inputs),
        (
            audio::Kind::Playback,
            "Playback apps",
            "No apps are playing audio",
            &s.playback,
        ),
    ];
    const HEADER: f32 = 24.;
    const AUDIO_ROW: f32 = 56.;
    const GROUP_GAP: f32 = 8.;
    let extent = groups
        .iter()
        .map(|(_, _, _, rows)| {
            HEADER
                + if rows.is_empty() {
                    24.
                } else {
                    AUDIO_ROW * rows.len() as f32
                }
        })
        .sum::<f32>()
        + 2. * GROUP_GAP;
    let mut y = view.y - scroll(l, v, view, extent);
    let writes = !e.audio_loading && e.audio_error.is_none();
    let outer_clip = c.clip;
    c.clip = c.clip.intersection(view);
    for (kind, title, empty, rows) in groups {
        if y >= view.bottom() {
            break;
        }
        audio_text(
            p,
            c,
            Rect::new(view.x, y, view.w, 20.),
            Align::Left,
            title,
            14.,
            Weight::Semibold,
            CENTER_INK,
        );
        y += HEADER;
        if rows.is_empty() {
            audio_text(
                p,
                c,
                Rect::new(view.x, y, view.w, 16.),
                Align::Left,
                empty,
                12.,
                Weight::Regular,
                AUDIO_TEXT,
            );
            y += 24. + GROUP_GAP;
            continue;
        }
        let start = ((view.y - y) / AUDIO_ROW).floor().max(0.) as usize;
        let end = ((view.bottom() - y) / AUDIO_ROW).ceil().max(0.) as usize;
        for (index, row) in rows.iter().enumerate().take(end).skip(start) {
            let r = Rect::new(view.x, y + index as f32 * AUDIO_ROW, view.w, AUDIO_ROW);
            let target = |action| {
                (writes && row.allows(action)).then_some(Target::Audio {
                    kind,
                    index,
                    action,
                })
            };
            let device = kind != audio::Kind::Playback;
            let name_w = if device { r.w - 124. } else { r.w };
            audio_text(
                p,
                c,
                Rect::new(r.x, r.y, name_w, 20.),
                Align::Left,
                &row.label,
                14.,
                Weight::Medium,
                CENTER_INK,
            );
            if device {
                let badge = Rect::new(r.right() - 112., r.y, 112., 20.);
                if row.is_default {
                    default_audio_badge(p, c, badge);
                } else {
                    audio_action(
                        p,
                        c,
                        l,
                        v,
                        view,
                        badge,
                        target(audio::Action::Default),
                        "Make default",
                        12.,
                    );
                }
            }

            let y = r.y + 24.;
            let mute = Rect::new(r.x, y, 84., 24.);
            let minus = Rect::new(r.x + 92., y, 36., 24.);
            let plus = Rect::new(r.right() - 92., y, 32., 24.);
            let percent = Rect::new(r.right() - 52., y, 52., 24.);
            let track = Rect::new(
                minus.right() + 8.,
                y + 10.,
                (plus.x - minus.right() - 16.).max(0.),
                4.,
            );
            let volume = row.volume_percent;
            let is_muted = row.muted == Some(true);
            c.fill(track, AUDIO_TRACK);
            if let Some(n) = volume {
                c.fill(
                    Rect::new(
                        track.x,
                        track.y,
                        track.w * f32::from(n.min(100)) / 100.,
                        track.h,
                    ),
                    if is_muted { AUDIO_MUTED } else { g::ACCENT },
                );
            }
            audio_text(
                p,
                c,
                percent,
                Align::Right,
                &volume.map_or_else(|| "—".into(), |n| format!("{n}%")),
                12.,
                Weight::Medium,
                if is_muted || volume.is_none() {
                    AUDIO_TEXT
                } else {
                    CENTER_INK
                },
            );
            let lower = volume
                .filter(|n| *n > 0)
                .and_then(|n| target(audio::Action::SetVolume(n.saturating_sub(5).min(100) as u8)));
            let raise = volume
                .filter(|n| *n < 100)
                .and_then(|n| target(audio::Action::SetVolume(n.saturating_add(5).min(100) as u8)));
            audio_action(
                p,
                c,
                l,
                v,
                view,
                mute,
                row.muted.and_then(|m| target(audio::Action::SetMute(!m))),
                match row.muted {
                    Some(true) => "Muted",
                    Some(false) => "Mute",
                    None => "Mute —",
                },
                12.,
            );
            audio_action(
                p,
                c,
                l,
                v,
                view,
                minus,
                lower,
                if volume.is_some_and(|n| n > 105) {
                    "100%"
                } else {
                    "−"
                },
                14.,
            );
            audio_action(p, c, l, v, view, plus, raise, "+", 14.);
            c.fill(Rect::new(r.x, r.bottom() - 1., r.w, 1.), g::RULE);
        }
        y += AUDIO_ROW * rows.len() as f32 + GROUP_GAP;
    }
    c.clip = outer_clip;
}

fn media_name(player: &media::Player) -> &str {
    player
        .key
        .bus_name
        .strip_prefix("org.mpris.MediaPlayer2.")
        .filter(|s| !s.is_empty())
        .unwrap_or(&player.key.bus_name)
}

fn media_triangle(c: &mut Canvas<'_>, x: f32, y: f32, left: bool, ink: Color) {
    for step in 0..8 {
        let i = if left { 7 - step } else { step };
        let h = 14. - 1.75 * i as f32;
        c.fill(Rect::new(x + step as f32 * 1.25, y - h / 2., 1.25, h), ink);
    }
}

fn media_control(
    c: &mut Canvas<'_>,
    l: &mut Layout,
    v: View,
    bounds: Rect,
    r: Rect,
    target: Option<Target>,
    command: Command,
    playing: bool,
) {
    let hit = r.intersection(bounds);
    if hit.w <= 0. || hit.h <= 0. {
        return;
    }
    if let Some(t) = target {
        l.push(hit, bounds, t);
    }
    let old = c.clip;
    c.clip = c.clip.intersection(bounds);
    if target.is_some() && target == v.hover {
        c.fill(r, g::HOVER);
    }
    c.frame(r, 1., CENTER_RULE);
    if target.is_some() && target == v.focus {
        c.frame(r, 2., CENTER_FOCUS);
    }
    let ink = if target.is_some() {
        CENTER_INK
    } else {
        CENTER_MUTED
    };
    let (x, y) = (r.mid_x(), r.mid_y());
    match command {
        Command::PlayPause if playing => {
            c.fill(Rect::new(x - 5., y - 7., 3., 14.), ink);
            c.fill(Rect::new(x + 2., y - 7., 3., 14.), ink);
        }
        Command::PlayPause => media_triangle(c, x - 4., y, false, ink),
        Command::Previous => {
            c.fill(Rect::new(x - 7., y - 7., 2., 14.), ink);
            media_triangle(c, x - 4., y, true, ink);
        }
        Command::Next => {
            media_triangle(c, x - 7., y, false, ink);
            c.fill(Rect::new(x + 4., y - 7., 2., 14.), ink);
        }
    }
    c.clip = old;
}

fn media_note(c: &mut Canvas<'_>, r: Rect) {
    c.fill(r, [0x27, 0x24, 0x21, 255]);
    c.frame(r, 1., CENTER_RULE);
    let (x, y) = (r.mid_x(), r.mid_y());
    c.fill(Rect::new(x + 1., y - 13., 3., 21.), CENTER_MUTED);
    c.fill(Rect::new(x + 3., y - 13., 10., 3.), CENTER_MUTED);
    // Flat native vector, not a purported thumbnail. MPRIS intentionally
    // drops artwork and URLs, so this path never loads a remote image.
    for (dx, dy, w) in [(-6., 3., 8.), (-8., 5., 12.), (-8., 7., 12.), (-6., 9., 8.)] {
        c.fill(Rect::new(x + dx, y + dy, w, 2.), CENTER_MUTED);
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
    let old = c.clip;
    c.clip = c.clip.intersection(body);
    label(
        p,
        c,
        Rect::new(body.x, body.y, body.w, 28.),
        "Media",
        22.,
        true,
        CENTER_INK,
    );
    let header = |c: &mut Canvas<'_>, p: &mut Painter, status, detail| {
        label(
            p,
            c,
            Rect::new(body.x, body.y + 44., body.w, 20.),
            status,
            14.,
            true,
            CENTER_INK,
        );
        label(
            p,
            c,
            Rect::new(body.x, body.y + 68., body.w, 16.),
            detail,
            12.,
            false,
            CENTER_MUTED,
        );
    };

    let Some(s) = e.media.filter(|s| s.status == media::Status::Ready) else {
        let loading =
            e.media_loading || e.media.is_some_and(|s| s.status == media::Status::Loading);
        if loading {
            header(c, p, "Finding players…", "Looking for MPRIS players.");
        } else {
            header(c, p, "Media unavailable", "MPRIS data is not available.");
        }
        c.clip = old;
        return;
    };
    let choice = s
        .players
        .iter()
        .enumerate()
        .find(|(_, player)| Some(&player.key) == s.selected.as_ref());
    let list_top = if let Some((index, player)) = choice {
        let top = body.y + 40.;
        media_note(c, Rect::new(body.x, top, 64., 64.).intersection(body));
        let x = body.x + 80.;
        let w = (body.right() - x).max(0.);
        let simple = |y, h| Rect::new(x, top + y, w, h);
        let title = if player.state.title.is_empty() {
            "Track title unavailable"
        } else {
            &player.state.title
        };
        let artist = if player.state.artist.is_empty() {
            "Artist unavailable"
        } else {
            &player.state.artist
        };
        label(p, c, simple(0., 20.), title, 14., true, CENTER_INK);
        label(p, c, simple(24., 16.), artist, 12., false, CENTER_MUTED);
        let playing = player.state.playing;
        let play_status = if playing { "Playing" } else { "Not playing" };
        label(
            p,
            c,
            Rect::new(x, top + 48., 104_f32.min(w), 16.),
            play_status,
            12.,
            true,
            if playing { g::ACCENT } else { CENTER_MUTED },
        );
        label(
            p,
            c,
            Rect::new(x + 112., top + 48., (w - 112.).max(0.), 16.),
            media_name(player),
            12.,
            false,
            CENTER_MUTED,
        );

        let y = top + 76.;
        for (off, width, command) in [
            (0., 36., Command::Previous),
            (44., 44., Command::PlayPause),
            (96., 36., Command::Next),
        ] {
            let target = (!e.media_loading && player.available(command))
                .then_some(Target::MediaControl { index, command });
            media_control(
                c,
                l,
                v,
                body,
                Rect::new(x + off, y + (44. - width) / 2., width, width),
                target,
                command,
                playing,
            );
        }
        y + 52.
    } else {
        if s.players.is_empty() {
            header(c, p, "No players", "No MPRIS player has registered.");
            c.clip = old;
            return;
        }
        header(c, p, "No player selected", "Choose a player below.");
        body.y + 100.
    };

    if s.players.len() > 1 || choice.is_none() {
        media_players(p, c, l, body, list_top, v, s, e.media_loading);
    }
    c.clip = old;
}

/// Keep the current focused player visible while exposing the next clipped
/// item. Controls and other tabs retain their normal focus wrap.
pub(crate) fn media_keyboard_scroll(
    targets: &[Target],
    focus: Option<Target>,
    up: bool,
    current: f32,
    max: f32,
) -> Option<f32> {
    let edge = if up {
        targets.iter().find(|t| matches!(t, Target::MediaSelect(_)))
    } else {
        targets
            .iter()
            .rev()
            .find(|t| matches!(t, Target::MediaSelect(_)))
    };
    if edge.is_none() || focus.as_ref() != edge {
        return None;
    }
    let next = if up {
        (current - 28.).max(0.)
    } else {
        (current + 28.).min(max)
    };
    (next != current).then_some(next)
}

fn media_players(
    p: &mut Painter,
    c: &mut Canvas<'_>,
    l: &mut Layout,
    body: Rect,
    top: f32,
    v: View,
    s: &media::Snapshot,
    busy: bool,
) {
    const PLAYER_ROW: f32 = 28.;
    c.fill(Rect::new(body.x, top, body.w, 1.), CENTER_RULE);
    label(
        p,
        c,
        Rect::new(body.x, top + 8., body.w, 20.),
        "Players",
        14.,
        true,
        CENTER_INK,
    );
    let view = Rect::new(
        body.x,
        top + 32.,
        body.w,
        (body.bottom() - top - 32.).max(0.),
    )
    .intersection(body);
    let off = scroll(l, v, view, s.players.len() as f32 * PLAYER_ROW);
    let first = (off / PLAYER_ROW).floor() as usize;
    let end = ((off + view.h) / PLAYER_ROW).ceil() as usize;
    let old = c.clip;
    c.clip = c.clip.intersection(view);
    for (index, player) in s.players.iter().enumerate().take(end).skip(first) {
        let r = Rect::new(
            view.x,
            view.y + index as f32 * PLAYER_ROW - off,
            view.w,
            PLAYER_ROW,
        );
        let h = r.intersection(view);
        let selected = Some(&player.key) == s.selected.as_ref();
        let target = Target::MediaSelect(index);
        if !busy && !selected && h.h >= 16. && h.w >= 16. {
            l.push(h, view, target);
            if v.hover == Some(target) {
                c.fill(r, g::HOVER);
            }
            if v.focus == Some(target) {
                c.frame(r, 2., CENTER_FOCUS);
            }
        }
        c.fill(Rect::new(r.x, r.bottom() - 1., r.w, 1.), CENTER_RULE);
        if selected {
            c.fill(Rect::new(r.x, r.y + 4., 2., 20.), g::ACCENT);
            label(
                p,
                c,
                Rect::new(r.right() - 72., r.y, 72., r.h),
                "Selected",
                12.,
                true,
                g::ACCENT,
            );
        }
        label(
            p,
            c,
            Rect::new(r.x + 8., r.y, (r.w - 88.).max(0.), r.h),
            media_name(player),
            14.,
            selected,
            if busy && !selected {
                CENTER_MUTED
            } else {
                CENTER_INK
            },
        );
    }
    c.clip = old;
}

fn power_page(
    p: &mut Painter,
    c: &mut Canvas<'_>,
    l: &mut Layout,
    body: Rect,
    v: View,
    e: Extras<'_>,
) {
    let area = |x, y, w, h| Rect::new(body.x + x, body.y + y, w, h).intersection(body);
    if let Some(intent) = e.power_confirm {
        let allowed = e.power_available.contains(&intent);
        let (question, detail) = match intent {
            PowerIntent::Sleep => (
                "Sleep this computer?",
                "Your session will be available when the computer wakes.",
            ),
            PowerIntent::Restart => (
                "Restart this computer?",
                "Save your open work before restarting.",
            ),
            PowerIntent::Shutdown => (
                "Shut down this computer?",
                "Save your open work before shutting down.",
            ),
        };
        label(
            p,
            c,
            area(0., 0., body.w, 28.),
            question,
            22.,
            true,
            CENTER_INK,
        );
        label(
            p,
            c,
            area(0., 42., body.w, 24.),
            if allowed {
                detail
            } else {
                "This action is no longer available."
            },
            14.,
            false,
            CENTER_MUTED,
        );
        // All rows on the first screen end at 214 logical px. The
        // confirmation buttons have disjoint positions, even at full width.
        let bottom = (body.h - 58.).max(236.);
        c.fill(area(0., bottom - 16., body.w, 1.), CENTER_RULE);
        let confirm_w = (body.w / 2.).min(166.);
        for (r, target, enabled, title, intent_action) in [
            (
                area(0., bottom, (body.w / 2.).min(128.), 42.),
                Target::PowerCancel,
                true,
                "Cancel",
                false,
            ),
            (
                area(body.w - confirm_w, bottom, confirm_w, 42.),
                Target::PowerConfirm(intent),
                allowed,
                intent.label(),
                true,
            ),
        ] {
            if enabled {
                l.push(r, body, target);
            }
            if enabled && v.hover == Some(target) {
                c.fill(r, g::HOVER);
            }
            c.frame(
                r,
                if v.focus == Some(target) { 2. } else { 1. },
                if v.focus == Some(target) {
                    CENTER_FOCUS
                } else {
                    CENTER_RULE
                },
            );
            p.label(
                c,
                r,
                Align::Center,
                title,
                14.,
                Weight::Semibold,
                if intent_action && enabled {
                    g::ACCENT
                } else {
                    CENTER_INK
                },
                0.,
            );
        }
        return;
    }
    label(
        p,
        c,
        area(0., 0., body.w, 28.),
        "Power",
        22.,
        true,
        CENTER_INK,
    );
    for (i, intent) in PowerIntent::ALL.into_iter().enumerate() {
        let y = 52. + i as f32 * 54.;
        let r = area(0., y, body.w, 54.);
        let target = Target::PowerChoose(intent);
        let enabled = e.power_available.contains(&intent);
        if enabled {
            l.push(r, body, target);
            if v.hover == Some(target) {
                c.fill(r, g::HOVER);
            }
            if v.focus == Some(target) {
                c.frame(r, 2., CENTER_FOCUS);
            }
        }
        c.fill(area(0., y + 53., body.w, 1.), CENTER_RULE);
        label(
            p,
            c,
            area(12., y + 5., (body.w - 118.).max(0.), 22.),
            intent.label(),
            14.,
            true,
            if enabled { CENTER_INK } else { CENTER_MUTED },
        );
        let subtitle = match intent {
            PowerIntent::Sleep => "Pause your session",
            PowerIntent::Restart => "Close applications and restart",
            PowerIntent::Shutdown => "Close applications and power off",
        };
        label(
            p,
            c,
            area(12., y + 27., (body.w - 118.).max(0.), 19.),
            if enabled { subtitle } else { "Unavailable" },
            12.,
            false,
            CENTER_MUTED,
        );
        if enabled {
            p.label(
                c,
                area(body.w - 42., y + 3., 28., 48.),
                Align::Right,
                "→",
                14.,
                Weight::Medium,
                CENTER_MUTED,
                0.,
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
    c.fill(bounds, CENTER_SURFACE);
    c.frame(bounds, 1., CENTER_RULE);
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
    let nav = Rect::new(body.x, bounds.y + 12., body.w, 38.).intersection(bounds);
    let brand = (nav.w * 0.18).min(96.);
    label(
        p,
        c,
        Rect::new(nav.x, nav.y, brand, nav.h),
        "RSHELL",
        16.,
        true,
        CENTER_INK,
    );
    c.fill(
        Rect::new(nav.x + brand, nav.y + 10., 1., (nav.h - 20.).max(0.)),
        CENTER_RULE,
    );
    let tabs = Rect::new(
        nav.x + brand + 8.,
        nav.y,
        (nav.w - brand - 8.).max(0.),
        nav.h,
    );
    let width = tabs.w / Tab::ALL.len() as f32;
    for (i, tab) in Tab::ALL.into_iter().enumerate() {
        let r = Rect::new(tabs.x + width * i as f32, tabs.y, width, tabs.h).intersection(tabs);
        let target = Target::Tab(tab);
        let active = v.tab == tab;
        layout.push(r, tabs, target);
        if v.hover == Some(target) {
            c.fill(r, g::HOVER);
        }
        if active {
            c.fill(
                Rect::new(r.x + 7., r.bottom() - 5., (r.w - 14.).max(0.), 2.),
                g::ACCENT,
            );
        }
        if v.focus == Some(target) {
            c.frame(r, 2., CENTER_FOCUS);
        }
        p.label(
            c,
            r,
            Align::Center,
            tab.label(),
            13.,
            if active {
                Weight::Semibold
            } else {
                Weight::Regular
            },
            if active { CENTER_INK } else { CENTER_MUTED },
            0.,
        );
    }
    c.fill(
        Rect::new(body.x, bounds.y + 56., body.w, 1.).intersection(bounds),
        CENTER_RULE,
    );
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
        assert_eq!(a.hit(155., 30.), Some(Target::Tab(Tab::System)));
        assert_eq!(a.hit(25., 111.), Some(Target::Sort(Sort::Name)));
        let hits: Vec<_> = a
            .hits
            .iter()
            .filter(|(_, t)| matches!(t, Target::Task(_)))
            .collect();
        assert!(hits.len() < 15);
        assert_eq!(hits[0].0.h, TASK_ROW - 15.5);
        assert!(hits.iter().all(|(r, _)| r.intersection(a.viewport) == *r));
        assert_eq!(a.hit(25., a.viewport.bottom().into()), None);
    }

    #[test]
    fn tasks_uses_fixed_columns_no_empty_filler_and_one_row_keyboard_steps() {
        let bounds = dimensions();
        let mut m = tasks();
        m.tasks.truncate(1);
        m.tasks[0].name = "Очень длинное имя процесса для проверки обрезки ".repeat(9);
        let id = m.tasks[0].id;
        let draw = |m: &Model, focus| {
            let mut px = vec![0; 560 * 470 * 4];
            let mut c = Canvas::new(&mut px, 560, 470, 560., 470.).unwrap();
            let layout = paint(
                &mut Painter::new(),
                &mut c,
                bounds,
                m,
                View {
                    tab: Tab::Tasks,
                    focus,
                    ..View::default()
                },
            );
            (layout, px)
        };
        let (one, pixels) = draw(&m, None);
        let (_, focused) = draw(&m, Some(Target::Task(id)));
        let col: Vec<_> = one
            .hits
            .iter()
            .filter_map(|(r, t)| matches!(t, Target::Sort(_)).then_some((r.x, r.w)))
            .collect();
        assert_eq!(col, [(20., 250.), (270., 70.), (340., 80.), (420., 120.)]);
        let (row, _) = one
            .hits
            .iter()
            .find(|(_, t)| *t == Target::Task(id))
            .unwrap();
        assert_eq!(row.h, TASK_ROW);
        assert_ne!(pixels, focused);
        let end = row.bottom() as usize * 560 * 4;
        assert_eq!(pixels[end..], focused[end..]);
        m.tasks.clear();
        let (_, empty) = draw(&m, None);
        assert_eq!(pixels[end..], empty[end..]);
        assert_eq!(tasks_keyboard_scroll(8., false, 120.), 42.);
        assert_eq!(tasks_keyboard_scroll(42., true, 120.), 8.);
        assert_eq!(tasks_keyboard_scroll(4., true, 120.), 0.);
        assert_eq!(tasks_keyboard_scroll(110., false, 120.), 120.);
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
    fn gpu_memory_keeps_fixed_readable_units_and_marks_missing_data() {
        let mib = 1 << 20;
        assert_eq!(
            gpu_memory(Some(512 * mib), Some(2048 * mib)),
            "512 / 2048 MiB"
        );
        assert_eq!(gpu_memory(None, Some(16 * (1 << 30))), "— / 16.0 GiB");
        assert_eq!(gpu_memory(None, None), "—");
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
        let damage = Rect::new(212., 108., 328., 68.);
        m.graph.push_back(GraphPoint {
            cpu_percent: Some(19.),
            memory_percent: None,
        });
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

    #[test]
    fn audio_control_geometry_is_compact_stable_clipped_and_track_is_inert() {
        let body = Rect::new(20., 68., 520., 382.);
        let mut snapshot = audio::scene_fixture();
        snapshot.outputs[0].label = "Длинное имя выхода для кириллицы и клиппинга ".repeat(9);
        let playback = snapshot.playback[0].clone();
        snapshot.playback.resize(25, playback);
        let raise = Target::Audio {
            kind: audio::Kind::Output,
            index: 0,
            action: audio::Action::SetVolume(25),
        };
        let draw = |w: u32, h: u32, v: View| {
            let mut px = vec![0; (w * h * 4) as usize];
            let mut c = Canvas::new(&mut px, w, h, 560., 470.).unwrap();
            let mut l = Layout {
                viewport: body,
                hits: Vec::new(),
                max_scroll: 0.,
            };
            audio_page(
                &mut Painter::new(),
                &mut c,
                &mut l,
                body,
                v,
                Extras {
                    audio: Some(&snapshot),
                    audio_refresh: true,
                    ..Extras::default()
                },
            );
            (l, px)
        };
        let (normal, normal_px) = draw(560, 470, View::default());
        let (focus, focus_px) = draw(
            560,
            470,
            View {
                hover: Some(raise),
                focus: Some(raise),
                ..View::default()
            },
        );
        let (scaled, _) = draw(700, 588, View::default());
        assert_eq!(normal.hits, focus.hits);
        assert_eq!(normal.hits, scaled.hits);
        assert_ne!(normal_px, focus_px);
        assert!(normal.max_scroll > 0.);
        assert!(normal.hits.iter().any(|(_, t)| *t == raise));
        assert!(normal.hits.iter().any(|(_, t)| *t == Target::AudioRefresh));
        assert!(normal.hits.iter().enumerate().all(|(i, (r, t))| {
            (*t == Target::AudioRefresh || l_contains(normal.viewport, *r))
                && normal.hits[i + 1..]
                    .iter()
                    .all(|(later, _)| !r.intersects(*later))
        }));
        assert_eq!(normal.hit(340., 167.), None);
        let (end, _) = draw(
            560,
            470,
            View {
                scroll: f32::MAX,
                ..View::default()
            },
        );
        assert!(end.hits.iter().any(|(_, t)| matches!(
            t,
            Target::Audio {
                kind: audio::Kind::Playback,
                index: 24,
                ..
            }
        )));
        assert!(!end.hits.iter().any(|(_, t)| matches!(
            t,
            Target::Audio {
                kind: audio::Kind::Playback,
                index: 0,
                ..
            }
        )));
    }

    fn l_contains(outer: Rect, inner: Rect) -> bool {
        outer.intersection(inner) == inner
    }

    #[test]
    fn audio_clearly_disables_unknown_controls_and_keeps_refresh_for_recovery() {
        let body = Rect::new(20., 68., 520., 382.);
        let mut snapshot = audio::scene_fixture();
        snapshot.outputs[0].volume_percent = None;
        snapshot.outputs[0].muted = None;
        snapshot.outputs[0].is_default = true;
        snapshot.playback.clear();
        let draw = |extras: Extras<'_>| {
            let mut px = vec![0; 560 * 470 * 4];
            let mut c = Canvas::new(&mut px, 560, 470, 560., 470.).unwrap();
            let mut l = Layout {
                viewport: body,
                hits: Vec::new(),
                max_scroll: 0.,
            };
            audio_page(
                &mut Painter::new(),
                &mut c,
                &mut l,
                body,
                View::default(),
                extras,
            );
            assert_eq!(
                l.hits.iter().map(|(_, t)| *t).collect::<Vec<_>>(),
                [Target::AudioRefresh]
            );
            px
        };
        let unavailable = draw(Extras {
            audio_error: Some(audio::Error::Timeout),
            audio_refresh: true,
            ..Extras::default()
        });
        let ready = draw(Extras {
            audio: Some(&snapshot),
            audio_refresh: true,
            ..Extras::default()
        });
        assert_ne!(unavailable, ready);
    }

    #[test]
    fn media_many_players_have_ordered_clipped_targets_and_stable_focus_at_fractional_scale() {
        let body = Rect::new(20., 68., 520., 382.);
        let first = media::PlayerKey {
            bus_name: "org.mpris.MediaPlayer2.first".into(),
            owner: ":1.1".into(),
        };
        let mut players = vec![media::Player {
            key: first.clone(),
            can_control: true,
            state: rshell_tray_core::media_state::State {
                title: "Длинное название трека с кириллицей ".repeat(9),
                artist: "Исполнитель с очень длинной подписью ".repeat(8),
                playing: true,
                can_previous: true,
                can_pause: true,
                can_next: true,
                ..Default::default()
            },
        }];
        players.extend((1..16).map(|i| media::Player {
            key: media::PlayerKey {
                bus_name: format!("org.mpris.MediaPlayer2.fixture.{i}"),
                owner: format!(":1.{}", i + 1),
            },
            can_control: false,
            state: Default::default(),
        }));
        let snap = media::Snapshot {
            generation: 1,
            status: media::Status::Ready,
            selected: Some(first),
            players,
        };
        let draw = |w: u32, h: u32, v: View| {
            let mut px = vec![0; (w * h * 4) as usize];
            let mut c = Canvas::new(&mut px, w, h, 560., 470.).unwrap();
            let mut l = Layout {
                viewport: body,
                hits: Vec::new(),
                max_scroll: 0.,
            };
            media_page(
                &mut Painter::new(),
                &mut c,
                &mut l,
                body,
                v,
                Extras {
                    media: Some(&snap),
                    ..Extras::default()
                },
            );
            (l, px)
        };
        let (normal, normal_px) = draw(560, 470, View::default());
        let next = Target::MediaControl {
            index: 0,
            command: Command::Next,
        };
        let (focus, focus_px) = draw(
            560,
            470,
            View {
                hover: Some(next),
                focus: Some(next),
                ..View::default()
            },
        );
        let (scaled, _) = draw(700, 588, View::default());
        assert_eq!(normal.hits, focus.hits);
        assert_eq!(normal.hits, scaled.hits);
        assert_ne!(normal_px, focus_px);
        assert_eq!(
            normal
                .hits
                .iter()
                .take(3)
                .map(|(r, t)| (r.w, *t))
                .collect::<Vec<_>>(),
            [
                (
                    36.,
                    Target::MediaControl {
                        index: 0,
                        command: Command::Previous
                    }
                ),
                (
                    44.,
                    Target::MediaControl {
                        index: 0,
                        command: Command::PlayPause
                    }
                ),
                (36., next),
            ]
        );
        assert!(normal.hits.iter().take(3).all(|(r, _)| r.w == r.h));
        assert_eq!(normal.hits[3].1, Target::MediaSelect(1));
        let targets: Vec<_> = normal.hits.iter().map(|(_, target)| *target).collect();
        let last = targets.last().copied();
        assert_eq!(
            media_keyboard_scroll(&targets, last, false, 0., normal.max_scroll),
            Some(28.)
        );
        assert_eq!(
            media_keyboard_scroll(
                &targets,
                Some(Target::MediaSelect(1)),
                true,
                28.,
                normal.max_scroll
            ),
            Some(0.)
        );
        assert_eq!(
            media_keyboard_scroll(&targets, last, false, normal.max_scroll, normal.max_scroll),
            None
        );
        assert_eq!(
            media_keyboard_scroll(&targets, Some(next), false, 0., normal.max_scroll),
            None
        );

        assert!(normal.hits.iter().enumerate().all(|(i, (r, t))| {
            (!matches!(t, Target::MediaSelect(_)) || normal.viewport.intersection(*r) == *r)
                && normal.hits[i + 1..]
                    .iter()
                    .all(|(later, _)| !r.intersects(*later))
        }));
        assert!(normal.max_scroll > 0.);
        let (end, _) = draw(
            560,
            470,
            View {
                scroll: f32::MAX,
                ..View::default()
            },
        );
        assert_eq!(
            end.hits.last().map(|(_, t)| *t),
            Some(Target::MediaSelect(15))
        );
        assert!(!end.hits.iter().any(|(_, t)| *t == Target::MediaSelect(1)));
    }
}
