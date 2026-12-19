//! The taskbar: one layer-shell surface per output, along the bottom edge.
//!
//! `Bars` (one entity for the daemon) owns everything the bars show: the Hyprland
//! snapshot, the clock, notification state and the config. Each output gets a `BarView`
//! that renders it and runs its own auto-hide.
//!
//! Auto-hide: the surface keeps its 40 px but reserves no space, and while hidden its
//! input region is only the bottom `HOT_EDGE` px, so clicks pass through to windows.
//! Pushing the pointer into the edge brings the bar up over the windows; it hides back
//! once the pointer leaves and nothing holds it (the Start menu, a popup). While a real
//! fullscreen window is focused on the output (a game, a video), auto-hide is suspended
//! and the bar stays on screen: there is no edge to hit, so it must not leave.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use gpui::{
    AnyElement, App, AppContext as _, Bounds, Context, DisplayId, Entity, FontWeight, Global,
    ImageSource, MouseButton, Pixels, MouseDownEvent, Render, ScrollEvent, SharedString, Size,
    popup::{PopupAnchor, PopupConstraintAdjustment, PopupGravity, PopupOptions},
    Subscription, Window, WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind,
    WindowOptions, div, img, layer_shell::*, point, prelude::*, px, svg,
};

use crate::assets;
use crate::capture::{Feed, Live, Thumbnail};
use crate::popup::{self, Entry, Glyph};
use crate::preview;
use crate::raster;
use crate::tray::{self, TrayCmd, TrayEvent, TrayIcon, TrayItem};
use crate::hypr::{self, Snapshot};
use crate::theme::{self, MONO};
use crate::ui::{self, Shell};

pub const BAR_H: f32 = 40.;
/// The strip at the very bottom that wakes a hidden bar.
const HOT_EDGE: f32 = 2.;
/// The pointer has to rest on the edge this long: brushing past it while aiming at a
/// window's bottom row does not pop the bar.
const REVEAL_DWELL: Duration = Duration::from_millis(80);
/// How long the bar stays after the pointer leaves it.
const HIDE_DELAY: Duration = Duration::from_millis(450);
/// How long a keyboard focus jump keeps an auto-hidden bar on screen.
const PEEK_DURATION: Duration = Duration::from_millis(1600);
const TIP_DELAY: Duration = Duration::from_millis(500);
const TIP_WARM: Duration = Duration::from_millis(800);
/// The pointer rests on a taskbar icon this long before its preview card opens.
const PREVIEW_DELAY: Duration = Duration::from_millis(400);
/// Time to move from an icon to its card (or back) without the card closing.
const PREVIEW_GRACE: Duration = Duration::from_millis(250);
/// Last-seen pictures kept per bar. Each is one card-sized BGRA frame (about 290 KiB).
const PREVIEW_CACHE_MAX: usize = 12;
/// Refresh the last-seen pictures in the background this often. A hover then starts from
/// a frame from the last few seconds instead of an empty card.
const PREVIEW_WARM_INTERVAL: Duration = Duration::from_secs(5);
/// Give the bar its first Hyprland snapshot before the first warm-up.
const PREVIEW_WARM_START: Duration = Duration::from_millis(600);
/// A cached frame younger than this is treated as current; no "last seen" badge.
const PREVIEW_BADGE_AFTER: Duration = Duration::from_secs(60);
const DEFAULT_OPACITY: f32 = 0.78;
const SIDE_PAD: f32 = 28.;
const TASK_W: f32 = 44.;
const ICON: f32 = 22.;
const TRAY_ICON: f32 = 16.;
const TRAY_CELL: f32 = 28.;
const WORKSPACE_GAP: f32 = 2.;
const WORKSPACE_MORE: f32 = 16.;
const STATUS_MIN_ROOM: f32 = 130.;

/// Compact outputs reduce the middle group before the two flanks run out of
/// room. A single cell remains enough for the window drawer.
fn task_slots(width: f32) -> usize {
    if width < 750. {
        1
    } else if width < 930. {
        2
    } else if width < 1100. {
        3
    } else {
        (((width - 1300.) / TASK_W).floor().max(4.)) as usize
    }
}

fn bar_side_width(width: f32, task_count: usize) -> f32 {
    let center = 46. + TASK_W * task_count.min(task_slots(width)) as f32;
    ((width - center) * 0.5).max(0.)
}

fn tray_slots(width: f32, task_count: usize, layout_count: usize) -> usize {
    let side = bar_side_width(width, task_count);
    // Leave room for the clock, spacing/padding, notifications and layouts.
    let controls = if width < 500. { 124. } else { 196. + 38. * layout_count as f32 };
    (((side - controls) / TRAY_CELL).floor().max(1.)) as usize
}

fn workspace_tab_width(id: i64) -> f32 {
    // Match the explicit tab box below, including enough room for tracked digits.
    14. + format!("{id:02}").len() as f32 * 8.
}

struct WorkspaceLayout {
    visible: Range<usize>,
    overflow: bool,
    width: f32,
}

/// Fit a contiguous set of complete tabs around the active workspace. A more
/// button replaces each hidden run, not a crop through the last tab.
fn workspace_layout(ids: &[i64], active: i64, available: f32) -> WorkspaceLayout {
    if ids.is_empty() || available <= 0. {
        return WorkspaceLayout { visible: 0..0, overflow: false, width: 0. };
    }
    let pivot = ids.binary_search(&active).unwrap_or(0);
    let mut bounds = pivot..pivot + 1;
    let mut tabs = workspace_tab_width(ids[pivot]).min(available);
    let more = |range: &Range<usize>| {
        (usize::from(range.start > 0) + usize::from(range.end < ids.len())) as f32
            * (WORKSPACE_MORE + WORKSPACE_GAP)
    };
    let overflow = tabs + more(&bounds) <= available;
    let cost = |range: &Range<usize>, tabs: f32| tabs + if overflow { more(range) } else { 0. };
    loop {
        let left = bounds.start.checked_sub(1);
        let right = (bounds.end < ids.len()).then_some(bounds.end);
        let prefer_left = pivot - bounds.start < bounds.end - pivot;
        let candidates = if prefer_left { [left, right] } else { [right, left] };
        let next = candidates.into_iter().flatten().find_map(|index| {
            let extended = bounds.start.min(index)..bounds.end.max(index + 1);
            let width = tabs + WORKSPACE_GAP + workspace_tab_width(ids[index]);
            (cost(&extended, width) <= available).then_some((extended, width))
        });
        let Some((extended, width)) = next else { break };
        bounds = extended;
        tabs = width;
    }
    WorkspaceLayout { width: cost(&bounds, tabs), visible: bounds, overflow }
}

fn inline_tray_count(active: usize, configured_hidden: usize, slots: usize) -> usize {
    let needs_drawer = configured_hidden > 0 || active > slots;
    active.saturating_sub(configured_hidden).min(slots.saturating_sub(usize::from(needs_drawer)))
}

/// Space the Start menu overlay leaves free at the bottom, as `f32` bits. With a fixed bar
/// the exclusive zone already does it; an auto-hiding bar reserves nothing, so the menu
/// takes a bottom margin instead and the bar under it stays clickable.
static MENU_MARGIN: AtomicU32 = AtomicU32::new(0);

pub fn menu_margin() -> f32 {
    f32::from_bits(MENU_MARGIN.load(Ordering::Relaxed))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LivePreview {
    /// Live on desktop/AC, static on a laptop battery.
    Auto,
    /// Live even on battery (for testing).
    Always,
    /// Always static.
    Never,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BarConfig {
    pub autohide: bool,
    /// Ground alpha, 0.4..1.
    pub opacity: f32,
    /// Show seconds on the clock (one redraw a second instead of a minute).
    pub seconds: bool,
    /// Tray items moved to the overflow drawer, by `tray_id`. Kept by id, so they stay
    /// hidden across app restarts and reboots.
    pub tray_hidden: Vec<String>,
    /// Ask the compositor for windows scrolled off the monitor too. Needs a patched
    /// Hyprland; without it the request just times out and the last-seen frame stays.
    pub offscreen_preview: bool,
    /// Whether a hovered window gets a live stream or only a still thumbnail.
    pub live_preview: LivePreview,
}

impl Default for BarConfig {
    fn default() -> Self {
        Self {
            autohide: false,
            opacity: DEFAULT_OPACITY,
            seconds: false,
            tray_hidden: Vec::new(),
            offscreen_preview: false,
            live_preview: LivePreview::Auto,
        }
    }
}

fn config_path() -> PathBuf {
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"));
    config_home.join("rshell/bar.json")
}

impl BarConfig {
    /// `$XDG_CONFIG_HOME/rshell/bar.json`, e.g. `{"autohide": true, "opacity": 0.8}`.
    pub fn load() -> Self {
        let value: serde_json::Value = std::fs::read_to_string(config_path())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(serde_json::Value::Null);
        Self::from_value(&value)
    }

    fn from_value(value: &serde_json::Value) -> Self {
        let d = Self::default();
        Self {
            autohide: value.get("autohide").and_then(|v| v.as_bool()).unwrap_or(d.autohide),
            opacity: value
                .get("opacity")
                .and_then(|v| v.as_f64())
                .map(|o| (o as f32).clamp(0.4, 1.0))
                .unwrap_or(d.opacity),
            seconds: value.get("seconds").and_then(|v| v.as_bool()).unwrap_or(d.seconds),
            tray_hidden: value
                .get("tray_hidden")
                .and_then(|v| v.as_array())
                .map(|ids| ids.iter().filter_map(|id| id.as_str().map(str::to_string)).collect())
                .unwrap_or(d.tray_hidden),
            offscreen_preview: value.get("offscreen_preview").and_then(|v| v.as_bool()).unwrap_or(d.offscreen_preview),
            live_preview: match value.get("live_preview").and_then(|v| v.as_str()) {
                Some("always") => LivePreview::Always,
                Some("never") => LivePreview::Never,
                _ => d.live_preview,
            },
        }
    }

    /// LIVE only when the config allows it and the machine is not running from a battery.
    pub fn live_previews(&self) -> bool {
        match self.live_preview {
            LivePreview::Always => true,
            LivePreview::Never => false,
            LivePreview::Auto => !crate::power::on_battery(),
        }
    }

    fn save_autohide(autohide: bool) {
        Self::save_key("autohide", serde_json::Value::Bool(autohide));
    }

    /// Writes one key back atomically, keeping the others (including unknown keys).
    fn save_key(key: &str, new: serde_json::Value) {
        let path = config_path();
        if let Err(err) = crate::state::update_json_key(&path, key, new) {
            eprintln!("start-menu: cannot save {}: {err}", path.display());
        }
    }
}

/// Local wall-clock time, via libc (std has no time zones).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Clock {
    pub time: String,
    pub date: String,
    pub long_date: String,
}

impl Clock {
    pub fn now(seconds: bool) -> Self {
        // SAFETY: `time` and `localtime_r` only write into the buffers passed in.
        let tm = unsafe {
            let t = libc::time(std::ptr::null_mut());
            let mut tm: libc::tm = std::mem::zeroed();
            libc::localtime_r(&t, &mut tm);
            tm
        };
        const DAYS: [&str; 7] = ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"];
        const MONTHS: [&str; 12] = ["JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC"];
        let day = DAYS[tm.tm_wday.clamp(0, 6) as usize];
        let month = MONTHS[tm.tm_mon.clamp(0, 11) as usize];
        let time = if seconds {
            format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
        } else {
            format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
        };
        Self {
            time,
            date: format!("{day} · {:02} {month}", tm.tm_mday),
            long_date: format!("{day} · {:02} {month} {}", tm.tm_mday, tm.tm_year + 1900),
        }
    }

    /// Time to the next change of the displayed value.
    fn until_next(seconds: bool) -> Duration {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let period = if seconds { 1000 } else { 60_000 };
        let ms = now.as_millis() as u64 % period;
        Duration::from_millis(period - ms + 15)
    }
}

/// Runs `noctalia msg …` without waiting for it.
fn noctalia(args: &[&str]) {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    std::thread::spawn(move || {
        let _ = std::process::Command::new("noctalia")
            .env_remove("LD_LIBRARY_PATH")
            .arg("msg")
            .args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    });
}

fn noctalia_dnd() -> Option<bool> {
    let out = std::process::Command::new("noctalia")
        .env_remove("LD_LIBRARY_PATH")
        .args(["msg", "notification-dnd-status"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_lowercase();
    match text.as_str() {
        "on" | "true" | "enabled" => Some(true),
        "off" | "false" | "disabled" => Some(false),
        _ => None,
    }
}

/// What a click on a task resolves to: the app's catalog entry, if any.
fn app_for_class(catalog: &ui::Catalog, class: &str) -> Option<usize> {
    if class.is_empty() {
        return None;
    }
    let lower = class.to_lowercase();
    if let Some(&i) = catalog.by_id.get(class).or_else(|| catalog.by_id.get(&lower)) {
        return Some(i);
    }
    let apps = &catalog.apps;
    apps.iter()
        .position(|a| a.wm_class.as_deref().is_some_and(|w| w.eq_ignore_ascii_case(class)))
        .or_else(|| {
            apps.iter().position(|a| {
                let id = a.id.to_lowercase();
                id.ends_with(&format!(".{lower}")) || lower.ends_with(&format!(".{id}"))
            })
        })
        .or_else(|| {
            apps.iter().position(|a| {
                a.exec.first().and_then(|e| std::path::Path::new(e).file_name()).is_some_and(|f| f.to_string_lossy().eq_ignore_ascii_case(class))
            })
        })
        .or_else(|| apps.iter().position(|a| a.name.eq_ignore_ascii_case(class)))
}

/// A tray menu request waiting for its GetLayout reply.
struct TrayMenuPending {
    request_id: u64,
    key: String,
    parent: gpui::AnyWindowHandle,
    anchor: Bounds<Pixels>,
}

/// The daemon-wide bar state.
pub struct Bars {
    shell: Entity<Shell>,
    pub config: BarConfig,
    pub snap: Arc<Snapshot>,
    pub clock: Clock,
    /// Windows that asked for attention and have not been focused since.
    urgent: HashSet<String>,
    dnd: bool,
    /// A notification toast appeared since the notification panel was last opened.
    unread: bool,
    /// Icon file per window class; `None` once looked up and not found.
    icons: HashMap<String, Option<PathBuf>>,
    /// The catalog's app name per window class, for monograms and the status line.
    names: HashMap<String, String>,
    icons_pending: HashSet<String>,
    windows: Vec<(DisplayId, WindowHandle<BarView>)>,
    opening_windows: Vec<DisplayId>,
    /// Bumped when `seconds` changes, so an old tick loop sleeping until the next minute
    /// exits and a new one starts at once.
    clock_gen: u64,
    menu_open: bool,
    /// Keyboard focus jumps keep the bar up until this instant.
    peek_until: Option<Instant>,
    /// Bumped on every peek so an older expiry timer cannot hide a newer peek.
    peek_gen: u64,
    /// Open popup menus; the bar stays up while any is open.
    holds: usize,
    tray: Vec<TrayItem>,
    tray_tx: Option<futures::channel::mpsc::UnboundedSender<TrayCmd>>,
    /// Monotonic request id for tray menu requests (OpenMenu and Activate fallback).
    tray_request_id: u64,
    /// The tray menu asked for, with where to open it.
    tray_menu: Option<TrayMenuPending>,
    /// The overflow drawer of hidden tray icons is open.
    drawer_open: bool,
    /// Window thumbnails, on its own Wayland connection.
    capture: crate::capture::Capture,
    _subscriptions: Vec<Subscription>,
}

struct BarsGlobal(Entity<Bars>);
impl Global for BarsGlobal {}

fn global_bars(cx: &App) -> Option<Entity<Bars>> {
    cx.try_global::<BarsGlobal>().map(|g| g.0.clone())
}

/// Called by the Start menu when it opens or starts closing.
pub fn menu_state_changed(open: bool, cx: &mut App) {
    let Some(bars) = global_bars(cx) else { return };
    bars.update(cx, |b, cx| {
        if open {
            // One menu at a time: the Start menu is opened from a key binding, not from
            // the bar, so a bar popup would stay above it (top layer), keep grabbing
            // clicks and hold the bar up. A tray reply in flight must not reopen one.
            b.tray_menu = None;
        }
        if b.menu_open != open {
            b.menu_open = open;
            cx.notify();
        }
    });
    if open {
        popup::close_all(cx);
    }
}

/// Reveals an auto-hidden bar for `PEEK_DURATION` (the `peek` command).
pub fn peek(cx: &mut App) {
    let Some(bars) = global_bars(cx) else { return };
    // The intent listener issues peek only after continuous dwell and model readiness.
    if research_edge_blocks_visibility() {
        RESEARCH_INTENT_RELEASED.store(true, Ordering::Relaxed);
    }
    let deadline = Instant::now() + PEEK_DURATION;
    let generation = bars.update(cx, |b, cx| {
        b.peek_until = Some(deadline);
        b.peek_gen += 1;
        cx.notify();
        b.peek_gen
    });
    let weak = bars.downgrade();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(PEEK_DURATION).await;
        let _ = weak.update(cx, |b, cx| {
            if b.peek_gen == generation {
                b.peek_until = None;
                cx.notify();
            }
        });
    })
    .detach();
}

/// Re-reads bar.json (the `reload` command).
pub fn reload_config(cx: &mut App) {
    if let Some(bars) = global_bars(cx) {
        bars.update(cx, |b, cx| b.set_config(BarConfig::load(), cx));
    }
}

/// One on-demand diagnostics record after benchmark sampling. No IDs or pixel
/// contents are emitted, and neither cache age nor view invalidation changes.
#[cfg(feature = "residency-diagnostics")]
pub(crate) fn trace_preview_cache(cx: &mut App) {
    let Some(bars) = global_bars(cx) else { return };
    let windows = bars.read(cx).windows.clone();
    let mut raw_count = 0;
    let mut raw_bytes = 0;
    let mut raw_capacity_bytes = 0;
    let mut packed_count = 0;
    let mut packed_bytes = 0;
    let mut sampled_windows = 0;
    let mut shown_windows = 0;
    for (_, window) in &windows {
        let _ = window.update(cx, |bar, _, _| {
            sampled_windows += 1;
            shown_windows += usize::from(bar.shown);
            for entry in bar.preview_cache.values() {
                match &entry.thumb {
                    CachedThumbnail::Raw(thumb) => {
                        raw_count += 1;
                        raw_bytes += thumb.bgra.len();
                        raw_capacity_bytes += thumb.bgra.capacity();
                    }
                    CachedThumbnail::Packed(bytes) => {
                        packed_count += 1;
                        packed_bytes += bytes.len();
                    }
                }
            }
        });
    }
    eprintln!(
        "rshell-preview-cache-snapshot: {}",
        serde_json::json!({
            "windows": windows.len(),
            "sampled_windows": sampled_windows,
            "shown_windows": shown_windows,
            "raw_count": raw_count,
            "raw_bytes": raw_bytes,
            "raw_capacity_bytes": raw_capacity_bytes,
            "packed_count": packed_count,
            "packed_bytes": packed_bytes,
        })
    );
}

/// Starts the bars on every output and everything that feeds them.
pub fn start(shell: &Entity<Shell>, cx: &mut App) {
    theme::load_fonts(cx);
    let config = BarConfig::load();
    MENU_MARGIN.store((if config.autohide { BAR_H } else { 0. }).to_bits(), Ordering::Relaxed);
    let shell = shell.clone();
    let bars = cx.new(|cx| {
        let displays = cx.observe_displays(|_, cx| {
            if let Some(bars) = global_bars(cx) {
                sync_windows(&bars, cx);
            }
        });
        // The catalog arrives after start and is refreshed in the background: retry
        // classes that had no icon.
        let catalog = cx.observe(&shell, |b: &mut Bars, _, cx| {
            b.icons.retain(|_, v| v.is_some());
            b.resolve_icons(cx);
            // Catalog icons are resolved synchronously; repaint with them now rather than
            // on the next Hyprland event or clock tick.
            cx.notify();
        });
        Bars {
            clock: Clock::now(config.seconds),
            shell: shell.clone(),
            config,
            snap: Arc::new(Snapshot::default()),
            urgent: HashSet::new(),
            dnd: false,
            unread: false,
            icons: HashMap::new(),
            names: HashMap::new(),
            icons_pending: HashSet::new(),
            windows: Vec::new(),
            opening_windows: Vec::new(),
            clock_gen: 0,
            menu_open: false,
            peek_until: None,
            peek_gen: 0,
            holds: 0,
            tray: Vec::new(),
            tray_tx: None,
            tray_request_id: 0,
            tray_menu: None,
            drawer_open: false,
            capture: crate::capture::Capture::start(),
            _subscriptions: vec![displays, catalog],
        }
    });
    cx.set_global(BarsGlobal(bars.clone()));
    sync_windows(&bars, cx);
    follow_hyprland(&bars, cx);
    follow_tray(&bars, cx);
    let generation = bars.read(cx).clock_gen;
    tick_clock(bars.downgrade(), generation, cx);
    refresh_dnd(&bars, cx);
}

fn tick_clock(bars: gpui::WeakEntity<Bars>, generation: u64, cx: &mut App) {
    cx.spawn(async move |cx| {
        loop {
            let Some((seconds, current)) = bars.read_with(cx, |b, _| (b.config.seconds, b.clock_gen)).ok() else { return };
            if current != generation {
                return;
            }
            cx.background_executor().timer(Clock::until_next(seconds)).await;
            let alive = bars.update(cx, |b, cx| {
                if b.clock_gen != generation {
                    return false;
                }
                let clock = Clock::now(b.config.seconds);
                if clock != b.clock {
                    b.clock = clock;
                    cx.notify();
                }
                true
            });
            if !matches!(alive, Ok(true)) {
                return;
            }
        }
    })
    .detach();
}

fn refresh_dnd(bars: &Entity<Bars>, cx: &mut App) {
    let bars = bars.downgrade();
    let task = cx.background_spawn(async move { noctalia_dnd() });
    cx.spawn(async move |cx| {
        if let Some(dnd) = task.await {
            let _ = bars.update(cx, |b, cx| {
                if b.dnd != dnd {
                    b.dnd = dnd;
                    cx.notify();
                }
            });
        }
    })
    .detach();
}

/// After a toggle command, poll the local Noctalia state a few times and commit only a
/// confirmed answer instead of optimistically flipping the indicator.
fn refresh_dnd_after_toggle(bars: &Entity<Bars>, cx: &mut App) {
    let bars = bars.downgrade();
    cx.spawn(async move |cx| {
        for _ in 0..6 {
            let task = cx.background_spawn(async { noctalia_dnd() });
            if let Some(dnd) = task.await {
                let _ = bars.update(cx, |b, cx| {
                    if b.dnd != dnd {
                        b.dnd = dnd;
                        cx.notify();
                    }
                });
                return;
            }
            cx.background_executor().timer(Duration::from_millis(150)).await;
        }
    })
    .detach();
}

/// Takes snapshots after bursts of Hyprland events.
fn follow_hyprland(bars: &Entity<Bars>, cx: &mut App) {
    let (tx, mut rx) = futures::channel::mpsc::unbounded();
    hypr::watch(tx);
    let weak = bars.downgrade();
    cx.spawn(async move |cx| {
        let mut first = true;
        loop {
            let mut layers = false;
            let mut toast = false;
            if !first {
                let Some(event) = rx.next().await else { return };
                // Coalesce the burst that one action produces (focus + workspace + …).
                cx.background_executor().timer(Duration::from_millis(25)).await;
                let mut events = vec![event];
                while let Ok(e) = rx.try_recv() {
                    events.push(e);
                }
                let mut urgent = Vec::new();
                for e in events {
                    match e {
                        hypr::Event::Urgent(addr) => urgent.push(addr),
                        hypr::Event::Layer { namespace, open } => {
                            layers |= namespace.starts_with("noctalia");
                            toast |= open && namespace == "noctalia-notification";
                        }
                        hypr::Event::Layout(_) | hypr::Event::Changed => {}
                    }
                }
                if !urgent.is_empty() || toast {
                    let _ = weak.update(cx, |b, cx| {
                        b.urgent.extend(urgent);
                        b.unread |= toast && !b.dnd;
                        cx.notify();
                    });
                }
            }
            first = false;
            let snap = cx.background_spawn(async { Snapshot::try_take() }).await;
            let alive = weak.update(cx, |b, cx| {
                if layers && let Some(bars) = global_bars(cx) {
                    refresh_dnd(&bars, cx);
                }
                let Some(snap) = snap else { return };
                if b.snap.active_window != snap.active_window {
                    // A click into a window: menus go, like anywhere else.
                    popup::close_all(cx);
                }
                if *b.snap != snap {
                    b.urgent.retain(|a| a != &snap.active_window && snap.clients.iter().any(|c| &c.address == a));
                    b.snap = Arc::new(snap);
                    b.resolve_icons(cx);
                    cx.notify();
                }
            });
            if alive.is_err() {
                return;
            }
        }
    })
    .detach();
}

/// A tray icon as something `img` can draw `logical` px square (see `raster`).
fn tray_image(icon: &TrayIcon, logical: f32) -> Option<ImageSource> {
    match icon {
        TrayIcon::None => None,
        TrayIcon::Path(path) => Some(raster::file(path.clone(), logical)),
        TrayIcon::Pixmap(pixels) => Some(raster::pixmap(pixels.clone(), logical)),
    }
}

/// Drops the rasterized copies of an icon that is no longer shown.
fn forget_icon(icon: &TrayIcon, cx: &mut App) {
    match icon {
        TrayIcon::None => {}
        TrayIcon::Path(path) => raster::forget_file(path, cx),
        TrayIcon::Pixmap(pixels) => raster::forget_pixmap(pixels, cx),
    }
}

/// Builds a popup menu from a DBusMenu level; submenus open as nested popups.
fn tray_entries(
    key: &str,
    request_id: u64,
    nodes: &[tray::MenuNode],
    tx: &futures::channel::mpsc::UnboundedSender<TrayCmd>,
) -> Vec<Entry> {
    let mut entries = Vec::new();
    for node in nodes.iter().filter(|n| n.visible) {
        if node.separator {
            if !matches!(entries.last(), None | Some(Entry::Separator)) {
                entries.push(Entry::Separator);
            }
            continue;
        }
        let (k, id, t) = (key.to_string(), node.id, tx.clone());
        let mut entry = Entry::item(node.label.clone(), move |_, _| {
            let _ = t.unbounded_send(TrayCmd::MenuClicked { request_id, key: k.clone(), id });
        })
        .enabled(node.enabled)
        .with_check(node.toggle.map(|(_, on)| on));
        if let Some(img) = tray_image(&node.icon, popup::GLYPH) {
            entry = entry.with_glyph(Glyph::Image(img));
        }
        if !node.children.is_empty() {
            let (k, children, t, title) = (key.to_string(), node.children.clone(), tx.clone(), node.label.clone());
            if let Entry::Item { submenu, .. } = &mut entry {
                *submenu = Some(std::rc::Rc::new(move || popup::Menu {
                    title: truncate(&title, 18),
                    tag: format!("{:02}", children.iter().filter(|c| c.visible && !c.separator).count()),
                    entries: tray_entries(&k, request_id, &children, &t),
                }));
            }
        }
        entries.push(entry);
    }
    while matches!(entries.last(), Some(Entry::Separator)) {
        entries.pop();
    }
    entries
}

/// Runs the StatusNotifierItem host and keeps the tray list current.
fn follow_tray(bars: &Entity<Bars>, cx: &mut App) {
    let (tx, mut rx) = futures::channel::mpsc::unbounded();
    let cmd = tray::spawn(tx);
    bars.update(cx, |b, _| b.tray_tx = Some(cmd));
    let weak = bars.downgrade();
    cx.spawn(async move |cx| {
        while let Some(event) = rx.next().await {
            let alive = weak.update(cx, |b, cx| match event {
                TrayEvent::Items(items) => {
                    let mut old = std::mem::take(&mut b.tray);
                    b.tray = items
                        .into_iter()
                        .map(|mut item| {
                            // An unchanged icon keeps its old buffer: the buffer is the key of
                            // its rasterized copy.
                            if let Some(i) = old.iter().position(|o| o.key == item.key && same_icon(&o.icon, &item.icon)) {
                                item.icon = old.swap_remove(i).icon;
                            }
                            item
                        })
                        .collect();
                    // A path can be shared (the same theme icon in two items); keep it while
                    // anything still shows it.
                    for gone in old.iter().filter(|o| !b.tray.iter().any(|n| same_raster(&n.icon, &o.icon))) {
                        forget_icon(&gone.icon, cx);
                    }
                    cx.notify();
                }
                TrayEvent::Menu { request_id, key, root } => {
                    // Leave a newer request alone: replies can arrive out of order, and the
                    // stale one must not consume the pending request of the newer one.
                    let Some(pending) = b.tray_menu.as_ref() else { return };
                    if pending.request_id != request_id || pending.key.as_str() != key.as_str() {
                        return;
                    }
                    let Some(tx) = b.tray_tx.clone() else { return };
                    let mut entries = tray_entries(&key, request_id, &root.children, &tx);
                    // Ours, after the app's own entries: hide the icon or bring it back.
                    if let Some(item) = b.tray.iter().find(|i| i.key == key) {
                        let (id, hidden, model) = (tray_id(item), b.is_tray_hidden(item), cx.entity());
                        let (label, glyph) = if hidden { ("Show on the bar", assets::PIN) } else { ("Move to hidden icons", assets::UNPIN) };
                        if !entries.is_empty() {
                            entries.push(Entry::Separator);
                        }
                        entries.push(
                            Entry::item(label, move |_, cx| model.update(cx, |b, cx| b.set_tray_hidden(&id, !hidden, cx)))
                                .with_glyph(Glyph::Svg(glyph)),
                        );
                    }
                    if entries.is_empty() {
                        if b.tray_menu.as_ref().is_some_and(|p| p.request_id == request_id && p.key.as_str() == key.as_str()) {
                            b.tray_menu = None;
                        }
                        return;
                    }
                    let title = b.tray.iter().find(|i| i.key == key).map(tray_name).unwrap_or_default();
                    let menu = popup::Menu { title: "Tray".into(), tag: truncate(&title, 18), entries };
                    let model = cx.entity();
                    let bars = cx.weak_entity();
                    let defer_key = key.clone();
                    cx.defer(move |cx| {
                        // Re-check after the defer hop: the Start menu may have opened, a
                        // newer tray request may have replaced this one, or it may have
                        // been cleared while the reply was in flight.
                        let Some((key, parent, anchor, request_id)) = bars
                            .update(cx, |b, _| {
                                if b.menu_open {
                                    return None;
                                }
                                let pending = b.tray_menu.as_ref()?;
                                if pending.request_id != request_id || pending.key.as_str() != defer_key.as_str() {
                                    return None;
                                }
                                let pending = b.tray_menu.take()?;
                                Some((pending.key, pending.parent, pending.anchor, pending.request_id))
                            })
                            .ok()
                            .flatten()
                        else {
                            return;
                        };
                        let keep_up = hold(&model);
                        let opened_tx = tx.clone();
                        let opened_key = key.clone();
                        let opened: popup::Notify = std::rc::Rc::new(move |_cx| {
                            let _ = opened_tx.unbounded_send(TrayCmd::MenuOpened { request_id, key: opened_key.clone() });
                        });
                        let closed_tx = tx;
                        let closed_key = key;
                        let closed: popup::Notify = std::rc::Rc::new(move |_cx| {
                            let _ = closed_tx.unbounded_send(TrayCmd::MenuClosed { request_id, key: closed_key.clone() });
                        });
                        popup::open_root_menu(parent, anchor, menu, keep_up, opened, closed, cx);
                    });
                }
            });
            if alive.is_err() {
                return;
            }
        }
    })
    .detach();
}

fn same_icon(a: &TrayIcon, b: &TrayIcon) -> bool {
    match (a, b) {
        (TrayIcon::None, TrayIcon::None) => true,
        (TrayIcon::Path(x), TrayIcon::Path(y)) => x == y,
        (TrayIcon::Pixmap(x), TrayIcon::Pixmap(y)) => Arc::ptr_eq(x, y) || x == y,
        _ => false,
    }
}

/// Whether two icons share one rasterized copy: the same file or the same buffer.
fn same_raster(a: &TrayIcon, b: &TrayIcon) -> bool {
    match (a, b) {
        (TrayIcon::Path(x), TrayIcon::Path(y)) => x == y,
        (TrayIcon::Pixmap(x), TrayIcon::Pixmap(y)) => Arc::ptr_eq(x, y),
        _ => false,
    }
}

/// What `tray_hidden` remembers an item by: its SNI `Id`, stable across restarts (the bus
/// name is not), else its title.
fn tray_id(item: &TrayItem) -> String {
    if item.id.trim().is_empty() { item.title.clone() } else { item.id.clone() }
}

/// The window and a point anchor under the pointer, for a popup above it.
fn pointer_anchor(window: &Window) -> (gpui::AnyWindowHandle, Bounds<Pixels>) {
    let x = window.mouse_position().x;
    (window.window_handle(), Bounds { origin: point(x, px(0.)), size: Size::new(px(1.), px(1.)) })
}

fn tray_name(item: &TrayItem) -> String {
    if !item.title.trim().is_empty() {
        return item.title.clone();
    }
    // Electron leaves the title empty and names the item "<App>_status_icon_<n>".
    let id = item.id.trim();
    let id = id.rsplit_once("_status_icon_").filter(|(_, n)| n.chars().all(|c| c.is_ascii_digit())).map_or(id, |(app, _)| app);
    if id.is_empty() { "App".into() } else { id.to_string() }
}

/// Opens a bar on every output that has none and closes bars of removed outputs.
fn sync_windows(bars: &Entity<Bars>, cx: &mut App) {
    let displays = cx.displays();
    let ids: Vec<DisplayId> = displays.iter().map(|d| d.id()).collect();
    let stale: Vec<WindowHandle<BarView>> = bars.update(cx, |b, cx| {
        let (keep, stale): (Vec<_>, Vec<_>) = b.windows.drain(..).partition(|(id, _)| ids.contains(id));
        b.windows = keep;
        // A position-only layout change also needs to refresh existing bars.
        cx.notify();
        stale.into_iter().map(|(_, w)| w).collect()
    });
    for w in stale {
        let _ = w.update(cx, |_, window, _| window.remove_window());
    }
    let open: Vec<DisplayId> = {
        let bars = bars.read(cx);
        bars.windows.iter().map(|(id, _)| *id).chain(bars.opening_windows.iter().copied()).collect()
    };
    let autohide = bars.read(cx).config.autohide;
    for display in displays {
        let id = display.id();
        if open.contains(&id) {
            continue;
        }
        bars.update(cx, |b, _| b.opening_windows.push(id));
        let options = WindowOptions {
            titlebar: None,
            // Width 0 with left and right anchors: the compositor makes it output-wide.
            window_bounds: Some(WindowBounds::Windowed(Bounds { origin: point(px(0.), px(0.)), size: Size::new(px(0.), px(BAR_H)) })),
            app_id: Some("rshell-bar".into()),
            window_background: WindowBackgroundAppearance::Transparent,
            kind: WindowKind::LayerShell(LayerShellOptions {
                namespace: "rshell-bar".into(),
                layer: Layer::Top,
                anchor: Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
                exclusive_zone: Some(px(if autohide { 0. } else { BAR_H })),
                keyboard_interactivity: KeyboardInteractivity::None,
                ..Default::default()
            }),
            display_id: Some(id),
            focus: false,
            show: true,
            is_resizable: false,
            ..Default::default()
        };
        let model = bars.clone();
        let task = cx.open_window(options, move |window, cx| {
            cx.new(|cx| BarView::new(model, id, window, cx))
        });
        let bars = bars.clone();
        cx.spawn(async move |cx| {
            let result = task.await;
            bars.update(cx, |b, cx| {
                b.opening_windows.retain(|pending| *pending != id);
                match result {
                    Ok(handle) if cx.displays().iter().any(|d| d.id() == id) => {
                        b.windows.push((id, handle));
                    }
                    Ok(handle) => {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    }
                    Err(err) => eprintln!("start-menu: cannot open the bar: {err:#}"),
                }
            });
        })
        .detach();
    }
}

/// Keeps the bars up while a popup menu is open.
fn hold(model: &Entity<Bars>) -> popup::Hold {
    let model = model.downgrade();
    std::rc::Rc::new(move |on: bool, cx: &mut App| {
        let _ = model.update(cx, |b, cx| {
            b.holds = if on { b.holds + 1 } else { b.holds.saturating_sub(1) };
            cx.notify();
        });
    })
}

// Research-only rendezvous: the transparent edge can keep input until
// the worker has laid out a real workspace/task snapshot and all fixture SNI
// items. No clock-based guess, no forwarding pointer serials to the worker.
fn research_edge_marker() -> Option<&'static PathBuf> {
    use std::sync::OnceLock;
    static MARKER: OnceLock<Option<PathBuf>> = OnceLock::new();
    MARKER.get_or_init(|| {
        if std::env::var("GITHUB_ACTIONS").as_deref() != Ok("true")
            || std::env::var("RUNNER_ENVIRONMENT").as_deref() != Ok("github-hosted")
            || std::env::var_os("RSHELL_EDGE_TEST_GUARDED").is_none()
        {
            return None;
        }
        let lab = PathBuf::from(std::env::var_os("RSHELL_LAB_DIR")?);
        let runtime = lab.join("r");
        if lab.parent() != Some(std::path::Path::new("/tmp"))
            || !lab.file_name().and_then(|x| x.to_str()).is_some_and(|x| x.starts_with("rs-ui-"))
            || std::env::var_os("XDG_RUNTIME_DIR").as_deref() != Some(runtime.as_os_str())
        {
            return None;
        }
        Some(runtime.join("edge-worker-ready"))
    }).as_ref()
}

static RESEARCH_INTENT_RELEASED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn research_edge_blocks_visibility() -> bool {
    static INTENT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *INTENT.get_or_init(|| research_edge_marker().is_some()
        && std::env::var_os("RSHELL_EDGE_TEST_INTENT").is_some())
        && !RESEARCH_INTENT_RELEASED.load(Ordering::Relaxed)
}

fn research_edge_snapshot_ready(model: &Bars) {
    use std::sync::Once;
    static WRITTEN: Once = Once::new();
    let Some(marker) = research_edge_marker() else { return };
    // These are benchmark predicates, not general production readiness rules.
    if !model.snap.monitors.is_empty() && model.tray.len() == 8 {
        WRITTEN.call_once(|| {
            if let Err(err) = std::fs::OpenOptions::new().create_new(true).write(true).open(marker) {
                eprintln!("rshell-edge: ready marker failed: {err}");
            }
        });
    }
}

impl Bars {
    fn set_config(&mut self, config: BarConfig, cx: &mut Context<Self>) {
        if config == self.config {
            return;
        }
        let seconds_changed = config.seconds != self.config.seconds;
        MENU_MARGIN.store((if config.autohide { BAR_H } else { 0. }).to_bits(), Ordering::Relaxed);
        self.clock = Clock::now(config.seconds);
        self.config = config;
        if seconds_changed {
            // The running loop may be asleep until the next minute: restart it now.
            self.clock_gen = self.clock_gen.wrapping_add(1);
            tick_clock(cx.weak_entity(), self.clock_gen, cx);
        }
        cx.notify();
    }

    /// Moves a tray icon into the overflow drawer or back onto the bar, and saves it.
    fn set_tray_hidden(&mut self, id: &str, hidden: bool, cx: &mut Context<Self>) {
        let mut config = self.config.clone();
        config.tray_hidden.retain(|h| h != id);
        if hidden {
            config.tray_hidden.push(id.to_string());
        }
        BarConfig::save_key("tray_hidden", serde_json::json!(config.tray_hidden));
        self.set_config(config, cx);
    }

    fn is_tray_hidden(&self, item: &TrayItem) -> bool {
        self.config.tray_hidden.contains(&tray_id(item))
    }

    fn send_tray(&self, cmd: TrayCmd) {
        if let Some(tx) = &self.tray_tx {
            let _ = tx.unbounded_send(cmd);
        }
    }

    /// Next request id for a tray menu request (or an Activate that may fall back to one).
    fn next_tray_request_id(&mut self) -> u64 {
        self.tray_request_id += 1;
        self.tray_request_id
    }

    /// Asks an item for its menu; it opens at `anchor` in `parent` when the reply comes.
    fn request_tray_menu(&mut self, key: &str, parent: gpui::AnyWindowHandle, anchor: Bounds<Pixels>) {
        let request_id = self.next_tray_request_id();
        self.tray_menu = Some(TrayMenuPending { request_id, key: key.to_string(), parent, anchor });
        self.send_tray(TrayCmd::OpenMenu { request_id, key: key.to_string() });
    }

    /// A left click: `Activate`, or the menu for an `ItemIsMenu` item. The backend answers
    /// a failed `Activate` with the menu, so its place is set up front.
    fn tray_click(&mut self, key: &str, is_menu: bool, parent: gpui::AnyWindowHandle, anchor: Bounds<Pixels>) {
        if is_menu {
            self.request_tray_menu(key, parent, anchor);
        } else {
            let request_id = self.next_tray_request_id();
            self.tray_menu = Some(TrayMenuPending { request_id, key: key.to_string(), parent, anchor });
            self.send_tray(TrayCmd::Activate { request_id, key: key.to_string(), x: 0, y: 0 });
        }
    }

    pub fn toggle_autohide(&mut self, cx: &mut Context<Self>) {
        let mut config = self.config.clone();
        config.autohide = !config.autohide;
        BarConfig::save_autohide(config.autohide);
        self.set_config(config, cx);
    }

    /// The app's display name for a window class: the catalog name, else the class.
    fn name<'a>(&'a self, class: &'a str) -> &'a str {
        self.names.get(class).map(String::as_str).unwrap_or_else(|| class.rsplit('.').next().unwrap_or(class))
    }

    fn icon(&self, class: &str) -> Option<&PathBuf> {
        self.icons.get(class).and_then(|p| p.as_ref())
    }

    /// Finds icons for new window classes: the catalog first, then the icon theme by
    /// class name on a background thread.
    fn resolve_icons(&mut self, cx: &mut Context<Self>) {
        let catalog = self.shell.read(cx).catalog();
        let mut missing = Vec::new();
        for client in &self.snap.clients {
            let class = if client.class.is_empty() { &client.initial_class } else { &client.class };
            if self.icons.contains_key(class) || self.icons_pending.contains(class) {
                continue;
            }
            let app = app_for_class(&catalog, class);
            if let Some(i) = app {
                self.names.insert(class.clone(), catalog.apps[i].name.clone());
            }
            let found = app.and_then(|i| catalog.apps[i].icon_path.clone());
            if found.is_some() || catalog.apps.is_empty() {
                if found.is_some() {
                    self.icons.insert(class.clone(), found);
                }
            } else {
                self.icons_pending.insert(class.clone());
                missing.push(class.clone());
            }
        }
        if missing.is_empty() {
            return;
        }
        let task = cx.background_spawn(async move {
            let mut names: Vec<String> = Vec::new();
            for class in &missing {
                names.push(class.clone());
                names.push(class.to_lowercase());
                if let Some(last) = class.rsplit('.').next() {
                    names.push(last.to_lowercase());
                }
            }
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            let found = crate::icons::resolve_themed(&refs);
            missing
                .into_iter()
                .map(|class| {
                    let path = found
                        .get(&class)
                        .or_else(|| found.get(&class.to_lowercase()))
                        .or_else(|| class.rsplit('.').next().and_then(|l| found.get(&l.to_lowercase())))
                        .cloned();
                    (class, path)
                })
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let results = task.await;
            let _ = this.update(cx, |b, cx| {
                for (class, path) in results {
                    b.icons_pending.remove(&class);
                    b.icons.insert(class, path);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn launch_class(&self, class: &str, cx: &App) {
        let catalog = self.shell.read(cx).catalog();
        if let Some(i) = app_for_class(&catalog, class) {
            crate::apps::launch(&catalog.apps[i]);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Input {
    Full,
    Edge,
    Disabled,
}

impl Input {
    fn region(self, size: Size<Pixels>) -> Option<Bounds<Pixels>> {
        if size.width <= px(0.) || size.height <= px(0.) || size.height > px(BAR_H) {
            return None;
        }
        let height = match self {
            Self::Full => size.height,
            Self::Edge => px(HOT_EDGE).min(size.height),
            Self::Disabled => return None,
        };
        Some(Bounds {
            origin: point(px(0.), size.height - height),
            size: Size::new(size.width, height),
        })
    }
}

/// Whether the bar is on screen. A permanent bar and a focused fullscreen window keep
/// it up; otherwise auto-hide waits for the pointer edge or something holding it (the
/// Start menu, a popup, a card).
fn bar_shown(autohide: bool, fullscreen: bool, armed: bool, held: bool) -> bool {
    fullscreen || !autohide || armed || held
}

/// Anchor position for things attached to the bar even while it is tucked away.
fn bar_offset(shown: bool) -> f32 {
    if shown { 0. } else { BAR_H }
}

pub struct BarView {
    model: Entity<Bars>,
    display_id: DisplayId,
    /// A short-lived wheel target, independent of Hyprland’s authoritative snapshot.
    wheel_target: Option<(String, Instant)>,
    /// Whether the panel is on screen, not tucked below the bottom edge.
    shown: bool,
    hovered: bool,
    /// Bumped on every hover change, so stale dwell and hide timers do nothing.
    hover_gen: u64,
    /// The pointer dwelt on the hot edge long enough.
    armed: bool,
    /// The input region last set, with the surface size it was computed for.
    input: Option<(Input, Size<Pixels>)>,
    /// Exclusive zone currently set, to follow config changes.
    zone: Option<bool>,
    tip: Option<gpui::WindowHandle<popup::Tip>>,
    tip_gen: u64,
    /// When the last tooltip went away: the next one within `TIP_WARM` shows at once.
    tip_closed: Option<Instant>,
    /// The overflow drawer was open when the current press began.
    drawer_was_open: bool,
    preview: Option<gpui::WindowHandle<crate::preview::Preview>>,
    /// The card's entity, to hand it a thumbnail after the window opened.
    preview_card: Option<Entity<crate::preview::Preview>>,
    /// Bumped whenever the card opens or closes, so stale open and close timers stop.
    preview_gen: u64,
    /// The pointer is on a taskbar icon or on the card: the card must stay open.
    preview_held: bool,
    /// The window the current card belongs to.
    preview_address: Option<String>,
    /// The taskbar icon the pointer is on: GPUI can report the old cell's leave after
    /// the new cell's enter, and that stale leave must not close the new card or tip.
    hovered_task: Option<String>,
    /// Last good picture per window. Hyprland does not paint a window that is fully
    /// off-screen, so there is nothing fresh to copy; this keeps its last seen frame.
    preview_cache: HashMap<String, CachedPreview>,
    /// The live capture stream for the hovered taskbar icon, while a live card is wanted.
    live: Option<Live>,
    live_address: Option<String>,
    live_gen: u64,
    /// Window scale factor; background captures are sized for it.
    scale: f32,
}

#[derive(Clone)]
struct CachedPreview {
    thumb: CachedThumbnail,
    at: Instant,
}

#[derive(Clone)]
enum CachedThumbnail {
    Raw(Thumbnail),
    Packed(Arc<[u8]>),
}

impl CachedThumbnail {
    fn pack(thumb: Thumbnail) -> Self {
        let bytes = thumb.bgra.len();
        if (64 * 1024..=2 * 1024 * 1024).contains(&bytes)
            && let Ok(encoded) = qoi::encode_to_vec(thumb.bgra.as_slice(), thumb.width, thumb.height)
            && encoded.len() <= bytes / 2
        {
            return Self::Packed(encoded.into_boxed_slice().into());
        }
        Self::Raw(thumb)
    }

    fn unpack(&self) -> Option<Thumbnail> {
        match self {
            Self::Raw(thumb) => Some(thumb.clone()),
            Self::Packed(bytes) => {
                let (header, pixels) = qoi::decode_to_vec(bytes.as_ref()).ok()?;
                Some(Thumbnail { width: header.width, height: header.height, bgra: Arc::new(pixels) })
            }
        }
    }
}

fn compact_hidden_previews() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("RSHELL_HIDDEN_BAR_MODE").as_deref() == Ok("hybrid"))
}

impl BarView {
    fn new(model: Entity<Bars>, display_id: DisplayId, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&model, |view: &mut BarView, model: Entity<Bars>, cx| {
            // The Start menu opens above the bar: a tooltip left over from hovering a
            // task would stay on screen. A fullscreen window or a vanished task closes
            // the preview card and stops its live stream.
            let (menu_open, invalid) = {
                let m = model.read(cx);
                let snap = &m.snap;
                let monitor = view.monitor(snap, cx);
                let fullscreen = monitor.is_some_and(|monitor| snap.fullscreen_on(monitor));
                let address_gone = view.preview_address.as_deref().is_some_and(|address| {
                    !snap.clients.iter().any(|c| c.address.as_str() == address && task_on_bar(c, monitor))
                });
                (m.menu_open, m.menu_open || fullscreen || address_gone)
            };
            if menu_open || invalid {
                view.close_tip(cx);
            }
            if invalid {
                view.close_preview(cx);
            }
            cx.notify();
        })
        .detach();
        let autohide = model.read(cx).config.autohide;
        let mut view = Self {
            model,
            display_id,
            wheel_target: None,
            shown: !autohide,
            hovered: false,
            hover_gen: 0,
            armed: false,
            input: None,
            zone: None,
            tip: None,
            tip_gen: 0,
            tip_closed: None,
            drawer_was_open: false,
            preview: None,
            preview_card: None,
            preview_gen: 0,
            preview_held: false,
            preview_address: None,
            hovered_task: None,
            preview_cache: HashMap::new(),
            live: None,
            live_address: None,
            live_gen: 0,
            scale: window.scale_factor().max(0.1),
        };
        view.warm_previews(cx);
        view
    }

    /// Keeps the last-seen picture of every visible window on this monitor fresh. The
    /// pointer has only `PREVIEW_DELAY` to spare before the card opens; a cached frame
    /// from this loop fills that gap until the fresh capture arrives.
    fn warm_previews(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut delay = PREVIEW_WARM_START;
            loop {
                cx.background_executor().timer(delay).await;
                delay = PREVIEW_WARM_INTERVAL;
                let targets = match this.update(cx, |view, cx| {
                    if view.preview.is_some() || view.live.is_some() {
                        return None;
                    }
                    let model = view.model.read(cx);
                    if model.menu_open || !model.config.live_previews() {
                        return None;
                    }
                    let snap = &model.snap;
                    let monitor = view.monitor(snap, cx)?;
                    if snap.fullscreen_on(monitor) {
                        return None;
                    }
                    let max = (
                        (preview::IMAGE_W * view.scale).round().max(1.) as u32,
                        (preview::IMAGE_H * view.scale).round().max(1.) as u32,
                    );
                    // Off-screen capture needs the local Hyprland patch, which is what
                    // `offscreen_preview` opts into; then those windows can be warmed too.
                    let include_offscreen = model.config.offscreen_preview;
                    let ids: Vec<String> = snap
                        .clients
                        .iter()
                        .filter(|c| c.monitor == monitor.id && c.workspace.id == monitor.active_workspace.id)
                        .filter(|c| !c.stable_id.is_empty())
                        .filter(|c| include_offscreen || window_on_monitor(c, monitor))
                        .take(PREVIEW_CACHE_MAX)
                        .map(|c| c.stable_id.clone())
                        .collect();
                    (!ids.is_empty()).then_some((ids, max))
                }) {
                    Ok(Some(targets)) => targets,
                    Ok(None) => continue,
                    Err(_) => return,
                };
                let (ids, max) = targets;
                for stable_id in ids {
                    let requested_at = Instant::now();
                    let shot = match this.update(cx, |view, cx| {
                        let model = view.model.read(cx);
                        // A shot can take long enough for a menu or live card to open.
                        // Let the in-flight shot finish; do not queue the rest ahead
                        // of foreground capture requests.
                        if model.menu_open || view.preview.is_some() || view.live.is_some() {
                            return None;
                        }
                        Some(model.capture.request(&stable_id, max))
                    }) {
                        Ok(Some(shot)) => shot,
                        Ok(None) => break,
                        Err(_) => return,
                    };
                    let Some(shot) = shot else { continue };
                    let Ok(Ok(thumb)) = shot.await else { continue };
                    let at = Instant::now();
                    let compact_scale = this.update(cx, |view, cx| {
                        (compact_hidden_previews() && view.model.read(cx).config.autohide)
                            .then_some(view.scale)
                    }).ok().flatten();
                    if let Some(scale) = compact_scale {
                        let packed = cx.background_spawn(async move { CachedThumbnail::pack(thumb) }).await;
                        let _ = this.update(cx, |view, cx| {
                            let current_max = (
                                (preview::IMAGE_W * view.scale).round().max(1.) as u32,
                                (preview::IMAGE_H * view.scale).round().max(1.) as u32,
                            );
                            if view.scale == scale && current_max == max
                                && view.model.read(cx).config.autohide
                                && !view.preview_cache.get(&stable_id).is_some_and(|entry| entry.at > requested_at)
                            {
                                view.store_preview(stable_id, packed, at);
                            }
                        });
                    } else {
                        let _ = this.update(cx, |view, _| view.cache_preview(stable_id, thumb));
                    }
                }
            }
        })
        .detach();
    }

    fn monitor<'a>(&self, snap: &'a Snapshot, cx: &App) -> Option<&'a hypr::Monitor> {
        let origin = cx.displays().into_iter().find(|display| display.id() == self.display_id)?.bounds().origin;
        snap.monitors
            .iter()
            .find(|m| (m.x as f32 - f32::from(origin.x)).abs() < 1. && (m.y as f32 - f32::from(origin.y)).abs() < 1.)
            .or_else(|| (snap.monitors.len() == 1).then(|| &snap.monitors[0]))
    }
    /// Scrolls through the windows of this output's active workspace, wrapping at the ends.
    fn cycle_window(&mut self, direction: i32, cx: &mut Context<Self>) {
        let addresses: Vec<String> = {
            let model = self.model.read(cx);
            let snap = &model.snap;
            let monitor = self.monitor(snap, cx);
            snap.clients
                .iter()
                .filter(|c| task_on_bar(c, monitor))
                .map(|c| c.address.clone())
                .collect()
        };
        let active = &self.model.read(cx).snap.active_window;
        let active = self.wheel_target.as_ref()
            .filter(|(address, deadline)| *deadline > Instant::now() && addresses.contains(address))
            .map_or(active.as_str(), |(address, _)| address.as_str());
        let Some(address) = next_window(&addresses, active, direction) else { return };
        self.close_tip(cx);
        self.close_preview(cx);
        self.wheel_target = Some((address.clone(), Instant::now() + Duration::from_millis(150)));
        hypr::focus_window(&address);
    }

    fn prepare_menu_on_edge(&self, hover_generation: u64, cx: &mut Context<Self>) {
        // Do not pay for a graze. During a real dwell the parked launcher
        // gets a head start, but the normal 80 ms bar delay is unchanged.
        let timer = cx.background_executor().timer(Duration::from_millis(30));
        cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |view, cx| {
                if view.hover_gen == hover_generation && view.hovered && !view.shown {
                    let app = view.model.read(cx);
                    if app.config.autohide && !app.menu_open && app.holds == 0 {
                        let shell = app.shell.clone();
                        ui::prepare_menu(&shell, view.display_id, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn on_hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
        if hovered == self.hovered {
            return;
        }
        self.hovered = hovered;
        self.hover_gen += 1;
        let generation = self.hover_gen;
        if ui::hybrid_hidden_bar() && self.model.read(cx).config.autohide {
            if hovered {
                if !self.shown {
                    self.prepare_menu_on_edge(generation, cx);
                }
            } else {
                let shell = self.model.read(cx).shell.clone();
                ui::cancel_prepared_menu(&shell, self.display_id, cx);
            }
        }
        let delay = if hovered { REVEAL_DWELL } else { HIDE_DELAY };
        if !hovered {
            // Leaving cancels a pending reveal at once; hiding waits for HIDE_DELAY.
            if !self.shown {
                self.armed = false;
            }
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |view, cx| {
                if view.hover_gen == generation {
                    view.armed = view.hovered;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Updates the bar visibility and the input region for the current state.
    fn settle(&mut self, fullscreen: bool, held: bool, window: &mut Window, cx: &mut Context<Self>) {
        let config = &self.model.read(cx).config;
        let blocked = research_edge_blocks_visibility();
        let autohide = config.autohide || blocked;
        if self.zone != Some(autohide) {
            window.set_exclusive_zone(px(if autohide { 0. } else { BAR_H }));
            self.zone = Some(autohide);
        }
        let want = !blocked && bar_shown(autohide, fullscreen, self.armed, held);
        if std::env::var_os("START_MENU_DEBUG").is_some() && want != self.shown {
            eprintln!("bar: shown -> {want} (autohide {autohide}, fullscreen {fullscreen}, armed {}, hovered {}, held {held})", self.armed, self.hovered);
        }
        self.shown = want;

        let input = if blocked { Input::Disabled } else if want { Input::Full } else { Input::Edge };
        let size = window.viewport_size();
        if self.input != Some((input, size)) {
            // An oversized layer can cover the entire output. Reassert the bar height
            // once per unexpected size and leave its input region empty until it fits.
            if size.width > px(0.) && size.height > px(BAR_H)
                && self.input.is_none_or(|(_, previous_size)| previous_size != size)
            {
                eprintln!("rshell-bar: configured at {}×{}, restoring height {BAR_H}",
                    f32::from(size.width), f32::from(size.height));
                window.resize(Size::new(size.width, px(BAR_H)));
            }
            window.set_input_region(Some(input.region(size).as_slice()));
            self.input = Some((input, size));
        }
    }

    // ---------- pieces ----------

    fn workspaces(&self, snap: &Snapshot, monitor: Option<&hypr::Monitor>, available: f32) -> (AnyElement, f32) {
        let active = monitor.map(|m| m.active_workspace.id).unwrap_or(0);
        let mut ids: Vec<i64> = snap
            .workspaces
            .iter()
            .filter(|w| monitor.is_none_or(|m| w.monitor == m.name))
            .map(|w| w.id)
            .collect();
        if active > 0 && !ids.contains(&active) {
            ids.push(active);
        }
        ids.sort_unstable();
        ids.dedup();
        let layout = workspace_layout(&ids, active, available);
        let more = |element: &'static str, target: i64| {
            div()
                .id(element)
                .w(px(WORKSPACE_MORE))
                .h(px(22.))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .text_size(px(11.))
                .text_color(theme::ink2())
                .hover(|style| style.bg(theme::hover()).text_color(theme::ink()))
                .child("…")
                .on_click(move |_, _, _| hypr::focus_workspace(target))
        };
        let mut row = div().flex().flex_none().items_center().gap(px(WORKSPACE_GAP));
        if layout.overflow && let Some(index) = layout.visible.start.checked_sub(1) {
            row = row.child(more("workspaces-before", ids[index]));
        }
        for &id in &ids[layout.visible.clone()] {
            let is_active = id == active;
            let tab = div()
                .id(SharedString::from(format!("ws-{id}")))
                .relative()
                .h(px(22.))
                .w(px(workspace_tab_width(id).min(available)))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .child(div().min_w_0().overflow_hidden().child(theme::tracked(
                    &format!("{id:02}"), 11., 1., FontWeight::MEDIUM,
                    if is_active { theme::on_paper() } else { theme::ink2() },
                )))
                .on_click(move |_, _, _| hypr::focus_workspace(id));
            row = row.child(if is_active {
                tab.bg(theme::paper()).child(theme::marker(5.))
            } else {
                tab.hover(|s| s.bg(theme::hover())).active(|s| s.bg(theme::press()))
            });
        }
        if layout.overflow && let Some(&next) = ids.get(layout.visible.end) {
            row = row.child(more("workspaces-after", next));
        }
        let strip = row.id("workspaces")
            .on_scroll(move |ev: &ScrollEvent, _, cx: &mut App| {
                cx.stop_propagation();
                let dy = f32::from(ev.delta.pixel_delta(px(16.)).y);
                if dy.abs() > 0.5
                    && let Some(target) = next_monitor_workspace(&ids, active, if dy < 0. { 1 } else { -1 })
                {
                    hypr::focus_workspace(target);
                }
            })
            .into_any_element();
        (strip, layout.width)
    }

    fn status(&self, snap: &Snapshot, monitor: Option<&hypr::Monitor>, cx: &App) -> AnyElement {
        let model = self.model.read(cx);
        let active = snap
            .clients
            .iter()
            .find(|c| c.address == snap.active_window && monitor.is_none_or(|m| c.monitor == m.id));
        let (class, title) = match active {
            Some(c) => {
                let class = if c.class.is_empty() { &c.initial_class } else { &c.class };
                (model.name(class).to_string(), c.title.clone())
            }
            None => ("DESKTOP".into(), monitor.map(|m| m.name.clone()).unwrap_or_default()),
        };
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .min_w_0()
            .overflow_hidden()
            .child(div().flex_none().w(px(10.)).h(px(2.)).bg(theme::ink2()))
            .child(theme::tracked(&truncate(&class, 18), 10., 1.4, FontWeight::SEMIBOLD, theme::ink()))
            .child(div().flex_none().text_size(px(10.)).text_color(theme::ink3()).child("·"))
            .child(
                div()
                    .min_w_0()
                    .max_w(px(460.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(11.))
                    .text_color(theme::ink2())
                    .child(title),
            )
            .into_any_element()
    }

    fn start_button(&self, menu_open: bool, cx: &mut Context<Self>) -> AnyElement {
        let model = self.model.read(cx);
        let shell = model.shell.clone();
        let display = (ui::hybrid_hidden_bar() && model.config.autohide).then_some(self.display_id);
        div()
            .id("start")
            .relative()
            .flex_none()
            .w(px(40.))
            .h(px(28.))
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::paper())
            .hover(|s| s.bg(theme::paper_hover()))
            .child(svg().path(assets::BAR_START).size(px(14.)).text_color(theme::on_paper()))
            .children(menu_open.then(|| theme::marker(6.)))
            .on_click(move |_, _, cx| ui::toggle_for_display(&shell, display, cx))
            .into_any_element()
    }

    fn tasks(&self, snap: &Snapshot, monitor: Option<&hypr::Monitor>, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let model = self.model.read(cx);
        let mut row = div().flex().flex_none().items_center();
        // Like Windows: the windows of the workspace shown on this output.
        let clients = snap
            .clients
            .iter()
            .filter(|c| task_on_bar(c, monitor));
        let clients: Vec<&hypr::Client> = clients.collect();
        // The middle may take what the sides leave (about 650 px each); the rest of the
        // windows go behind a "+N" cell.
        let fit = task_slots(width);
        let (visible, hidden) = if clients.len() > fit { clients.split_at(fit - 1) } else { (&clients[..], &[][..]) };
        let hidden: Vec<String> = hidden.iter().map(|c| c.address.clone()).collect();
        for client in visible {
            let class = if client.class.is_empty() { client.initial_class.clone() } else { client.class.clone() };
            let active = client.address == snap.active_window;
            let urgent = model.urgent.contains(&client.address);
            let icon: AnyElement = match model.icon(&class) {
                Some(path) => img(raster::file(path.clone(), ICON)).size(px(ICON)).flex_none().into_any_element(),
                None => div()
                    .size(px(ICON))
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_1()
                    .border_color(theme::rule_strong())
                    .child(theme::tracked(&monogram(model.name(&class)), 9., 0.5, FontWeight::SEMIBOLD, theme::ink2()))
                    .into_any_element(),
            };
            let indicator = if urgent || active {
                div().w(px(14.)).h(px(2.)).bg(theme::accent())
            } else {
                div().w(px(4.)).h(px(2.)).bg(theme::ink3())
            };
            let address = client.address.clone();
            let close_address = client.address.clone();
            let launch_model = self.model.clone();
            let launch_class = class.clone();
            let mut cell = div()
                .id(SharedString::from(format!("task-{}", client.address)))
                .relative()
                .flex_none()
                .w(px(TASK_W))
                .h(px(BAR_H))
                .flex()
                .items_center()
                .justify_center()
                .child(icon)
                .child(div().absolute().bottom(px(3.)).left_0().right_0().flex().justify_center().child(indicator))
                .on_click(move |_, _, _| hypr::focus_window(&address))
                .on_mouse_down(MouseButton::Middle, move |_, _, cx| {
                    launch_model.read(cx).launch_class(&launch_class, cx);
                })
                .on_mouse_down(MouseButton::Right, cx.listener(move |view, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    view.task_menu(&close_address, ev, window, cx);
                }))
                .on_hover(cx.listener({
                    let address = client.address.clone();
                    move |view, hovered: &bool, window, cx| view.task_hover(&address, *hovered, window, cx)
                }));
            if urgent {
                cell = cell.bg(gpui::Hsla { a: 0.12, ..theme::accent() });
            }
            if active {
                cell = cell.bg(theme::hover()).children(theme::brackets(theme::ink(), 5., 4.));
            } else {
                let group = SharedString::from(format!("task-{}", client.address));
                cell = cell
                    .group(group.clone())
                    .hover(|s| s.bg(theme::hover()))
                    .active(|s| s.bg(theme::press()))
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .invisible()
                            .group_hover(group, |s| s.visible())
                            .children(theme::brackets(theme::ink3(), 5., 4.)),
                    );
            }
            row = row.child(cell);
        }
        if !hidden.is_empty() {
            let urgent = hidden.iter().any(|a| model.urgent.contains(a));
            let active = hidden.contains(&snap.active_window);
            let count = hidden.len();
            row = row.child(
                div()
                    .id("more")
                    .relative()
                    .flex_none()
                    .w(px(TASK_W))
                    .h(px(BAR_H))
                    .flex()
                    .items_center()
                    .justify_center()
                    .hover(|s| s.bg(theme::hover()))
                    .active(|s| s.bg(theme::press()))
                    .when(active, |cell| cell.bg(theme::hover()).children(theme::brackets(theme::ink(), 5., 4.)))
                    .child(theme::tracked(&format!("+{count}"), 11., 0.6, FontWeight::SEMIBOLD, if urgent || active { theme::accent() } else { theme::ink2() }))
                    .on_click(cx.listener(move |view, _, window, cx| view.more_menu(&hidden, window, cx))),
            );
        }
        row.into_any_element()
    }

    /// The windows that did not fit, as a menu.
    fn more_menu(&mut self, addresses: &[String], window: &mut Window, cx: &mut Context<Self>) {
        self.close_tip(cx);
        self.close_preview(cx);
        let model = self.model.read(cx);
        let entries = addresses
            .iter()
            .filter_map(|a| model.snap.clients.iter().find(|c| &c.address == a))
            .map(|c| {
                let class = if c.class.is_empty() { c.initial_class.clone() } else { c.class.clone() };
                let title = if c.title.trim().is_empty() { model.name(&class).to_string() } else { c.title.clone() };
                let glyph = model.icon(&class).map(|p| Glyph::Image(raster::file(p.clone(), popup::GLYPH))).unwrap_or(Glyph::None);
                let address = c.address.clone();
                Entry::item(truncate(&title, 48), move |_, _| hypr::focus_window(&address)).with_glyph(glyph)
            })
            .collect();
        let menu = popup::Menu { title: "Windows".into(), tag: format!("{:02}", addresses.len()), entries };
        let x = window.mouse_position().x;
        let anchor = Bounds { origin: point(x, px(0.)), size: Size::new(px(1.), px(1.)) };
        popup::open_menu(window.window_handle(), anchor, menu, hold(&self.model), cx);
    }

    fn task_menu(&mut self, address: &str, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.close_tip(cx);
        self.close_preview(cx);
        let model = self.model.read(cx);
        let Some(client) = model.snap.clients.iter().find(|c| c.address == address) else { return };
        let class = if client.class.is_empty() { client.initial_class.clone() } else { client.class.clone() };
        let name = model.name(&class).to_string();
        let catalog = model.shell.read(cx).catalog();
        let app = app_for_class(&catalog, &class).map(|i| catalog.apps[i].clone());
        let (focus, close) = (address.to_string(), address.to_string());
        let mut entries = vec![Entry::item("Focus", move |_, _| hypr::focus_window(&focus))];
        if let Some(app) = app {
            let glyph = app.icon_path.clone().map(|p| Glyph::Image(raster::file(p, popup::GLYPH))).unwrap_or(Glyph::Svg(assets::BAR_LAUNCH));
            entries.push(Entry::item(format!("New window · {}", app.name), move |_, _| crate::apps::launch(&app)).with_glyph(glyph));
        }
        entries.push(Entry::Separator);
        entries.push(Entry::item("Close window", move |_, _| hypr::close_window(&close)).with_glyph(Glyph::Svg(assets::BAR_CLOSE)));
        let menu = popup::Menu { title: "Window".into(), tag: truncate(&name, 16), entries };
        let anchor = Bounds { origin: point(ev.position.x, px(0.)), size: Size::new(px(1.), px(1.)) };
        popup::open_menu(window.window_handle(), anchor, menu, hold(&self.model), cx);
    }

    fn layouts(&self, snap: &Snapshot, compact: bool) -> AnyElement {
        let current = hypr::keymap_label(&snap.keymap);
        let mut codes: Vec<String> = snap.layouts.iter().map(|c| hypr::layout_code_label(c)).collect();
        if compact && !current.is_empty() {
            codes = vec![current.clone()];
        } else if compact {
            codes.truncate(1);
        } else if codes.is_empty() && !current.is_empty() {
            codes.push(current.clone());
        }
        let mut row = div()
            .id("layouts")
            .flex()
            .flex_none()
            .items_center()
            .h(px(22.))
            .border_1()
            .border_color(theme::rule())
            .hover(|s| s.border_color(theme::rule_strong()))
            .on_click(|_, _, _| hypr::next_layout());
        for code in codes {
            let on = code == current;
            let square = if on {
                div().size(px(5.)).bg(theme::accent())
            } else {
                div().size(px(5.)).border_1().border_color(theme::ink3())
            };
            let cell = div()
                .h_full()
                .px(px(6.))
                .flex()
                .items_center()
                .gap(px(5.))
                .child(square)
                .child(theme::tracked(&code, 10., 1., FontWeight::SEMIBOLD, if on { theme::on_paper() } else { theme::ink3() }));
            row = row.child(if on { cell.bg(theme::paper()) } else { cell });
        }
        row.into_any_element()
    }

    fn tray_parts(model: &Bars, slots: usize) -> (Vec<&TrayItem>, Vec<&TrayItem>) {
        let active = model.tray.iter().filter(|item| item.status != tray::Status::Passive);
        let all = active.clone().count();
        let hidden = active.clone().filter(|item| model.is_tray_hidden(item)).count();
        let capacity = inline_tray_count(all, hidden, slots);
        let mut visible = Vec::new();
        let mut drawer = Vec::new();
        for item in active {
            if model.is_tray_hidden(item) || visible.len() >= capacity {
                drawer.push(item);
            } else {
                visible.push(item);
            }
        }
        (visible, drawer)
    }

    fn tray(&self, slots: usize, cx: &mut Context<Self>) -> AnyElement {
        let model = self.model.read(cx);
        let mut row = div().flex().flex_none().items_center();
        let (visible, hidden) = Self::tray_parts(model, slots);
        // The drawer's chevron goes right of the icons on the bar.
        let chevron = (!hidden.is_empty()).then(|| {
            let attention = hidden.iter().any(|it| it.status == tray::Status::NeedsAttention);
            let tag = format!("TRAY · {:02}", hidden.len());
            div()
                .id("tray-hidden")
                .relative()
                .flex_none()
                .w(px(TRAY_CELL))
                .h(px(BAR_H))
                .flex()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(theme::hover()))
                .active(|s| s.bg(theme::press()))
                .child(svg().path(assets::CHEVRON_UP).size(px(12.)).text_color(theme::ink2()))
                .children(attention.then(|| div().absolute().bottom(px(6.)).left(px((TRAY_CELL - 4.) / 2.)).size(px(4.)).bg(theme::accent())))
                .on_click(cx.listener(move |view, _, window, cx| {
                    // A click on the chevron while the drawer is open only closes it
                    // (the bar's capture handler already did).
                    if !std::mem::take(&mut view.drawer_was_open) {
                        view.tray_drawer(slots, window, cx);
                    }
                }))
                .on_hover(cx.listener(move |view, hovered: &bool, window, cx| {
                    view.close_tip(cx);
                    if *hovered {
                        view.open_tip_later("Hidden icons".into(), tag.clone(), window, cx);
                    }
                }))
        });
        for item in visible {
            let icon: AnyElement = match tray_image(&item.icon, TRAY_ICON) {
                Some(src) => img(src).size(px(TRAY_ICON)).flex_none().into_any_element(),
                None => theme::tracked(&monogram(&tray_name(item)), 8., 0.4, FontWeight::SEMIBOLD, theme::ink2()).into_any_element(),
            };
            let attention = item.status == tray::Status::NeedsAttention;
            let (k1, k2, k3, k4, k5) = (item.key.clone(), item.key.clone(), item.key.clone(), item.key.clone(), item.key.clone());
            let is_menu = item.item_is_menu;
            let cell = div()
                .id(SharedString::from(format!("tray-{}", item.key)))
                .relative()
                .flex_none()
                .w(px(TRAY_CELL))
                .h(px(BAR_H))
                .flex()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(theme::hover()))
                .active(|s| s.bg(theme::press()))
                .child(icon)
                .children(attention.then(|| div().absolute().bottom(px(6.)).left(px(12.)).size(px(4.)).bg(theme::accent())))
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.close_tip(cx);
                    let (parent, anchor) = pointer_anchor(window);
                    view.model.update(cx, |b, _| b.tray_click(&k1, is_menu, parent, anchor));
                }))
                .on_mouse_down(MouseButton::Right, cx.listener(move |view, _, window, cx| {
                    // Even an item without a menu gets one: ours, to hide the icon.
                    cx.stop_propagation();
                    view.tray_menu(&k2, window, cx);
                }))
                .on_mouse_down(MouseButton::Middle, cx.listener(move |view, _, _, cx| {
                    view.model.update(cx, |b, _| {
                        let request_id = b.next_tray_request_id();
                        b.send_tray(TrayCmd::SecondaryActivate { request_id, key: k3.clone(), x: 0, y: 0 });
                    });
                }))
                .on_scroll(cx.listener(move |view, ev: &ScrollEvent, _, cx| {
                    cx.stop_propagation();
                    let d = ev.delta.pixel_delta(px(16.));
                    let (dx, dy) = (f32::from(d.x), f32::from(d.y));
                    if dy.abs() >= 1. {
                        view.tray_cmd(TrayCmd::Scroll { key: k4.clone(), delta: -dy.round() as i32, horizontal: false }, cx);
                    } else if dx.abs() >= 1. {
                        view.tray_cmd(TrayCmd::Scroll { key: k4.clone(), delta: -dx.round() as i32, horizontal: true }, cx);
                    }
                }))
                .on_hover(cx.listener(move |view, hovered: &bool, window, cx| {
                    view.close_tip(cx);
                    if !*hovered {
                        return;
                    }
                    let model = view.model.read(cx);
                    let Some(item) = model.tray.iter().find(|i| i.key == k5) else { return };
                    let title = if item.tooltip.trim().is_empty() { tray_name(item) } else { item.tooltip.clone() };
                    let tag = format!("TRAY · {}", truncate(&tray_name(item), 18));
                    view.open_tip_later(title, tag, window, cx);
                }));
            row = row.child(cell);
        }
        row.children(chevron).into_any_element()
    }

    fn tray_cmd(&self, cmd: TrayCmd, cx: &App) {
        if let Some(tx) = &self.model.read(cx).tray_tx {
            let _ = tx.unbounded_send(cmd);
        }
    }

    /// Asks the item for its menu; it opens above the pointer when the reply comes.
    fn tray_menu(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.close_tip(cx);
        let (parent, anchor) = pointer_anchor(window);
        self.model.update(cx, |b, _| b.request_tray_menu(key, parent, anchor));
    }

    /// The overflow drawer: hidden tray icons as menu rows above the chevron. A row's
    /// left click acts like a click on the icon; its right click opens the item's menu
    /// (with "Show on the bar") in the drawer's place.
    fn tray_drawer(&mut self, slots: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.close_tip(cx);
        let (parent, anchor) = pointer_anchor(window);
        let model = self.model.clone();
        let b = model.read(cx);
        let (_, drawer) = Self::tray_parts(b, slots);
        let entries: Vec<Entry> = drawer
            .into_iter()
            .map(|it| {
                let glyph = tray_image(&it.icon, popup::GLYPH).map(Glyph::Image).unwrap_or(Glyph::None);
                let (k1, k2, m1, m2, is_menu) = (it.key.clone(), it.key.clone(), model.downgrade(), model.downgrade(), it.item_is_menu);
                Entry::item(tray_name(it), move |_, cx| {
                    let _ = m1.update(cx, |b, _| b.tray_click(&k1, is_menu, parent, anchor));
                })
                .with_glyph(glyph)
                .with_secondary(move |_, cx| {
                    let _ = m2.update(cx, |b, _| b.request_tray_menu(&k2, parent, anchor));
                })
            })
            .collect();
        if entries.is_empty() {
            return;
        }
        let menu = popup::Menu { title: "Tray overflow".into(), tag: format!("{:02}", entries.len()), entries };
        let base = hold(&model);
        let weak = model.downgrade();
        let hold: popup::Hold = std::rc::Rc::new(move |on, cx| {
            let _ = weak.update(cx, |b, _| b.drawer_open = on);
            base(on, cx);
        });
        popup::open_menu(parent, anchor, menu, hold, cx);
    }

    fn icon_button(id: &'static str, glyph: &'static str, color: gpui::Hsla) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .relative()
            .flex_none()
            .w(px(34.))
            .h(px(BAR_H))
            .flex()
            .items_center()
            .justify_center()
            .hover(|s| s.bg(theme::hover()))
            .active(|s| s.bg(theme::press()))
            .child(svg().path(glyph).size(px(16.)).text_color(color))
    }

    fn bell(&self, cx: &mut Context<Self>) -> AnyElement {
        let model = self.model.read(cx);
        let (glyph, color) = if model.dnd { (assets::BAR_BELL_OFF, theme::ink3()) } else { (assets::BAR_BELL, theme::ink2()) };
        let unread = model.unread && !model.dnd;
        let open = self.model.clone();
        let toggle = self.model.clone();
        Self::icon_button("bell", glyph, color)
            .children(unread.then(|| div().absolute().top(px(11.)).right(px(9.)).size(px(5.)).bg(theme::accent())))
            .on_click(move |_, _, cx| {
                noctalia(&["panel-toggle", "control-center", "notifications"]);
                open.update(cx, |b, cx| {
                    b.unread = false;
                    cx.notify();
                });
            })
            .on_mouse_down(MouseButton::Right, move |_, _, cx| {
                cx.stop_propagation();
                noctalia(&["notification-dnd-toggle"]);
                refresh_dnd_after_toggle(&toggle, cx);
            })
            .into_any_element()
    }

    fn clock(&self, clock: &Clock) -> AnyElement {
        div()
            .id("clock")
            .flex_none()
            .h(px(BAR_H))
            .px(px(10.))
            .flex()
            .flex_col()
            .justify_center()
            .items_end()
            .gap(px(2.))
            .hover(|s| s.bg(theme::hover()))
            .active(|s| s.bg(theme::press()))
            .child(div().text_size(px(13.)).line_height(px(14.)).font_weight(FontWeight::MEDIUM).text_color(theme::ink()).child(clock.time.clone()))
            .child(theme::tracked(&clock.date, 8.5, 1.2, FontWeight::MEDIUM, theme::ink2()))
            .on_click(|_, _, _| noctalia(&["panel-toggle", "control-center", "calendar"]))
            .into_any_element()
    }
}

/// Keep the rendered task list, wheel navigation, and hover cards on the same workspace.
fn task_on_bar(client: &hypr::Client, monitor: Option<&hypr::Monitor>) -> bool {
    monitor.is_none_or(|m| client.monitor == m.id && client.workspace.id == m.active_workspace.id)
}

/// Whether Hyprland paints the window on this output. A window scrolled fully off the
/// monitor has no buffer, so a capture of it would only time out.
fn window_on_monitor(client: &hypr::Client, monitor: &hypr::Monitor) -> bool {
    // Hyprland reports monitor width/height in physical pixels while client at/size use
    // layout logical units; divide the monitor box by its scale before intersecting.
    let scale = if monitor.scale.is_finite() && monitor.scale > 0. { monitor.scale } else { 1. };
    let x0 = monitor.x as f32;
    let y0 = monitor.y as f32;
    let x1 = x0 + monitor.width as f32 / scale;
    let y1 = y0 + monitor.height as f32 / scale;
    let left = client.at[0] as f32;
    let top = client.at[1] as f32;
    let right = left + client.size[0] as f32;
    let bottom = top + client.size[1] as f32;
    left < x1 && right > x0 && top < y1 && bottom > y0
}

/// The next/previous workspace tab on this bar's monitor, wrapping inside that monitor.
fn next_monitor_workspace(ids: &[i64], active: i64, direction: i32) -> Option<i64> {
    if ids.is_empty() {
        return None;
    }
    if ids.len() == 1 {
        return ids.first().copied();
    }
    let index = ids.iter().position(|id| *id == active).unwrap_or(0) as i32;
    let len = ids.len() as i32;
    let next = (index + direction).rem_euclid(len) as usize;
    ids.get(next).copied()
}

/// The next window in taskbar order, wrapping around. `None` when there is nothing to
/// cycle.
fn next_window(addresses: &[String], active: &str, direction: i32) -> Option<String> {
    if addresses.len() < 2 {
        return None;
    }
    let len = addresses.len() as i32;
    let index = match addresses.iter().position(|a| a == active) {
        Some(i) => (i as i32 + direction).rem_euclid(len),
        None if direction > 0 => 0,
        None => len - 1,
    };
    addresses.get(index as usize).cloned()
}

fn seen_badge(age: Duration) -> String {
    let minutes = age.as_secs() / 60;
    if minutes == 0 { "SEEN NOW".into() } else { format!("SEEN {minutes}M AGO") }
}

/// Two letters for an app without an icon: "Sunbird" → "SU", "org.foo.Bar" → "BA".
fn monogram(name: &str) -> String {
    let m: String = name.chars().filter(|c| c.is_alphanumeric()).take(2).collect();
    if m.is_empty() { "··".into() } else { m }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn vrule() -> gpui::Div {
    div().flex_none().w(px(1.)).h(px(16.)).bg(theme::rule())
}

impl Render for BarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scale = window.scale_factor().max(0.1);
        if (self.scale - scale).abs() > 0.01 {
            self.scale = scale;
            // Cached frames were sized for the old scale; a card must not draw them at
            // the wrong resolution.
            self.preview_cache.clear();
        }
        let model = self.model.read(cx);
        let snap = model.snap.clone();
        research_edge_snapshot_ready(model);

        let menu_open = model.menu_open;
        let held = menu_open
            || model.holds > 0
            || self.preview.is_some()
            || model.peek_until.is_some_and(|until| until > Instant::now());
        let monitor = self.monitor(&snap, cx).cloned();
        let fullscreen = monitor.as_ref().is_some_and(|m| snap.active_fullscreen_on(m));
        self.settle(fullscreen, held, window, cx);

        let root = div()
            .id("bar")
            .capture_any_mouse_down(cx.listener(|view, _, _, cx| {
                view.drawer_was_open = view.model.read(cx).drawer_open;
                popup::close_all(cx);
            }))
            .size_full()
            .relative()
            .overflow_hidden()
            .font_family(MONO)
            .text_color(theme::ink())
            // GPUI starts with the pointer at (0, 0), inside the bar, and reports a hover
            // before any pointer ever entered; only real motion counts as arriving.
            .on_mouse_move(cx.listener(|view, _, _, cx| view.on_hover(true, cx)))
            .on_hover(cx.listener(|view, hovered: &bool, _, cx| {
                if !*hovered {
                    view.on_hover(false, cx);
                }
            }));
        // A hidden layer still needs its edge hitbox and a transparent frame.
        // Its old child was fully clipped; skip building the controls until shown.
        if !self.shown {
            return root;
        }

        let model = self.model.read(cx);
        let clock = model.clock.clone();
        let opacity = model.config.opacity;
        let width = window.viewport_size().width;
        let monitor = monitor.as_ref();
        let width_px = f32::from(width);
        let compact = width_px < 960.;
        let minimal = width_px < 500.;
        let tasks = snap.clients.iter().filter(|client| task_on_bar(client, monitor)).count();
        let layouts = if compact { 1 } else { snap.layouts.len().max(1) };
        let tray_capacity = tray_slots(width_px, tasks, layouts);
        // Keep a few pixels for the active tab marker, which protrudes from its box.
        let left_room = (bar_side_width(width_px, tasks) - SIDE_PAD - 4.).max(0.);
        let (workspaces, workspace_width) = self.workspaces(&snap, monitor, left_room);

        let left = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .pl(px(SIDE_PAD))
            .flex()
            .items_center()
            .gap(px(14.))
            .overflow_hidden()
            .child(workspaces)
            .when(!minimal && left_room - workspace_width >= STATUS_MIN_ROOM,
                |d| d.child(vrule()).child(self.status(&snap, monitor, cx)));
        let center = div()
            .flex_none()
            .h_full()
            .flex()
            .items_center()
            .gap(px(6.))
            .child(self.start_button(menu_open, cx))
            .child(self.tasks(&snap, monitor, width_px, cx));
        let right = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .pr(px(SIDE_PAD - 10.))
            .flex()
            .items_center()
            .justify_end()
            .gap(px(4.))
            .child(self.tray(tray_capacity, cx))
            .when(!minimal, |d| {
                d.child(div().w(px(6.)))
                    .child(self.layouts(&snap, compact))
                    .child(div().w(px(6.)))
                    .child(self.bell(cx))
            })
            .child(self.clock(&clock))
            .when(!minimal, |d| {
                d.child(Self::icon_button("panel", assets::BAR_PANEL, theme::ink2()).on_click(|_, _, _| {
                    noctalia(&["panel-toggle", "control-center", "home"]);
                }))
            });

        let panel = div()
            .absolute()
            .left_0()
            .w(width)
            .h(px(BAR_H))
            .top_0()
            .bg(theme::ground(opacity))
            .border_t_1()
            .border_color(theme::rule())
            .flex()
            .items_center()
            .child(left)
            .child(center)
            .child(right)
            .child(theme::crosshair(px(10.), px(BAR_H / 2.), theme::ink3()))
            .child(theme::crosshair(width - px(10.), px(BAR_H / 2.), theme::ink3()))
            .on_mouse_down(MouseButton::Right, cx.listener(|view, ev: &MouseDownEvent, window, cx| view.bar_menu(ev, window, cx)))
            .on_scroll(cx.listener(|view, ev: &ScrollEvent, _, cx| {
                cx.stop_propagation();
                let dy = f32::from(ev.delta.pixel_delta(px(16.)).y);
                if dy.abs() >= 0.5 {
                    // GPUI reports a wheel-down tick as a negative line delta, the same
                    // way the workspace strip below reads it.
                    view.cycle_window(if dy < 0. { 1 } else { -1 }, cx);
                }
            }));

        root.child(panel)
    }
}

impl BarView {
    fn bar_menu(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.close_preview(cx);
        let config = self.model.read(cx).config.clone();
        let (m1, m2) = (self.model.clone(), self.model.clone());
        let entries = vec![
            Entry::item("Auto-hide the taskbar", move |_, cx| m1.update(cx, |b, cx| b.toggle_autohide(cx))).with_check(Some(config.autohide)),
            Entry::item("Seconds on the clock", move |_, cx| {
                m2.update(cx, |b, cx| {
                    let mut c = b.config.clone();
                    c.seconds = !c.seconds;
                    BarConfig::save_key("seconds", serde_json::Value::Bool(c.seconds));
                    b.set_config(c, cx);
                })
            })
            .with_check(Some(config.seconds)),
            Entry::Separator,
            Entry::item("Next keyboard layout", |_, _| hypr::next_layout()),
            Entry::item("Control center", |_, _| noctalia(&["panel-toggle", "control-center", "home"])).with_glyph(Glyph::Svg(assets::BAR_PANEL)),
            Entry::item("Notifications", |_, _| noctalia(&["panel-toggle", "control-center", "notifications"])).with_glyph(Glyph::Svg(assets::BAR_BELL)),
        ];
        let menu = popup::Menu { title: "Taskbar".into(), tag: "RSHELL".into(), entries };
        let anchor = Bounds { origin: point(ev.position.x, px(0.)), size: Size::new(px(1.), px(1.)) };
        popup::open_menu(window.window_handle(), anchor, menu, hold(&self.model), cx);
    }

    /// Opens a tooltip above the pointer: after `TIP_DELAY` the first time, at once while
    /// moving from one item to the next.
    fn open_tip_later(&mut self, title: String, tag: String, window: &mut Window, cx: &mut Context<Self>) {
        let (holds, menu_open) = { let model = self.model.read(cx); (model.holds, model.menu_open) };
        if holds > 0 || menu_open {
            return;
        }
        let warm = self.tip_closed.is_some_and(|t| t.elapsed() < TIP_WARM);
        let delay = if warm { Duration::ZERO } else { TIP_DELAY };
        let x = window.mouse_position().x;
        let anchor = Bounds { origin: point(x, px(bar_offset(self.shown))), size: Size::new(px(1.), px(1.)) };
        let parent = window.window_handle();
        let generation = self.tip_gen;
        cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let Some(task) = this
                .update(cx, |view, cx| (view.tip_gen == generation).then(|| popup::open_tip(parent, anchor, title, tag, cx)))
                .ok()
                .flatten()
            else {
                return;
            };
            if let Ok(handle) = task.await {
                let stale = this
                    .update(cx, |view, _| {
                        if view.tip_gen == generation {
                            view.tip = Some(handle);
                            false
                        } else {
                            true
                        }
                    })
                    .unwrap_or(true);
                if stale {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
            }
        })
        .detach();
    }

    fn close_tip(&mut self, cx: &mut Context<Self>) {
        self.tip_gen += 1;
        if let Some(tip) = self.tip.take() {
            let _ = tip.update(cx, |_, window, _| window.remove_window());
            self.tip_closed = Some(Instant::now());
        }
    }


    fn stop_live(&mut self) {
        self.live_gen += 1;
        self.live_address = None;
        if let Some(mut live) = self.live.take() {
            live.stop();
        }
    }

    fn preview_allowed(&self, address: Option<&str>, cx: &App) -> bool {
        let model = self.model.read(cx);
        let snap = &model.snap;
        if model.menu_open || model.holds > 0 {
            return false;
        }
        let monitor = self.monitor(snap, cx);
        if monitor.is_some_and(|m| snap.fullscreen_on(m)) {
            return false;
        }
        if let Some(address) = address
            && !snap.clients.iter().any(|c| c.address.as_str() == address && task_on_bar(c, monitor))
        {
            return false;
        }
        true
    }

    /// Starts the live stream for a visible window. Returns the feed the card consumes;
    /// the stream itself stays with the bar so it can be stopped when the card closes.
    fn start_live(
        &mut self,
        address: &str,
        stable_id: &str,
        max: (u32, u32),
        poll: bool,
        cx: &mut Context<Self>,
    ) -> Option<(Feed, u64)> {
        self.stop_live();
        if stable_id.is_empty() || !self.preview_allowed(Some(address), cx) {
            return None;
        }
        let live = {
            let model = self.model.read(cx);
            if !model.config.live_previews() {
                return None;
            }
            model.capture.live(stable_id, max, 30, poll)
        };
        let mut live = live?;
        let feed = live.take_feed()?;
        if std::env::var_os("START_MENU_DEBUG").is_some() {
            eprintln!("preview: live {stable_id} start (poll {poll})");
        }
        self.live = Some(live);
        self.live_address = Some(address.to_string());
        self.live_gen += 1;
        let generation = self.live_gen;
        self.watch_live_power(generation, cx);
        Some((feed, generation))
    }

    fn stop_live_if(&mut self, generation: Option<u64>) {
        if generation.is_some_and(|g| self.live_gen == g) {
            self.stop_live();
        }
    }

    /// Stops the stream if the charger disappears or `live_preview` stops allowing it.
    fn watch_live_power(&mut self, generation: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let stop = this
                    .update(cx, |view, cx| {
                        if view.live_gen != generation || view.live.is_none() {
                            return true;
                        }
                        !view.preview_allowed(view.preview_address.as_deref(), cx)
                            || !view.model.read(cx).config.live_previews()
                    })
                    .unwrap_or(true);
                if !stop {
                    continue;
                }
                let _ = this.update(cx, |view, _| {
                    if view.live_gen == generation {
                        view.stop_live();
                    }
                });
                break;
            }
        })
        .detach();
    }

    /// A card with the window's picture after the pointer rests on its taskbar icon: the
    /// old tooltip stays as the fallback when the compositor cannot provide one.
    fn task_hover(&mut self, address: &str, hovered: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.hovered_task.as_deref() == Some(address) && !hovered {
            self.hovered_task = None;
        } else if hovered {
            self.hovered_task = Some(address.to_string());
        } else {
            // The pointer already entered another cell: this leave is out of order.
            return;
        }
        self.close_tip(cx);
        if !hovered {
            self.preview_held = false;
            if self.preview.is_none() {
                self.preview_gen += 1;
                self.stop_live();
            }
            self.schedule_preview_close(cx);
            return;
        }
        if self.model.read(cx).holds > 0 || !self.preview_allowed(Some(address), cx) {
            return;
        }
        // Moving from the card back to its icon keeps the card: just cancel a pending close.
        if self.preview.is_some() && self.preview_address.as_deref() == Some(address) {
            self.preview_held = true;
            return;
        }

        self.close_preview(cx);

        let (title, class, workspace, stable_id, icon, app_name, player, visible) = {
            let model = self.model.read(cx);
            let Some(client) = model.snap.clients.iter().find(|c| c.address == address) else { return };
            let class = if client.class.is_empty() { client.initial_class.clone() } else { client.class.clone() };
            let title = if client.title.trim().is_empty() { model.name(&class).to_string() } else { client.title.clone() };
            let monitor = self.monitor(&model.snap, cx);
            // Hyprland only paints a window whose box intersects its output. A window
            // scrolled off the scrolling layout has no buffer, so do not ask for it.
            let visible = monitor.is_some_and(|m| window_on_monitor(client, m));
            (
                title,
                class.clone(),
                client.workspace.id,
                client.stable_id.clone(),
                model.icon(&class).cloned(),
                model.name(&class).to_string(),
                class.eq_ignore_ascii_case("spotify"),
                visible,
            )
        };

        let scale = window.scale_factor();
        let max = (
            (preview::IMAGE_W * scale).round().max(1.) as u32,
            (preview::IMAGE_H * scale).round().max(1.) as u32,
        );
        // Off-screen capture needs the local Hyprland patch; without it the request
        // times out and the cached frame below is what the card keeps showing.
        let want_shot = visible || self.model.read(cx).config.offscreen_preview;
        // Start the stream before the card's dwell timer: by the time the card opens it
        // already has frames, so there is no static phase after it appears. The scrolling
        // layout keeps most windows off the output, so gate this on the capture policy
        // (`offscreen_preview`, with the Hyprland patch), not on the window's position.
        let (live_feed, live_generation) = if want_shot {
            match self.start_live(address, &stable_id, max, !visible, cx) {
                Some((feed, generation)) => (Some(feed), Some(generation)),
                None => (None, None),
            }
        } else {
            (None, None)
        };
        let live_thumb = live_feed.as_ref().and_then(|feed| feed.latest.snapshot());
        let shot = if live_feed.is_some() {
            None
        } else {
            want_shot
                .then(|| (!stable_id.is_empty()).then(|| self.model.read(cx).capture.request(&stable_id, max)).flatten())
                .flatten()
        };
        let cached = self.preview_cache.get(&stable_id).cloned();
        let cached_thumb = cached.as_ref().and_then(|cached| match &cached.thumb {
            CachedThumbnail::Raw(thumb) => Some(thumb.clone()),
            CachedThumbnail::Packed(_) => None,
        });
        let packed = cached.as_ref().and_then(|cached| match &cached.thumb {
            CachedThumbnail::Packed(_) if live_thumb.is_none() => Some(cached.thumb.clone()),
            _ => None,
        });
        let mut decoded = packed.as_ref().map(|packed| {
            let packed = packed.clone();
            let (send, receive) = futures::channel::oneshot::channel();
            cx.background_spawn(async move { let _ = send.send(packed.unpack()); }).detach();
            receive
        });
        let had_cached = cached.is_some();
        // A live frame always wins over the cache. If the stream has not produced one yet,
        // the cached still is the first paint; the feed replaces it as soon as it arrives.
        let thumb = live_thumb.clone().or(cached_thumb);
        let badge = if live_thumb.is_some() {
            None
        } else {
            cached.as_ref().and_then(|cached| {
                let age = cached.at.elapsed();
                (age >= PREVIEW_BADGE_AFTER).then(|| seen_badge(age))
            })
        };
        // Off-screen windows still get the card: the last seen frame, title, workspace,
        // close button and the Spotify strip stay useful while a fresh frame is missing.
        let note = if live_thumb.is_some() {
            ""
        } else if had_cached {
            "LAST SEEN"
        } else if !want_shot {
            "NOT ON SCREEN"
        } else {
            "CAPTURING"
        };
        let cache_id = stable_id.clone();
        let live_latest = live_feed.as_ref().map(|feed| feed.latest.clone());
        let fallback_id = stable_id.clone();

        let data = preview::Data {
            address: address.to_string(),
            title,
            class,
            workspace,
            icon: icon.map(|path| raster::file(path, 64.)),
            monogram: monogram(&app_name),
            player,
            note: note.into(),
            badge,
            thumb,
            live: live_feed,
            scale,
        };

        let generation = self.preview_gen;
        let address = address.to_string();
        // The card is centred on the anchor rect, so the rect itself sits under the pointer.
        let half = preview::WIDTH / 2.;
        let viewport = f32::from(window.viewport_size().width);
        let x = f32::from(window.mouse_position().x).clamp(half + 8., (viewport - half - 8.).max(half + 8.));
        let anchor = Bounds {
            origin: point(px(x), px(bar_offset(self.shown))),
            size: Size::new(px(1.), px(1.)),
        };
        let parent = window.window_handle();
        let options = WindowOptions {
            titlebar: None,
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(0.), px(0.)),
                size: Size::new(px(preview::WIDTH), px(preview::height(player))),
            })),
            app_id: Some("rshell-bar".into()),
            window_background: WindowBackgroundAppearance::Transparent,
            kind: WindowKind::AnchoredPopup(PopupOptions {
                parent,
                anchor_rect: anchor,
                anchor: PopupAnchor::Top,
                gravity: PopupGravity::Top,
                constraint_adjustment: PopupConstraintAdjustment::SLIDE_X
                    | PopupConstraintAdjustment::SLIDE_Y
                    | PopupConstraintAdjustment::FLIP_X
                    | PopupConstraintAdjustment::FLIP_Y,
                offset: point(px(0.), px(-4.)),
                grab: false,
            }),
            focus: false,
            show: true,
            is_resizable: false,
            ..Default::default()
        };
        let hooks = {
            let weak = cx.entity().downgrade();
            let hover_weak = weak.clone();
            preview::Hooks {
                hover: Rc::new(move |hovered, cx| {
                    let _ = hover_weak.update(cx, |view, cx| view.card_hover(hovered, cx));
                }),
                released: Rc::new(move |cx| {
                    let _ = weak.update(cx, |view, cx| {
                        if view.preview_gen == generation {
                            view.stop_live();
                            view.preview = None;
                            view.preview_card = None;
                            view.preview_address = None;
                            view.preview_held = false;
                            cx.notify();
                        }
                    });
                }),
            }
        };

        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PREVIEW_DELAY).await;
            let Some(task) = this
                .update(cx, |view, cx| {
                    if view.preview_gen != generation || view.preview_held {
                        view.stop_live_if(live_generation);
                        return None;
                    }
                    if !view.preview_allowed(Some(address.as_str()), cx) {
                        view.stop_live_if(live_generation);
                        return None;
                    }
                    let mut data = data;
                    if let Some(packed) = packed {
                        // Do not wait on a saturated worker pool at the first-frame
                        // deadline. The bounded in-memory payload is safe to decode here.
                        data.thumb = decoded.as_mut().and_then(|rx| rx.try_recv().ok().flatten().flatten())
                            .or_else(|| packed.unpack());
                    }
                    Some(cx.open_window(options, move |_, cx| {
                        cx.new(|cx| preview::Preview::new(data, hooks, cx))
                    }))
                })
                .ok()
                .flatten()
            else {
                return;
            };
            let Ok(handle) = task.await else {
                let _ = this.update(cx, |view, _| view.stop_live_if(live_generation));
                return;
            };
            let Ok(card) = handle.entity(cx) else {
                let _ = this.update(cx, |view, _| view.stop_live_if(live_generation));
                return;
            };
            let stored = card.clone();
            let orphan = this
                .update(cx, |view, cx| {
                    if view.preview_gen != generation {
                        return Some(handle);
                    }
                    view.preview = Some(handle);
                    view.preview_card = Some(stored);
                    view.preview_address = Some(address.clone());
                    cx.notify();
                    None
                })
                .ok()
                .flatten();
            if let Some(handle) = orphan {
                let _ = this.update(cx, |view, _| view.stop_live_if(live_generation));
                let _ = handle.update(cx, |_, window, _| window.remove_window());
                return;
            }
            let Some(shot) = shot else {
                let Some(latest) = live_latest else {
                    if !had_cached {
                        card.update(cx, |card, cx| card.set_note("NO PREVIEW", cx));
                    }
                    return;
                };
                let wait_until = Instant::now() + Duration::from_millis(1200);
                loop {
                    if latest.snapshot().is_some() {
                        return;
                    }
                    if latest.error().is_some() || Instant::now() >= wait_until {
                        break;
                    }
                    cx.background_executor().timer(Duration::from_millis(50)).await;
                }
                let fallback = this
                    .update(cx, |view, cx| {
                        if view.preview_gen != generation
                            || view.preview_address.as_deref() != Some(address.as_str())
                        {
                            return None;
                        }
                        if fallback_id.is_empty() {
                            return None;
                        }
                        view.model.read(cx).capture.request(&fallback_id, max)
                    })
                    .ok()
                    .flatten();
                match fallback {
                    Some(shot) => match shot.await {
                        Ok(Ok(thumb)) => {
                            let _ = this.update(cx, |view, _| view.cache_preview(cache_id, thumb.clone()));
                            if !had_cached {
                                card.update(cx, |card, cx| {
                                    card.set_thumbnail(thumb, scale, cx);
                                    card.clear_badge(cx);
                                });
                            }
                        }
                        Ok(Err(error)) => {
                            eprintln!("preview: fallback capture failed: {error}");
                            if !had_cached {
                                card.update(cx, |card, cx| card.set_note("NO PREVIEW", cx));
                            }
                        }
                        Err(_) => {
                            if !had_cached {
                                card.update(cx, |card, cx| card.set_note("NO PREVIEW", cx));
                            }
                        }
                    },
                    None => {
                        if !had_cached {
                            card.update(cx, |card, cx| card.set_note("NO PREVIEW", cx));
                        }
                    }
                }
                return;
            };
            match shot.await {
                Ok(Ok(thumb)) => {
                    let _ = this.update(cx, |view, _| view.cache_preview(cache_id, thumb.clone()));
                    // A card that opened from the cache keeps that frame: swapping it
                    // for the fresh capture a moment later reads as a late load.
                    if !had_cached {
                        card.update(cx, |card, cx| {
                            card.set_thumbnail(thumb, scale, cx);
                            card.clear_badge(cx);
                        });
                    }
                }
                Ok(Err(error)) => {
                    eprintln!("preview: capture failed: {error}");
                    if !had_cached {
                        card.update(cx, |card, cx| card.set_note("NO PREVIEW", cx));
                    }
                }
                Err(_) => {
                    if !had_cached {
                        card.update(cx, |card, cx| card.set_note("NO PREVIEW", cx));
                    }
                }
            }
        })
        .detach();
    }

    /// Remembers the last good picture of a window. A window that scrolls off the
    /// output keeps this frame, so its card still shows something useful.
    fn cache_preview(&mut self, stable_id: String, thumb: Thumbnail) {
        self.store_preview(stable_id, CachedThumbnail::Raw(thumb), Instant::now());
    }

    fn store_preview(&mut self, stable_id: String, thumb: CachedThumbnail, at: Instant) {
        if stable_id.is_empty() {
            return;
        }
        if self.preview_cache.len() >= PREVIEW_CACHE_MAX && !self.preview_cache.contains_key(&stable_id) {
            let oldest = self
                .preview_cache
                .iter()
                .min_by_key(|(_, cached)| cached.at)
                .map(|(id, _)| id.clone());
            if let Some(id) = oldest {
                self.preview_cache.remove(&id);
            }
        }
        self.preview_cache.insert(stable_id, CachedPreview { thumb, at });
    }

    fn card_hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.preview_held = hovered;
        if !hovered {
            self.schedule_preview_close(cx);
        }
    }

    fn schedule_preview_close(&mut self, cx: &mut Context<Self>) {
        let generation = self.preview_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PREVIEW_GRACE).await;
            let _ = this.update(cx, |view, cx| {
                if view.preview_gen == generation && !view.preview_held {
                    view.close_preview(cx);
                }
            });
        })
        .detach();
    }

    fn close_preview(&mut self, cx: &mut Context<Self>) {
        self.stop_live();
        self.preview_gen += 1;
        self.preview_held = false;
        self.preview_card = None;
        self.preview_address = None;
        if let Some(preview) = self.preview.take() {
            let _ = preview.update(cx, |_, window, _| window.remove_window());
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrow_workspace_strip_keeps_the_active_tab_and_never_partially_clips() {
        let ids: Vec<_> = (1..=11).chain([99]).collect();
        for width in [480., 720., 1152.] {
            let room = bar_side_width(width, 31) - SIDE_PAD - 4.;
            for active in [1, 5, 99] {
                let layout = workspace_layout(&ids, active, room);
                let visible = &ids[layout.visible.clone()];
                assert!(visible.contains(&active));
                assert!(layout.width <= room);
                assert!(visible.iter().map(|&id| workspace_tab_width(id)).sum::<f32>() <= room);
            }
        }
        let narrow = workspace_layout(&ids, 99, 283.);
        assert!(narrow.overflow);
        assert!(narrow.visible.start > 0);
        assert_eq!(narrow.visible.end, ids.len());
        assert_eq!(workspace_layout(&ids, 99, 1000.).visible, 0..ids.len());
        assert_eq!(workspace_layout(&[], 99, 150.).visible, 0..0);
    }


    #[test]
    fn bar_input_is_limited_to_configured_bar() {
        let normal = Size::new(px(2560.), px(BAR_H));
        assert_eq!(Input::Full.region(normal).unwrap().size, normal);
        let edge = Input::Edge.region(normal).unwrap();
        assert_eq!(edge.origin.y, px(BAR_H - HOT_EDGE));
        assert_eq!(edge.size.height, px(HOT_EDGE));

        let oversized = Size::new(px(2560.), px(1440.));
        for input in [Input::Full, Input::Edge] {
            assert_eq!(input.region(oversized), None);
        }
    }

    #[test]
    fn fullscreen_keeps_an_auto_hidden_bar_up() {
        // A focused fullscreen window suspends auto-hide: no edge to hit, the bar stays.
        assert!(bar_shown(true, true, false, false));
        // Outside fullscreen, auto-hide still tucks the bar away until the pointer edge.
        assert!(!bar_shown(true, false, false, false));
        assert!(bar_shown(true, false, true, false));
        assert!(bar_shown(true, false, false, true));
        // A permanent bar ignores the flags entirely.
        assert!(bar_shown(false, false, false, false));
    }

    #[test]
    fn reads_offscreen_preview() {
        assert!(BarConfig::from_value(&serde_json::json!({ "offscreen_preview": true })).offscreen_preview);
        assert!(!BarConfig::from_value(&serde_json::Value::Null).offscreen_preview);
    }

    #[test]
    fn reads_live_preview_mode() {
        let parse = |value: serde_json::Value| BarConfig::from_value(&value).live_preview;
        assert_eq!(parse(serde_json::Value::Null), LivePreview::Auto);
        assert_eq!(parse(serde_json::json!({ "live_preview": "always" })), LivePreview::Always);
        assert_eq!(parse(serde_json::json!({ "live_preview": "never" })), LivePreview::Never);
        assert_eq!(parse(serde_json::json!({ "live_preview": "nonsense" })), LivePreview::Auto);
    }

    #[test]
    fn cycles_windows_in_taskbar_order_and_wraps() {
        let windows = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        assert_eq!(next_window(&windows, "b", 1).as_deref(), Some("c"));
        assert_eq!(next_window(&windows, "c", 1).as_deref(), Some("a"));
        assert_eq!(next_window(&windows, "a", -1).as_deref(), Some("c"));
        assert_eq!(next_window(&windows, "c", -1).as_deref(), Some("b"));
        assert_eq!(next_window(&windows, "missing", 1).as_deref(), Some("a"));
        assert_eq!(next_window(&windows, "missing", -1).as_deref(), Some("c"));
        assert_eq!(next_window(&windows[..1], "a", 1), None);
        assert_eq!(next_window(&[], "a", 1), None);
    }

    #[test]
    fn compact_bar_keeps_a_drawer_and_wide_bar_keeps_room_for_tasks() {
        assert_eq!(task_slots(680.), 1);
        assert!(task_slots(2560.) > 20);
        assert_eq!(tray_slots(680., 5, 1), 2);
        assert_eq!(inline_tray_count(6, 0, 2), 1);
        assert_eq!(inline_tray_count(6, 5, 2), 1);
        assert_eq!(inline_tray_count(6, 2, 1), 0);
        assert_eq!(inline_tray_count(6, 0, 6), 6);
    }

    #[test]
    fn tasks_follow_the_active_workspace_of_their_own_output() {
        let monitor = hypr::Monitor {
            id: 1,
            active_workspace: hypr::WorkspaceRef { id: 4, ..Default::default() },
            ..Default::default()
        };
        let mut client = hypr::Client {
            monitor: 1,
            workspace: hypr::WorkspaceRef { id: 4, ..Default::default() },
            ..Default::default()
        };
        assert!(task_on_bar(&client, Some(&monitor)));
        client.workspace.id = 5;
        assert!(!task_on_bar(&client, Some(&monitor)));
        client.workspace.id = 4;
        client.monitor = 2;
        assert!(!task_on_bar(&client, Some(&monitor)));
    }

    #[test]
    fn windows_are_visible_only_where_their_box_intersects_the_monitor() {
        let monitor = hypr::Monitor { x: 0, y: 0, width: 2560, height: 1440, ..Default::default() };
        let mut client = hypr::Client { at: [3000, 0], size: [800, 600], ..Default::default() };
        assert!(!window_on_monitor(&client, &monitor));
        client.at = [2500, 0];
        assert!(window_on_monitor(&client, &monitor));
        client.at = [-100, 0];
        assert!(window_on_monitor(&client, &monitor));
        client.at = [-900, 0];
        assert!(!window_on_monitor(&client, &monitor));

        // A 2x monitor reports physical 3840x2160 but layout coordinates are 1920x1080.
        let scaled = hypr::Monitor { x: 0, y: 0, width: 3840, height: 2160, scale: 2.0, ..Default::default() };
        let client = hypr::Client { at: [2000, 0], size: [800, 600], ..Default::default() };
        assert!(!window_on_monitor(&client, &scaled));
        let client = hypr::Client { at: [1500, 0], size: [500, 600], ..Default::default() };
        assert!(window_on_monitor(&client, &scaled));
    }

    #[test]
    fn workspace_scroll_stays_on_this_monitor() {
        assert_eq!(next_monitor_workspace(&[1, 2, 3], 1, 1), Some(2));
        assert_eq!(next_monitor_workspace(&[1, 2, 3], 3, 1), Some(1));
        assert_eq!(next_monitor_workspace(&[1, 2, 3], 1, -1), Some(3));
        assert_eq!(next_monitor_workspace(&[5], 5, 1), Some(5));
        assert_eq!(next_monitor_workspace(&[], 0, 1), None);
    }

    #[test]
    fn formats_last_seen_age() {
        assert_eq!(seen_badge(Duration::from_secs(30)), "SEEN NOW");
        assert_eq!(seen_badge(Duration::from_secs(120)), "SEEN 2M AGO");
    }

    #[test]
    fn reads_hidden_tray_ids() {
        let c = BarConfig::from_value(&serde_json::json!({"autohide": true, "tray_hidden": ["Throne", 7, "steam"]}));
        assert!(c.autohide);
        assert_eq!(c.tray_hidden, ["Throne", "steam"]);
        assert!(BarConfig::from_value(&serde_json::Value::Null).tray_hidden.is_empty());
    }

    #[test]
    fn tray_id_falls_back_to_title() {
        let mut item = TrayItem {
            key: ":1.5/StatusNotifierItem".into(),
            id: "KeePassXC".into(),
            title: "KeePassXC - db".into(),
            tooltip: String::new(),
            status: tray::Status::Active,
            icon: TrayIcon::None,
            has_menu: true,
            item_is_menu: false,
        };
        assert_eq!(tray_id(&item), "KeePassXC");
        item.id = " ".into();
        assert_eq!(tray_id(&item), "KeePassXC - db");
    }

    #[test]
    fn tray_name_drops_electron_suffix() {
        let item = TrayItem {
            key: "org.freedesktop.StatusNotifierItem-1-1/StatusNotifierItem".into(),
            id: "Bitwarden_status_icon_1".into(),
            title: String::new(),
            tooltip: String::new(),
            status: tray::Status::Active,
            icon: TrayIcon::None,
            has_menu: true,
            item_is_menu: false,
        };
        assert_eq!(tray_name(&item), "Bitwarden");
        let odd = TrayItem { id: "x_status_icon_beta".into(), ..item };
        assert_eq!(tray_name(&odd), "x_status_icon_beta");
    }
}

#[cfg(test)]
mod compact_preview_tests {
    use super::*;
    #[test]
    fn exact_bgra_and_small_raw_fallback() {
        let pixels = [17, 74, 240, 91].repeat(256 * 128);
        let packed = CachedThumbnail::pack(Thumbnail { width: 256, height: 128, bgra: Arc::new(pixels.clone()) });
        assert!(matches!(packed, CachedThumbnail::Packed(_)));
        let image = packed.unpack().unwrap();
        assert_eq!((image.width, image.height), (256, 128));
        assert_eq!(*image.bgra, pixels);
        let pixels = Arc::new(vec![10, 20, 30, 40]);
        let raw = CachedThumbnail::pack(Thumbnail { width: 1, height: 1, bgra: pixels.clone() });
        assert!(matches!(raw, CachedThumbnail::Raw(_)));
        assert!(Arc::ptr_eq(&raw.unpack().unwrap().bgra, &pixels));
    }
}
