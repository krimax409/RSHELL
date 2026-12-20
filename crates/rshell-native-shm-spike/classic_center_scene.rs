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
        assert_eq!(a.hit(25., 81.), Some(Target::Sort(Sort::Name)));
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
}
