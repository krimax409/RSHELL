//! Native Classic: the same connection owns the bar, launcher, seat and their buffers.
//! A bar keeps an invisible 2 px input edge, not its heavy rendered frame.
use crate::{
    Result,
    classic_bar_data::{BarAction, BarSettings, Clock},
    classic_bar_popup_scene::{self, PopupEntry, PopupGlyph, PopupItem, PopupMenu},
    classic_bar_scene::{self, BarFrame, BarHit, TrayCell},
    classic_endpoint::Endpoint,
    classic_folder_edit::FolderEdit,
    classic_geometry::{
        BAR_HEIGHT, Canvas, HOT_EDGE, MenuPlacement, Pixels, Rect, ground, premultiplied_bgra,
    },
    classic_icons::{self, Icon},
    classic_menu_model::{self, Action, ClassicMenu, Key},
    classic_menu_scene::{self, ContextAction, MenuContext, MenuHit, MenuStyle, ScrollState},
    classic_motion::{Motion, MotionSample, Visual},
    classic_painter::{IconRequest, Painter},
    classic_popup_model::{self, PopupAction, PopupModel},
    classic_popup_timing::PopupTiming,
    classic_popup_transport::{AnchorRect, LogicalSize, Popup, PopupId},
    classic_power::{PowerChoice, PowerView, external_panel},
    classic_raster_pages::RasterPages,
    classic_task_popup::{TaskAction, TaskPopup, launcher_for_window},
    classic_tray::{ClassicTray, TrayMenuReply, TrayRequest, TrayTarget},
    live_native::Command,
    monotonic_ns, read_keymap,
};
#[path = "classic_ime.rs"]
mod ime;
use crate::{
    classic_center_pages::{Pages, Receipt},
    classic_center_scene as center,
    classic_center_worker::SystemWorker,
    classic_system as system,
};
use ime::Ime;
use rshell_tray_core::tray::{MenuNode, Status, TrayIcon};
use std::{
    collections::{BTreeMap, HashSet},
    fs::File,
    io::{self, Write},
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{fs::FileExt, net::UnixDatagram},
    },
    sync::mpsc::{self, Receiver, SyncSender},
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum,
    backend::WaylandError,
    delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_region,
        wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_subcompositor, wl_subsurface, wl_surface,
    },
};
use wayland_protocols::wp::{
    fractional_scale::v1::client::{wp_fractional_scale_manager_v1, wp_fractional_scale_v1},
    presentation_time::client::{wp_presentation, wp_presentation_feedback},
    viewporter::client::{wp_viewport, wp_viewporter},
};
use wayland_protocols::xdg::shell::client::{xdg_popup, xdg_positioner, xdg_surface, xdg_wm_base};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1 as shell, zwlr_layer_surface_v1 as layer,
};
use xkbcommon::xkb;

const DEFAULT_EDGE_DWELL: Duration = Duration::ZERO;
const MAX_EDGE_DWELL_MS: u64 = 2_000;
const HIDE: Duration = Duration::from_millis(450);
const PEEK: Duration = Duration::from_millis(1600);
const FOCUS_GRACE: Duration = Duration::from_millis(18);
const POPUP_PREPARE: Duration = Duration::from_millis(1400);
const POPUP_LEAVE: Duration = Duration::from_millis(290);
const MAX_OUTPUTS: usize = 8;
const MAX_PIXEL_BYTES: usize = 128 * 1024 * 1024;
const MAX_ICON_REQUESTS: usize = 48;
const PIN_CLICK_SLOP: f64 = 6.;
const PIN_SCROLL_FRAME: Duration = Duration::from_millis(16);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SurfaceId {
    Bar(u32),
    Menu(u64),
    Popup(PopupId),
}

fn cancel_menu_press_on(left: &mut Option<(SurfaceId, f64, f64)>, generation: u64) -> bool {
    if left.is_some_and(|(id, _, _)| id == SurfaceId::Menu(generation)) {
        *left = None;
        true
    } else {
        false
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DrawBuffer {
    Blank,
    Bar(u32),
    Panel(u64),
    MenuBackdrop,
    Popup(PopupId),
    Preview(PopupId, usize, u64),
}

struct PresentationMark {
    surface: SurfaceId,
    // Timestamp at delivery of the actual wl_pointer.enter on the hidden bar.
    edge_ns: Option<i128>,
    sequence: u64,
}

#[derive(Clone, Copy)]
struct FrameTicket {
    surface: SurfaceId,
    sequence: u64,
}

#[derive(Default)]
struct Animation {
    model: Motion,
    previous: Option<MotionSample>,
    ticket: Option<u64>,
    due: bool,
    by_callback: bool,
    pulse: bool,
    phase: Option<&'static str>,
}

impl Animation {
    fn cancel(&mut self) {
        // The compositor owns an outstanding callback. Keep its slot until
        // Done so a hidden/occluded surface never accumulates requests.
        self.model.reset();
        self.previous = None;
        self.due = false;
        self.by_callback = false;
        self.pulse = false;
        self.phase = None;
    }

    fn target(&mut self, r: Option<Rect>, now: Instant) {
        if self.model.set_hover(r, now) {
            self.changed("hover");
        }
    }

    fn changed(&mut self, phase: &'static str) {
        self.phase = Some(phase);
        self.due = true;
        self.by_callback = false;
    }

    fn begin_pulse(&mut self, phase: &'static str) {
        self.pulse = true;
        self.changed(phase);
    }

    fn sample(&mut self, now: Instant, enabled: bool) -> Option<MotionSample> {
        if !enabled {
            return None;
        }
        if std::mem::take(&mut self.pulse) {
            self.model.pulse(now);
        }
        Some(self.model.sample(now))
    }

    fn damage(&self, sample: Option<MotionSample>, pulse_rule: Rect) -> Option<Rect> {
        let mut r = self
            .previous
            .iter()
            .chain(sample.iter())
            .flat_map(MotionSample::damage_rects)
            .reduce(Rect::union);
        if sample.is_some_and(|s| s.pulse != 0)
            || self.previous.is_some_and(|s| s.pulse != 0)
            || matches!(self.phase, Some("focus" | "reveal"))
        {
            r = Some(r.map_or(pulse_rule, |r| r.union(pulse_rule)));
        }
        r.map(|r| Rect::new(r.x - 1., r.y - 1., r.w + 2., r.h + 2.))
    }

    fn complete(
        &mut self,
        sample: Option<MotionSample>,
        surface: &wl_surface::WlSurface,
        tag: FrameTicket,
        qh: &QueueHandle<Classic>,
    ) {
        let animate = sample.is_some_and(|s| s.animating)
            || sample.is_some() && self.model.sample(Instant::now()).animating;
        if animate && self.ticket.is_none() {
            self.ticket = Some(tag.sequence);
            surface.frame(qh, tag);
        }
        self.previous = sample;
        self.due = false;
        self.by_callback = false;
        if !animate {
            self.phase = None;
        }
    }

    fn frame_done(&mut self, ticket: u64, now: Instant) {
        if self.ticket != Some(ticket) {
            return;
        }
        self.ticket = None;
        // Include the last, exact endpoint when a compositor misses samples.
        if self.model.sample(now).animating || self.previous.is_some() && self.phase.is_some() {
            if !self.due {
                self.by_callback = true;
            }
            self.due = true;
        }
    }
}

#[derive(Default)]
struct Raster {
    pages: Option<RasterPages>,
    size: (u32, u32),
}

impl Raster {
    fn bytes(&self) -> &[u8] {
        self.pages
            .as_ref()
            .expect("raster was prepared before attach")
            .bytes()
    }

    fn begin(
        &mut self,
        size: (u32, u32),
        logical: (f32, f32),
        damage: Option<Rect>,
    ) -> Result<(Canvas<'_>, Option<Pixels>)> {
        let same = self.size == size && self.pages.is_some();
        if !same {
            self.pages = Some(RasterPages::zeroed(rgba_size(size.0, size.1)?)?);
            self.size = size;
        }
        let full = !same || damage.is_none();
        let bytes = self
            .pages
            .as_mut()
            .expect("raster pages were provided")
            .bytes_mut();
        if full && same {
            bytes.fill(0);
        }
        let mut canvas = Canvas::new(bytes, size.0, size.1, logical.0, logical.1)
            .ok_or("invalid Classic canvas dimensions")?;
        let pixels = damage
            .filter(|_| !full)
            .map(|rect| canvas.restrict_damage(rect));
        Ok((canvas, pixels))
    }
}

fn edge_dwell(value: Option<&str>) -> Duration {
    value
        .and_then(|ms| ms.parse::<u64>().ok())
        .filter(|&ms| ms <= MAX_EDGE_DWELL_MS)
        .map_or(DEFAULT_EDGE_DWELL, Duration::from_millis)
}

#[derive(Default)]
struct Visibility {
    inside: bool,
    armed: bool,
    shown: bool,
    deadline: Option<Instant>,
}
impl Visibility {
    fn enter(&mut self, now: Instant, dwell: Duration) {
        self.inside = true;
        self.deadline = (!self.armed && !dwell.is_zero()).then(|| now + dwell);
    }
    fn leave(&mut self, now: Instant) {
        self.inside = false;
        self.deadline = self.armed.then_some(now + HIDE);
    }
    fn settle(&mut self, now: Instant, autohide: bool, fullscreen: bool, held: bool) -> bool {
        // Zero dwell has no reveal deadline: the poll loop settles it in
        // this turn, after dispatching the current Wayland input batch. A
        // leave in that batch wins before drawing; a shown bar still keeps
        // the ordinary hide grace when the pointer leaves.
        if self.deadline.is_none_or(|deadline| deadline <= now) {
            self.deadline = None;
            self.armed = self.inside;
        }
        let visible = fullscreen || !autohide || self.armed || held;
        if self.shown != visible {
            self.shown = visible;
            true
        } else {
            false
        }
    }
}

struct Layer {
    surface: wl_surface::WlSurface,
    role: layer::ZwlrLayerSurfaceV1,
    viewport: Option<wp_viewport::WpViewport>,
    fraction: Option<wp_fractional_scale_v1::WpFractionalScaleV1>,
    preferred: Option<u32>,
    width: u32,
    height: u32,
}
impl Layer {
    fn configured(&self) -> bool {
        self.width > 0 && self.height > 0
    }
    fn destroy(self) {
        if let Some(fraction) = self.fraction {
            fraction.destroy();
        }
        if let Some(viewport) = self.viewport {
            viewport.destroy();
        }
        self.role.destroy();
        self.surface.destroy();
    }
}

struct Output {
    proxy: wl_output::WlOutput,
    name: String,
    integer_scale: u32,
    layer: Layer,
    visibility: Visibility,
    dirty: bool,
    pending: u8,
    hits: Vec<(Rect, BarHit)>,
    tray_targets: Vec<Option<TrayTarget>>,
    lab_edge_ns: Option<i128>,
    animation: Animation,
    raster: Raster,
}
/// Output metadata without a layer surface for the explicitly barless daemon.
struct BareOutput {
    proxy: wl_output::WlOutput,
    name: String,
    integer_scale: u32,
}

fn menu_output<'a>(
    bars: &'a BTreeMap<u32, Output>,
    bare: Option<&'a BTreeMap<u32, BareOutput>>,
    id: u32,
) -> Option<(&'a wl_output::WlOutput, &'a str, u32)> {
    if let Some(bare) = bare {
        bare.get(&id)
            .map(|o| (&o.proxy, o.name.as_str(), o.integer_scale))
    } else {
        bars.get(&id)
            .map(|o| (&o.proxy, o.name.as_str(), o.integer_scale))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum PinDrop {
    Before(classic_menu_model::Item),
    After(classic_menu_model::Item),
    Into(classic_menu_model::Item),
    InFolder(classic_menu_model::Item, bool),
    End,
}

struct PinDrag {
    item: classic_menu_model::Item,
    source: crate::state::Dragged,
    active: bool,
    redraw: bool,
    scroll_at: Option<Instant>,
}

impl PinDrag {
    fn source_is_current(&self, cat: &crate::native_catalog::Catalog) -> bool {
        use crate::state::Dragged;
        let expected = match &self.source { Dragged::App(id) | Dragged::Folder(id) => id.as_str() };
        pin_key(cat, self.item) == Some(expected)
    }
}

fn pin_drop(
    hits: &[(Rect, MenuHit)],
    source: classic_menu_model::Item,
    x: f64,
    y: f64,
) -> Option<(PinDrop, Rect)> {
    use classic_menu_model::Item;
    let (r, zone) = hits
        .iter()
        .rev()
        .find(|(r, h)| r.contains(x, y) && matches!(h, MenuHit::Item(_) | MenuHit::PinTile(_) | MenuHit::PinEnd))?;
    let drop = match *zone {
        MenuHit::PinEnd => PinDrop::End,
        MenuHit::PinTile(target) | MenuHit::Item(target) if target == source => return None,
        MenuHit::Item(target) if matches!(source, Item::App(_)) => {
            PinDrop::InFolder(target, x >= f64::from(r.mid_x()))
        }
        MenuHit::PinTile(target) => {
            let frac = (x - f64::from(r.x)) / f64::from(r.w);
            match source {
                Item::Folder(_) if frac < 0.5 => PinDrop::Before(target),
                Item::Folder(_) => PinDrop::After(target),
                Item::App(_) if frac < 0.25 => PinDrop::Before(target),
                Item::App(_) if frac > 0.75 => PinDrop::After(target),
                Item::App(_) => PinDrop::Into(target),
            }
        }
        _ => return None,
    };
    Some((drop, *r))
}

fn drag_drop(
    cat: &crate::native_catalog::Catalog,
    state: &ClassicMenu, scroll: &ScrollState, drag: &PinDrag, x: f64, y: f64,
) -> Option<(PinDrop, Rect)> {
    use crate::{classic_menu_model::Item, state::{Dragged, Pin}};
    let hit = classic_menu_scene::drag_target(state, scroll, x, y)?;
    let (drop, rect) = pin_drop(&[hit], drag.item, x, y)?;
    if let (PinDrop::Into(Item::Folder(index)), Dragged::App(id)) = (drop, &drag.source)
        && matches!(cat.pins().get(index), Some(Pin::Folder { apps, .. }) if apps.contains(id))
    {
        // A member is already inside this folder; the middle is not a target.
        return None;
    }
    Some((drop, rect))
}

fn pin_key(
    catalog: &crate::native_catalog::Catalog,
    item: classic_menu_model::Item,
) -> Option<&str> {
    use classic_menu_model::Item;
    match item {
        Item::App(index) => catalog.entries().get(index).map(|a| a.id.as_str()),
        Item::Folder(index) => match catalog.pins().get(index)? {
            crate::state::Pin::Folder { apps, .. } => apps.first().map(String::as_str),
            _ => None,
        },
    }
}

struct Menu {
    generation: u64,
    layer: Layer,
    output: Option<u32>,
    panel: wl_surface::WlSurface,
    panel_link: wl_subsurface::WlSubsurface,
    panel_viewport: Option<wp_viewport::WpViewport>,
    state: ClassicMenu,
    scroll: ScrollState,
    placement: Option<MenuPlacement>,
    pending: u8,
    focused: bool,
    focus_loss: Option<Instant>,
    search_engaged: bool,
    folder_edit: Option<Box<FolderEdit>>,
    last_folder_edit: u64,
    ime_cursor_rect: Option<(i32, i32, i32, i32)>,
    dirty: bool,
    power: Option<PowerView>,
    context: Option<Box<MenuContext>>,
    animation: Animation,
    raster: Raster,
    overlay: Option<MenuOverlay>,
    hits: Vec<(Rect, MenuHit)>,
    drag: Option<PinDrag>,
    drag_painted: Option<Rect>,
}
impl Menu {
    fn rename_folder(&mut self, catalog: &crate::native_catalog::Catalog) -> bool {
        let classic_menu_model::View::Folder(index) = self.state.view() else { return false };
        if self.folder_edit.is_none()
            && let Some(target) = catalog.folder_rename_target(index)
        {
            self.state.set_preedit(String::new());
            self.folder_edit = Some(Box::new(FolderEdit::new(
                target, serial(&mut self.last_folder_edit),
            )));
            self.dirty = true;
            return true;
        }
        false
    }

    fn finish_folder_edit(&mut self, catalog: &mut crate::native_catalog::Catalog) -> bool {
        let Some(edit) = self.folder_edit.as_mut() else { return true };
        if edit.composing() {
            return false;
        }
        let accepted = edit.commit(catalog);
        if accepted {
            self.folder_edit = None;
        }
        self.dirty = true;
        accepted
    }

    fn composing_text(&self) -> bool {
        self.folder_edit.as_ref().map_or_else(
            || !self.state.preedit().is_empty(),
            |edit| edit.composing(),
        )
    }

    fn destroy(self) {
        self.panel_link.destroy();
        if let Some(viewport) = self.panel_viewport {
            viewport.destroy();
        }
        self.panel.destroy();
        self.layer.destroy();
        if let Some(overlay) = self.overlay {
            overlay.destroy();
        }
    }
}

#[derive(Clone)]
enum BarPopupAction {
    Center(center::Target, Option<Receipt>),
    Task(TaskAction),
    Tray(PopupAction),
    Settings(SettingsAction),
}

#[derive(Clone, Copy)]
enum SettingsAction {
    Autohide,
    Seconds,
    Layout,
    Panel,
    Notifications,
}
struct SettingsPopup {
    autohide: bool,
    seconds: bool,
}
impl SettingsPopup {
    fn with_menu<R>(&self, render: impl FnOnce(&PopupMenu<'_, SettingsAction>) -> R) -> R {
        let entry = |label, glyph, check, primary| {
            PopupEntry::Item(PopupItem {
                label,
                glyph,
                check,
                enabled: true,
                submenu: false,
                primary: Some(primary),
                secondary: None,
            })
        };
        render(&PopupMenu {
            title: "Taskbar",
            tag: "RSHELL",
            entries: &[
                entry(
                    "Auto-hide the taskbar",
                    PopupGlyph::None,
                    Some(self.autohide),
                    &SettingsAction::Autohide,
                ),
                entry(
                    "Seconds on the clock",
                    PopupGlyph::None,
                    Some(self.seconds),
                    &SettingsAction::Seconds,
                ),
                PopupEntry::Separator,
                entry(
                    "Next keyboard layout",
                    PopupGlyph::None,
                    None,
                    &SettingsAction::Layout,
                ),
                entry(
                    "Control center",
                    PopupGlyph::Svg(crate::asset_glyphs::BAR_PANEL),
                    None,
                    &SettingsAction::Panel,
                ),
                entry(
                    "Notifications",
                    PopupGlyph::Svg(crate::asset_glyphs::BAR_BELL),
                    None,
                    &SettingsAction::Notifications,
                ),
            ],
        })
    }
}

struct PreviewCard {
    live: bool,
    frame: crate::capture::Thumbnail,
    address: String,
    title: String,
}

#[derive(Default)]
struct CenterPopup {
    view: center::View,
    // These pages hold only the CPU staging pixels, never the compositor's
    // wl_shm buffer. Keep them out of malloc and drop them with this popup.
    raster: Raster,
    metrics: system::Model,
    worker: Option<SystemWorker>,
    system_attempted: bool,
    pages: Pages,
    max_scroll: f32,
    power_key: crate::classic_center_power::ActivationKey,
}

impl CenterPopup {
    fn set_target(&mut self, target: center::Target, now: Instant) -> bool {
        self.view.focus = Some(target);
        match target {
            center::Target::Tab(tab) if self.view.tab != tab => {
                self.view.tab = tab;
                self.view.selected = None;
                self.metrics.set_visible_tab(None, now);
                self.worker = None;
                self.system_attempted = false;
                self.pages.leave();
                self.max_scroll = 0.;
                true
            }
            center::Target::Sort(sort) => {
                self.view.descending = self.view.sort != sort || !self.view.descending;
                self.view.sort = sort;
                self.view.selected = None;
                true
            }
            center::Target::Task(task) => {
                self.view.selected = Some(task);
                false
            }
            _ => false,
        }
    }
}

enum PopupView {
    Center(Box<CenterPopup>),
    Preview(PreviewCard),
    Tasks(TaskPopup),
    Tray(PopupModel),
    Settings(SettingsPopup),
    Context {
        model: PopupModel,
        request: TrayRequest,
        root: Box<MenuNode>,
        path: Vec<usize>,
        hidden: bool,
    },
}
impl PopupView {
    fn center_raster(&mut self) -> Option<&mut Raster> {
        match self {
            Self::Center(panel) => Some(&mut panel.raster),
            _ => None,
        }
    }

    fn size(&self) -> (u32, u32) {
        match self {
            Self::Center(_) => center::preferred_size(),
            Self::Preview(_) => (360, 230),
            Self::Tasks(m) => m.with_menu(classic_bar_popup_scene::preferred_size),
            Self::Settings(m) => m.with_menu(classic_bar_popup_scene::preferred_size),
            Self::Tray(m) | Self::Context { model: m, .. } => {
                m.with_menu(classic_bar_popup_scene::preferred_size)
            }
        }
    }

    fn request(&self) -> Option<&TrayRequest> {
        match self {
            Self::Context { request, .. } => Some(request),
            _ => None,
        }
    }

    fn scoped_keyboard(&self) -> bool {
        self.request().is_some() || matches!(self, Self::Center(_))
    }

    fn path(&self) -> Option<&[usize]> {
        match self {
            Self::Context { path, .. } => Some(path),
            _ => None,
        }
    }
}
struct PopupRow {
    index: usize,
    rect: Rect,
    primary: Option<BarPopupAction>,
    secondary: Option<BarPopupAction>,
}
#[derive(Clone, Copy, Eq, PartialEq)]
struct PreviewGeometry {
    logical: (u32, u32),
    pixels: (u32, u32),
    scale: u32,
    integer: u32,
}

struct PreviewSlot<T> {
    geometry: PreviewGeometry,
    epoch: u64,
    busy: bool,
    storage: T,
}

struct PreviewSlots<T> {
    slots: [Option<PreviewSlot<T>>; 2],
    epoch: u64,
}

impl<T> Default for PreviewSlots<T> {
    fn default() -> Self {
        Self {
            slots: [None, None],
            epoch: 0,
        }
    }
}

impl<T> PreviewSlots<T> {
    fn available(&self, geometry: PreviewGeometry) -> Option<usize> {
        self.slots
            .iter()
            .position(|slot| {
                slot.as_ref()
                    .is_some_and(|slot| !slot.busy && slot.geometry == geometry)
            })
            .or_else(|| {
                self.slots
                    .iter()
                    .position(|slot| slot.as_ref().is_none_or(|slot| !slot.busy))
            })
    }

    fn prepare<E>(
        &mut self,
        i: usize,
        geometry: PreviewGeometry,
        create: impl FnOnce(u64) -> std::result::Result<T, E>,
    ) -> std::result::Result<Option<&mut PreviewSlot<T>>, E> {
        let Some(slot) = self.slots.get_mut(i) else {
            return Ok(None);
        };
        if slot.as_ref().is_some_and(|s| s.busy) {
            return Ok(None);
        }
        if slot.as_ref().is_none_or(|s| s.geometry != geometry) {
            self.epoch = self.epoch.wrapping_add(1);
            // Retire old storage before allocation so even replacement
            // never needs a third client-owned SHM buffer or fd.
            drop(slot.take());
            *slot = Some(PreviewSlot {
                geometry,
                epoch: self.epoch,
                busy: false,
                storage: create(self.epoch)?,
            });
        }
        Ok(slot.as_mut())
    }

    fn release(&mut self, i: usize, epoch: u64, owns: impl FnOnce(&T) -> bool) {
        if let Some(slot) = self.slots.get_mut(i).and_then(Option::as_mut)
            && slot.epoch == epoch
            && slot.busy
            && owns(&slot.storage)
        {
            slot.busy = false;
        }
    }
}

struct PreviewStorage {
    file: File,
    buffer: wl_buffer::WlBuffer,
}

impl Drop for PreviewStorage {
    fn drop(&mut self) {
        // A busy buffer may be destroyed on close: its backing is never
        // written again, and the compositor owns its own reference to it.
        self.buffer.destroy();
    }
}

#[derive(Default)]
struct PreviewBuffers {
    slots: PreviewSlots<PreviewStorage>,
    raster: Raster,
}

struct BarPopup {
    id: PopupId,
    output: u32,
    anchor: Rect,
    transport: Popup,
    view: PopupView,
    size: Option<LogicalSize>,
    opened: bool,
    dirty: bool,
    pending_buffers: u8,
    preview_buffers: Option<Box<PreviewBuffers>>,
    keyboard_focused: bool,
    keyboard_lost: bool,
    timing: PopupTiming,
    scroll: f32,
    hover: Option<usize>,
    hits: Vec<PopupRow>,
}
struct PendingPopup {
    output: u32,
    anchor: Rect,
    request: TrayRequest,
    expire: Instant,
}

enum IconWork {
    Decode(IconRequest),
    Resolve(Vec<(String, Option<String>)>),
}
enum IconOutcome {
    Decoded(IconRequest, Option<Icon>),
    Resolved(Vec<(String, Option<std::path::PathBuf>)>),
}
struct Icons {
    wake: UnixDatagram,
    work: SyncSender<IconWork>,
    results: Receiver<IconOutcome>,
    pending: HashSet<IconRequest>,
}
impl Icons {
    fn new() -> io::Result<Self> {
        let (wake, send) = UnixDatagram::pair()?;
        wake.set_nonblocking(true)?;
        send.set_nonblocking(true)?;
        let (tx, rx) = mpsc::sync_channel::<IconWork>(MAX_ICON_REQUESTS);
        let (out, results) = mpsc::sync_channel(MAX_ICON_REQUESTS);
        std::thread::Builder::new()
            .name("classic-icons".into())
            .spawn(move || {
                while let Ok(work) = rx.recv() {
                    let result = match work {
                        IconWork::Decode(request) => {
                            let icon = classic_icons::decode_file(&request.path, request.side);
                            IconOutcome::Decoded(request, icon)
                        }
                        IconWork::Resolve(items) => {
                            let names: Vec<_> = items
                                .iter()
                                .flat_map(|(id, icon)| {
                                    icon.as_deref().into_iter().chain([id.as_str()])
                                })
                                .collect();
                            let found = crate::icons::resolve(&names);
                            IconOutcome::Resolved(
                                items
                                    .into_iter()
                                    .map(|(id, icon)| {
                                        let path = icon
                                            .as_ref()
                                            .and_then(|name| found.get(name))
                                            .or_else(|| found.get(&id))
                                            .cloned();
                                        (id, path)
                                    })
                                    .collect(),
                            )
                        }
                    };
                    if out.send(result).is_err() {
                        break;
                    }
                    let _ = send.send(&[1]);
                }
            })?;
        Ok(Self {
            wake,
            work: tx,
            results,
            pending: HashSet::new(),
        })
    }

    fn send(&mut self, requests: Vec<IconRequest>) {
        for request in requests {
            if self.pending.len() >= MAX_ICON_REQUESTS {
                break;
            }
            if !self.pending.contains(&request)
                && self
                    .work
                    .try_send(IconWork::Decode(request.clone()))
                    .is_ok()
            {
                self.pending.insert(request);
            }
        }
    }

    fn resolve(&self, catalogue: &crate::native_catalog::Catalog) -> bool {
        self.work
            .try_send(IconWork::Resolve(catalogue.icon_seeds()))
            .is_ok()
    }
    fn drain(
        &mut self,
        painter: &mut Painter,
        catalog: &mut crate::native_catalog::Catalog,
    ) -> bool {
        let mut b = [0; 64];
        while self.wake.recv(&mut b).is_ok() {}
        let mut changed = false;
        while let Ok(outcome) = self.results.try_recv() {
            match outcome {
                IconOutcome::Decoded(request, icon) => {
                    self.pending.remove(&request);
                    changed |= painter.remember(request, icon);
                }
                IconOutcome::Resolved(paths) => changed |= catalog.receive_icon_paths(paths),
            }
        }
        changed
    }
}

struct Classic {
    compositor: wl_compositor::WlCompositor,
    subcompositor: wl_subcompositor::WlSubcompositor,
    shm: wl_shm::WlShm,
    shell: shell::ZwlrLayerShellV1,
    viewporter: Option<wp_viewporter::WpViewporter>,
    fractions: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    presentation: Option<wp_presentation::WpPresentation>,
    presentation_clock: Option<u32>,
    wm: Option<xdg_wm_base::XdgWmBase>,
    popup: Option<BarPopup>,
    pending_popup: Option<PendingPopup>,
    preview: crate::classic_preview::Preview,
    preview_target: Option<(u32, String)>,
    preview_started: bool,
    preview_deadline: Option<Instant>,
    outputs: BTreeMap<u32, Output>,
    bare_outputs: Option<BTreeMap<u32, BareOutput>>,
    menu: Option<Menu>,
    generation: u64,
    frame_sequence: u64,
    motion_enabled: bool,
    edge_dwell: Duration,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    ime: Ime,
    compose: Option<Option<xkb::compose::State>>,
    xkb: Option<xkb::State>,
    pointer_at: Option<(SurfaceId, f64, f64)>,
    last_bar: Option<u32>,
    left_down: Option<(SurfaceId, f64, f64)>,
    repeat_settings: Option<(Duration, Duration)>,
    repeat: Option<(u32, Instant, Duration)>,
    peek_until: Option<Instant>,
    blank: wl_buffer::WlBuffer,
    painter: Painter,
    icons: Option<Icons>,
    icons_resolve_started: bool,
    tray: ClassicTray,
    data: crate::classic_bar_data::ClassicBarData,
    catalog: crate::native_catalog::Catalog,
    settings: BarSettings,
    menu_settings: crate::classic_endpoint::MenuSettings,
    config_home: Option<std::path::PathBuf>,
    lab: bool,
    changed: bool,
    quitting: bool,
    failure: Option<String>,
    clock: Option<(Clock, Instant)>,
}

fn rgba_size(w: u32, h: u32) -> Result<usize> {
    (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .filter(|&n| w != 0 && h != 0 && n <= MAX_PIXEL_BYTES)
        .ok_or_else(|| "Classic surface exceeds its bounded SHM size".into())
}

fn shm_file(len: usize) -> Result<File> {
    // SAFETY: the name is nul terminated; on success Linux returns a new owned fd.
    let fd = unsafe { libc::memfd_create(c"rshell-classic".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: fd came directly from successful memfd_create and is not shared/closed.
    let file = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    file.set_len(len as u64)?;
    Ok(file)
}

fn buffer_from_file(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<Classic>,
    (w, h): (u32, u32),
    len: usize,
    file: &File,
    tag: DrawBuffer,
) -> wl_buffer::WlBuffer {
    let pool = shm.create_pool(file.as_fd(), len as i32, qh, ());
    let result = pool.create_buffer(
        0,
        w as i32,
        h as i32,
        (w * 4) as i32,
        wl_shm::Format::Argb8888,
        qh,
        tag,
    );
    pool.destroy();
    result
}

fn buffer(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<Classic>,
    w: u32,
    h: u32,
    contents: Option<&[u8]>,
    tag: DrawBuffer,
) -> Result<wl_buffer::WlBuffer> {
    let len = rgba_size(w, h)?;
    let mut file = shm_file(len)?;
    if let Some(bytes) = contents {
        if bytes.len() != len {
            return Err("invalid length for Classic frame".into());
        }
        file.write_all(bytes)?;
    }
    Ok(buffer_from_file(shm, qh, (w, h), len, &file, tag))
}

fn pixels(logical: u32, scale_120: u32) -> u32 {
    ((u64::from(logical) * u64::from(scale_120)).div_ceil(120) as u32).max(1)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct MenuBackdropLayout {
    size: (u32, u32),
    tint: Pixels,
    bgra: [u8; 4],
}

impl MenuBackdropLayout {
    fn fit(
        logical: (u32, u32),
        scale: u32,
        (x, y, w, h): (i32, i32, u32, u32),
        opacity: f32,
    ) -> Option<Self> {
        let (x, y) = (u32::try_from(x).ok()?, u32::try_from(y).ok()?);
        let (right, bottom) = (x.checked_add(w)?, y.checked_add(h)?);
        if w == 0 || h == 0 || right > logical.0 || bottom > logical.1 {
            return None;
        }
        let bgra = premultiplied_bgra(ground(opacity));
        if bgra[3] == 255 {
            return None;
        }
        let physical = |logical| {
            u32::try_from((u64::from(logical) * u64::from(scale)).div_ceil(120)).ok()
        };
        let size = (physical(logical.0)?, physical(logical.1)?);
        rgba_size(size.0, size.1).ok()?;

        // Match the integer Wayland panel rectangle in the root viewport. Do
        // not round width separately: both edges must align at fractional DPI.
        let edge = |coord: u32, logical: u32, physical: u32| {
            ((u64::from(coord) * u64::from(physical) + u64::from(logical / 2))
                / u64::from(logical)) as usize
        };
        let left = edge(x, logical.0, size.0);
        let top = edge(y, logical.1, size.1);
        let right = edge(right, logical.0, size.0);
        let bottom = edge(bottom, logical.1, size.1);
        (left < right && top < bottom).then_some(Self {
            size,
            tint: Pixels {
                x: left,
                y: top,
                w: right - left,
                h: bottom - top,
            },
            bgra,
        })
    }

    fn file(self) -> Result<(File, usize)> {
        let len = rgba_size(self.size.0, self.size.1)?;
        let file = shm_file(len)?;
        // Unwritten regions of the new file are transparent. No screen-sized
        // userspace allocation, clear or per-keystroke upload is needed.
        let row = self.bgra.repeat(self.tint.w);
        let stride = u64::from(self.size.0) * 4;
        let x = self.tint.x as u64 * 4;
        for y in self.tint.y..self.tint.y + self.tint.h {
            file.write_all_at(&row, y as u64 * stride + x)?;
        }
        Ok((file, len))
    }
}

struct MenuOverlay {
    logical: (u32, u32),
    layout: Option<MenuBackdropLayout>,
    buffer: Option<wl_buffer::WlBuffer>,
}

impl MenuOverlay {
    fn prepare(
        logical: (u32, u32),
        layout: Option<MenuBackdropLayout>,
        shm: &wl_shm::WlShm,
        qh: &QueueHandle<Classic>,
    ) -> Self {
        let buffer = layout.and_then(|layout| match layout.file() {
            Ok((file, len)) => Some(buffer_from_file(
                shm,
                qh,
                layout.size,
                len,
                &file,
                DrawBuffer::MenuBackdrop,
            )),
            Err(error) => {
                eprintln!("rshell: cannot allocate launcher blur backdrop; retaining compact menu: {error}");
                None
            }
        });
        Self { logical, layout, buffer }
    }

    fn destroy(self) {
        if let Some(buffer) = self.buffer {
            buffer.destroy();
        }
    }
}

fn attach(
    surface: &wl_surface::WlSurface,
    viewport: Option<&wp_viewport::WpViewport>,
    buf: &wl_buffer::WlBuffer,
    logical: (u32, u32),
    physical: (u32, u32),
    scale: u32,
) {
    attach_damage(surface, viewport, buf, logical, physical, scale, None);
}

fn attach_damage(
    surface: &wl_surface::WlSurface,
    viewport: Option<&wp_viewport::WpViewport>,
    buf: &wl_buffer::WlBuffer,
    logical: (u32, u32),
    physical: (u32, u32),
    scale: u32,
    damage: Option<Pixels>,
) {
    if let Some(viewport) = viewport {
        surface.set_buffer_scale(1);
        viewport.set_destination(logical.0 as i32, logical.1 as i32);
    } else {
        surface.set_buffer_scale(scale as i32);
    }
    surface.attach(Some(buf), 0, 0);
    if let Some(p) = damage {
        if p.w != 0 && p.h != 0 {
            surface.damage_buffer(p.x as i32, p.y as i32, p.w as i32, p.h as i32);
        }
    } else {
        surface.damage_buffer(0, 0, physical.0 as i32, physical.1 as i32);
    }
    surface.commit();
}

fn serial(value: &mut u64) -> u64 {
    *value = value.wrapping_add(1).max(1);
    *value
}

fn trace_frame(
    surface: &str,
    output: &str,
    sequence: u64,
    phase: &str,
    reason: &str,
    size: (u32, u32),
    damage: Option<Pixels>,
) {
    let total = u64::from(size.0) * u64::from(size.1);
    let area = damage.map_or(total, |p| (p.w as u64) * (p.h as u64));
    println!(
        "classic-motion-frame t_ns={} surface={surface} output={output} seq={sequence} phase={phase} reason={reason} damage_px={area} total_px={total}",
        monotonic_ns()
    );
}

fn scale_120(layer: &Layer, integer: u32) -> u32 {
    if layer.viewport.is_some() {
        layer.preferred.unwrap_or(120 * integer)
    } else {
        120 * integer
    }
}

/// Hyprland reports client rectangles in global logical pixels.
fn preview_intersects_output(at: [i32; 2], size: [i32; 2], output: [f32; 4]) -> bool {
    let [x, y] = at.map(f64::from);
    let [w, h] = size.map(f64::from);
    let [ox, oy, ow, oh] = output.map(f64::from);
    w > 0. && h > 0. && ow > 0. && oh > 0. && x < ox + ow && x + w > ox && y < oy + oh && y + h > oy
}

#[cfg(test)]
#[test]
fn preview_requires_positive_intersection_in_logical_coordinates() {
    let scaled_output = [-1920., 0., 1920., 1080.];
    assert!(preview_intersects_output([-10, 0], [20, 20], scaled_output));
    assert!(!preview_intersects_output([0, 0], [20, 20], scaled_output));
    assert!(!preview_intersects_output(
        [-10, 1080],
        [20, 20],
        scaled_output
    ));
    assert!(!preview_intersects_output([-10, 0], [0, 20], scaled_output));
}

impl Classic {
    fn layer(
        &self,
        id: SurfaceId,
        output: Option<&wl_output::WlOutput>,
        top: bool,
        ns: &str,
        qh: &QueueHandle<Self>,
    ) -> Layer {
        let surface = self.compositor.create_surface(qh, ());
        let viewport = self
            .viewporter
            .as_ref()
            .map(|m| m.get_viewport(&surface, qh, ()));
        let fraction = self
            .fractions
            .as_ref()
            .map(|m| m.get_fractional_scale(&surface, qh, id));
        let role = self.shell.get_layer_surface(
            &surface,
            output,
            if top {
                shell::Layer::Top
            } else {
                shell::Layer::Overlay
            },
            ns.into(),
            qh,
            id,
        );
        let sides = layer::Anchor::Left | layer::Anchor::Right | layer::Anchor::Bottom;
        role.set_anchor(if top {
            sides
        } else {
            sides | layer::Anchor::Top
        });
        role.set_size(0, if top { BAR_HEIGHT } else { 0 });
        role.set_exclusive_zone(if top && !self.settings.autohide {
            BAR_HEIGHT as i32
        } else {
            0
        });
        role.set_keyboard_interactivity(if top {
            layer::KeyboardInteractivity::None
        } else {
            layer::KeyboardInteractivity::Exclusive
        });
        Layer {
            surface,
            role,
            viewport,
            fraction,
            preferred: None,
            width: 0,
            height: 0,
        }
    }

    fn add_output(
        &mut self,
        registry: &wl_registry::WlRegistry,
        name: u32,
        version: u32,
        qh: &QueueHandle<Self>,
    ) {
        let (seen, count) = if let Some(bare) = &self.bare_outputs {
            (bare.contains_key(&name), bare.len())
        } else {
            (self.outputs.contains_key(&name), self.outputs.len())
        };
        if seen || count >= MAX_OUTPUTS || version < 2 {
            return;
        }
        let proxy = registry.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, name);
        if let Some(bare) = self.bare_outputs.as_mut() {
            bare.insert(
                name,
                BareOutput {
                    proxy,
                    name: String::new(),
                    integer_scale: 1,
                },
            );
            return;
        }
        let layer = self.layer(SurfaceId::Bar(name), Some(&proxy), true, "rshell-bar", qh);
        layer.surface.commit();
        self.outputs.insert(
            name,
            Output {
                proxy,
                name: String::new(),
                integer_scale: 1,
                layer,
                visibility: Visibility::default(),
                dirty: true,
                pending: 0,
                hits: Vec::new(),
                tray_targets: Vec::new(),
                lab_edge_ns: None,
                animation: Animation::default(),
                raster: Raster::default(),
            },
        );
    }

    fn remove_output(&mut self, id: u32) {
        let known = self.bare_outputs.as_ref().map_or_else(
            || self.outputs.contains_key(&id),
            |bare| bare.contains_key(&id),
        );
        if !known {
            return;
        }
        // Dismiss anchored children before destroying their layer surface.
        if self.popup.as_ref().is_some_and(|p| p.output == id)
            || self.pending_popup.as_ref().is_some_and(|p| p.output == id)
        {
            self.close_popup();
        }
        if self.menu.as_ref().is_some_and(|m| m.output == Some(id)) {
            self.close_menu();
        }
        if self.last_bar == Some(id) {
            self.last_bar = None;
        }
        let proxy = if let Some(bare) = &mut self.bare_outputs {
            bare.remove(&id).map(|o| o.proxy)
        } else {
            self.outputs.remove(&id).map(|o| {
                o.layer.destroy();
                o.proxy
            })
        };
        if let Some(proxy) = proxy.filter(|proxy| proxy.version() >= 3) {
            proxy.release();
        }
    }

    fn output_name_match(&self, name: &str) -> Option<u32> {
        if let Some(bare) = &self.bare_outputs {
            bare.iter()
                .find_map(|(&id, o)| (o.name == name).then_some(id))
        } else {
            self.outputs
                .iter()
                .find_map(|(&id, o)| (o.name == name).then_some(id))
        }
    }

    fn output_proxy_match(&self, proxy: &wl_output::WlOutput) -> Option<u32> {
        if let Some(bare) = &self.bare_outputs {
            bare.iter()
                .find_map(|(&id, o)| (&o.proxy == proxy).then_some(id))
        } else {
            self.outputs
                .iter()
                .find_map(|(&id, o)| (&o.proxy == proxy).then_some(id))
        }
    }

    fn apply_bar_zone(&mut self) {
        let zone = if self.settings.autohide {
            0
        } else {
            BAR_HEIGHT as i32
        };
        for o in self.outputs.values_mut() {
            o.layer.role.set_exclusive_zone(zone);
            o.layer.surface.commit();
            o.dirty = true;
        }
    }

    fn reload_settings(&mut self) {
        let config = self.config_home.as_deref();
        let settings = config.map_or_else(BarSettings::default, BarSettings::from_config_home);
        let zone_changed = self.settings.autohide != settings.autohide;
        self.settings = settings;
        self.menu_settings = crate::classic_endpoint::MenuSettings::load(config);
        if let Some(menu) = &mut self.menu {
            menu.dirty = true;
        }
        if zone_changed {
            self.apply_bar_zone();
        }
        self.clock = None;
        self.changed = true;
        if self.lab {
            println!(
                "classic-settings-reload autohide={} seconds={}",
                self.settings.autohide, self.settings.seconds,
            );
        }
    }

    fn close_menu(&mut self) {
        if let Some(m) = self.menu.take() {
            self.ime.sync(None);
            self.compose = None;
            if self
                .pointer_at
                .is_some_and(|x| x.0 == SurfaceId::Menu(m.generation))
            {
                self.pointer_at = None;
            }
            m.destroy();
            self.repeat = None;
            self.changed = true;
        }
    }

    fn open_menu(&mut self, output: Option<u32>, qh: &QueueHandle<Self>) {
        if self.menu.is_some() {
            return;
        }
        self.close_popup();
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        // A START click already identifies the output. For hotkeys match the
        // authenticated Hyprland focus snapshot rather than painting at 1×.
        let output = output.or_else(|| {
            let snapshot = self.data.snapshot();
            let focused = snapshot
                .hypr
                .monitors
                .iter()
                .find(|monitor| monitor.focused)?;
            self.output_name_match(&focused.name)
        });
        let output_proxy = output
            .and_then(|id| menu_output(&self.outputs, self.bare_outputs.as_ref(), id))
            .map(|(proxy, _, _)| proxy);
        let layer = self.layer(
            SurfaceId::Menu(generation),
            output_proxy,
            false,
            "rshell-start-menu",
            qh,
        );
        let panel = self.compositor.create_surface(qh, ());
        let panel_viewport = self
            .viewporter
            .as_ref()
            .map(|v| v.get_viewport(&panel, qh, ()));
        let panel_link = self
            .subcompositor
            .get_subsurface(&panel, &layer.surface, qh, ());
        // All menu input, including outside clicks, arrives on the same parent.
        let empty = self.compositor.create_region(qh, ());
        panel.set_input_region(Some(&empty));
        empty.destroy();
        layer.surface.commit();
        self.menu = Some(Menu {
            generation,
            layer,
            output,
            panel,
            panel_link,
            panel_viewport,
            state: ClassicMenu::new(&self.catalog),
            scroll: ScrollState::default(),
            placement: None,
            pending: 0,
            focused: false,
            focus_loss: None,
            search_engaged: false,
            folder_edit: None,
            last_folder_edit: 0,
            ime_cursor_rect: None,
            dirty: true,
            power: None,
            context: None,
            animation: Animation::default(),
            raster: Raster::default(),
            overlay: None,
            hits: Vec::new(),
            drag: None,
            drag_painted: None,
        });
        self.changed = true;
    }

    fn pointer_id(&self, surface: &wl_surface::WlSurface) -> Option<SurfaceId> {
        if let Some(p) = self
            .popup
            .as_ref()
            .filter(|p| &p.transport.surface == surface)
        {
            Some(SurfaceId::Popup(p.id))
        } else if let Some((&id, _)) = self
            .outputs
            .iter()
            .find(|(_, o)| &o.layer.surface == surface)
        {
            Some(SurfaceId::Bar(id))
        } else {
            self.menu
                .as_ref()
                .filter(|m| &m.layer.surface == surface)
                .map(|m| SurfaceId::Menu(m.generation))
        }
    }

    fn pointer_target(&self, id: SurfaceId, x: f64, y: f64) -> Option<Rect> {
        match id {
            SurfaceId::Bar(i) => self
                .outputs
                .get(&i)
                .filter(|o| o.visibility.shown)?
                .hits
                .iter()
                .rev()
                .find(|(r, _)| r.contains(x, y))
                .map(|(r, _)| *r),
            SurfaceId::Menu(g) => {
                let m = self
                    .menu
                    .as_ref()
                    .filter(|m| m.generation == g && m.power.is_none())?;
                let (x, y) = m.placement?.local(x, y);
                if let Some(context) = &m.context {
                    return context.at(x, y).map(|(_, rect)| rect);
                }
                m.hits
                    .iter()
                    .rev()
                    .find(|(r, h)| !matches!(h, MenuHit::PinEnd) && r.contains(x, y))
                    .map(|(r, _)| *r)
            }
            SurfaceId::Popup(_) => None,
        }
    }

    fn animation(&mut self, id: SurfaceId) -> Option<&mut Animation> {
        match id {
            SurfaceId::Bar(i) => self
                .outputs
                .get_mut(&i)
                .filter(|o| o.visibility.shown)
                .map(|o| &mut o.animation),
            SurfaceId::Menu(g) => self
                .menu
                .as_mut()
                .filter(|m| m.generation == g)
                .map(|m| &mut m.animation),
            SurfaceId::Popup(_) => None,
        }
    }

    fn update_hover(&mut self, id: SurfaceId, now: Instant) {
        let r = self
            .pointer_at
            .filter(|(target, _, _)| *target == id)
            .and_then(|(_, x, y)| self.pointer_target(id, x, y));
        if self.motion_enabled {
            if let Some(animation) = self.animation(id) {
                animation.target(r, now);
            }
        } else {
            match id {
                SurfaceId::Bar(i) => {
                    if let Some(o) = self.outputs.get_mut(&i).filter(|o| o.visibility.shown) {
                        o.dirty = true;
                    }
                }
                SurfaceId::Menu(g) => {
                    if let Some(m) = self.menu.as_mut().filter(|m| m.generation == g) {
                        m.dirty = true;
                    }
                }
                SurfaceId::Popup(_) => (),
            }
        }
    }

    fn invalidate_menu_press(&mut self, generation: u64) {
        if cancel_menu_press_on(&mut self.left_down, generation)
            && let Some(m) = self.menu.as_mut().filter(|m| m.generation == generation)
            && m.animation.model.set_pressed(None, Instant::now())
        {
            m.animation.changed("active");
        }
    }

    fn cancel_pin_drag(&mut self, id: SurfaceId) -> bool {
        let Some(m) = self
            .menu
            .as_mut()
            .filter(|m| id == SurfaceId::Menu(m.generation))
        else {
            return false;
        };
        let Some(drag) = m.drag.take() else {
            return false;
        };
        m.dirty |= drag.active;
        let generation = m.generation;
        self.invalidate_menu_press(generation);
        true
    }

    fn pin_drag_press(&mut self, id: SurfaceId, x: f64, y: f64) {
        use classic_menu_model::{Item, View};
        use crate::state::Dragged;
        let Some(m) = self.menu.as_mut().filter(|m| {
            id == SurfaceId::Menu(m.generation) && m.power.is_none() && m.context.is_none()
                && m.folder_edit.is_none() && m.state.view() != View::Search
        }) else { return };
        let Some(place) = m.placement else { return };
        let (x, y) = place.local(x, y);
        let hit = m.hits.iter().rev().find(|(r, _)| r.contains(x, y));
        m.drag = hit.and_then(|(_, hit)| {
            let item = match *hit {
                MenuHit::Item(item) | MenuHit::PinTile(item) => item,
                _ => return None,
            };
            let key = pin_key(&self.catalog, item)?.to_owned();
            let source = match item {
                Item::App(_) => Dragged::App(key),
                Item::Folder(_) => Dragged::Folder(key),
            };
            Some(PinDrag { item, source, active: false, redraw: false, scroll_at: None })
        });
    }

    fn pin_drag_motion(&mut self, id: SurfaceId, x: f64, y: f64, now: Instant) -> bool {
        let Some((origin, px, py)) = self.left_down else { return false };
        let Some(m) = self.menu.as_mut().filter(|m| id == SurfaceId::Menu(m.generation) && origin == id)
        else { return false };
        let Some(drag) = &mut m.drag else { return false };
        let Some(place) = m.placement else { return false };
        let was_active = drag.active;
        drag.active |= (x - px).hypot(y - py) >= PIN_CLICK_SLOP;
        if !drag.active {
            return false;
        }
        if !drag.source_is_current(&self.catalog) {
            self.cancel_pin_drag(id);
            return true;
        }
        if !was_active {
            m.animation.model.set_pressed(None, now);
            m.animation.model.set_hover(None, now);
            if self.lab {
                println!("classic-pinned-drag-start");
            }
        }
        let (lx, ly) = place.local(x, y);
        if matches!(m.state.view(), classic_menu_model::View::Folder(_))
            && !classic_menu_scene::folder_bounds(&m.state).contains(lx, ly)
        {
            // GPUI closes the folder when a member is dragged out. The same
            // gesture continues on the pinned shelf with the original app id.
            m.state.key(&self.catalog, Key::Escape);
            if let Some(target) = m.state.take_scroll_target() {
                m.scroll.apply(&m.state, target);
            }
            m.dirty = true;
        }
        if m.scroll.drag_scroll_delta(&m.state, lx, ly) != 0. {
            drag.scroll_at.get_or_insert(now + PIN_SCROLL_FRAME);
        } else {
            drag.scroll_at = None;
        }
        drag.redraw = true;
        true
    }

    fn tick_pin_scroll(&mut self, now: Instant) {
        let Some(m) = self.menu.as_mut() else { return };
        let Some(drag) = m.drag.as_mut().filter(|drag| drag.scroll_at.is_some_and(|at| at <= now))
        else { return };
        drag.scroll_at = None;
        let Some((id, x, y)) = self.pointer_at else { return };
        if id != SurfaceId::Menu(m.generation) {
            return;
        }
        let Some(place) = m.placement else { return };
        let (lx, ly) = place.local(x, y);
        let delta = m.scroll.drag_scroll_delta(&m.state, lx, ly);
        if delta != 0. {
            m.scroll.wheel(&m.state, delta);
            m.dirty = true;
            if m.scroll.drag_scroll_delta(&m.state, lx, ly) != 0. {
                drag.scroll_at = Some(now + PIN_SCROLL_FRAME);
            }
        }
    }

    /// An established drag always consumes its release, including a rejected
    /// drop. A short click must end on the same tile, not launch its neighbor.
    fn finish_pin_drag(&mut self, id: SurfaceId, pointer: Option<(SurfaceId, f64, f64)>) -> bool {
        use crate::state::DropAt;
        let Some(m) = self.menu.as_mut().filter(|m| id == SurfaceId::Menu(m.generation))
        else { return false };
        let Some(drag) = m.drag.take() else { return false };
        m.dirty |= drag.active;
        let local = pointer.filter(|(on, _, _)| *on == id)
            .and_then(|(_, x, y)| Some(m.placement?.local(x, y)));
        if !drag.source_is_current(&self.catalog) {
            return true;
        }
        if !drag.active {
            return !local.is_some_and(|(x, y)| m.hits.iter().rev()
                .find(|(r, _)| r.contains(x, y))
                .is_some_and(|(_, hit)| matches!(hit, MenuHit::Item(item) | MenuHit::PinTile(item) if *item == drag.item)));
        }
        let apply = (|| {
            let (x, y) = local?;
            let (drop, _) = drag_drop(&self.catalog, &m.state, &m.scroll, &drag, x, y)?;
            let key = |item| pin_key(&self.catalog, item).map(str::to_owned);
            Some(match drop {
                PinDrop::End => DropAt::End,
                PinDrop::Before(item) => DropAt::Before(key(item)?),
                PinDrop::After(item) => DropAt::After(key(item)?),
                PinDrop::Into(item) => DropAt::Into(key(item)?),
                PinDrop::InFolder(item, after) => DropAt::InFolder { target: key(item)?, after },
            })
        })();
        if let Some(at) = apply
            && self.catalog.drop_classic_pin(&drag.source, &at)
        {
            m.state.refresh_pins(&self.catalog);
            if self.lab {
                println!("classic-pinned-drop");
            }
        }
        true
    }

    fn pointer_departed(&mut self, id: SurfaceId, now: Instant) {
        self.cancel_pin_drag(id);
        if let SurfaceId::Bar(i) = id
            && let Some(o) = self.outputs.get_mut(&i)
        {
            if let Some(enter_ns) = o.lab_edge_ns.take() {
                println!(
                    "classic-dwell-abort enter_ns={enter_ns} leave_ns={}",
                    monotonic_ns()
                );
            }
            o.visibility.leave(now);
        }
        if matches!(id, SurfaceId::Bar(output) if self.preview_target.as_ref().is_some_and(|(current, _)| *current == output))
            && !self
                .popup
                .as_ref()
                .is_some_and(|p| matches!(p.view, PopupView::Preview(_)))
        {
            // A leave/enter pair may arrive in the same Wayland dispatch batch.
            // Re-entry before the loop settles must still start a fresh dwell.
            self.preview.stop();
            if self.lab && self.preview_started {
                println!("classic-preview-stop");
            }
            self.preview_target = None;
            self.preview_started = false;
            self.preview_deadline = None;
        }
        let cancel_unmapped = self
            .popup
            .as_mut()
            .filter(|p| id == SurfaceId::Popup(p.id) || id == SurfaceId::Bar(p.output))
            .is_some_and(|p| p.timing.leave(now, POPUP_LEAVE));
        if cancel_unmapped
            || self
                .pending_popup
                .as_ref()
                .is_some_and(|p| id == SurfaceId::Bar(p.output))
        {
            self.close_popup();
        }
        if self.pointer_at.is_some_and(|(target, _, _)| target == id) {
            self.pointer_at = None;
        }
        if self.left_down.is_some_and(|(target, _, _)| target == id) {
            self.left_down = None;
        }
        if let Some(a) = self.animation(id)
            && a.model.set_pressed(None, now)
        {
            a.changed("active");
        }
        self.update_hover(id, now);
    }

    fn keyboard_departed(&mut self) {
        if let Some(m) = &self.menu {
            self.cancel_pin_drag(SurfaceId::Menu(m.generation));
        }
        self.compose = None;
        if let Some(m) = self.menu.as_mut().filter(|m| m.focused) {
            m.focused = false;
            Ime::cancel_preedit(m);
            m.dirty |= m.search_engaged;
            m.focus_loss = Some(Instant::now() + FOCUS_GRACE);
        }
        self.repeat = None;
    }

    fn mark_changed(&mut self) {
        for o in self.outputs.values_mut() {
            if o.visibility.shown {
                o.dirty = true;
            }
        }
        if let Some(m) = &mut self.menu {
            m.dirty = true;
        }
        if let Some(p) = &mut self.popup {
            p.dirty = true;
        }
    }

    fn action(&mut self, action: Action) {
        match action {
            Action::None => {}
            Action::Close => self.close_menu(),
            Action::Launch(i) => match self.catalog.launch_index(i) {
                Ok(true) => {
                    if self.lab
                        && let Some(entry) = self.catalog.entries().get(i)
                    {
                        println!("classic-launch app={} t_ns={}", entry.id, monotonic_ns());
                    }
                    self.close_menu();
                }
                Ok(false) => {}
                Err(err) => eprintln!("Classic launcher did not run the selected app: {err}"),
            },
        }
    }

    fn open_menu_context(&mut self, index: usize, x: f64, y: f64, keyboard: bool) {
        let Some(m) = self.menu.as_mut() else { return };
        let Some(app) = self.catalog.entries().get(index) else { return };
        m.context = Some(Box::new(MenuContext::new(app.id.clone(), x, y, keyboard)));
        m.dirty = true;
        let generation = m.generation;
        if self.lab {
            println!("classic-menu-context-open app={}", app.id);
        }
        // A button pressed against the previous scene cannot activate a row
        // in the layer that has just appeared.
        self.invalidate_menu_press(generation);
    }

    fn menu_context_action(&mut self, action: Option<ContextAction>) {
        let Some(m) = self.menu.as_mut() else { return };
        let Some(context) = m.context.take() else { return };
        m.dirty = true;
        let generation = m.generation;
        // Escape or RMB may dismiss a flyout while LMB is still held.
        // Consume that pending release before it can hit an app underneath.
        self.invalidate_menu_press(generation);
        let Some(action) = action else { return };
        let Some(index) = self.catalog.entries().iter().position(|app| app.id == context.app_id) else { return };
        match action {
            ContextAction::Open => self.action(Action::Launch(index)),
            ContextAction::Pin => {
                if self.catalog.toggle_classic_pin(index)
                    && let Some(m) = self.menu.as_mut()
                {
                    m.state.refresh_pins(&self.catalog);
                    if self.lab {
                        println!("classic-menu-context-pin app={}", context.app_id);
                    }
                }
            }
        }
    }

    fn input_key(&mut self, key: Key) {
        if let Some(m) = self.menu.as_ref().filter(|m| m.focused) {
            let generation = m.generation;
            let active = m.drag.as_ref().is_some_and(|d| d.active);
            // Key-driven scene changes (including Escape clearing search) can
            // also expose a different target under an unfinished mouse press.
            self.invalidate_menu_press(generation);
            let cancelled = self.cancel_pin_drag(SurfaceId::Menu(generation));
            if cancelled && active && matches!(key, Key::Escape) {
                return;
            }
        }
        let Some(m) = &mut self.menu else {
            return;
        };
        if !m.focused {
            return;
        }
        if let Some(view) = m.power {
            if matches!(key, Key::Escape) {
                m.power = if matches!(view, PowerView::Confirm(_)) {
                    Some(PowerView::Actions)
                } else {
                    None
                };
                m.dirty = true;
            }
            return;
        }
        if let Some(context) = m.context.as_mut() {
            match key {
                Key::Escape | Key::Context => self.menu_context_action(None),
                Key::Enter => {
                    let action = context.selected;
                    if action.is_some() {
                        self.menu_context_action(action);
                    }
                }
                Key::Text(ref text) if text == " " => {
                    let action = context.selected;
                    if action.is_some() {
                        self.menu_context_action(action);
                    }
                }
                Key::Up | Key::Down | Key::Tab => {
                    context.step(matches!(key, Key::Up));
                    m.dirty = true;
                }
                Key::Home | Key::End => {
                    context.selected = Some(if key == Key::Home { ContextAction::Open } else { ContextAction::Pin });
                    m.dirty = true;
                }
                _ => {}
            }
            return;
        }
        if matches!(key, Key::Context) && m.folder_edit.is_none() {
            if let Some(classic_menu_model::Item::App(index)) = m.state.selection() {
                let (x, y) = m.hits.iter().rev().find_map(|(r, hit)| {
                    matches!(hit, MenuHit::Item(classic_menu_model::Item::App(i))
                        | MenuHit::PinTile(classic_menu_model::Item::App(i)) if *i == index)
                        .then_some((f64::from(r.mid_x()), f64::from(r.mid_y())))
                }).unwrap_or((320., 360.));
                self.open_menu_context(index, x, y, true);
            }
            return;
        }
        if matches!(key, Key::Rename) {
            if m.rename_folder(&self.catalog)
                && let Some(Some(state)) = self.compose.as_mut()
            {
                state.reset();
            }
            return;
        }
        if let Some(edit) = m.folder_edit.as_mut() {
            let changed = match key {
                Key::Escape => {
                    m.folder_edit = None;
                    if let Some(Some(state)) = self.compose.as_mut() {
                        state.reset();
                    }
                    m.dirty = true;
                    false
                }
                Key::Enter => {
                    // Enter must never reach the selected tile from this mode.
                    if !edit.composing() {
                        let accepted = m.finish_folder_edit(&mut self.catalog);
                        if accepted && let Some(Some(state)) = self.compose.as_mut() {
                            state.reset();
                        }
                        if self.lab {
                            println!("classic-folder-rename accepted={accepted}");
                        }
                    }
                    false
                }
                Key::Clear => edit.clear(),
                Key::Backspace => edit.backspace(),
                Key::Text(text) => edit.change(0, &text),
                _ => false,
            };
            self.ime.external_change |= changed;
            m.dirty |= changed;
            return;
        }
        let old_len = m.state.query().len();
        let action = m.state.key(&self.catalog, key);
        // Current direct/Compose routes only append, truncate, or clear.
        self.ime.external_change |= old_len != m.state.query().len();
        m.search_engaged |= !m.state.query().is_empty();
        if let Some(target) = m.state.take_scroll_target() {
            m.scroll.apply(&m.state, target);
        }
        m.dirty = true;
        self.action(action);
    }

    fn click(&mut self, id: SurfaceId, x: f64, y: f64, qh: &QueueHandle<Self>) {
        match id {
            SurfaceId::Bar(i) => {
                let hit = self.bar_hit(i, x, y);
                let close_center = matches!(hit.as_ref(), Some((_, BarHit::Panel)))
                    && self
                        .popup
                        .as_ref()
                        .is_some_and(|p| p.output == i && matches!(p.view, PopupView::Center(_)));
                self.close_popup();
                if close_center {
                    return;
                }
                let anchor = hit.as_ref().map(|(r, _)| *r);
                match hit.map(|(_, hit)| hit) {
                    Some(BarHit::Start) => {
                        if self.lab {
                            println!("pointer-start t_ns={}", monotonic_ns());
                        }
                        if self.menu.is_some() {
                            self.close_menu();
                        } else {
                            self.open_menu(Some(i), qh);
                        }
                    }
                    Some(BarHit::Workspace(w)) => {
                        let _ = self.data.action(BarAction::Workspace(w));
                    }
                    Some(BarHit::Task(addr)) => {
                        let _ = self.data.action(BarAction::Focus(addr));
                    }
                    Some(BarHit::Layouts) => {
                        let _ = self.data.action(BarAction::NextLayout);
                    }
                    Some(BarHit::Tray(index)) => {
                        if let (Some(anchor), Some(target)) = (
                            anchor,
                            self.outputs
                                .get(&i)
                                .and_then(|o| o.tray_targets.get(index))
                                .and_then(Clone::clone),
                        ) {
                            self.tray_trigger(i, anchor, &target, false, (x, y));
                        }
                    }
                    Some(BarHit::TrayDrawer(indices)) => {
                        if let Some(anchor) = anchor
                            && let Some(o) = self.outputs.get(&i)
                        {
                            let targets = indices
                                .into_iter()
                                .filter_map(|index| {
                                    o.tray_targets.get(index).and_then(Clone::clone)
                                })
                                .collect::<Vec<_>>();
                            if let Some(view) = classic_popup_model::drawer(&self.tray, &targets) {
                                self.show_popup(i, anchor, PopupView::Tray(view), qh);
                            }
                        }
                    }
                    Some(BarHit::TasksDrawer(addresses)) => {
                        if let Some(anchor) = anchor
                            && let Some(view) = TaskPopup::drawer(
                                &self.catalog,
                                &self.data.snapshot().hypr,
                                &addresses,
                            )
                        {
                            self.show_popup(i, anchor, PopupView::Tasks(view), qh);
                        }
                    }
                    Some(BarHit::Notifications) => {
                        let _ = self.data.action(BarAction::OpenNotifications);
                    }
                    Some(BarHit::Clock) if !self.lab => external_panel("calendar"),
                    Some(BarHit::Panel) if self.center_enabled() => {
                        if let Some(anchor) = anchor {
                            self.show_popup(i, anchor, PopupView::Center(Box::default()), qh);
                        }
                    }
                    Some(BarHit::Panel) if !self.lab => external_panel("home"),
                    _ => {}
                }
            }
            SurfaceId::Popup(id) => self.popup_click(id, x, y, false, qh),
            SurfaceId::Menu(g) => {
                let Some(m) = self.menu.as_mut().filter(|m| m.generation == g) else {
                    return;
                };
                let Some(place) = m.placement else {
                    return;
                };
                let (lx, ly) = place.local(x, y);
                if let Some(context) = &m.context {
                    let action = context.at(lx, ly).map(|(action, _)| action);
                    // The first click outside dismisses only the flyout.
                    self.menu_context_action(action);
                    return;
                }
                if !Rect::new(0., 0., 640., 720.).contains(lx, ly) {
                    self.close_menu();
                    return;
                }
                if let Some(view) = m.power {
                    let choice = view.click(lx, ly);
                    match choice {
                        PowerChoice::Back => m.power = Some(PowerView::Actions),
                        PowerChoice::Dismiss => m.power = None,
                        PowerChoice::Confirm(action) => m.power = Some(PowerView::Confirm(action)),
                        PowerChoice::Run(action) => {
                            if !self.lab {
                                action.run();
                            }
                            self.close_menu();
                            return;
                        }
                    }
                    m.dirty = true;
                    return;
                }
                let hit = m
                    .hits
                    .iter()
                    .rev()
                    .find(|(r, _)| r.contains(lx, ly))
                    .map(|(_, h)| *h);
                if hit == Some(MenuHit::FolderTitle) {
                    if m.rename_folder(&self.catalog)
                        && let Some(Some(state)) = self.compose.as_mut()
                    {
                        state.reset();
                    }
                    return;
                }
                if m.folder_edit.is_some() {
                    let accepted = m.finish_folder_edit(&mut self.catalog);
                    if accepted && let Some(Some(state)) = self.compose.as_mut() {
                        state.reset();
                    }
                    if self.lab {
                        println!("classic-folder-rename accepted={accepted}");
                    }
                    // A click finishing text editing must not also launch an app.
                    if !accepted || hit != Some(MenuHit::DismissFolder) {
                        return;
                    }
                }
                let mut action = Action::None;
                match hit {
                    Some(MenuHit::Item(item) | MenuHit::PinTile(item)) => {
                        action = m.state.activate(&self.catalog, item)
                    }
                    Some(MenuHit::DismissFolder) => {
                        action = m.state.key(&self.catalog, Key::Escape)
                    }
                    Some(MenuHit::Pin(i)) => {
                        if self.catalog.toggle_classic_pin(i) {
                            m.state.refresh_pins(&self.catalog);
                        }
                    }
                    Some(MenuHit::Expand) => {
                        m.state.toggle_pins_expanded(&self.catalog);
                    }
                    Some(MenuHit::SearchField) => m.search_engaged = true,
                    Some(MenuHit::Power) => m.power = Some(PowerView::Actions),
                    _ => {}
                }
                if let Some(target) = m.state.take_scroll_target() {
                    m.scroll.apply(&m.state, target);
                }
                m.dirty = true;
                self.action(action);
            }
        }
    }

    fn center_enabled(&self) -> bool {
        let key = if self.lab {
            "RSHELL_CLASSIC_LAB_CENTER"
        } else {
            "RSHELL_NATIVE_CENTER"
        };
        std::env::var_os(key).is_some_and(|value| value == "1")
    }

    fn center_wake_fd(&self) -> RawFd {
        self.popup
            .as_ref()
            .and_then(|p| {
                let PopupView::Center(center) = &p.view else {
                    return None;
                };
                Some(
                    center
                        .worker
                        .as_ref()
                        .map_or_else(|| center.pages.wake_fd(), SystemWorker::wake_fd),
                )
            })
            .unwrap_or(-1)
    }

    fn center_drain(&mut self, now: Instant) {
        let Some(p) = self.popup.as_mut() else { return };
        let PopupView::Center(center) = &mut p.view else {
            return;
        };
        if let Some(worker) = &center.worker {
            for sample in worker.drain() {
                if center.metrics.accept(sample, now) {
                    if self.lab {
                        let m = &center.metrics;
                        let cpu = m
                            .cpu_percent
                            .map_or_else(|| "none".into(), |v| format!("{v:.0}"));
                        println!(
                            "classic-center-sample tab={:?} cpu={cpu} ram={} temp={} rows={} pid={}",
                            center.view.tab,
                            m.memory.map_or(0, |v| v.used_bytes),
                            m.temperatures.first().map_or(0, |v| v.milli_c),
                            m.tasks.len(),
                            m.tasks.first().map_or(0, |v| v.id.pid),
                        );
                        for gpu in &m.gpus {
                            println!(
                                "classic-center-gpu card={} load={:?} used={:?} total={:?} temp={:?}",
                                gpu.card,
                                gpu.load_percent,
                                gpu.vram_used_bytes,
                                gpu.vram_total_bytes,
                                gpu.temp_milli_c,
                            );
                        }
                    }
                    center.view.loading = false;
                    p.dirty = true;
                }
            }
        }
        p.dirty |= center.pages.drain();
    }

    fn center_after_submit(&mut self, now: Instant) -> bool {
        let Some(p) = self.popup.as_mut().filter(|p| p.opened && !p.dirty) else {
            return false;
        };
        let PopupView::Center(center) = &mut p.view else {
            return false;
        };
        let Some(tab) = center.view.tab.sampler() else {
            p.dirty = center.pages.after_submit(center.view.tab, self.lab);
            return p.dirty;
        };
        if !center.system_attempted {
            center.system_attempted = true;
            let worker = if self.lab {
                // A verified lab never samples the runner's /proc.
                let worker = std::env::var_os("RSHELL_LAB_DIR")
                    .map(std::path::PathBuf::from)
                    .map(|lab| {
                        SystemWorker::for_sampler(system::Sampler::new(
                            lab.join("center-proc"),
                            lab.join("center-hwmon"),
                            lab.join("center-drm"),
                            4096,
                        ))
                    });
                worker.transpose().and_then(|worker| {
                    worker.ok_or_else(|| io::Error::other("missing center lab fixture"))
                })
            } else {
                SystemWorker::new()
            };
            match worker {
                Ok(worker) => {
                    center.metrics.set_visible_tab(Some(tab), now);
                    center.worker = Some(worker);
                }
                Err(_) => {
                    center.view.loading = false;
                    p.dirty = true;
                    return true;
                }
            }
        }
        if let Some(ticket) = center.metrics.take_due(now) {
            if center
                .worker
                .as_ref()
                .is_some_and(|worker| worker.request(ticket))
            {
                if self.lab {
                    println!("classic-center-request tab={:?}", center.view.tab);
                }
            } else {
                center.metrics.set_visible_tab(None, now);
            }
        }
        false
    }

    fn center_activate(&mut self, id: PopupId, target: center::Target, receipt: Option<Receipt>) {
        let Some(p) = self.popup.as_mut().filter(|p| p.id == id) else {
            return;
        };
        let PopupView::Center(center) = &mut p.view else {
            return;
        };
        if let Some(receipt) = receipt {
            if center.pages.activate(center.view.tab, receipt, self.lab) {
                center.view.focus = match target {
                    // A second key press or click on the same spot cannot
                    // endorse a new power prompt. Start on its Cancel choice.
                    center::Target::PowerChoose(_) => Some(center::Target::PowerCancel),
                    center::Target::PowerCancel | center::Target::PowerConfirm(_) => None,
                    _ => Some(target),
                };
                p.dirty = true;
            }
        } else if matches!(
            target,
            center::Target::Tab(_) | center::Target::Sort(_) | center::Target::Task(_)
        ) {
            if center.set_target(target, Instant::now()) {
                p.scroll = 0.;
                p.hover = None;
            }
            p.dirty = true;
        }
    }

    fn center_key(&mut self, key: &Key, raw: u32) -> bool {
        let Some(p) = self.popup.as_mut().filter(|p| p.keyboard_focused) else {
            return false;
        };
        let PopupView::Center(center) = &mut p.view else {
            return false;
        };
        let current_tab = center.view.tab;
        if matches!(key, Key::Escape) {
            if current_tab == center::Tab::Power && center.pages.cancel_power_question() {
                center.view.focus = None;
                p.hover = None;
                p.dirty = true;
            } else {
                self.close_popup();
            }
            return true;
        }
        if current_tab == center::Tab::Power
            && (matches!(key, Key::Enter) || matches!(key, Key::Text(t) if t == " "))
            && !center.power_key.press(raw)
        {
            return true;
        }
        let id = p.id;
        let target = match key {
            Key::Tab | Key::Left | Key::Right => {
                let current = center::Tab::ALL.iter().position(|tab| *tab == current_tab);
                rotate(
                    center::Tab::ALL.len(),
                    current,
                    if matches!(key, Key::Left) { -1 } else { 1 },
                )
                .map(|i| center::Target::Tab(center::Tab::ALL[i]))
            }
            Key::Up | Key::Down if current_tab == center::Tab::Tasks => {
                let rows = p
                    .hits
                    .iter()
                    .filter_map(|row| match row.primary.as_ref()? {
                        BarPopupAction::Center(center::Target::Task(id), _) => Some(*id),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                let current = rows
                    .iter()
                    .position(|row| Some(*row) == center.view.selected);
                let next = if matches!(key, Key::Up) {
                    current.and_then(|i| i.checked_sub(1)).or_else(|| {
                        if current.is_none() {
                            rows.len().checked_sub(1)
                        } else {
                            None
                        }
                    })
                } else {
                    current
                        .map_or(Some(0), |i| i.checked_add(1))
                        .filter(|&i| i < rows.len())
                };
                if next.is_none() {
                    p.scroll = center::tasks_keyboard_scroll(
                        p.scroll,
                        matches!(key, Key::Up),
                        center.max_scroll,
                    );
                    p.dirty = true;
                }
                next.and_then(|i| rows.get(i))
                    .map(|&id| center::Target::Task(id))
            }
            Key::Up | Key::Down => {
                let rows = p
                    .hits
                    .iter()
                    .filter_map(|row| match row.primary.as_ref()? {
                        BarPopupAction::Center(target, Some(_)) => Some(*target),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                if current_tab == center::Tab::Media
                    && let Some(next) = center::media_keyboard_scroll(
                        &rows,
                        center.view.focus,
                        matches!(key, Key::Up),
                        p.scroll,
                        center.max_scroll,
                    )
                {
                    p.scroll = next;
                    p.dirty = true;
                    return true;
                }
                let current = rows
                    .iter()
                    .position(|target| Some(*target) == center.view.focus);
                if let Some(i) = rotate(
                    rows.len(),
                    current,
                    if matches!(key, Key::Up) { -1 } else { 1 },
                ) {
                    center.view.focus = rows.get(i).copied();
                    p.dirty = true;
                }
                None
            }
            Key::Enter | Key::Text(_) => {
                if matches!(key, Key::Enter) || matches!(key, Key::Text(t) if t == " ") {
                    let chosen = p.hits.iter().find_map(|row| match row.primary.as_ref()? {
                        BarPopupAction::Center(target, receipt)
                            if Some(*target) == center.view.focus
                                && !matches!(target, center::Target::Tab(_)) =>
                        {
                            Some((*target, receipt.clone()))
                        }
                        _ => None,
                    });
                    if let Some((target, receipt)) = chosen {
                        self.center_activate(id, target, receipt);
                    }
                }
                None
            }
            _ => None,
        };
        if let Some(target) = target {
            self.center_activate(id, target, None);
        }
        true
    }

    fn close_popup(&mut self) {
        if self
            .popup
            .as_ref()
            .is_some_and(|p| matches!(p.view, PopupView::Preview(_)))
        {
            self.preview.stop();
            if self.lab {
                println!("classic-preview-stop");
            }
        }

        self.pending_popup = None;
        self.tray.cancel_pending();
        if let Some(p) = self.popup.take() {
            if self.lab && matches!(p.view, PopupView::Center(_)) {
                println!("classic-center-close id={}", p.id.0);
            }
            if p.opened
                && p.view.scoped_keyboard()
                && let Some(o) = self.outputs.get(&p.output)
            {
                o.layer
                    .role
                    .set_keyboard_interactivity(layer::KeyboardInteractivity::None);
                o.layer.surface.commit();
            }
            if p.opened
                && let Some(request) = p.view.request()
            {
                self.tray.menu_closed(request);
            }
            if self
                .pointer_at
                .is_some_and(|s| s.0 == SurfaceId::Popup(p.id))
            {
                self.pointer_at = None;
                self.left_down = None;
            }
        }
    }

    fn show_popup(&mut self, output: u32, anchor: Rect, view: PopupView, qh: &QueueHandle<Self>) {
        let Some(wm) = &self.wm else { return };
        let Some(owner) = self.outputs.get(&output).filter(|o| o.visibility.shown) else {
            return;
        };
        let (width, height) = view.size();
        if self.popup.is_some() || self.menu.is_some() {
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        let id = PopupId(self.generation);
        // SNI preparation is asynchronous. Deliberately never reuse a stale
        // pointer serial for a grab. This first native popup path is pointer-only.
        let popup = Popup::create(
            &self.compositor,
            wm,
            &owner.layer.role,
            self.viewporter.as_ref(),
            qh,
            id,
            AnchorRect {
                x: anchor.x.floor() as i32,
                y: anchor.y.floor() as i32,
                width: anchor.w.ceil() as i32,
                height: anchor.h.ceil() as i32,
            },
            LogicalSize {
                width: width as i32,
                height: height as i32,
            },
            None,
        );
        if let Ok(transport) = popup {
            self.popup = Some(BarPopup {
                id,
                output,
                anchor,
                transport,
                view,
                size: None,
                opened: false,
                dirty: true,
                pending_buffers: 0,
                preview_buffers: None,
                keyboard_focused: false,
                keyboard_lost: false,
                timing: PopupTiming::new(Instant::now(), POPUP_PREPARE),
                scroll: 0.,
                hover: None,
                hits: Vec::new(),
            });
        }
    }

    fn tray_trigger(
        &mut self,
        output: u32,
        anchor: Rect,
        target: &TrayTarget,
        context: bool,
        at: (f64, f64),
    ) {
        self.close_popup();
        let result = if context {
            self.tray.request_menu(target)
        } else {
            self.tray
                .activate(target, self.output_point(output, at.0, at.1))
        };
        if let Some(request) = result {
            self.pending_popup = Some(PendingPopup {
                output,
                anchor,
                request,
                expire: Instant::now() + POPUP_PREPARE,
            });
        }
    }

    fn popup_reply(&mut self, reply: TrayMenuReply, qh: &QueueHandle<Self>) {
        if self
            .pending_popup
            .as_ref()
            .is_none_or(|p| p.request != reply.request)
        {
            return;
        }
        let Some(waiting) = self.pending_popup.take() else {
            return;
        };
        if Instant::now() >= waiting.expire {
            self.close_popup();
            return;
        }
        let Some(root) = reply.root else { return };
        let hidden = self
            .tray
            .entries()
            .iter()
            .find(|item| item.key == waiting.request.target.key())
            .map(classic_popup_model::persisted_id)
            .is_some_and(|id| self.settings.tray_hidden.iter().any(|entry| entry == id));
        if let Some(model) =
            classic_popup_model::context(&self.tray, &waiting.request, &root, &[], hidden)
        {
            self.show_popup(
                waiting.output,
                waiting.anchor,
                PopupView::Context {
                    model,
                    request: waiting.request,
                    root: Box::new(root),
                    path: Vec::new(),
                    hidden,
                },
                qh,
            );
        }
        if self.popup.is_none() {
            self.tray.cancel_pending();
        }
    }

    fn popup_level(&mut self, path: Vec<usize>) {
        let Some(p) = self.popup.as_mut() else { return };
        let PopupView::Context {
            model,
            request,
            root,
            path: current,
            hidden,
        } = &mut p.view
        else {
            return;
        };
        if let Some(next) = classic_popup_model::context(&self.tray, request, root, &path, *hidden)
        {
            *model = next;
            *current = path;
            p.scroll = 0.;
            p.hover = None;
            p.hits.clear();
            p.dirty = true;
        }
    }

    fn tray_focus_surface(&self, surface: &wl_surface::WlSurface) -> bool {
        self.popup.as_ref().is_some_and(|p| {
            p.opened
                && p.view.scoped_keyboard()
                && (&p.transport.surface == surface
                    || self
                        .outputs
                        .get(&p.output)
                        .is_some_and(|o| &o.layer.surface == surface))
        })
    }

    fn tray_select(&mut self, child: Option<&[usize]>) {
        let Some(p) = self.popup.as_mut() else { return };
        let PopupView::Context { model, .. } = &p.view else {
            return;
        };
        model.with_menu(|menu| {
            p.hover = child
                .and_then(|path| {
                    menu.entries.iter().position(|row| matches!(
                row, crate::classic_bar_popup_scene::PopupEntry::Item(row)
                    if row.enabled && matches!(row.primary,
                        Some(PopupAction::OpenSubmenu { path: target, .. }) if target == path)
            ))
                })
                .or_else(|| classic_bar_popup_scene::step_enabled(menu, None, 1));
            if let (Some(i), Some(size)) = (p.hover, p.size) {
                p.scroll = classic_bar_popup_scene::reveal_index(
                    menu,
                    Rect::new(0., 0., size.width as f32, size.height as f32),
                    p.scroll,
                    i,
                );
            }
        });
        p.dirty = true;
    }

    fn tray_key(&mut self, key: &Key) -> bool {
        let Some(p) = self.popup.as_mut().filter(|p| p.keyboard_focused) else {
            return false;
        };
        let PopupView::Context { model, path, .. } = &p.view else {
            return false;
        };
        let back = |path: &[usize]| {
            path.get(..path.len().saturating_sub(1))
                .unwrap_or_default()
                .to_vec()
        };
        match key {
            Key::Escape | Key::Left if !path.is_empty() => {
                let parent = back(path);
                let child = path.clone();
                self.popup_level(parent);
                self.tray_select(Some(&child));
            }
            Key::Escape => self.close_popup(),
            Key::Up | Key::Down | Key::Home | Key::End => {
                let current = if matches!(key, Key::Home | Key::End) {
                    None
                } else {
                    p.hover
                };
                let dir = if matches!(key, Key::Up | Key::End) {
                    -1
                } else {
                    1
                };
                model.with_menu(|menu| {
                    p.hover = classic_bar_popup_scene::step_enabled(menu, current, dir);
                    if let (Some(i), Some(size)) = (p.hover, p.size) {
                        p.scroll = classic_bar_popup_scene::reveal_index(
                            menu,
                            Rect::new(0., 0., size.width as f32, size.height as f32),
                            p.scroll,
                            i,
                        );
                    }
                });
                p.dirty = true;
            }
            key if matches!(key, Key::Right | Key::Enter)
                || matches!(key, Key::Text(s) if s == " ") =>
            {
                let action =
                    model.with_menu(|menu| match p.hover.and_then(|i| menu.entries.get(i)) {
                        Some(crate::classic_bar_popup_scene::PopupEntry::Item(row))
                            if row.enabled =>
                        {
                            row.primary.cloned()
                        }
                        _ => None,
                    });
                if let Some(action) = action.filter(|a| a.is_current(&self.tray, p.view.request()))
                {
                    match action {
                        PopupAction::OpenSubmenu { path, .. } => {
                            self.popup_level(path);
                            self.tray_select(None);
                        }
                        PopupAction::SniClick { request, id } if !matches!(key, Key::Right) => {
                            self.tray.menu_clicked(&request, id);
                            self.close_popup();
                        }
                        PopupAction::SetHidden { id, hidden, .. } if !matches!(key, Key::Right) => {
                            self.settings.tray_hidden.retain(|entry| entry != &id);
                            if hidden {
                                self.settings.tray_hidden.push(id);
                            }
                            self.close_popup();
                            self.changed = true;
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        true
    }

    fn popup_click(
        &mut self,
        id: PopupId,
        x: f64,
        y: f64,
        secondary: bool,
        qh: &QueueHandle<Self>,
    ) {
        let Some(p) = self.popup.as_ref().filter(|p| p.id == id) else {
            return;
        };
        if y < 24.
            && let Some(path) = p.view.path().filter(|path| !path.is_empty())
        {
            let parent = path[..path.len() - 1].to_vec();
            self.popup_level(parent);
            return;
        }
        let action = p
            .hits
            .iter()
            .find(|row| row.rect.contains(x, y))
            .and_then(|r| {
                if secondary {
                    r.secondary.as_ref()
                } else {
                    r.primary.as_ref()
                }
            })
            .cloned();
        match action {
            Some(BarPopupAction::Center(target, receipt)) => {
                self.center_activate(id, target, receipt)
            }
            Some(BarPopupAction::Tray(action))
                if action.is_current(&self.tray, p.view.request()) =>
            {
                match action {
                    PopupAction::Activate(ref target) | PopupAction::RequestMenu(ref target) => {
                        let context = matches!(action, PopupAction::RequestMenu(_));
                        let anchor = p.anchor;
                        self.tray_trigger(
                            p.output,
                            anchor,
                            target,
                            context,
                            (f64::from(anchor.mid_x()), f64::from(anchor.mid_y())),
                        );
                    }
                    PopupAction::OpenSubmenu { path, .. } => self.popup_level(path),
                    PopupAction::SniClick { request, id } => {
                        self.tray.menu_clicked(&request, id);
                        self.close_popup();
                    }
                    PopupAction::SetHidden { id, hidden, .. } => {
                        // Trial changes remain in memory. Do not rewrite the live GPUI config.
                        self.settings.tray_hidden.retain(|entry| entry != &id);
                        if hidden {
                            self.settings.tray_hidden.push(id);
                        }
                        self.close_popup();
                        self.changed = true;
                    }
                }
            }
            Some(BarPopupAction::Settings(action)) => {
                let (output, anchor) = (p.output, p.anchor);
                self.close_popup();
                // Trial settings are session-local, not written to the GPUI config.
                match action {
                    SettingsAction::Autohide => {
                        self.settings.autohide = !self.settings.autohide;
                        self.apply_bar_zone();
                    }
                    SettingsAction::Seconds => {
                        self.settings.seconds = !self.settings.seconds;
                        self.clock = None;
                    }
                    SettingsAction::Layout => {
                        let _ = self.data.action(BarAction::NextLayout);
                    }
                    SettingsAction::Panel if self.center_enabled() => {
                        self.show_popup(output, anchor, PopupView::Center(Box::default()), qh);
                    }
                    SettingsAction::Panel if !self.lab => external_panel("home"),
                    SettingsAction::Notifications => {
                        let _ = self.data.action(BarAction::OpenNotifications);
                    }
                    _ => {}
                }
                self.changed = true;
            }
            Some(BarPopupAction::Task(action)) => {
                self.close_popup();
                match action {
                    TaskAction::Focus(addr) => {
                        let _ = self.data.action(BarAction::Focus(addr));
                    }
                    TaskAction::NewWindow(i) => self.action(Action::Launch(i)),
                    TaskAction::Close(addr) => {
                        let _ = self.data.action(BarAction::Close(addr));
                    }
                }
            }
            _ => {}
        }
    }

    fn bar_hit(&self, id: u32, x: f64, y: f64) -> Option<(Rect, BarHit)> {
        self.outputs
            .get(&id)
            .filter(|o| o.visibility.shown)?
            .hits
            .iter()
            .rev()
            .find(|(r, _)| r.contains(x, y))
            .cloned()
    }

    fn secondary_click(&mut self, at: SurfaceId, x: f64, y: f64, qh: &QueueHandle<Self>) {
        if let SurfaceId::Popup(id) = at {
            self.popup_click(id, x, y, true, qh);
            return;
        }

        if let SurfaceId::Menu(g) = at {
            let Some(m) = self.menu.as_ref().filter(|m| m.generation == g && m.power.is_none() && m.folder_edit.is_none()) else { return };
            let Some(position) = m.placement else { return };
            let (x, y) = position.local(x, y);
            if m.context.as_ref().is_some_and(|context| context.at(x, y).is_some()) {
                return;
            }
            let item = m.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, hit)| hit);
            if let Some(MenuHit::Item(classic_menu_model::Item::App(index))
                | MenuHit::PinTile(classic_menu_model::Item::App(index))) = item
            {
                self.open_menu_context(*index, x, y, false);
            } else {
                self.menu_context_action(None);
            }
            return;
        }
        let SurfaceId::Bar(id) = at else { return };
        match self.bar_hit(id, x, y) {
            Some((_, BarHit::Notifications)) => {
                let _ = self.data.action(BarAction::ToggleDnd);
            }
            Some((anchor, BarHit::Tray(index))) => {
                if let Some(target) = self
                    .outputs
                    .get(&id)
                    .and_then(|o| o.tray_targets.get(index))
                    .and_then(Clone::clone)
                {
                    self.tray_trigger(id, anchor, &target, true, (x, y));
                }
            }
            Some((anchor, BarHit::Task(address))) => {
                self.close_popup();
                if let Some(model) =
                    TaskPopup::context(&self.catalog, &self.data.snapshot().hypr, &address)
                {
                    self.show_popup(id, anchor, PopupView::Tasks(model), qh);
                }
            }
            _ => {
                self.close_popup();
                self.show_popup(
                    id,
                    Rect::new(x.max(0.) as f32, 0., 1., 1.),
                    PopupView::Settings(SettingsPopup {
                        autohide: self.settings.autohide,
                        seconds: self.settings.seconds,
                    }),
                    qh,
                );
            }
        }
    }

    fn update_preview(&mut self, qh: &QueueHandle<Self>) {
        use crate::classic_bar_data::LivePreview;
        let candidate = (|| {
            if self.wm.is_none()
                || self.menu.is_some()
                || self.pending_popup.is_some()
                || self
                    .popup
                    .as_ref()
                    .is_some_and(|p| !matches!(p.view, PopupView::Preview(_)))
            {
                return None;
            }
            let (output, anchor, address) = match self.pointer_at {
                Some((SurfaceId::Bar(output), x, y)) => {
                    let (anchor, BarHit::Task(address)) = self.bar_hit(output, x, y)? else {
                        return None;
                    };
                    (output, anchor, address)
                }
                at => {
                    let popup = self.popup.as_ref()?;
                    let PopupView::Preview(card) = &popup.view else {
                        return None;
                    };
                    // A short compositor gap between the layer and its own popup is
                    // covered by the existing one-shot popup departure deadline.
                    if at.is_some_and(|(id, _, _)| id != SurfaceId::Popup(popup.id)) {
                        return None;
                    }
                    (popup.output, popup.anchor, card.address.clone())
                }
            };
            self.outputs
                .get(&output)?
                .visibility
                .shown
                .then_some((output, anchor, address))
        })();
        // No snapshot acquisition and no cloning of window metadata in idle.
        let snapshot = candidate.as_ref().map(|_| self.data.snapshot());
        let candidate = candidate.and_then(|(output, anchor, address)| {
            let bar = self.outputs.get(&output)?;
            let snapshot = snapshot.as_ref()?;
            let info = snapshot.output_info(&bar.name)?;
            if snapshot.hypr.active_fullscreen_on(info.monitor) {
                return None;
            }
            let client = snapshot.hypr.clients.iter().find(|c| {
                c.address == address && c.mapped && !c.hidden && !c.stable_id.is_empty()
            })?;
            if !self.settings.offscreen_preview
                && !preview_intersects_output(client.at, client.size, info.logical_bounds)
            {
                return None;
            }
            Some((output, anchor, client))
        });
        let keep = match (candidate.as_ref(), self.preview_target.as_ref()) {
            (None, None) => true,
            (Some((output, _, client)), Some((current, id))) => {
                output == current && client.stable_id == *id
            }
            _ => false,
        };
        if !keep {
            // Drop old pixels before starting the next source, even if a pending
            // compositor frame never arrives.
            if self
                .popup
                .as_ref()
                .is_some_and(|p| matches!(p.view, PopupView::Preview(_)))
            {
                self.close_popup();
            } else if self.preview_started {
                self.preview.stop();
                if self.lab {
                    println!("classic-preview-stop");
                }
            }
            self.preview_target = candidate
                .as_ref()
                .map(|(output, _, client)| (*output, client.stable_id.clone()));
            self.preview_started = false;
            self.preview_deadline = self
                .preview_target
                .as_ref()
                .map(|_| Instant::now() + Duration::from_millis(400));
        }
        let thumbnail = self.preview.next_frame();
        let Some((output, anchor, client)) = candidate else {
            return;
        };
        if let Some(deadline) = self.preview_deadline {
            if Instant::now() < deadline {
                return;
            }
            self.preview_deadline = None;
        }
        if self.preview.live_ended() {
            if self
                .popup
                .as_ref()
                .is_some_and(|p| matches!(p.view, PopupView::Preview(_)))
            {
                self.close_popup();
            } else {
                self.preview.stop();
            }
            return;
        }
        if !self.preview_started {
            let static_only = self.settings.live_preview == LivePreview::Never
                || (!self.lab
                    && self.settings.live_preview == LivePreview::Auto
                    && crate::preview_power::on_battery());
            self.preview_started = self
                .preview
                .begin(
                    client.stable_id.clone(),
                    self.lab,
                    if static_only { 0 } else { 30 },
                )
                .map(|started| {
                    if self.lab && started {
                        println!("classic-preview-start live={}", !static_only);
                    }
                    started
                })
                .unwrap_or(true);
        }
        if let Some(frame) = thumbnail {
            if self.lab {
                println!("classic-preview-frame");
            }
            let title = if client.title.trim().is_empty() {
                &client.class
            } else {
                &client.title
            };
            let bounded = title
                .char_indices()
                .nth(160)
                .map_or(title.len(), |(i, _)| i);
            let title = &title[..bounded];
            if let Some(p) = self.popup.as_mut() {
                if let PopupView::Preview(card) = &mut p.view {
                    card.frame = frame;
                    if card.title != title {
                        title.clone_into(&mut card.title);
                    }
                    p.dirty = true;
                }
            } else {
                let view = PopupView::Preview(PreviewCard {
                    live: self.preview.is_live(),
                    frame,
                    address: client.address.clone(),
                    title: title.into(),
                });
                self.show_popup(output, anchor, view, qh);
                if self.popup.is_none() {
                    self.preview.stop();
                }
            }
        }
    }

    fn draw_popup(&mut self, qh: &QueueHandle<Self>) -> Result<()> {
        let Some(p) = self
            .popup
            .as_mut()
            .filter(|p| p.dirty && p.pending_buffers < 2)
        else {
            return Ok(());
        };
        let Some(size) = p.size else { return Ok(()) };
        let out = self
            .outputs
            .get(&p.output)
            .ok_or("popup parent output disappeared")?;
        let integer = out.integer_scale;
        let scale = scale_120(&out.layer, integer);
        let w = size.width as u32;
        let h = size.height as u32;
        let bw = pixels(w, scale);
        let bh = pixels(h, scale);
        let geometry = PreviewGeometry {
            logical: (w, h),
            pixels: (bw, bh),
            scale,
            integer,
        };
        let live_preview = matches!(&p.view, PopupView::Preview(card) if card.live);
        // Detach the Center's staging pages while painting its view. Other
        // popup kinds keep their original scratch and transport paths.
        let mut center_raster = p.view.center_raster().map(std::mem::take);
        let mut frame = Vec::new();
        let mut reusable = None;
        let mut canvas = if live_preview {
            let buffers = p.preview_buffers.get_or_insert_with(Default::default);
            let Some(slot) = buffers.slots.available(geometry) else {
                // Latest card pixels stay dirty; a release will wake the queue.
                return Ok(());
            };
            reusable = Some(slot);
            buffers
                .raster
                .begin((bw, bh), (w as f32, h as f32), None)?
                .0
        } else if let Some(raster) = center_raster.as_mut() {
            raster.begin((bw, bh), (w as f32, h as f32), None)?.0
        } else {
            frame = vec![0; rgba_size(bw, bh)?];
            Canvas::new(&mut frame, bw, bh, w as f32, h as f32)
                .ok_or("invalid Classic popup canvas")?
        };
        let bounds = Rect::new(0., 0., w as f32, h as f32);
        fn paint<T: Clone>(
            menu: &PopupMenu<'_, T>,
            canvas: &mut Canvas<'_>,
            painter: &mut Painter,
            bounds: Rect,
            scroll: &mut f32,
            hover: Option<usize>,
            wrap: impl Fn(T) -> BarPopupAction,
        ) -> Vec<PopupRow> {
            *scroll = classic_bar_popup_scene::clamp_scroll(menu, bounds, *scroll);
            classic_bar_popup_scene::paint_popup(canvas, painter, bounds, menu, *scroll, hover)
                .into_iter()
                .map(|h| PopupRow {
                    index: h.index,
                    rect: h.rect,
                    primary: h.primary.cloned().map(&wrap),
                    secondary: h.secondary.cloned().map(&wrap),
                })
                .collect()
        }
        p.hits = match &mut p.view {
            PopupView::Center(panel) => {
                panel.view.loading = panel.view.tab.sampler().is_some() && !panel.system_attempted;
                let mut view = panel.view;
                view.scroll = p.scroll;
                view.hover = p
                    .hover
                    .and_then(|idx| p.hits.iter().find(|row| row.index == idx))
                    .and_then(|row| match row.primary.as_ref()? {
                        BarPopupAction::Center(target, _) => Some(*target),
                        _ => None,
                    });
                let layout = center::paint_with_extras(
                    &mut self.painter,
                    &mut canvas,
                    bounds,
                    &panel.metrics,
                    view,
                    panel.pages.extras(view.tab),
                );
                panel.max_scroll = layout.max_scroll;
                p.scroll = p.scroll.min(panel.max_scroll);
                layout
                    .hits
                    .into_iter()
                    .enumerate()
                    .map(|(index, (rect, target))| PopupRow {
                        index,
                        rect,
                        primary: {
                            let receipt = panel.pages.receipt(view.tab, target);
                            (receipt.is_some()
                                || matches!(
                                    target,
                                    center::Target::Tab(_)
                                        | center::Target::Sort(_)
                                        | center::Target::Task(_)
                                ))
                            .then_some(BarPopupAction::Center(target, receipt))
                        },
                        secondary: None,
                    })
                    .collect()
            }
            PopupView::Preview(card) => {
                use crate::{classic_painter::Align, classic_text::Weight};
                let thumb = &card.frame;
                let title = Rect::new(8., 0., bounds.w - 42., 26.);
                let close = Rect::new(bounds.w - 30., 0., 30., 26.);
                let body = Rect::new(0., 26., bounds.w, bounds.h - 26.);
                let bg = [16, 16, 23, 255];
                let fg = [245, 245, 245, 255];
                canvas.fill(bounds, bg);
                if p.hover == Some(1) {
                    canvas.fill(close, [151, 44, 44, 255]);
                }
                let label =
                    self.painter
                        .ellipsis(&canvas, &card.title, title.w, 12., Weight::Regular, 0.);
                self.painter.label(
                    &mut canvas,
                    title,
                    Align::Left,
                    &label,
                    12.,
                    Weight::Regular,
                    fg,
                    0.,
                );
                self.painter.label(
                    &mut canvas,
                    close,
                    Align::Center,
                    "×",
                    16.,
                    Weight::Regular,
                    fg,
                    0.,
                );
                let scale =
                    ((body.w - 8.) / thumb.width as f32).min((body.h - 8.) / thumb.height as f32);
                let (w, h) = (thumb.width as f32 * scale, thumb.height as f32 * scale);
                canvas.thumbnail(
                    Rect::new((body.w - w) / 2., body.y + (body.h - h) / 2., w, h),
                    thumb.width,
                    thumb.height,
                    &thumb.bgra,
                );
                let mut hits = std::mem::take(&mut p.hits);
                if let [close_hit, focus_hit] = &mut hits[..] {
                    close_hit.rect = close;
                    focus_hit.rect = bounds;
                    hits
                } else {
                    vec![
                        PopupRow {
                            index: 1,
                            rect: close,
                            primary: Some(BarPopupAction::Task(TaskAction::Close(
                                card.address.clone(),
                            ))),
                            secondary: None,
                        },
                        PopupRow {
                            index: 0,
                            rect: bounds,
                            primary: Some(BarPopupAction::Task(TaskAction::Focus(
                                card.address.clone(),
                            ))),
                            secondary: None,
                        },
                    ]
                }
            }
            PopupView::Tasks(model) => model.with_menu(|menu| {
                paint(
                    menu,
                    &mut canvas,
                    &mut self.painter,
                    bounds,
                    &mut p.scroll,
                    p.hover,
                    BarPopupAction::Task,
                )
            }),
            PopupView::Settings(model) => model.with_menu(|menu| {
                paint(
                    menu,
                    &mut canvas,
                    &mut self.painter,
                    bounds,
                    &mut p.scroll,
                    p.hover,
                    BarPopupAction::Settings,
                )
            }),
            PopupView::Tray(model) | PopupView::Context { model, .. } => model.with_menu(|menu| {
                paint(
                    menu,
                    &mut canvas,
                    &mut self.painter,
                    bounds,
                    &mut p.scroll,
                    p.hover,
                    BarPopupAction::Tray,
                )
            }),
        };
        let buf = if let Some(i) = reusable {
            let buffers = p
                .preview_buffers
                .as_mut()
                .expect("preview buffers were selected");
            let bytes = buffers.raster.bytes();
            let slot = buffers
                .slots
                .prepare(i, geometry, |epoch| -> Result<_> {
                    let file = shm_file(bytes.len())?;
                    let buffer = buffer_from_file(
                        &self.shm,
                        qh,
                        (bw, bh),
                        bytes.len(),
                        &file,
                        DrawBuffer::Preview(p.id, i, epoch),
                    );
                    Ok(PreviewStorage { file, buffer })
                })?
                .expect("a free slot was chosen in the same dispatch");
            // Do not write to a compositor-owned buffer. prepare has rejected
            // any busy slot; release is the only transition back to writable.
            slot.storage.file.write_all_at(bytes, 0)?;
            slot.busy = true;
            slot.storage.buffer.clone()
        } else {
            let bytes = center_raster
                .as_ref()
                .map_or(frame.as_slice(), Raster::bytes);
            let result = buffer(&self.shm, qh, bw, bh, Some(bytes), DrawBuffer::Popup(p.id));
            if let Some(raster) = center_raster {
                // buffer() has copied the bytes to a distinct wl_shm file.
                *p.view.center_raster().expect("same Center popup") = raster;
            }
            result?
        };
        if !p.opened
            && let Some(request) = p.view.request()
            && !self.tray.menu_opened(request)
        {
            buf.destroy();
            self.close_popup();
            return Ok(());
        }
        let seq = serial(&mut self.frame_sequence);
        if let Some(presentation) = &self.presentation {
            presentation.feedback(
                &p.transport.surface,
                qh,
                PresentationMark {
                    surface: SurfaceId::Popup(p.id),
                    edge_ns: None,
                    sequence: seq,
                },
            );
        }
        attach(
            &p.transport.surface,
            p.transport.viewport.as_ref(),
            &buf,
            (w, h),
            (bw, bh),
            integer,
        );
        if !p.opened {
            // Context requests originate from a direct click in this process.
            // Use the owning layer's scoped focus; no async reuse of a grab serial.
            if p.view.scoped_keyboard() {
                out.layer
                    .role
                    .set_keyboard_interactivity(layer::KeyboardInteractivity::Exclusive);
                out.layer.surface.commit();
            }
            p.opened = true;
            p.timing.attached();
        }
        if reusable.is_none() {
            p.pending_buffers += 1;
        }
        p.dirty = false;
        if self.lab {
            trace_frame("popup", &out.name, seq, "settled", "state", (bw, bh), None);
            if let PopupView::Center(center) = &p.view {
                let tab = center.view.tab;
                if tab == center::Tab::Media {
                    let page = center.pages.extras(tab);
                    if !page.media_loading {
                        let ready = page.media.map_or("Unavailable", |m| match m.status {
                            rshell_tray_core::media::Status::Ready => "Ready",
                            rshell_tray_core::media::Status::Unavailable => "Unavailable",
                            rshell_tray_core::media::Status::Loading => "Loading",
                        });
                        println!(
                            "classic-center-media-state id={} seq={seq} status={ready}",
                            p.id.0
                        );
                    }
                }
                println!(
                    "classic-center-frame id={} seq={seq} tab={tab:?} selected={}",
                    p.id.0,
                    center.view.selected.map_or(0, |task| task.pid)
                );
                for row in &p.hits {
                    if let Some(BarPopupAction::Center(target, _)) = row.primary.as_ref()
                        && let Some(action) = target.lab_action()
                    {
                        let Rect { x, y, w, h } = row.rect;
                        println!(
                            "classic-center-hit id={} seq={seq} tab={tab:?} action={action} x={x} y={y} w={w} h={h}",
                            p.id.0
                        );
                    }
                }
            }
        }
        Ok(())
    }

    fn bar_axis(&mut self, id: u32, x: f64, y: f64, value: f64, horizontal: bool) {
        if !value.is_finite() || value.abs() < 0.5 {
            return;
        }
        let Some(out) = self.outputs.get(&id).filter(|o| o.visibility.shown) else {
            return;
        };
        let hit = out
            .hits
            .iter()
            .rev()
            .find(|(rect, _)| rect.contains(x, y))
            .map(|(_, hit)| hit);
        if let Some(BarHit::Tray(index)) = hit {
            if let Some(target) = out.tray_targets.get(*index).and_then(Option::as_ref) {
                let _ = self.tray.scroll(
                    target,
                    value.round().clamp(-1000., 1000.) as i32,
                    horizontal,
                );
            }
            return;
        }
        if horizontal {
            return;
        }
        let snapshot = self.data.snapshot();
        let Some(output) = snapshot.output_info(&out.name) else {
            return;
        };
        let direction = if value > 0. { 1 } else { -1 };
        if matches!(hit, Some(BarHit::Workspace(_))) {
            let ids = output.workspaces(&snapshot);
            if let Some(i) = rotate(
                ids.len(),
                ids.iter()
                    .position(|id| *id == output.monitor.active_workspace.id),
                direction,
            ) {
                let _ = self.data.action(BarAction::Workspace(ids[i]));
            }
        } else {
            let tasks = output.tasks(&snapshot).collect::<Vec<_>>();
            if tasks.len() > 1
                && let Some(i) = rotate(
                    tasks.len(),
                    tasks
                        .iter()
                        .position(|c| c.address == snapshot.hypr.active_window),
                    direction,
                )
            {
                let _ = self.data.action(BarAction::Focus(tasks[i].address.clone()));
            }
        }
    }

    fn output_point(&self, id: u32, x: f64, y: f64) -> (i32, i32) {
        let state = self.data.snapshot();
        if let Some(output) = self
            .outputs
            .get(&id)
            .and_then(|o| state.output_info(&o.name))
        {
            let [left, top, _, height] = output.logical_bounds;
            (
                (f64::from(left) + x).round() as i32,
                (f64::from(top + height - BAR_HEIGHT as f32) + y).round() as i32,
            )
        } else {
            (x.round() as i32, y.round() as i32)
        }
    }

    fn update(&mut self, now: Instant) {
        // Leave followed by Enter on another surface of this popup can arrive
        // in the same Wayland dispatch batch. Only close after that batch.
        if self.popup.as_ref().is_some_and(|p| p.keyboard_lost) {
            self.close_popup();
        }
        if self
            .popup
            .as_ref()
            .and_then(|p| p.timing.deadline())
            .is_some_and(|at| at <= now)
            || self.pending_popup.as_ref().is_some_and(|p| p.expire <= now)
        {
            self.close_popup();
        }
        if self
            .menu
            .as_ref()
            .and_then(|m| m.focus_loss)
            .is_some_and(|at| at <= now)
        {
            self.close_menu();
        }
        if let Some((key, at, rate)) = self.repeat
            && at <= now
        {
            self.repeat = Some((key, now + rate, rate));
            if let Some(key) = self.xkb.as_ref().and_then(|map| classic_key(map, key)) {
                self.input_key(key);
            }
        }
        self.tick_pin_scroll(now);
        let source = self.data.snapshot();
        if self.peek_until.is_some_and(|end| end <= now) {
            self.peek_until = None;
        }
        let held = self.menu.is_some() || self.peek_until.is_some();
        let popup_held = self
            .popup
            .as_ref()
            .map(|p| p.output)
            .or_else(|| self.pending_popup.as_ref().map(|p| p.output));
        let wanted = self.outputs.values().any(|o| o.visibility.shown);
        for (&id, o) in &mut self.outputs {
            let full = source
                .output_info(&o.name)
                .is_some_and(|out| source.hypr.active_fullscreen_on(out.monitor));
            if o.visibility.settle(
                now,
                self.settings.autohide,
                full,
                held || popup_held == Some(id),
            ) {
                o.dirty = true;
                if o.visibility.shown {
                    if self.motion_enabled {
                        o.animation.begin_pulse("reveal");
                    }
                } else {
                    o.animation.cancel();
                    o.raster = Raster::default();
                }
            }
        }
        let shown = self.outputs.values().any(|o| o.visibility.shown);
        if shown {
            if !wanted || self.clock.as_ref().is_none_or(|(_, d)| *d <= now) {
                self.clock = Some((
                    Clock::now(self.settings.seconds),
                    now + Clock::until_next(self.settings.seconds),
                ));
                for o in self.outputs.values_mut() {
                    o.dirty |= o.visibility.shown;
                }
            }
        } else {
            // Output removal can make `wanted` false before this iteration.
            // Never leave an expired visible clock deadline in a hidden wait loop.
            self.clock = None;
        }
        if self.changed {
            self.changed = false;
            self.mark_changed();
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.outputs
            .values()
            .filter_map(|o| o.visibility.deadline)
            .chain(self.peek_until)
            .chain(self.preview_deadline)
            .chain(self.popup.as_ref().and_then(|p| match &p.view {
                PopupView::Center(center) => center.metrics.next_deadline(),
                _ => None,
            }))
            .chain(self.clock.as_ref().map(|(_, d)| *d))
            .chain(self.menu.as_ref().and_then(|m| m.focus_loss))
            .chain(self.menu.as_ref().and_then(|m| m.drag.as_ref()?.scroll_at))
            .chain(self.repeat.map(|(_, at, _)| at))
            .chain(self.popup.as_ref().and_then(|p| p.timing.deadline()))
            .chain(self.pending_popup.as_ref().map(|p| p.expire))
            .min()
    }

    fn draw(&mut self, qh: &QueueHandle<Self>) -> Result<()> {
        let bar_ready = |o: &Output| (o.dirty || o.animation.due) && o.layer.configured();
        let menu_ready = |m: &Menu| {
            (m.dirty || m.animation.due || m.drag.as_ref().is_some_and(|d| d.redraw))
                && m.layer.configured() && m.pending < 2
        };
        if !self.outputs.values().any(bar_ready) && !self.menu.as_ref().is_some_and(menu_ready) {
            return self.draw_popup(qh);
        }
        let now = Instant::now();
        let source = self.data.snapshot();
        let pointer = self.pointer_at;
        let needs_tray = self
            .outputs
            .values()
            .any(|o| bar_ready(o) && o.visibility.shown);
        let targets = needs_tray
            .then(|| self.tray.entries())
            .unwrap_or_default()
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let (pixels, path) = match &item.icon {
                    TrayIcon::Pixmap(pix) => (Some(pix), None),
                    TrayIcon::Path(path) => (None, Some(path.as_path())),
                    _ => (None, None),
                };
                TrayCell {
                    index: i,
                    id: if item.id.is_empty() {
                        &item.title
                    } else {
                        &item.id
                    },
                    label: &item.title,
                    pixels,
                    path,
                    passive: item.status == Status::Passive,
                    attention: item.status == Status::NeedsAttention,
                }
            })
            .collect::<Vec<_>>();
        let has_menu = self.menu.is_some();
        for (&id, o) in &mut self.outputs {
            if !bar_ready(o) {
                continue;
            }
            let surface_id = SurfaceId::Bar(id);
            let w = o.layer.width;
            let h = BAR_HEIGHT;
            let scale = scale_120(&o.layer, o.integer_scale);
            let bw = pixels(w, scale);
            let bh = pixels(h, scale);
            let mut size = (bw, bh);
            let (buf, input_top, damage);
            let mut sample = None;
            let phase;
            let reason = if o.dirty {
                "state"
            } else if o.animation.by_callback {
                "animation"
            } else {
                "input"
            };
            if o.visibility.shown {
                if o.pending >= 2 {
                    continue;
                }
                let first = o.raster.size == (0, 0);
                phase = if first {
                    "reveal"
                } else {
                    o.animation.phase.unwrap_or("settled")
                };
                sample = o.animation.sample(now, self.motion_enabled);
                let footprint = (!o.dirty)
                    .then(|| {
                        o.animation
                            .damage(sample, classic_bar_scene::reveal_rule(w as f32))
                    })
                    .flatten();
                let (mut canvas, region) = o.raster.begin(size, (w as f32, h as f32), footprint)?;
                damage = region;
                let clock = self
                    .clock
                    .as_ref()
                    .map(|(clock, _)| clock)
                    .ok_or("visible Classic bar without a clock")?;
                let pointer = pointer
                    .filter(|(target, _, _)| *target == surface_id)
                    .map(|(_, x, y)| (x, y));
                o.hits = classic_bar_scene::paint_bar(
                    &mut canvas,
                    &mut self.painter,
                    BarFrame {
                        snapshot: &source,
                        output: &o.name,
                        clock,
                        settings: &self.settings,
                        apps: self.catalog.entries(),
                        tray: &targets,
                        menu_open: has_menu,
                        visual: Visual { sample, pointer },
                        external_actions: true,
                    },
                );
                if o.dirty
                    && self.motion_enabled
                    && let Some((x, y)) = pointer
                {
                    // Reconcile after layout changes, without repainting or
                    // delaying the first hit-map. The callback paints next.
                    let r = o
                        .hits
                        .iter()
                        .rev()
                        .find(|(r, _)| r.contains(x, y))
                        .map(|(r, _)| *r);
                    if o.animation.model.set_hover(r, now) && !first {
                        o.animation.phase = Some("hover");
                    }
                }
                o.tray_targets = (0..targets.len()).map(|i| self.tray.target(i)).collect();
                buf = buffer(
                    &self.shm,
                    qh,
                    bw,
                    bh,
                    Some(o.raster.bytes()),
                    DrawBuffer::Bar(id),
                )?;
                o.pending += 1;
                input_top = 0;
            } else {
                phase = "hidden";
                damage = None;
                o.hits.clear();
                o.tray_targets.clear();
                input_top = h - HOT_EDGE;
                if o.layer.viewport.is_some() {
                    buf = self.blank.clone();
                    size = (1, 1);
                } else {
                    if o.pending >= 2 {
                        continue;
                    }
                    buf = buffer(&self.shm, qh, bw, bh, None, DrawBuffer::Bar(id))?;
                    o.pending += 1;
                }
            }
            if o.dirty {
                let region = self.compositor.create_region(qh, ());
                region.add(0, input_top as i32, w as i32, (h - input_top) as i32);
                o.layer.surface.set_input_region(Some(&region));
                region.destroy();
            }
            let seq = serial(&mut self.frame_sequence);
            if let Some(presentation) = &self.presentation {
                let edge_ns = if o.visibility.shown {
                    o.lab_edge_ns.take()
                } else {
                    None
                };
                presentation.feedback(
                    &o.layer.surface,
                    qh,
                    PresentationMark {
                        surface: surface_id,
                        edge_ns,
                        sequence: seq,
                    },
                );
            }
            o.animation.complete(
                sample,
                &o.layer.surface,
                FrameTicket {
                    surface: surface_id,
                    sequence: seq,
                },
                qh,
            );
            attach_damage(
                &o.layer.surface,
                o.layer.viewport.as_ref(),
                &buf,
                (w, h),
                size,
                o.integer_scale,
                damage,
            );
            if self.lab {
                if o.visibility.shown
                    && let Some((bell, _)) = o
                        .hits
                        .iter()
                        .find(|(_, hit)| matches!(hit, BarHit::Notifications))
                {
                    let n = source.notifications;
                    let dnd = match n.dnd {
                        Some(true) => "on",
                        Some(false) => "off",
                        None => "unknown",
                    };
                    println!(
                        "classic-notifications dnd={dnd} unread={} bell_x={} bell_y={} bell_w={} bell_h={} output={}",
                        n.unread, bell.x, bell.y, bell.w, bell.h, o.name
                    );
                }
                trace_frame("bar", &o.name, seq, phase, reason, size, damage);
                if o.visibility.shown
                    && std::env::var_os("RSHELL_CLASSIC_LAB_CENTER").is_some_and(|v| v == "1")
                {
                    for (rect, hit) in &o.hits {
                        let kind = match hit {
                            BarHit::Panel => "panel",
                            BarHit::Start => "start",
                            _ => continue,
                        };
                        println!(
                            "classic-center-button {kind} x={} y={} w={} h={}",
                            rect.x, rect.y, rect.w, rect.h
                        );
                    }
                }
                for (rect, hit) in &o.hits {
                    if let BarHit::Task(address) = hit
                        && source
                            .hypr
                            .clients
                            .iter()
                            .any(|c| &c.address == address && !c.stable_id.is_empty())
                    {
                        println!(
                            "classic-preview-target x={} y={} w={} h={}",
                            rect.x, rect.y, rect.w, rect.h
                        );
                    }
                }
                let stamp = monotonic_ns();
                let (workspace, tasks) = source.output_info(&o.name).map_or((-1, 0), |out| {
                    (out.monitor.active_workspace.id, out.tasks(&source).count())
                });
                println!(
                    "classic-bar output={} visible={} t_ns={stamp} workspace={workspace} tasks={tasks}",
                    o.name, o.visibility.shown
                );
            }
            o.dirty = false;
        }
        if let Some(m) = self.menu.as_mut().filter(|m| menu_ready(m)) {
            let (w, h) = (m.layer.width, m.layer.height);
            let obstructing_bar = self.bare_outputs.is_none() && self.settings.autohide;
            let Some(place) = MenuPlacement::fit(w, h, self.menu_settings.scale, obstructing_bar)
            else {
                return Err("Classic menu cannot fit the configured output".into());
            };
            let surface_id = SurfaceId::Menu(m.generation);
            let (x, y, pw, ph) = place.surface_box();
            let (output_name, integer) = m
                .output
                .and_then(|id| menu_output(&self.outputs, self.bare_outputs.as_ref(), id))
                .map_or(("-", 1), |(_, name, scale)| (name, scale));
            let scale = scale_120(&m.layer, integer);
            let size = (pixels(pw, scale), pixels(ph, scale));
            let geometry_changed = m.placement.is_none_or(|old| old.rect != place.rect);
            // Hyprland applies the layer's behind-surface blur to its first
            // buffer, not the UI subsurface. Keep the configured tint there
            // and paint the controls on the small synchronized child.
            let logical = (w, h);
            let layout =
                MenuBackdropLayout::fit(logical, scale, (x, y, pw, ph), self.menu_settings.opacity);
            let overlay = m.overlay
                .as_ref()
                .is_none_or(|old| old.logical != logical || old.layout != layout)
                .then(|| MenuOverlay::prepare(logical, layout, &self.shm, qh));
            let separate_tint = overlay
                .as_ref()
                .or(m.overlay.as_ref())
                .is_some_and(|active| active.buffer.is_some());
            let phase = m.animation.phase.unwrap_or(if m.placement.is_none() {
                "reveal"
            } else {
                "settled"
            });
            let reason = if m.dirty {
                "state"
            } else if m.animation.by_callback {
                "animation"
            } else {
                "input"
            };
            let sample = m.animation.sample(now, self.motion_enabled);
            let pointer = pointer
                .filter(|(target, _, _)| *target == surface_id)
                .map(|(_, x, y)| place.local(x, y));
            let drag = m.drag.as_ref().filter(|d| d.active);
            let (ghost, drop) = match (drag, pointer) {
                (Some(d), Some((x, y))) => (
                    classic_menu_scene::drag_ghost_rect(x, y).map(|r| (r, d.item)),
                    drag_drop(&self.catalog, &m.state, &m.scroll, d, x, y),
                ),
                _ => (None, None),
            };
            let highlight = drop.map(|(mark, r)| match mark {
                PinDrop::Before(_) | PinDrop::InFolder(_, false) => Rect::new(r.x, r.y + 8., 3., (r.h - 16.).max(1.)),
                PinDrop::After(_) | PinDrop::InFolder(_, true) => Rect::new(r.right() - 3., r.y + 8., 3., (r.h - 16.).max(1.)),
                _ => r,
            });
            let union = |a: Option<Rect>, b: Option<Rect>| match (a, b) {
                (Some(a), Some(b)) => Some(a.union(b)),
                (a, b) => a.or(b),
            };
            let drag_rect = union(ghost.map(|(r, _)| r), highlight);
            let footprint = (!m.dirty && !geometry_changed && overlay.is_none())
                .then(|| union(
                    m.animation.damage(sample, classic_menu_scene::FOCUS_RULE),
                    union(m.drag_painted, drag_rect),
                ))
                .flatten();
            let (mut canvas, damage) = m.raster.begin(size, (640., 720.), footprint)?;
            let style = MenuStyle {
                user: &self.menu_settings.user,
                tint: (!separate_tint).then_some(self.menu_settings.opacity),
                caret: m.folder_edit.is_none()
                    && m.focused && (m.search_engaged || !m.state.preedit().is_empty()),
                folder_title: m.folder_edit.as_ref().map(|edit| edit.view(m.focused)),
                visual: Visual { sample, pointer: if drag.is_none() { pointer } else { None } },
            };
            let (hits, caret_x) = classic_menu_scene::paint(
                &mut self.painter, &mut canvas, &m.state, &self.catalog, &m.scroll, style,
            );
            m.hits = hits;
            if let (Some((mark, _)), Some(r)) = (drop, highlight) {
                use crate::classic_geometry::ACCENT;
                if matches!(mark, PinDrop::Into(_) | PinDrop::End) {
                    canvas.frame(r, 2., ACCENT);
                } else {
                    canvas.fill(r, ACCENT);
                }
            }
            if let Some((r, item)) = ghost {
                classic_menu_scene::paint_drag_ghost(&mut self.painter, &mut canvas, &self.catalog, r, item, &style);
            }
            m.drag_painted = drag_rect;
            if let Some(drag) = &mut m.drag {
                drag.redraw = false;
            }
            // Keyboard focus is on the transparent parent, not the positioned panel.
            let caret_y = if m.folder_edit.is_some() {
                classic_menu_scene::FOLDER_TITLE.mid_y() - 9.
            } else {
                67.
            };
            m.ime_cursor_rect = Some((
                x + (caret_x * pw as f32 / 640.).round() as i32,
                y + (caret_y * ph as f32 / 720.).round() as i32,
                1,
                (18. * ph as f32 / 720.).round().max(1.) as i32,
            ));
            if let Some(view) = m.power {
                view.paint(&mut self.painter, &mut canvas);
            } else if let Some(context) = &m.context {
                classic_menu_scene::paint_context(
                    &mut self.painter, &mut canvas, &self.catalog, context,
                    Visual { sample, pointer },
                );
            } else if m.dirty
                && m.drag.as_ref().is_none_or(|d| !d.active)
                && self.motion_enabled
                && let Some((x, y)) = pointer
            {
                let r = m
                    .hits
                    .iter()
                    .rev()
                    .find(|(r, _)| r.contains(x, y))
                    .map(|(r, _)| *r);
                if m.animation.model.set_hover(r, now) && m.placement.is_some() {
                    m.animation.phase = Some("hover");
                }
            }
            self.ime.sync(Some(m));
            if geometry_changed {
                m.panel_link.set_position(x, y);
            }
            let panel_buf = buffer(
                &self.shm,
                qh,
                size.0,
                size.1,
                Some(m.raster.bytes()),
                DrawBuffer::Panel(m.generation),
            )?;
            let seq = serial(&mut self.frame_sequence);
            if let Some(presentation) = &self.presentation {
                presentation.feedback(
                    &m.panel,
                    qh,
                    PresentationMark {
                        surface: surface_id,
                        edge_ns: None,
                        sequence: seq,
                    },
                );
            }
            m.animation.complete(
                sample,
                &m.panel,
                FrameTicket {
                    surface: surface_id,
                    sequence: seq,
                },
                qh,
            );
            attach_damage(
                &m.panel,
                m.panel_viewport.as_ref(),
                &panel_buf,
                (pw, ph),
                size,
                integer,
                damage,
            );
            if let Some(overlay) = overlay {
                let viewport = m.layer.viewport.as_ref().ok_or("Classic launcher requires the compositor viewporter for its sparse overlay")?;
                let (buffer, physical) = match (&overlay.buffer, overlay.layout) {
                    (Some(buffer), Some(layout)) => (buffer, layout.size),
                    _ => (&self.blank, (1, 1)),
                };
                attach(&m.layer.surface, Some(viewport), buffer, logical, physical, integer);
                if let Some(previous) = m.overlay.replace(overlay) {
                    previous.destroy();
                }
            } else {
                // Latch the synchronized child without uploading the backdrop.
                m.layer.surface.commit();
            }
            m.pending += 1;
            m.placement = Some(place);
            m.dirty = false;
            if self.lab {
                trace_frame("menu", output_name, seq, phase, reason, size, damage);
                println!(
                    "classic-ime-frame preedit={}",
                    !m.state.preedit().is_empty()
                );
                println!(
                    "classic-search-frame query_empty={} caret={}",
                    m.state.query().is_empty(),
                    m.focused && m.search_engaged && m.power.is_none()
                );
                println!(
                    "classic-menu generation={} frame-submitted t_ns={}",
                    m.generation,
                    monotonic_ns()
                );
            }
        }
        self.draw_popup(qh)
    }
}

impl Dispatch<wl_callback::WlCallback, FrameTicket> for Classic {
    fn event(
        st: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        tag: &FrameTicket,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if !matches!(event, wl_callback::Event::Done { .. }) {
            return;
        }
        // Hidden bars must retire the matching ticket without drawing.
        if let SurfaceId::Bar(id) = tag.surface {
            if let Some(o) = st.outputs.get_mut(&id) {
                o.animation.frame_done(tag.sequence, Instant::now());
            }
        } else if let Some(a) = st.animation(tag.surface) {
            a.frame_done(tag.sequence, Instant::now());
        }
    }
}

delegate_noop!(Classic: ignore wl_compositor::WlCompositor);
delegate_noop!(Classic: ignore wl_subcompositor::WlSubcompositor);
delegate_noop!(Classic: ignore wl_subsurface::WlSubsurface);
delegate_noop!(Classic: ignore wl_shm::WlShm);
delegate_noop!(Classic: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Classic: ignore wl_region::WlRegion);
impl Dispatch<wl_surface::WlSurface, ()> for Classic {
    fn event(
        st: &mut Self,
        surface: &wl_surface::WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_surface::Event::Enter { output } = event
            && st
                .menu
                .as_ref()
                .is_some_and(|m| &m.layer.surface == surface)
            && let Some(id) = st.output_proxy_match(&output)
            && let Some(m) = st.menu.as_mut().filter(|m| &m.layer.surface == surface)
            && m.output != Some(id)
        {
            // The compositor is authoritative after mapping, including output changes.
            m.output = Some(id);
            m.dirty = true;
        }
    }
}
delegate_noop!(Classic: ignore shell::ZwlrLayerShellV1);
delegate_noop!(Classic: ignore wp_viewport::WpViewport);
delegate_noop!(Classic: ignore wp_viewporter::WpViewporter);
delegate_noop!(Classic: ignore xdg_positioner::XdgPositioner);

impl Dispatch<wl_surface::WlSurface, PopupId> for Classic {
    fn event(
        _: &mut Self,
        _: &wl_surface::WlSurface,
        _: wl_surface::Event,
        _: &PopupId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<wp_viewport::WpViewport, PopupId> for Classic {
    fn event(
        _: &mut Self,
        _: &wp_viewport::WpViewport,
        _: wp_viewport::Event,
        _: &PopupId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Classic {
    fn event(
        _: &mut Self,
        wm: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}
impl Dispatch<xdg_popup::XdgPopup, PopupId> for Classic {
    fn event(
        st: &mut Self,
        _: &xdg_popup::XdgPopup,
        event: xdg_popup::Event,
        id: &PopupId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(p) = st.popup.as_mut().filter(|p| p.id == *id) else {
            return;
        };
        match event {
            xdg_popup::Event::Configure {
                x,
                y,
                width,
                height,
            } => {
                if p.transport.on_popup_configure(x, y, width, height).is_err() {
                    st.close_popup();
                }
            }
            xdg_popup::Event::PopupDone => {
                p.transport.on_done();
                st.close_popup();
            }
            _ => {}
        }
    }
}
impl Dispatch<xdg_surface::XdgSurface, PopupId> for Classic {
    fn event(
        st: &mut Self,
        _: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        id: &PopupId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(p) = st.popup.as_mut().filter(|p| p.id == *id) else {
            return;
        };
        if let xdg_surface::Event::Configure { serial } = event {
            match p.transport.on_surface_configure(serial) {
                Ok(Some(placement)) => {
                    p.size = p.transport.prepare_viewport().filter(|s| {
                        let width = if matches!(p.view, PopupView::Center(_)) {
                            640
                        } else {
                            460
                        };
                        s.width <= width && s.height <= 720
                    });
                    if p.size.is_none() {
                        st.close_popup();
                    } else {
                        p.dirty = true;
                        if st.lab && matches!(p.view, PopupView::Center(_)) {
                            println!(
                                "classic-center-placement id={} x={} y={} w={} h={}",
                                id.0,
                                placement.x,
                                placement.y,
                                placement.size.width,
                                placement.size.height
                            );
                        }
                        if st.lab && matches!(p.view, PopupView::Preview(_)) {
                            println!(
                                "classic-preview-placement x={} y={} w={} h={}",
                                placement.x,
                                placement.y,
                                placement.size.width,
                                placement.size.height
                            );
                        }
                    }
                }
                Err(_) => st.close_popup(),
                _ => {}
            }
        }
    }
}

fn presentation_ns(hi: u32, lo: u32, nanos: u32) -> Option<u128> {
    (nanos < 1_000_000_000).then(|| {
        let seconds = (u64::from(hi) << 32) | u64::from(lo);
        u128::from(seconds) * 1_000_000_000 + u128::from(nanos)
    })
}
impl Dispatch<wp_presentation::WpPresentation, ()> for Classic {
    fn event(
        st: &mut Self,
        _: &wp_presentation::WpPresentation,
        event: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            st.presentation_clock = Some(clk_id);
        }
    }
}
impl Dispatch<wp_presentation_feedback::WpPresentationFeedback, PresentationMark> for Classic {
    fn event(
        st: &mut Self,
        _: &wp_presentation_feedback::WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        marker: &PresentationMark,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // This is additional compositor evidence, not a replacement for the
        // paired screenshot/input gate or a physical display measurement.
        if st.presentation_clock != Some(libc::CLOCK_MONOTONIC as u32) {
            return;
        }
        if matches!(event, wp_presentation_feedback::Event::Discarded) {
            println!("classic-motion-discard seq={}", marker.sequence);
            return;
        }
        if let wp_presentation_feedback::Event::Presented {
            tv_sec_hi,
            tv_sec_lo,
            tv_nsec,
            flags,
            ..
        } = event
            && let Some(ns) = presentation_ns(tv_sec_hi, tv_sec_lo, tv_nsec)
        {
            println!("classic-motion-present seq={} t_ns={ns}", marker.sequence);
            if let Some(edge_ns) = marker.edge_ns {
                println!(
                    "classic-edge-presentation clock=monotonic enter_ns={edge_ns} present_ns={ns} flags={flags:?}"
                );
            } else {
                println!(
                    "classic-presentation surface={:?} clock=monotonic ns={ns} flags={flags:?}",
                    marker.surface
                );
            }
        }
    }
}
delegate_noop!(Classic: ignore wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Classic {
    fn event(
        st: &mut Self,
        reg: &wl_registry::WlRegistry,
        ev: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match ev {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == "wl_output" => st.add_output(reg, name, version, qh),
            wl_registry::Event::GlobalRemove { name } => st.remove_output(name),
            _ => {}
        }
    }
}

impl Dispatch<wl_output::WlOutput, u32> for Classic {
    fn event(
        st: &mut Self,
        _: &wl_output::WlOutput,
        ev: wl_output::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(bare) = &mut st.bare_outputs {
            let Some(o) = bare.get_mut(id) else { return };
            match ev {
                wl_output::Event::Scale { factor } if (1..=4).contains(&factor) => {
                    o.integer_scale = factor as u32;
                    if let Some(m) = st.menu.as_mut().filter(|m| m.output == Some(*id)) {
                        m.dirty = true;
                    }
                }
                wl_output::Event::Name { name } => o.name = name,
                _ => {}
            }
            return;
        }
        let Some(o) = st.outputs.get_mut(id) else {
            return;
        };
        match ev {
            wl_output::Event::Scale { factor } if (1..=4).contains(&factor) => {
                o.integer_scale = factor as u32;
                o.dirty = true;
            }
            wl_output::Event::Name { name } => {
                o.name = name;
                o.dirty = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, SurfaceId> for Classic {
    fn event(
        st: &mut Self,
        _: &wp_fractional_scale_v1::WpFractionalScaleV1,
        ev: wp_fractional_scale_v1::Event,
        id: &SurfaceId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = ev {
            if !(60..=480).contains(&scale) {
                return;
            }
            match *id {
                SurfaceId::Bar(id) => {
                    if let Some(o) = st.outputs.get_mut(&id) {
                        o.layer.preferred = Some(scale);
                        o.dirty = true;
                        if let Some(p) = st.popup.as_mut().filter(|p| p.output == id) {
                            p.dirty = true;
                        }
                    }
                }
                SurfaceId::Menu(g) => {
                    if let Some(m) = st.menu.as_mut().filter(|m| m.generation == g) {
                        m.layer.preferred = Some(scale);
                        m.dirty = true;
                    }
                }
                SurfaceId::Popup(_) => {}
            }
        }
    }
}
impl Dispatch<layer::ZwlrLayerSurfaceV1, SurfaceId> for Classic {
    fn event(
        st: &mut Self,
        role: &layer::ZwlrLayerSurfaceV1,
        ev: layer::Event,
        id: &SurfaceId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            layer::Event::Configure {
                serial,
                width,
                height,
            } => {
                role.ack_configure(serial);
                match *id {
                    SurfaceId::Bar(i) => {
                        if let Some(o) = st.outputs.get_mut(&i) {
                            if (160..=8192).contains(&width) && height == BAR_HEIGHT {
                                o.layer.width = width;
                                o.layer.height = height;
                                o.dirty = true;
                            } else {
                                st.failure = Some("unexpected Classic bar configuration".into());
                            }
                        }
                    }
                    SurfaceId::Menu(g) => {
                        if let Some(m) = st.menu.as_mut().filter(|m| m.generation == g) {
                            if (160..=8192).contains(&width) && (120..=8192).contains(&height) {
                                m.layer.width = width;
                                m.layer.height = height;
                                m.dirty = true;
                            } else {
                                st.failure = Some("unexpected Classic menu configuration".into());
                            }
                        }
                    }
                    SurfaceId::Popup(_) => {}
                }
            }
            layer::Event::Closed => match *id {
                SurfaceId::Bar(i) => st.remove_output(i),
                SurfaceId::Menu(g) if st.menu.as_ref().is_some_and(|m| m.generation == g) => {
                    st.close_menu()
                }
                _ => {}
            },
            _ => {}
        }
    }
}
impl Dispatch<wl_buffer::WlBuffer, DrawBuffer> for Classic {
    fn event(
        st: &mut Self,
        b: &wl_buffer::WlBuffer,
        ev: wl_buffer::Event,
        tag: &DrawBuffer,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if !matches!(ev, wl_buffer::Event::Release) {
            return;
        }
        match *tag {
            // The immutable backdrop is owned by MenuOverlay until close or resize.
            DrawBuffer::Blank | DrawBuffer::MenuBackdrop => return,
            DrawBuffer::Bar(i) => {
                if let Some(o) = st.outputs.get_mut(&i) {
                    o.pending = o.pending.saturating_sub(1);
                }
            }
            DrawBuffer::Popup(id) => {
                if let Some(p) = st.popup.as_mut().filter(|p| p.id == id) {
                    p.pending_buffers = p.pending_buffers.saturating_sub(1);
                }
            }
            DrawBuffer::Preview(id, i, epoch) => {
                if let Some(buffers) = st
                    .popup
                    .as_mut()
                    .filter(|p| p.id == id)
                    .and_then(|p| p.preview_buffers.as_mut())
                {
                    buffers
                        .slots
                        .release(i, epoch, |storage| &storage.buffer == b);
                }
                // The slot owns this proxy, even if a stale event is delivered.
                return;
            }
            DrawBuffer::Panel(g) => {
                if let Some(m) = st.menu.as_mut().filter(|m| m.generation == g) {
                    m.pending = m.pending.saturating_sub(1);
                }
            }
        }
        b.destroy();
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Classic {
    fn event(
        st: &mut Self,
        seat: &wl_seat::WlSeat,
        ev: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(cap),
        } = ev
        {
            if cap.contains(wl_seat::Capability::Pointer) {
                st.pointer.get_or_insert_with(|| seat.get_pointer(qh, ()));
            } else if let Some(p) = st.pointer.take() {
                if let Some((id, _, _)) = st.pointer_at {
                    st.pointer_departed(id, Instant::now());
                }
                st.left_down = None;
                if p.version() >= 3 {
                    p.release();
                }
            }
            if cap.contains(wl_seat::Capability::Keyboard) {
                st.keyboard.get_or_insert_with(|| seat.get_keyboard(qh, ()));
            } else if let Some(k) = st.keyboard.take() {
                if st.popup.as_ref().is_some_and(|p| p.view.scoped_keyboard()) {
                    st.close_popup();
                }
                if k.version() >= 3 {
                    k.release();
                }
                st.xkb = None;
                st.repeat_settings = None;
                st.keyboard_departed();
            }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Classic {
    fn event(
        st: &mut Self,
        _: &wl_pointer::WlPointer,
        ev: wl_pointer::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let now = Instant::now();
        match ev {
            wl_pointer::Event::Enter {
                surface,
                surface_x: x,
                surface_y: y,
                ..
            } => {
                if let Some(id) = st.pointer_id(&surface) {
                    st.pointer_at = Some((id, x, y));
                    if let SurfaceId::Bar(i) = id {
                        st.last_bar = Some(i);
                        if let Some(o) = st.outputs.get_mut(&i) {
                            if st.lab && !o.visibility.shown && !o.visibility.armed {
                                o.lab_edge_ns = Some(monotonic_ns());
                            }
                            o.visibility.enter(now, st.edge_dwell);
                        }
                    }
                    if let Some(p) = &mut st.popup {
                        if id == SurfaceId::Popup(p.id) || id == SurfaceId::Bar(p.output) {
                            p.timing.enter();
                        }
                    }
                    st.update_hover(id, now);
                }
            }
            wl_pointer::Event::Leave { surface, .. } => {
                if let Some(id) = st.pointer_id(&surface) {
                    st.pointer_departed(id, now);
                }
            }
            wl_pointer::Event::Motion {
                surface_x: x,
                surface_y: y,
                ..
            } => {
                if let Some((id, old_x, old_y)) = st.pointer_at {
                    st.pointer_at = Some((id, x, y));
                    match id {
                        SurfaceId::Bar(i) => {
                            if st
                                .pending_popup
                                .as_ref()
                                .is_some_and(|p| p.output == i && !p.anchor.contains(x, y))
                            {
                                st.close_popup();
                            }
                            if st.pointer_target(id, old_x, old_y) != st.pointer_target(id, x, y) {
                                st.update_hover(id, now);
                            }
                        }
                        SurfaceId::Popup(id) => {
                            if let Some(p) = st.popup.as_mut().filter(|p| p.id == id) {
                                let index = p
                                    .hits
                                    .iter()
                                    .find(|r| r.rect.contains(x, y))
                                    .map(|r| r.index);
                                if p.hover != index {
                                    p.hover = index;
                                    p.dirty = true;
                                }
                            }
                        }
                        SurfaceId::Menu(_) => {
                            if !st.pin_drag_motion(id, x, y, now)
                                && st.pointer_target(id, old_x, old_y)
                                    != st.pointer_target(id, x, y)
                            {
                                st.update_hover(id, now);
                            }
                        }
                    }
                }
            }
            wl_pointer::Event::Button {
                button: 0x110,
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } => {
                st.left_down = st.pointer_at;
                if let Some((id, x, y)) = st.left_down {
                    st.pin_drag_press(id, x, y);
                }
                if st.motion_enabled
                    && let Some((id, x, y)) = st.left_down
                {
                    let target = st.pointer_target(id, x, y);
                    if let Some(a) = st.animation(id)
                        && a.model.set_pressed(target, now)
                    {
                        a.changed("active");
                    }
                }
            }
            wl_pointer::Event::Button {
                button: 0x110,
                state: WEnum::Value(wl_pointer::ButtonState::Released),
                ..
            } => {
                let down = st.left_down.take();
                let dragged = down.is_some_and(|(id, _, _)| st.finish_pin_drag(id, st.pointer_at));
                let valid = match (st.pointer_at, down) {
                    (Some((id, x, y)), Some((a, px, py)))
                        if !dragged && id == a && (x - px).hypot(y - py) < PIN_CLICK_SLOP =>
                    {
                        Some((id, x, y))
                    }
                    _ => None,
                };
                if st.motion_enabled
                    && let Some((id, _, _)) = down
                {
                    let target = valid.and_then(|(id, x, y)| st.pointer_target(id, x, y));
                    if let Some(a) = st.animation(id) {
                        if let Some(r) = target {
                            a.model.confirm_press(r, now);
                            a.changed("active");
                        } else if a.model.set_pressed(None, now) {
                            a.changed("active");
                        }
                    }
                }
                if let Some((id, x, y)) = valid {
                    st.click(id, x, y, qh);
                }
            }
            wl_pointer::Event::Button {
                button: 0x111,
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } => {
                if let Some((id, x, y)) = st.pointer_at {
                    if !st.cancel_pin_drag(id) {
                        st.secondary_click(id, x, y, qh);
                    }
                }
            }
            wl_pointer::Event::Button {
                button: 0x112,
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } => {
                if let Some((SurfaceId::Bar(i), x, y)) = st.pointer_at {
                    if let Some((_, BarHit::Task(address))) = st.bar_hit(i, x, y) {
                        let source = st.data.snapshot();
                        if let Some(entry) =
                            launcher_for_window(&st.catalog, &source.hypr, &address)
                        {
                            st.action(Action::Launch(entry));
                        }
                        return;
                    }
                    let coords = st.output_point(i, x, y);
                    let target = st
                        .outputs
                        .get(&i)
                        .filter(|o| o.visibility.shown)
                        .and_then(|o| {
                            o.hits.iter().find_map(|(r, h)| match h {
                                BarHit::Tray(j) if r.contains(x, y) => {
                                    o.tray_targets.get(*j).and_then(Option::as_ref)
                                }
                                _ => None,
                            })
                        });
                    if let Some(target) = target {
                        let _ = st.tray.secondary(target, coords);
                    }
                }
            }
            wl_pointer::Event::Axis {
                axis: WEnum::Value(axis),
                value,
                ..
            } => match st.pointer_at {
                Some((SurfaceId::Bar(id), x, y)) => {
                    st.bar_axis(id, x, y, value, axis == wl_pointer::Axis::HorizontalScroll)
                }
                Some((SurfaceId::Popup(id), _, _)) if axis == wl_pointer::Axis::VerticalScroll => {
                    if let Some(p) = st.popup.as_mut().filter(|p| p.id == id) {
                        p.scroll = (p.scroll + value as f32).max(0.);
                        p.dirty = true;
                    }
                }
                Some((SurfaceId::Menu(g), _, _)) if axis == wl_pointer::Axis::VerticalScroll => {
                    if let Some(m) = st
                        .menu
                        .as_mut()
                        .filter(|m| m.generation == g && m.power.is_none() && m.drag.is_none() && m.context.is_none())
                    {
                        m.scroll.wheel(&m.state, value as f32);
                        m.dirty = true;
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
}

fn rotate(len: usize, current: Option<usize>, direction: i32) -> Option<usize> {
    if len == 0 {
        return None;
    }
    Some(current.map_or_else(
        || if direction < 0 { len - 1 } else { 0 },
        |i| (i as i64 + i64::from(direction)).rem_euclid(len as i64) as usize,
    ))
}

fn compose_state() -> Option<xkb::compose::State> {
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|value| !value.is_empty())
        .unwrap_or_else(|| "C".into());
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let table =
        xkb::compose::Table::new_from_locale(&context, &locale, xkb::compose::COMPILE_NO_FLAGS)
            .ok()?;
    Some(xkb::compose::State::new(
        &table,
        xkb::compose::STATE_NO_FLAGS,
    ))
}

fn classic_key(map: &xkb::State, key: u32) -> Option<Key> {
    let code = xkb::Keycode::new(key.checked_add(8)?);
    let mods = |name| map.mod_name_is_active(name, xkb::STATE_MODS_EFFECTIVE);
    Some(match map.key_get_one_sym(code).raw() {
        xkb::keysyms::KEY_Escape => Key::Escape,
        xkb::keysyms::KEY_BackSpace if mods(xkb::MOD_NAME_CTRL) => Key::Clear,
        xkb::keysyms::KEY_BackSpace => Key::Backspace,
        xkb::keysyms::KEY_Menu => Key::Context,
        xkb::keysyms::KEY_F10 if mods(xkb::MOD_NAME_SHIFT) && !mods(xkb::MOD_NAME_CTRL) && !mods(xkb::MOD_NAME_ALT) && !mods(xkb::MOD_NAME_LOGO) => Key::Context,
        xkb::keysyms::KEY_F2 if !mods(xkb::MOD_NAME_CTRL) && !mods(xkb::MOD_NAME_ALT) && !mods(xkb::MOD_NAME_LOGO) => Key::Rename,
        xkb::keysyms::KEY_Return | xkb::keysyms::KEY_KP_Enter => Key::Enter,
        xkb::keysyms::KEY_Left => Key::Left,
        xkb::keysyms::KEY_Right => Key::Right,
        xkb::keysyms::KEY_Up => Key::Up,
        xkb::keysyms::KEY_Down => Key::Down,
        xkb::keysyms::KEY_Page_Up => Key::PageUp,
        xkb::keysyms::KEY_Page_Down => Key::PageDown,
        xkb::keysyms::KEY_Home => Key::Home,
        xkb::keysyms::KEY_End => Key::End,
        xkb::keysyms::KEY_Tab => Key::Tab,
        _ => {
            if mods(xkb::MOD_NAME_CTRL) || mods(xkb::MOD_NAME_ALT) || mods(xkb::MOD_NAME_LOGO) {
                return None;
            }
            let text = map.key_get_utf8(code);
            if text.is_empty() || text.chars().any(char::is_control) {
                return None;
            }
            Key::Text(text)
        }
    })
}
impl Dispatch<wl_keyboard::WlKeyboard, ()> for Classic {
    fn event(
        st: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        ev: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                st.xkb = read_keymap(fd, size);
            }
            wl_keyboard::Event::Keymap { .. } => st.xkb = None,
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                if let Some(map) = &mut st.xkb {
                    map.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                }
            }
            wl_keyboard::Event::Enter { surface, keys, .. } => {
                if st.tray_focus_surface(&surface)
                    && let Some(p) = st.popup.as_mut()
                {
                    p.keyboard_focused = true;
                    p.keyboard_lost = false;
                    if let PopupView::Center(center) = &mut p.view {
                        let pressed = st.xkb.as_ref().and_then(|keyboard| {
                            keys.as_chunks::<4>().0.iter().find_map(|&bytes| {
                                let key = u32::from_ne_bytes(bytes);
                                classic_key(keyboard, key)
                                    .filter(|k| {
                                        matches!(k, Key::Enter)
                                            || matches!(k, Key::Text(t) if t == " ")
                                    })
                                    .map(|_| key)
                            })
                        });
                        center.power_key.sync_focus(pressed);
                    }
                    if st.lab {
                        println!("classic-tray-keyboard focused=true");
                    }
                }
                if let Some(m) = st.menu.as_mut().filter(|m| m.layer.surface == surface) {
                    if !m.focused && st.motion_enabled {
                        m.animation.begin_pulse("focus");
                    }
                    m.focused = true;
                    m.focus_loss = None;
                    m.dirty = true;
                    if st.lab {
                        println!(
                            "classic-keyboard-focus generation={} t_ns={}",
                            m.generation,
                            monotonic_ns()
                        );
                    }
                }
            }
            wl_keyboard::Event::Leave { surface, .. } => {
                if st.tray_focus_surface(&surface)
                    && let Some(p) = st.popup.as_mut()
                {
                    p.keyboard_lost |= p.keyboard_focused;
                    p.keyboard_focused = false;
                    if let PopupView::Center(center) = &mut p.view {
                        center.power_key.sync_focus(None);
                    }
                }
                if st.menu.as_ref().is_some_and(|m| m.layer.surface == surface) {
                    st.keyboard_departed();
                }
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                st.repeat_settings = (rate > 0).then(|| {
                    (
                        Duration::from_millis(delay.clamp(125, 2000) as u64),
                        Duration::from_millis(1000 / rate.clamp(2, 50) as u64),
                    )
                });
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(wl_keyboard::KeyState::Pressed),
                ..
            } => {
                let repeatable = st.xkb.as_ref().is_some_and(|map| {
                    key.checked_add(8)
                        .is_some_and(|code| map.get_keymap().key_repeats(xkb::Keycode::new(code)))
                });
                // A tray that actually owns Wayland keyboard focus must
                // handle its navigation before any launcher/IME fallback.
                let direct = st.xkb.as_ref().and_then(|map| classic_key(map, key));
                if direct
                    .as_ref()
                    .is_some_and(|decoded| st.center_key(decoded, key) || st.tray_key(decoded))
                {
                    return;
                }
                let mut composed = None;
                if st
                    .menu
                    .as_ref()
                    .is_some_and(|m| m.focused && m.power.is_none() && !m.composing_text())
                    && let Some(map) = &st.xkb
                    && let Some(code) = key.checked_add(8)
                {
                    if st.compose.is_none() {
                        st.compose = Some(compose_state());
                    }
                    if let Some(Some(state)) = st.compose.as_mut() {
                        state.feed(map.key_get_one_sym(xkb::Keycode::new(code)));
                        match state.status() {
                            xkb::compose::Status::Composing => {
                                st.repeat = None;
                                return;
                            }
                            xkb::compose::Status::Composed => {
                                composed = state.utf8().map(Key::Text);
                                state.reset();
                            }
                            xkb::compose::Status::Cancelled => state.reset(),
                            _ => {}
                        }
                    }
                }
                let composed_input = composed.is_some();
                if let Some(decoded) = composed.or(direct) {
                    if !composed_input
                        && repeatable
                        && !matches!(decoded, Key::Enter | Key::Escape | Key::Tab | Key::Rename)
                        && st.menu.as_ref().is_some_and(|m| m.focused)
                        && let Some((delay, rate)) = st.repeat_settings
                    {
                        st.repeat = Some((key, Instant::now() + delay, rate));
                    }
                    st.input_key(decoded);
                }
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(wl_keyboard::KeyState::Released),
                ..
            } => {
                if let Some(p) = st.popup.as_mut()
                    && let PopupView::Center(center) = &mut p.view
                {
                    center.power_key.release(key);
                }
                if st.repeat.is_some_and(|(active, _, _)| active == key) {
                    st.repeat = None;
                }
            }
            _ => {}
        }
    }
}

/// Preserve the nonblocking read semantics from the fixed prototype. Notifications
/// share the blocking poll; no interval timer runs while every bar is hidden.
fn poll(conn: &Connection, deadline: Option<Instant>, notifications: &[RawFd]) -> Result<()> {
    const MAX_NOTIFY_FDS: usize = 6;
    if notifications.len() > MAX_NOTIFY_FDS {
        return Err("too many Classic notification descriptors".into());
    }
    let Some(read) = conn.prepare_read() else {
        return Ok(());
    };
    let t = deadline.map_or(-1, |now| {
        now.saturating_duration_since(Instant::now())
            .as_millis()
            .saturating_add(1)
            .min(i32::MAX as u128) as i32
    });
    let writable = match conn.flush() {
        Ok(()) => false,
        Err(WaylandError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => true,
        Err(e) => return Err(e.into()),
    };
    let mut fds = [libc::pollfd {
        fd: -1,
        events: libc::POLLIN,
        revents: 0,
    }; 1 + MAX_NOTIFY_FDS];
    let fds = &mut fds[..1 + notifications.len()];
    fds[0].fd = read.connection_fd().as_raw_fd();
    if writable {
        fds[0].events |= libc::POLLOUT;
    }
    for (entry, &fd) in fds[1..].iter_mut().zip(notifications) {
        entry.fd = fd;
    }
    // SAFETY: array storage remains live through poll and its length matches nfds.
    let count = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, t) };
    if count < 0 {
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            return Ok(());
        }
        return Err(err.into());
    }
    if fds[0].revents & libc::POLLIN != 0 {
        match read.read() {
            Ok(_) => {}
            Err(WaylandError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e.into()),
        }
    }
    if fds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
        return Err("Classic compositor disconnected".into());
    }
    Ok(())
}

pub(crate) fn run(endpoint: Endpoint) -> Result<()> {
    run_with_options(endpoint, false, false)
}

pub(crate) fn run_with_options(endpoint: Endpoint, mut show_now: bool, no_bar: bool) -> Result<()> {
    let Endpoint {
        wayland,
        bus,
        ipc,
        bar,
        catalog,
        settings,
        menu,
        config_home,
        lab,
    } = endpoint;
    let conn = Connection::from_socket(wayland)?;
    let (registry, mut queue) = registry_queue_init::<Classic>(&conn)?;
    let qh = queue.handle();
    let compositor = registry.bind(&qh, 4..=5, ())?;
    let subcompositor = registry.bind(&qh, 1..=1, ())?;
    let shm = registry.bind(&qh, 1..=1, ())?;
    let shell = registry.bind(&qh, 4..=4, ())?;
    let viewporter = registry.bind(&qh, 1..=1, ()).map(Some)?;
    let fractions = registry.bind(&qh, 1..=1, ()).ok();
    let presentation = if lab {
        registry.bind(&qh, 1..=1, ()).ok()
    } else {
        None
    };
    let globals = registry.contents().clone_list();
    if globals.iter().filter(|g| g.interface == "wl_seat").count() != 1 {
        return Err("Classic requires one active Wayland seat".into());
    }
    let seat: wl_seat::WlSeat = registry.bind(&qh, 1..=7, ())?;
    let blank = buffer(&shm, &qh, 1, 1, None, DrawBuffer::Blank)?;
    let text_input = registry.bind::<wayland_protocols::wp::text_input::zv3::client::zwp_text_input_manager_v3::ZwpTextInputManagerV3, _, _>(&qh, 1..=1, ()).ok().map(|manager| {
        let input = manager.get_text_input(&seat, &qh, ());
        manager.destroy();
        input
    });
    let mut st = Classic {
        compositor,
        subcompositor,
        shm,
        shell,
        viewporter,
        fractions,
        presentation,
        presentation_clock: None,
        wm: registry.bind(&qh, 1..=1, ()).ok(),
        popup: None,
        pending_popup: None,
        preview: crate::classic_preview::Preview::new()?,
        preview_target: None,
        preview_started: false,
        preview_deadline: None,
        outputs: BTreeMap::new(),
        bare_outputs: no_bar.then(BTreeMap::new),
        menu: None,
        generation: 0,
        frame_sequence: 0,
        motion_enabled: std::env::var_os("RSHELL_CLASSIC_REDUCE_MOTION").is_none_or(|v| v != "1"),
        edge_dwell: edge_dwell(
            std::env::var("RSHELL_CLASSIC_EDGE_DWELL_MS")
                .ok()
                .as_deref(),
        ),
        pointer: None,
        keyboard: None,
        ime: Ime::default(),
        compose: None,
        xkb: None,
        pointer_at: None,
        last_bar: None,
        left_down: None,
        repeat_settings: None,
        repeat: None,
        peek_until: None,
        blank,
        painter: Painter::new(),
        icons: None,
        icons_resolve_started: lab,
        tray: ClassicTray::new(bus)?,
        data: bar,
        catalog,
        settings,
        menu_settings: menu,
        config_home,
        lab,
        changed: false,
        quitting: false,
        failure: None,
        clock: None,
    };
    st.ime.wire = text_input;
    if st.lab {
        println!("classic-edge-policy dwell_ms={}", st.edge_dwell.as_millis());
    }
    for g in globals.iter().filter(|g| g.interface == "wl_output") {
        st.add_output(registry.registry(), g.name, g.version, &qh);
    }
    if st.outputs.is_empty() && st.bare_outputs.as_ref().is_none_or(BTreeMap::is_empty) {
        return Err("Classic has no Wayland outputs".into());
    }
    let mut task_revision = 0;
    loop {
        queue.dispatch_pending(&mut st)?;
        if let Some(reason) = st.failure.take() {
            return Err(reason.into());
        }
        if std::mem::take(&mut show_now) {
            st.open_menu(None, &qh);
        }
        let mut bytes = [0; 64];
        while let Ok(n) = ipc.wake.recv(&mut bytes) {
            match Command::parse(&bytes[..n]) {
                Some(Command::Show) => st.open_menu(None, &qh),
                Some(Command::Toggle) if st.menu.is_some() => st.close_menu(),
                Some(Command::Toggle) => st.open_menu(None, &qh),
                Some(Command::Hide) => st.close_menu(),
                Some(Command::Peek) if !no_bar => st.peek_until = Some(Instant::now() + PEEK),
                Some(Command::Reload) => st.reload_settings(),
                Some(Command::Quit) => {
                    ipc.await_quit_ack();
                    st.quitting = true;
                    break;
                }
                _ => {}
            }
        }
        if st.quitting {
            st.close_popup();
            return Ok(());
        }
        if st.data.drain() {
            let revision = st.data.task_revision();
            if revision != task_revision
                && st
                    .popup
                    .as_ref()
                    .is_some_and(|p| matches!(p.view, PopupView::Tasks(_)))
            {
                st.close_popup();
            }
            task_revision = revision;
            st.changed = true;
        }
        let tray = st.tray.drain()?;
        if tray.changed {
            st.changed = true;
        }
        if tray
            .invalidated_open
            .is_some_and(|r| st.popup.as_ref().and_then(|p| p.view.request()) == Some(&r))
        {
            st.close_popup();
        }
        if let Some(reply) = tray.menu {
            st.popup_reply(reply, &qh);
        }
        if let Some(worker) = &mut st.icons
            && worker.drain(&mut st.painter, &mut st.catalog)
        {
            st.changed = true;
        }
        st.update(Instant::now());
        st.update_preview(&qh);
        st.center_drain(Instant::now());
        st.draw(&qh)?;
        st.ime.sync(st.menu.as_mut());
        // Do not start filesystem icon work ahead of the submitted first frame.
        match conn.flush() {
            Ok(()) => {
                let center_followup = st.center_after_submit(Instant::now());
                let needs = st.painter.take_requests();
                let after_frame = st.outputs.values().any(|o| o.visibility.shown && !o.dirty)
                    || st
                        .menu
                        .as_ref()
                        .is_some_and(|m| m.placement.is_some() && !m.dirty);
                let resolve = after_frame && !st.icons_resolve_started;
                if !needs.is_empty() || resolve {
                    if st.icons.is_none() {
                        st.icons = Some(Icons::new()?);
                    }
                    if let Some(worker) = &mut st.icons {
                        if resolve {
                            st.icons_resolve_started = worker.resolve(&st.catalog);
                        }
                        worker.send(needs);
                    }
                }
                // A synchronous page status change may have no FD or timer to
                // wake us. Paint it once, then return to event-driven waiting.
                if center_followup {
                    continue;
                }
            }
            Err(WaylandError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e.into()),
        }
        poll(
            &conn,
            st.next_deadline(),
            &[
                ipc.wake.as_raw_fd(),
                st.tray.wake_fd(),
                st.data.wake_fd(),
                st.icons.as_ref().map_or(-1, |w| w.wake.as_raw_fd()),
                st.preview.fd(),
                st.center_wake_fd(),
            ],
        )?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_backdrop_is_a_sparse_layer_with_only_the_original_tint() -> Result<()> {
        use std::os::unix::fs::MetadataExt;

        for (scale, corners) in [
            (120, (322, 128, 962, 608)),
            (150, (403, 160, 1203, 760)),
        ] {
            let layout = MenuBackdropLayout::fit(
                (1280, 720), scale, (322, 128, 640, 480), 0.70,
            ).expect("the panel fits the output");
            let (left, top, right, bottom) = corners;
            let (file, len) = layout.file()?;
            assert_eq!(file.metadata()?.len(), len as u64);
            assert!(file.metadata()?.blocks() * 512 < len as u64);
            let root_width = pixels(1280, scale) as u64;
            let sample = |x: u64, y: u64| -> Result<[u8; 4]> {
                let mut out = [0; 4];
                file.read_exact_at(&mut out, (y * root_width + x) * 4)?;
                Ok(out)
            };
            for (x, y) in [(0, 0), (left - 1, top), (left, top - 1),
                           (right, top), (left, bottom)] {
                assert_eq!(sample(x, y)?, [0; 4]);
            }
            for (x, y) in [(left, top), (right - 1, bottom - 1)] {
                assert_eq!(sample(x, y)?, [8, 8, 8, 179]);
            }
        }
        Ok(())
    }

    #[test]
    fn launcher_backdrop_refuses_oversized_or_invalid_geometry() {
        assert!(MenuBackdropLayout::fit((8192, 8192), 150, (32, 32, 640, 720), 0.70).is_none());
        assert!(MenuBackdropLayout::fit((1280, 720), 120, (-1, 0, 640, 720), 0.70).is_none());
        assert!(MenuBackdropLayout::fit((1280, 720), 120, (700, 0, 640, 720), 0.70).is_none());
        assert!(MenuBackdropLayout::fit((1280, 720), 120, (320, 0, 640, 720), 1.0).is_none());
    }

    #[test]
    fn center_raster_is_scoped_to_popup() -> Result<()> {
        use std::{io::Read, process::Command};

        // An isolated test subprocess prevents another test from mapping the
        // just-unmapped address between Drop and the /proc snapshot.
        const CHILD: &str = "RSHELL_TEST_CENTER_RASTER_CHILD";
        const PASS: &str = "Center raster mappings verified";
        if std::env::var_os(CHILD).is_none() {
            let child = Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "classic_wayland::tests::center_raster_is_scoped_to_popup",
                    "--test-threads=1",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()?;
            assert!(
                child.status.success() && String::from_utf8_lossy(&child.stdout).contains(PASS),
                "raster lifecycle subtest failed: {}{}",
                String::from_utf8_lossy(&child.stdout),
                String::from_utf8_lossy(&child.stderr)
            );
            return Ok(());
        }

        fn mapped(maps: &mut String, address: usize) -> io::Result<bool> {
            maps.clear();
            File::open("/proc/self/maps")?.read_to_string(maps)?;
            Ok(maps.lines().any(|line| {
                let Some((lo, hi)) = line
                    .split_whitespace()
                    .next()
                    .and_then(|r| r.split_once('-'))
                else {
                    return false;
                };
                match (usize::from_str_radix(lo, 16), usize::from_str_radix(hi, 16)) {
                    (Ok(lo), Ok(hi)) => (lo..hi).contains(&address),
                    _ => false,
                }
            }))
        }

        let mut maps = String::with_capacity(128 * 1024);
        let (w, h) = center::preferred_size();
        let physical = |scale| (pixels(w, scale), pixels(h, scale));
        let logical = (w as f32, h as f32);
        let mut open = Some(PopupView::Center(Box::default()));
        let raster = open.as_mut().unwrap().center_raster().unwrap();
        assert!(
            raster.pages.is_none(),
            "opening owns no scratch until paint"
        );
        {
            let (mut canvas, damage) = raster.begin(physical(120), logical, None)?;
            assert!(
                damage.is_none(),
                "Center keeps the original full-damage paint"
            );
            canvas.fill(Rect::new(0., 0., 3., 3.), [1, 2, 3, 255]);
        }
        let first = raster.bytes().as_ptr() as usize;
        assert!(raster.bytes().iter().any(|byte| *byte != 0));
        assert!(mapped(&mut maps, first)?);
        raster.begin(physical(120), logical, None)?;
        assert_eq!(raster.bytes().as_ptr() as usize, first);
        assert!(raster.bytes().iter().all(|byte| *byte == 0));

        raster.begin(physical(150), logical, None)?;
        let scaled = raster.bytes().as_ptr() as usize;
        assert_ne!(scaled, first, "size changes replace the mapping");
        assert_eq!(raster.bytes().len(), rgba_size(700, 588)?);
        assert!(!mapped(&mut maps, first)?);
        assert!(mapped(&mut maps, scaled)?);
        drop(open.take());
        assert!(!mapped(&mut maps, scaled)?);

        let on_exit = {
            let mut reopened = PopupView::Center(Box::default());
            let raster = reopened.center_raster().unwrap();
            assert!(
                raster.pages.is_none(),
                "reopened view has no global scratch"
            );
            raster.begin(physical(150), logical, None)?;
            let address = raster.bytes().as_ptr() as usize;
            assert!(mapped(&mut maps, address)?);
            address
        };
        assert!(!mapped(&mut maps, on_exit)?);
        println!("{PASS}");
        Ok(())
    }

    #[test]
    fn default_edge_enter_arms_same_turn_without_a_timer() {
        let t = Instant::now();
        let mut v = Visibility::default();
        v.enter(t, edge_dwell(None));
        assert!(v.deadline.is_none());
        assert!(v.settle(t, true, false, false));
        assert!(v.shown);
        assert!(v.deadline.is_none());
        v.leave(t);
        assert!(!v.settle(t + HIDE - Duration::from_millis(1), true, false, false));
        assert!(v.settle(t + HIDE, true, false, false));
        assert!(!v.shown);
        assert!(v.deadline.is_none());
    }
    #[test]
    fn zero_dwell_coalesces_unpublished_enter_leave_across_outputs() {
        let t = Instant::now();
        let mut a = Visibility::default();
        let mut b = Visibility::default();
        a.enter(t, DEFAULT_EDGE_DWELL);
        a.leave(t);
        b.enter(t, DEFAULT_EDGE_DWELL);
        assert!(!a.settle(t, true, false, false));
        assert!(b.settle(t, true, false, false));
        assert!(!a.shown && b.shown);
        assert!(a.deadline.is_none() && b.deadline.is_none());
    }
    #[test]
    fn zero_reentry_cancels_hide_and_menu_holds_still_work() {
        let t = Instant::now();
        let mut v = Visibility::default();
        v.enter(t, DEFAULT_EDGE_DWELL);
        assert!(v.settle(t, true, false, false));
        v.leave(t);
        v.enter(t + HIDE / 2, DEFAULT_EDGE_DWELL);
        assert!(v.deadline.is_none());
        assert!(!v.settle(t + HIDE, true, false, false));
        v.leave(t + HIDE);
        assert!(!v.settle(t + HIDE * 2, true, false, true));
        assert!(v.shown && v.deadline.is_none());
        assert!(v.settle(t + HIDE * 2, true, false, false));
        assert!(!v.shown);
    }
    #[test]
    fn explicit_nonzero_dwell_still_cancels_a_short_graze() {
        let t = Instant::now();
        let dwell = edge_dwell(Some("80"));
        let mut v = Visibility::default();
        v.enter(t, dwell);
        assert_eq!(v.deadline, Some(t + dwell));
        assert!(!v.settle(t + Duration::from_millis(75), true, false, false));
        v.leave(t + Duration::from_millis(75));
        assert!(!v.settle(t + dwell, true, false, false));
        assert!(!v.shown && v.deadline.is_none());
        v.enter(t + dwell, dwell);
        assert!(v.settle(t + dwell * 2, true, false, false));
        assert!(v.shown);
    }
    #[test]
    fn invalid_or_out_of_range_edge_dwell_falls_back_to_zero() {
        for value in [
            None,
            Some(""),
            Some("0"),
            Some("slow"),
            Some("-1"),
            Some("2001"),
        ] {
            assert!(edge_dwell(value).is_zero());
        }
        assert_eq!(edge_dwell(Some("2000")), Duration::from_secs(2));
    }
    #[test]
    fn fullscreen_and_fixed_modes_preserve_stock_visibility() {
        let t = Instant::now();
        for (auto, fullscreen, expected) in [
            (true, false, false),
            (false, false, true),
            (false, true, true),
            (true, true, true),
        ] {
            let mut view = Visibility::default();
            view.settle(t, auto, fullscreen, false);
            assert_eq!(view.shown, expected);
        }
    }
    #[test]
    fn wheel_wraps_without_selecting_missing_items() {
        assert_eq!(rotate(0, None, 1), None);
        assert_eq!(rotate(3, Some(0), -1), Some(2));
        assert_eq!(rotate(3, Some(2), 1), Some(0));
        assert_eq!(rotate(3, None, 1), Some(0));
    }
    #[test]
    fn presentation_feedback_keeps_the_high_seconds_and_rejects_bad_nanos() {
        assert_eq!(
            presentation_ns(1, 2, 3),
            Some(((1u128 << 32) + 2) * 1_000_000_000 + 3)
        );
        assert_eq!(presentation_ns(0, 0, 1_000_000_000), None);
    }
    #[test]
    fn real_fractional_buffers_do_not_round_output_scale_up() {
        assert_eq!(pixels(1152, 150), 1440);
        assert_eq!(pixels(40, 150), 50);
        assert_eq!(pixels(640, 150), 800);
    }
}

#[cfg(test)]
mod preview_slot_tests {
    use super::*;

    fn geometry(scale: u32, pixels: (u32, u32)) -> PreviewGeometry {
        PreviewGeometry {
            logical: (360, 230),
            pixels,
            scale,
            integer: 1,
        }
    }

    #[test]
    fn two_busy_slots_cannot_be_written_or_replaced() {
        let mut slots = PreviewSlots::default();
        let size = geometry(120, (360, 230));
        for n in 0..2 {
            assert_eq!(slots.available(size), Some(n));
            let slot = slots.prepare(n, size, Ok::<_, ()>).unwrap().unwrap();
            assert!(!slot.busy);
            slot.busy = true;
        }
        let other_scale = geometry(150, (450, 288));
        assert_eq!(slots.available(size), None);
        assert_eq!(slots.available(other_scale), None);
        assert!(
            slots
                .prepare(0, other_scale, |_| -> std::result::Result<u64, ()> {
                    panic!("busy slot attempted new backing storage")
                })
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn replacement_drops_old_storage_before_allocating() {
        use std::{cell::Cell, rc::Rc};

        struct Backing(Rc<Cell<bool>>);
        impl Drop for Backing {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }

        let old_dropped = Rc::new(Cell::new(false));
        let mut slots = PreviewSlots::default();
        slots
            .prepare(0, geometry(120, (360, 230)), |_| {
                Ok::<_, ()>(Backing(old_dropped.clone()))
            })
            .unwrap()
            .unwrap();
        slots
            .prepare(0, geometry(150, (450, 288)), |_| {
                assert!(old_dropped.get());
                Ok::<_, ()>(Backing(Rc::new(Cell::new(false))))
            })
            .unwrap()
            .unwrap();
    }

    #[test]
    fn only_own_release_allows_reuse_and_resize_retires_old_epoch() {
        let mut slots = PreviewSlots::default();
        let size = geometry(120, (360, 230));
        let old = slots.prepare(0, size, Ok::<_, ()>).unwrap().unwrap();
        old.busy = true;
        let old_epoch = old.epoch;
        slots.release(0, old_epoch, |_| false);
        assert_eq!(slots.available(size), Some(1));
        slots.release(0, old_epoch, |id| *id == old_epoch);
        assert_eq!(slots.available(size), Some(0));
        let same = slots
            .prepare(0, size, |_| -> std::result::Result<u64, ()> {
                panic!("same size replaced reusable storage")
            })
            .unwrap()
            .unwrap();
        assert_eq!(same.epoch, old_epoch);
        let shifted = geometry(150, (450, 288));
        let resized = slots.prepare(0, shifted, Ok::<_, ()>).unwrap().unwrap();
        assert_ne!(resized.epoch, old_epoch);
        let resized_epoch = resized.epoch;
        resized.busy = true;
        slots.release(0, old_epoch, |_| true);
        assert_eq!(slots.available(shifted), Some(1));
        slots.release(0, resized_epoch, |id| *id == resized_epoch);
        assert_eq!(slots.available(shifted), Some(0));
    }
}

#[cfg(test)]
mod pin_drag_tests {
    use super::*;
    use classic_menu_model::Item;

    #[test]
    fn keyboard_cancellation_consumes_only_this_menu_generation_press() {
        let mut down = Some((SurfaceId::Menu(7), 100., 185.));
        assert!(!cancel_menu_press_on(&mut down, 8));
        assert!(down.is_some());
        assert!(cancel_menu_press_on(&mut down, 7));
        assert!(down.is_none());
        let mut bar = Some((SurfaceId::Bar(7), 100., 185.));
        assert!(!cancel_menu_press_on(&mut bar, 7));
        assert!(bar.is_some());
    }

    #[test]
    fn folder_drop_zones_choose_halves_and_reject_folders_and_self() {
        let hits = [(Rect::new(0., 0., 96., 88.), MenuHit::Item(Item::App(1)))];
        let drop = |item, x| pin_drop(&hits, item, x, 20.).map(|(zone, _)| zone);
        assert!(drop(Item::App(2), 47.) == Some(PinDrop::InFolder(Item::App(1), false)));
        assert!(drop(Item::App(2), 48.) == Some(PinDrop::InFolder(Item::App(1), true)));
        assert!(drop(Item::App(1), 48.).is_none());
        assert!(drop(Item::Folder(2), 47.).is_none());
    }

    #[test]
    fn home_zones_use_gpui_quarters_and_no_drop_on_self_or_outside() {
        let tile = Rect::new(10., 10., 100., 90.);
        let end = Rect::new(110., 10., 100., 90.);
        let hits = [
            (tile, MenuHit::PinTile(Item::App(1))),
            (end, MenuHit::PinEnd),
        ];
        let drop = |item, x| pin_drop(&hits, item, x, 15.).map(|(zone, _)| zone);
        assert!(drop(Item::App(2), 0.).is_none());
        assert!(drop(Item::App(1), 15.).is_none());
        assert!(drop(Item::App(2), 15.) == Some(PinDrop::Before(Item::App(1))));
        assert!(drop(Item::App(2), 60.) == Some(PinDrop::Into(Item::App(1))));
        assert!(drop(Item::App(2), 88.) == Some(PinDrop::After(Item::App(1))));
        assert!(drop(Item::Folder(2), 62.) == Some(PinDrop::After(Item::App(1))));
        assert!(drop(Item::App(2), 111.) == Some(PinDrop::End));
    }
}
