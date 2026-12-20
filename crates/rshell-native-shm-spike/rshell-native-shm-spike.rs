//! One native layer, fixed geometry: 2 px input when hidden, CPU UI when visible.
#[allow(dead_code)]
#[path = "../start-menu/src/apps.rs"]
mod apps;
use rshell_tray_core::icons;
#[allow(dead_code)]
#[path = "../start-menu/src/state.rs"]
mod state;
#[path = "../start-menu/src/search.rs"]
mod search;
mod native_catalog;
mod live_native;
mod native_tray;

#[path = "../start-menu/src/asset_glyphs.rs"]
mod asset_glyphs;
#[path = "../start-menu/src/hypr.rs"]
mod hypr;
#[allow(dead_code)]
#[path = "../start-menu/src/ipc.rs"]
mod ipc;
#[allow(dead_code)]
#[path = "../start-menu/src/capture.rs"]
mod capture;
#[allow(dead_code)]
#[path = "../start-menu/src/power.rs"]
mod preview_power;
mod classic_preview;
mod classic_window_preview_scene;
mod classic_alpha;
mod classic_audio;
mod classic_audio_page;
mod classic_center_pages;
mod classic_bar_data;
mod classic_bar_popup_scene;
mod classic_bar_scene;
mod classic_endpoint;
mod classic_geometry;
mod classic_folder_edit;
mod classic_icons;
mod classic_menu_model;
mod classic_menu_scene;
mod classic_motion;
mod classic_notifications;
mod classic_painter;
mod classic_popup_model;
mod classic_popup_timing;
mod classic_popup_transport;
mod classic_power;
mod classic_raster_pages;
#[allow(dead_code)] // Control-center renderer is a separate, optional integration.
mod classic_system;
#[allow(dead_code)]
mod classic_center_worker;
#[allow(dead_code)]
mod classic_center_scene;
#[allow(dead_code)]
mod classic_center_power;
mod classic_task_popup;
mod classic_text;
mod classic_tray;
mod classic_wayland;

use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::{
            fs::{FileExt, MetadataExt, OpenOptionsExt},
            net::{UnixDatagram, UnixStream},
        },
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer, wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_region, wl_registry,
        wl_seat, wl_shm, wl_shm_pool, wl_surface,
    },
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1 as shell, zwlr_layer_surface_v1 as layer,
};
use xkbcommon::xkb;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const HEIGHT: u32 = 40;
const EDGE: u32 = 2;
const DWELL: Duration = Duration::from_millis(80);
const HIDE: Duration = Duration::from_millis(450);
const LIVE_PEEK: Duration = Duration::from_millis(1600);
const FOCUS_LOSS_GRACE: Duration = Duration::from_millis(18);
const START_END: f64 = 108.0;
const SEARCH_END: f64 = 320.0;
const RESULT_END: f64 = 625.0;
const ITEMS: [(&str, &str); 3] = [("SHOW", "show"), ("HIDE", "hide"), ("RELOAD", "reload")];

fn dwell_policy(value: Option<&str>) -> Result<Duration> {
    match value {
        None | Some("80") => Ok(DWELL),
        Some("60") => Ok(Duration::from_millis(60)),
        Some("40") => Ok(Duration::from_millis(40)),
        _ => Err("native spike dwell must be 40, 60 or 80 ms".into()),
    }
}

fn monotonic_ns() -> i128 {
    let mut stamp = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: Linux writes to the valid writable timespec; no other arguments are required.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut stamp) } == 0 {
        i128::from(stamp.tv_sec) * 1_000_000_000 + i128::from(stamp.tv_nsec)
    } else {
        -1
    }
}

#[derive(Default)]
struct Ui {
    visible: bool,
    editing: bool,
    focused: bool,
    inside: bool,
    deadline: Option<Instant>,
    peek_until: Option<Instant>,
    focus_loss_deadline: Option<Instant>,
    x: f64,
    y: f64,
    query: String,
}
impl Ui {
    fn keyboard_mode(&self) -> layer::KeyboardInteractivity {
        if self.visible && self.editing {
            layer::KeyboardInteractivity::Exclusive
        } else {
            layer::KeyboardInteractivity::None
        }
    }
    fn enter(&mut self, now: Instant, dwell: Duration) {
        self.inside = true;
        self.deadline = (!self.visible).then_some(now + dwell);
    }
    fn leave(&mut self, now: Instant) {
        self.inside = false;
        self.schedule_hide(now);
    }
    fn schedule_hide(&mut self, now: Instant) {
        self.deadline = (self.visible && !self.editing && !self.inside).then_some(now + HIDE);
    }
    fn next_deadline(&self) -> Option<Instant> {
        [self.deadline, self.focus_loss_deadline, self.peek_until]
            .into_iter()
            .flatten()
            .min()
    }
    fn keyboard_enter(&mut self, now: Instant) -> bool {
        if self.expire_focus_loss(now) {
            return true;
        }
        let was_pending = self.focus_loss_deadline.take().is_some();
        let gained = self.editing && update_if_changed(&mut self.focused, true);
        // Keep the focused styling through a transient leave; no focus-only
        // redraw is necessary when its matching enter comes in time.
        gained && !was_pending
    }
    fn keyboard_leave(&mut self, now: Instant) {
        self.focused = false;
        if self.editing {
            self.focus_loss_deadline
                .get_or_insert(now + FOCUS_LOSS_GRACE);
        }
    }
    fn expire_focus_loss(&mut self, now: Instant) -> bool {
        if self
            .focus_loss_deadline
            .is_some_and(|deadline| deadline <= now)
        {
            self.end_edit(now);
            true
        } else {
            false
        }
    }
    fn begin_edit(&mut self) {
        self.visible = true;
        self.editing = true;
        self.deadline = None;
    }
    fn end_edit(&mut self, now: Instant) {
        self.editing = false;
        self.focus_loss_deadline = None;
        self.query.clear();
        self.schedule_hide(now);
    }
    fn peek(&mut self, now: Instant) {
        self.visible = true;
        self.peek_until = Some(now + LIVE_PEEK);
    }
    fn tick(&mut self, now: Instant) -> bool {
        let peek_expired = self.peek_until.is_some_and(|deadline| deadline <= now);
        if peek_expired {
            self.peek_until = None;
        }
        let dwell_expired = self.deadline.is_some_and(|deadline| deadline <= now);
        if dwell_expired {
            self.deadline = None;
        }
        if dwell_expired || peek_expired && self.deadline.is_none() {
            let visible = self.inside || self.editing || self.peek_until.is_some();
            let changed = self.visible != visible;
            self.visible = visible;
            changed
        } else {
            false
        }
    }
    fn click(&self) -> Hit {
        if !self.visible || !self.inside || self.y < 0.0 || self.y >= HEIGHT as f64 {
            Hit::None
        } else if (0.0..START_END).contains(&self.x) {
            Hit::Start
        } else if (START_END..SEARCH_END).contains(&self.x) {
            Hit::Search
        } else {
            Hit::None
        }
    }
    fn selected(&self) -> Option<(&'static str, &'static str)> {
        ITEMS
            .iter()
            .find(|(label, _)| label.starts_with(&self.query))
            .copied()
    }
}
#[derive(Debug, PartialEq, Eq)]
enum Hit {
    None,
    Start,
    Search,
}

struct Bar {
    compositor: wl_compositor::WlCompositor,
    shm: wl_shm::WlShm,
    surface: Option<wl_surface::WlSurface>,
    role: Option<layer::ZwlrLayerSurfaceV1>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    keyboard_xkb: Option<xkb::State>,

    width: u32,
    scale: u32,
    keyboard_mode: layer::KeyboardInteractivity,
    runtime: PathBuf,
    action: PathBuf,
    catalog: Option<native_catalog::Catalog>,
    tray: Option<native_tray::NativeTray>,
    ui: Ui,
    dirty: bool,
    trace: bool,
    dwell: Duration,
    failure: Option<String>,
    buffer_index: u64,
    pending_buffers: u32,
}
delegate_noop!(Bar: ignore wl_compositor::WlCompositor);
delegate_noop!(Bar: ignore wl_shm::WlShm);
delegate_noop!(Bar: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Bar: ignore wl_region::WlRegion);
delegate_noop!(Bar: ignore wl_surface::WlSurface);
delegate_noop!(Bar: ignore shell::ZwlrLayerShellV1);
impl Dispatch<wl_buffer::WlBuffer, ()> for Bar {
    fn event(
        st: &mut Self,
        buf: &wl_buffer::WlBuffer,
        ev: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = ev {
            st.pending_buffers = st.pending_buffers.saturating_sub(1);
            if st.trace {
                st.report(format_args!(
                    "buffer-release id={} pending={} t_ns={}",
                    buf.id(),
                    st.pending_buffers,
                    monotonic_ns()
                ));
            }
            buf.destroy();
        }
    }
}
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Bar {
    fn event(
        st: &mut Self,
        _: &wl_registry::WlRegistry,
        ev: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(ev, wl_registry::Event::GlobalRemove { .. }) {
            st.failure = Some("lab global removed; restart the isolated spike".into());
        }
    }
}
impl Dispatch<wl_output::WlOutput, ()> for Bar {
    fn event(
        st: &mut Self,
        _: &wl_output::WlOutput,
        ev: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Scale { factor } = ev {
            if (1..=4).contains(&factor) {
                if update_if_changed(&mut st.scale, factor as u32) {
                    st.dirty = true;
                }
            } else {
                st.failure = Some("unsupported integer scale".into());
            }
        }
    }
}
impl Dispatch<wl_seat::WlSeat, ()> for Bar {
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
            } else if st.pointer.is_some() {
                st.failure = Some("pointer removed".into());
            }
            if cap.contains(wl_seat::Capability::Keyboard) {
                st.keyboard.get_or_insert_with(|| seat.get_keyboard(qh, ()));
            } else if st.keyboard.is_some() {
                st.failure = Some("keyboard removed".into());
            }
        }
    }
}
impl Dispatch<layer::ZwlrLayerSurfaceV1, ()> for Bar {
    fn event(
        st: &mut Self,
        role: &layer::ZwlrLayerSurfaceV1,
        ev: layer::Event,
        _: &(),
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
                if (320..=8192).contains(&width) && height == HEIGHT {
                    if update_if_changed(&mut st.width, width) {
                        st.dirty = true;
                    }
                } else {
                    st.failure = Some(format!("unsupported layer size {width}x{height}"));
                }
            }
            layer::Event::Closed => st.failure = Some("layer closed".into()),
            _ => {}
        }
    }
}
impl Dispatch<wl_pointer::WlPointer, ()> for Bar {
    fn event(
        st: &mut Self,
        _: &wl_pointer::WlPointer,
        ev: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let now = Instant::now();
        match ev {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } if st.owns(&surface) => {
                st.ui.x = surface_x;
                st.ui.y = surface_y;
                st.ui.enter(now, st.dwell);
                if st.trace {
                    st.report(format_args!(
                        "pointer-enter serial={serial} t_ns={}",
                        monotonic_ns()
                    ));
                }
            }
            wl_pointer::Event::Leave { surface, serial } if st.owns(&surface) => {
                st.ui.leave(now);
                if st.trace {
                    st.report(format_args!(
                        "pointer-leave t_ns={} serial={serial} visible={} editing={} hide_armed={}",
                        monotonic_ns(),
                        st.ui.visible,
                        st.ui.editing,
                        st.ui.deadline.is_some()
                    ));
                }
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                st.ui.x = surface_x;
                st.ui.y = surface_y;
            }
            wl_pointer::Event::Button {
                serial,
                button: 0x110,
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } => match st.ui.click() {
                Hit::None if st.catalog.is_some()
                    && st.ui.visible && st.ui.editing && st.ui.inside
                    && (SEARCH_END..RESULT_END).contains(&st.ui.x)
                    && (0.0..HEIGHT as f64).contains(&st.ui.y) => st.submit(),
                Hit::None => {
                    if st.ui.visible && st.ui.inside && !st.ui.editing
                        && let Some(tray) = &mut st.tray
                    {
                        match tray.activate(st.width, st.ui.x, st.ui.y) {
                            Ok(Some(id)) => st.report(format_args!("tray-activate request_id={id} serial={serial} t_ns={}", monotonic_ns())),
                            Err(err) => st.failure = Some(err.to_string()),
                            Ok(None) => {}
                        }
                    }
                }
                Hit::Start => {
                    st.report(format_args!("pointer-start serial={serial} t_ns={}", monotonic_ns()));
                    if st.catalog.is_some() {
                        st.begin_edit();
                    } else {
                        st.send("show");
                    }
                }
                Hit::Search => {
                    st.report(format_args!(
                        "pointer-search serial={serial} t_ns={}",
                        monotonic_ns()
                    ));
                    st.begin_edit();
                }
            },
            _ => {}
        }
    }
}
const MAX_KEYMAP_BYTES: u32 = 1024 * 1024;
const EVDEV_XKB_OFFSET: u32 = 8;

fn compile_keymap(text: String) -> Option<xkb::State> {
    // xkbcommon::new_from_string constructs CString internally.
    if text.as_bytes().contains(&0) {
        return None;
    }
    let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let keymap = xkb::Keymap::new_from_string(
        &ctx,
        text,
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )?;
    Some(xkb::State::new(&keymap))
}
fn read_keymap(fd: OwnedFd, size: u32) -> Option<xkb::State> {
    if !(2..=MAX_KEYMAP_BYTES).contains(&size) {
        return None;
    }
    let mut bytes = vec![0; size as usize];
    File::from(fd).read_exact_at(&mut bytes, 0).ok()?;
    // wl_keyboard requires the size to include the final NUL byte.
    if bytes.pop()? != 0 {
        return None;
    }
    compile_keymap(String::from_utf8(bytes).ok()?)
}

#[derive(Debug, PartialEq, Eq)]
enum SearchKey {
    Escape,
    Backspace,
    Submit,
    Letter(char),
}
fn search_key(map: &xkb::State, evdev: u32) -> Option<SearchKey> {
    let code = xkb::Keycode::new(evdev.checked_add(EVDEV_XKB_OFFSET)?);
    let sym = map.key_get_one_sym(code);
    let decoded = match sym.raw() {
        xkb::keysyms::KEY_Escape => SearchKey::Escape,
        xkb::keysyms::KEY_BackSpace => SearchKey::Backspace,
        xkb::keysyms::KEY_Return | xkb::keysyms::KEY_KP_Enter => SearchKey::Submit,
        _ => {
            let utf8 = map.key_get_utf8(code);
            let mut chars = utf8.chars();
            let ch = chars.next()?;
            if !ch.is_ascii_alphabetic() || chars.next().is_some() {
                return None;
            }
            SearchKey::Letter(ch.to_ascii_uppercase())
        }
    };
    Some(decoded)
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Bar {
    fn event(
        st: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        ev: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            wl_keyboard::Event::Keymap { format, fd, size } => {
                // A virtual input device may replace the active keymap while
                // this surface is already focused; never retain an old one.
                st.keyboard_xkb = match format {
                    WEnum::Value(wl_keyboard::KeymapFormat::XkbV1) => read_keymap(fd, size),
                    _ => None,
                };
                if st.trace {
                    st.report(format_args!(
                        "keymap loaded={} size={size} t_ns={}",
                        st.keyboard_xkb.is_some(),
                        monotonic_ns()
                    ));
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                if let Some(map) = &mut st.keyboard_xkb {
                    map.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                }
            }
            wl_keyboard::Event::Enter {
                surface, serial, ..
            } if st.owns(&surface) => {
                st.report(format_args!(
                    "keyboard-enter serial={serial} t_ns={} editing={}",
                    monotonic_ns(),
                    st.ui.editing
                ));
                st.dirty |= st.ui.keyboard_enter(Instant::now());
            }
            wl_keyboard::Event::Leave { surface, serial } if st.owns(&surface) => {
                st.ui.keyboard_leave(Instant::now());
                st.report(format_args!(
                    "keyboard-leave serial={serial} t_ns={} editing={} grace={}",
                    monotonic_ns(),
                    st.ui.editing,
                    st.ui.focus_loss_deadline.is_some()
                ));
            }
            wl_keyboard::Event::Key {
                key,
                serial,
                state: WEnum::Value(wl_keyboard::KeyState::Pressed),
                ..
            } if st.ui.visible && st.ui.editing && st.ui.focused => {
                let Some(decoded) = st
                    .keyboard_xkb
                    .as_ref()
                    .and_then(|map| search_key(map, key))
                else {
                    return;
                };
                st.report(format_args!(
                    "key serial={serial} evdev={key} decoded={decoded:?} t_ns={}",
                    monotonic_ns()
                ));
                match decoded {
                    SearchKey::Escape => st.end_edit(),
                    SearchKey::Backspace => {
                        if st.ui.query.pop().is_some() {
                            st.update_search();
                        }
                    }
                    SearchKey::Submit => st.submit(),
                    SearchKey::Letter(ch) if st.ui.query.len() < 12 => {
                        st.ui.query.push(ch);
                        st.update_search();
                    }
                    SearchKey::Letter(_) => {}
                }
            }
            _ => {}
        }
    }
}
fn update_if_changed<T: PartialEq>(current: &mut T, new: T) -> bool {
    if *current == new {
        false
    } else {
        *current = new;
        true
    }
}
impl Bar {
    fn owns(&self, surface: &wl_surface::WlSurface) -> bool {
        self.surface.as_ref() == Some(surface)
    }
    fn report(&self, value: std::fmt::Arguments<'_>) {
        if self.trace {
            println!("{value}");
        }
    }
    fn send(&self, cmd: &str) {
        let sent = UnixStream::connect(&self.action).and_then(|mut s| {
            s.set_write_timeout(Some(Duration::from_millis(50)))?;
            writeln!(s, "{cmd}")
        });
        if let Err(err) = sent {
            eprintln!("action {cmd} failed: {err}");
        } else {
            self.report(format_args!("ipc-sent {cmd}"));
        }
    }
    fn begin_edit(&mut self) {
        self.ui.begin_edit();
        self.update_search();
    }
    fn update_search(&mut self) {
        if let Some(catalog) = self.catalog.as_mut() {
            catalog.update(&self.ui.query);
        }
        self.dirty = true;
    }
    fn submit(&mut self) {
        if let Some(catalog) = self.catalog.as_mut() {
            match catalog.launch() {
                Ok(true) => self.end_edit(),
                Ok(false) => {}
                Err(err) => eprintln!("lab desktop launch failed: {err}"),
            }
        } else if let Some((_, cmd)) = self.ui.selected() {
            self.send(cmd);
            self.end_edit();
        }
    }
    fn end_edit(&mut self) {
        self.ui.end_edit(Instant::now());
        self.dirty = true;
    }
    fn drain_tray(&mut self) -> Result<()> {
        if let Some(tray) = self.tray.as_mut() {
            let (changed, activation) = tray.drain()?;
            let revision = tray.revision;
            if changed {
                self.report(format_args!("tray-snapshot revision={revision} visible={} t_ns={}", self.ui.visible, monotonic_ns()));
                self.dirty |= self.ui.visible;
            }
            if let Some(id) = activation {
                self.report(format_args!("tray-terminal request_id={id} root=None t_ns={}", monotonic_ns()));
            }
        }
        Ok(())
    }
    fn draw(&mut self, qh: &QueueHandle<Self>) -> Result<()> {
        if !self.dirty || self.width == 0 || self.pending_buffers >= 2 {
            return Ok(());
        }
        let surf = self.surface.as_ref().ok_or("surface missing")?;
        let role = self.role.as_ref().ok_or("role missing")?;
        let w = self.width * self.scale;
        let h = HEIGHT * self.scale;
        let bytes = 4 * w * h;
        self.buffer_index += 1;
        let path = self.runtime.join(format!(
            "bar-{}-{}.shm",
            std::process::id(),
            self.buffer_index
        ));
        let mut file = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        fs::remove_file(path)?;
        file.set_len(bytes.into())?;
        if self.ui.visible {
            let result = if let Some(catalog) = &self.catalog {
                catalog.label()
            } else {
                self.ui.selected().map(|(label, _)| label)
            };
            file.write_all(&render(&self.ui, self.width, self.scale, result, self.tray.as_ref()))?;
        }
        let pool = self.shm.create_pool(file.as_fd(), bytes as i32, qh, ());
        let buf = pool.create_buffer(
            0,
            w as i32,
            h as i32,
            (w * 4) as i32,
            wl_shm::Format::Argb8888,
            qh,
            (),
        );
        pool.destroy();
        let region = self.compositor.create_region(qh, ());
        let y = if self.ui.visible { 0 } else { HEIGHT - EDGE };
        region.add(0, y as i32, self.width as i32, (HEIGHT - y) as i32);
        surf.set_input_region(Some(&region));
        region.destroy();
        let mode = self.ui.keyboard_mode();
        if update_if_changed(&mut self.keyboard_mode, mode) {
            role.set_keyboard_interactivity(mode);
        }
        surf.set_buffer_scale(self.scale as i32);
        surf.attach(Some(&buf), 0, 0);
        surf.damage_buffer(0, 0, w as i32, h as i32);
        surf.commit();
        self.pending_buffers += 1;
        self.dirty = false;
        if self.trace {
            self.report(format_args!(
                "commit visible={} scale={} t_ns={} input_y={y} keyboard={mode:?} buffer={} pattern={} pending={} surface={}",
                self.ui.visible,
                self.scale,
                monotonic_ns(),
                buf.id(),
                if self.ui.visible { "cpu-rgba" } else { "sparse-zero-argb" },
                self.pending_buffers,
                surf.id()
            ));
        }
        Ok(())
    }
}
#[cfg(test)]
fn pixels(ui: &Ui, logical_width:u32, scale:u32, result: Option<&str>) -> Vec<u8> {
    render(ui, logical_width, scale, result, None)
}

fn render(ui: &Ui, logical_width: u32, scale: u32, result: Option<&str>, tray: Option<&native_tray::NativeTray>) -> Vec<u8> {
    let w = (logical_width * scale) as usize;
    let mut image = vec![0; w * (HEIGHT * scale) as usize * 4];
    let mut rect = |x: u32, y: u32, rw: u32, rh: u32, rgb: u32| {
        let p = (rgb | 0xff00_0000).to_ne_bytes();
        for row in y * scale..((y + rh).min(HEIGHT) * scale) {
            let from = (row as usize * w + (x.min(logical_width) * scale) as usize) * 4;
            let to = (row as usize * w + ((x + rw).min(logical_width) * scale) as usize) * 4;
            for pixel in image[from..to].as_chunks_mut::<4>().0 {
                *pixel = p;
            }
        }
    };
    rect(0, 0, logical_width, HEIGHT, 0x171b23);
    rect(5, 5, 97, 30, 0x3866a8);
    rect(
        112,
        5,
        201,
        30,
        if ui.editing && (ui.focused || ui.focus_loss_deadline.is_some()) {
            0x575174
        } else {
            0x343b47
        },
    );
    label(&mut rect, 17, 13, "START");
    label(
        &mut rect,
        122,
        13,
        if ui.editing {
            if ui.query.is_empty() {
                "TYPE"
            } else {
                &ui.query
            }
        } else {
            "SEARCH"
        },
    );
    if ui.editing
        && let Some(result) = result
    {
        let bitmap_name: String = result.chars().take(24)
            .map(|c| if c.is_ascii_alphabetic() { c.to_ascii_uppercase() } else { ' ' }).collect();
        label(&mut rect, 335, 13, &bitmap_name);
    }
    if !ui.editing && let Some(tray) = tray {
        tray.paint(logical_width, &mut rect);
    }
    image
}
fn label(rect: &mut impl FnMut(u32, u32, u32, u32, u32), x: u32, y: u32, text: &str) {
    for (i, c) in text.bytes().enumerate() {
        for (r, bits) in glyph(c).into_iter().enumerate() {
            for b in 0..5 {
                if bits & (1 << (4 - b)) != 0 {
                    rect(x + i as u32 * 12 + b * 2, y + r as u32 * 2, 2, 2, 0xf5f6fa);
                }
            }
        }
    }
}
fn glyph(c: u8) -> [u8; 7] {
    const FONT: [[u8; 7]; 26] = [
        [14, 17, 17, 31, 17, 17, 17],
        [30, 17, 17, 30, 17, 17, 30],
        [14, 17, 16, 16, 16, 17, 14],
        [30, 17, 17, 17, 17, 17, 30],
        [31, 16, 16, 30, 16, 16, 31],
        [31, 16, 16, 30, 16, 16, 16],
        [14, 17, 16, 23, 17, 17, 15],
        [17, 17, 17, 31, 17, 17, 17],
        [14, 4, 4, 4, 4, 4, 14],
        [7, 2, 2, 2, 18, 18, 12],
        [17, 18, 20, 24, 20, 18, 17],
        [16, 16, 16, 16, 16, 16, 31],
        [17, 27, 21, 21, 17, 17, 17],
        [17, 25, 25, 21, 19, 19, 17],
        [14, 17, 17, 17, 17, 17, 14],
        [30, 17, 17, 30, 16, 16, 16],
        [14, 17, 17, 17, 21, 18, 13],
        [30, 17, 17, 30, 20, 18, 17],
        [15, 16, 16, 14, 1, 1, 30],
        [31, 4, 4, 4, 4, 4, 4],
        [17, 17, 17, 17, 17, 17, 14],
        [17, 17, 17, 17, 17, 10, 4],
        [17, 17, 17, 21, 21, 27, 17],
        [17, 17, 10, 4, 10, 17, 17],
        [17, 17, 10, 4, 4, 4, 4],
        [31, 1, 2, 4, 8, 16, 31],
    ];
    if c.is_ascii_uppercase() {
        FONT[(c - b'A') as usize]
    } else {
        [0; 7]
    }
}
fn private_lab(root: &Path) -> bool {
    root.is_absolute()
        && root
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.starts_with("rshell-shm-lab-"))
        && fs::symlink_metadata(root).is_ok_and(|m| {
            m.is_dir() && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o777 == 0o700
        })
}
fn verify_peer(stream: &UnixStream, expected: i32) -> Result<()> {
    // SO_PEERCRED fills a fixed Linux ucred with the actual connected server.
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of_val(&cred) as libc::socklen_t;
    let status = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if status < 0 {
        return Err(io::Error::last_os_error().into());
    }
    if len as usize != std::mem::size_of_val(&cred)
        || cred.uid != unsafe { libc::geteuid() }
        || cred.pid != expected
    {
        return Err("server peer does not match the isolated compositor".into());
    }
    Ok(())
}
fn poll_wayland(conn: &Connection, deadline: Option<Instant>, show: Option<&UnixDatagram>, tray_fd: Option<i32>) -> Result<bool> {
    let timeout = deadline.map_or(-1, |d| {
        d.saturating_duration_since(Instant::now())
            .as_millis()
            .saturating_add(1)
            .min(i32::MAX as u128) as i32
    });
    let Some(read) = conn.prepare_read() else {
        return Ok(false);
    };
    let write = match conn.flush() {
        Ok(()) => false,
        Err(wayland_client::backend::WaylandError::Io(e))
            if e.kind() == io::ErrorKind::WouldBlock =>
        {
            true
        }
        Err(e) => return Err(e.into()),
    };
    let mut fds = [
        libc::pollfd {
            fd: read.connection_fd().as_raw_fd(),
            events: libc::POLLIN | if write { libc::POLLOUT } else { 0 },
            revents: 0,
        },
        libc::pollfd { fd: show.map_or(-1, AsRawFd::as_raw_fd), events: libc::POLLIN, revents: 0 },
        libc::pollfd { fd: tray_fd.unwrap_or(-1), events: libc::POLLIN, revents: 0 },
    ];
    // Disabled sources use a negative fd; all others block until actual I/O or a UI deadline.
    let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
    if ready < 0 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err.into());
        }
    }
    let wayland_events = fds[0].revents;
    if wayland_events & libc::POLLIN != 0 {
        match read.read() {
            Ok(_) => {}
            // Readable can still mean a partial message, or only an internally
            // handled wl_display event (e.g. delete_id after buffer destruction).
            Err(wayland_client::backend::WaylandError::Io(err))
                if err.kind() == io::ErrorKind::WouldBlock => {}
            Err(err) => return Err(err.into()),
        }
    }
    if wayland_events & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
        return Err("compositor disconnected".into());
    }
    Ok(fds[1].revents & libc::POLLIN != 0)
}

fn lab_connection(root: &Path, display: &str, pid: i32) -> Result<UnixStream> {
    if !private_lab(root) || env::var_os("WAYLAND_SOCKET").is_some() {
        return Err("a private disposable rshell-shm-lab-* runtime with no inherited Wayland fd is required".into());
    }
    if pid <= 1 || !display.strip_prefix("wayland-")
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
    {
        return Err("invalid isolated Wayland identity".into());
    }
    let path = root.join(display);
    use std::os::unix::fs::FileTypeExt as _;
    if !fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_socket() && m.uid() == unsafe { libc::geteuid() }) {
        return Err("missing private Wayland socket".into());
    }
    let stream = UnixStream::connect(path)?;
    verify_peer(&stream, pid)?;
    Ok(stream)
}

fn run(catalog_mode: bool, tray_mode: bool, session: Option<live_native::Session>) -> Result<()> {
    let live = session.is_some();
    // Never start discovery, tray ownership or surface construction while the
    // existing daemon owns the socket. Native mode never asks that daemon to quit.
    let live_ipc = session.as_ref().map(live_native::Ipc::bind).transpose()?;
    let (root, stream, catalog, tray) = if let Some(session) = session {
        let catalog = native_catalog::Catalog::from_session()?;
        let tray = native_tray::NativeTray::from_session(&session.runtime)?;
        (session.runtime, session.wayland, Some(catalog), Some(tray))
    } else {
        let root = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").ok_or("missing lab runtime")?);
        let display = env::var("WAYLAND_DISPLAY")?;
        let pid: i32 = env::var("RSHELL_SHM_SPIKE_COMPOSITOR_PID")?.parse()?;
        let stream = lab_connection(&root, &display, pid)?;
        let catalog = catalog_mode.then(|| native_catalog::Catalog::from_lab(&root, &display)).transpose()?;
        let tray = tray_mode.then(|| native_tray::NativeTray::from_lab(&root)).transpose()?;
        (root, stream, catalog, tray)
    };
    let show = if catalog_mode && !live {
        use std::os::unix::fs::PermissionsExt as _;
        let path = root.join("native-show.sock");
        let sock = UnixDatagram::bind(&path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        sock.set_nonblocking(true)?;
        Some(sock)
    } else { None };
    let conn = Connection::from_socket(stream)?;
    let (reg, mut queue) = registry_queue_init::<Bar>(&conn)?;
    let qh = queue.handle();
    let globals = reg.contents().clone_list();
    for iface in ["wl_output", "wl_seat"] {
        if globals.iter().filter(|g| g.interface == iface).count() != 1 {
            return Err("spike requires one output and seat".into());
        }
    }
    let compositor: wl_compositor::WlCompositor = reg.bind(&qh, 4..=5, ())?;
    let shm = reg.bind(&qh, 1..=1, ())?;
    let layer_shell: shell::ZwlrLayerShellV1 = reg.bind(&qh, 4..=4, ())?;
    let surface = compositor.create_surface(&qh, ());
    let output: wl_output::WlOutput = reg.bind(&qh, 2..=4, ())?;
    let _seat: wl_seat::WlSeat = reg.bind(&qh, 1..=7, ())?;
    let role = layer_shell.get_layer_surface(
        &surface,
        Some(&output),
        shell::Layer::Overlay,
        (if live { "rshell-native-live" } else { "rshell-native-shm-spike" }).into(),
        &qh,
        (),
    );
    role.set_anchor(layer::Anchor::Left | layer::Anchor::Right | layer::Anchor::Bottom);
    role.set_size(0, HEIGHT);
    role.set_exclusive_zone(-1);
    role.set_keyboard_interactivity(layer::KeyboardInteractivity::None);
    surface.commit();
    let mut bar = Bar {
        compositor,
        shm,
        surface: Some(surface),
        role: Some(role),
        pointer: None,
        keyboard: None,
        keyboard_xkb: None,
        width: 0,
        scale: 1,
        keyboard_mode: layer::KeyboardInteractivity::None,
        action: root.join("action.sock"),
        catalog,
        tray,
        runtime: root,
        ui: Ui::default(),
        dirty: false,
        trace: if live { env::var_os("RSHELL_NATIVE_LIVE_TRACE").is_some() }
               else { env::var_os("RSHELL_SHM_SPIKE_TRACE").is_some() },
        dwell: if live { DWELL } else { dwell_policy(env::var("RSHELL_SHM_SPIKE_DWELL_MS").ok().as_deref())? },
        failure: None,
        buffer_index: 0,
        pending_buffers: 0,
    };
    let command_fd = live_ipc.as_ref().map(|ipc| &ipc.wake).or(show.as_ref());
    let mut live_ready = false;
    loop {
        queue.dispatch_pending(&mut bar)?;
        bar.drain_tray()?;
        if let Some(reason) = bar.failure.take() {
            return Err(reason.into());
        }
        let now = Instant::now();
        if bar.ui.expire_focus_loss(now) {
            bar.report(format_args!("search-focus-expired t_ns={}", monotonic_ns()));
            bar.dirty = true;
        }
        bar.dirty |= bar.ui.tick(now);
        bar.draw(&qh)?;
        if live && !live_ready && bar.buffer_index != 0 {
            match conn.flush() {
                Ok(()) => {
                    // This is a successful configured layer commit, not a presentation timestamp.
                    println!("live-native ready configured=true first_buffer_submitted=true t_ns={}", monotonic_ns());
                    live_ready = true;
                }
                Err(wayland_client::backend::WaylandError::Io(err)) if err.kind() == io::ErrorKind::WouldBlock => {}
                Err(err) => return Err(err.into()),
            }
        }
        if poll_wayland(&conn, bar.ui.next_deadline(), command_fd, bar.tray.as_ref().map(native_tray::NativeTray::wake_fd))?
            && let Some(receiver) = command_fd
        {
            let mut datagram = [0; 16];
            let Ok(size) = receiver.recv(&mut datagram) else { continue };
            if let Some(ipc) = &live_ipc {
                use live_native::Command;
                match Command::parse(&datagram[..size]) {
                    Some(Command::Show) => {
                        bar.report(format_args!("hotkey-intent t_ns={}", monotonic_ns()));
                        if !bar.ui.editing { bar.begin_edit(); }
                    }
                    Some(Command::Toggle) if !bar.ui.editing => {
                        bar.report(format_args!("hotkey-intent t_ns={}", monotonic_ns()));
                        bar.begin_edit();
                    }
                    Some(Command::Toggle | Command::Hide) if bar.ui.editing => bar.end_edit(),
                    Some(Command::Peek) => { bar.ui.peek(Instant::now()); bar.dirty = true; }
                    Some(Command::Quit) => { ipc.await_quit_ack(); return Ok(()); }
                    _ => {}
                }
            } else if &datagram[..size] == b"show\n" {
                bar.report(format_args!("hotkey-intent t_ns={}", monotonic_ns()));
                bar.begin_edit();
            }
        }
    }
}
mod installed_cli;

fn main() -> Result<()> {
    let mut argv = env::args_os();
    let installed = argv.next().is_some_and(|p| Path::new(&p).file_name().is_some_and(|name| name == "start-menu"));
    if installed {
        return installed_cli::run(argv);
    }
    let args: Vec<_> = argv.map(|arg| arg.to_string_lossy().into_owned()).collect();
    match args.as_slice() {
        [flag] if flag == "--check-live" => {
            let session = live_native::Session::open()?;
            println!("live-native preflight ok: peer_pid={} display={} (no surface or input)",
                     session.compositor_pid, session.display);
            Ok(())
        }
        [flag] if flag == "--live-native" => run(true, true, Some(live_native::Session::open()?)),
        [flag] if flag == "--live-classic" => classic_wayland::run(classic_endpoint::Endpoint::live()?),
        [flag] if flag == "--classic-lab" => classic_wayland::run(classic_endpoint::Endpoint::lab()?),

        [] => run(false, false, None),
        [flag] if flag == "--catalog" => run(true, false, None),
        [flag] if flag == "--catalog-tray" => run(true, true, None),
        [flag, runtime, display, pid] if flag == "--private-show" => {
            use std::os::unix::fs::FileTypeExt as _;
            let root = Path::new(runtime);
            let _authenticated = lab_connection(root, display, pid.parse()?)?;
            let socket = root.join("native-show.sock");
            if !fs::symlink_metadata(&socket).is_ok_and(|m| m.file_type().is_socket()
                && m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o777 == 0o600) {
                return Err("missing private native show socket".into());
            }
            UnixDatagram::unbound()?.send_to(b"show\n", socket)?;
            Ok(())
        }
        _ => Err("expected --check-live, --live-native, --live-classic, --classic-lab, --catalog, --catalog-tray or --private-show RUNTIME DISPLAY COMPOSITOR_PID".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use wayland_client::protocol::wl_callback;

    #[derive(Default)]
    struct Callbacks(Vec<u32>);

    impl Dispatch<wl_callback::WlCallback, ()> for Callbacks {
        fn event(
            st: &mut Self,
            _: &wl_callback::WlCallback,
            event: wl_callback::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_callback::Event::Done { callback_data } = event {
                st.0.push(callback_data);
            }
        }
    }

    fn callback_packet(id: u32, opcode: u16, argument: u32) -> Vec<u8> {
        [id, (12 << 16) | u32::from(opcode), argument]
            .into_iter()
            .flat_map(u32::to_ne_bytes)
            .collect()
    }

    fn poll_deadline() -> Option<Instant> {
        Some(Instant::now() + Duration::from_secs(1))
    }

    #[test]
    fn wayland_delete_id_does_not_stop_polling_or_drop_ipc() {
        let (client, mut server) = UnixStream::pair().unwrap();
        let conn = Connection::from_socket(client).unwrap();
        let mut events = conn.new_event_queue();
        let mut received = Callbacks::default();

        let first = conn.display().sync(&events.handle(), ()).id().protocol_id();
        conn.flush().unwrap();
        server.write_all(&callback_packet(first, 0, 41)).unwrap();
        assert!(!poll_wayland(&conn, poll_deadline(), None, None).unwrap());
        events.dispatch_pending(&mut received).unwrap();
        assert_eq!(received.0, [41]);

        // A whole wl_display.delete_id is backend bookkeeping, not a queued event.
        // Deliver it alone, as a compositor can do after a buffer is destroyed.
        server.write_all(&callback_packet(1, 1, first)).unwrap();
        let (wake, send) = UnixDatagram::pair().unwrap();
        send.send(b"toggle").unwrap();
        assert!(poll_wayland(&conn, poll_deadline(), Some(&wake), None)
            .expect("delete_id must not turn a nonblocking read into a fatal error"));
        let mut command = [0; 6];
        assert_eq!(wake.recv(&mut command).unwrap(), 6);
        assert_eq!(&command, b"toggle");

        let next = conn.display().sync(&events.handle(), ()).id().protocol_id();
        assert_eq!(next, first, "the release was processed and recycled the protocol ID");
        conn.flush().unwrap();
        server.write_all(&callback_packet(next, 0, 42)).unwrap();
        assert!(!poll_wayland(&conn, poll_deadline(), None, None).unwrap());
        events.dispatch_pending(&mut received).unwrap();
        assert_eq!(received.0, [41, 42]);
    }

    #[test]
    fn wayland_partial_message_is_delivered_after_the_next_poll() {
        let (client, mut server) = UnixStream::pair().unwrap();
        let conn = Connection::from_socket(client).unwrap();
        let mut events = conn.new_event_queue();
        let mut received = Callbacks::default();
        let callback = conn.display().sync(&events.handle(), ()).id().protocol_id();
        conn.flush().unwrap();

        let packet = callback_packet(callback, 0, 73);
        server.write_all(&packet[..4]).unwrap();
        assert!(!poll_wayland(&conn, poll_deadline(), None, None).unwrap());
        events.dispatch_pending(&mut received).unwrap();
        assert!(received.0.is_empty());

        server.write_all(&packet[4..]).unwrap();
        assert!(!poll_wayland(&conn, poll_deadline(), None, None).unwrap());
        events.dispatch_pending(&mut received).unwrap();
        assert_eq!(received.0, [73]);
    }

    #[test]
    fn wayland_hangup_with_unread_data_still_fails() {
        let (client, mut server) = UnixStream::pair().unwrap();
        let conn = Connection::from_socket(client).unwrap();
        server.write_all(&1u32.to_ne_bytes()).unwrap();
        drop(server);
        assert!(poll_wayland(&conn, poll_deadline(), None, None).is_err());
    }
    #[test]
    fn live_peek_does_not_focus_and_expires() {
        let now = Instant::now();
        let mut ui = Ui::default();
        ui.peek(now);
        assert!(ui.visible);
        assert_eq!(ui.keyboard_mode(), layer::KeyboardInteractivity::None);
        assert_eq!(ui.next_deadline(), Some(now + LIVE_PEEK));
        assert!(ui.tick(now + LIVE_PEEK));
        assert!(!ui.visible);
    }
    #[test]
    fn hover_and_dwell_gate_first_click() {
        let now = Instant::now();
        let mut ui = Ui {
            x: 16.0,
            y: 38.0,
            ..Ui::default()
        };
        ui.enter(now, DWELL);
        assert_eq!(ui.click(), Hit::None);
        assert!(!ui.tick(now + DWELL - Duration::from_millis(1)));
        assert!(ui.tick(now + DWELL));
        assert_eq!(ui.click(), Hit::Start);
        ui.leave(now + DWELL);
        assert_eq!(ui.click(), Hit::None);
        assert!(ui.tick(now + DWELL + HIDE));
    }
    #[test]
    fn keyboard_leave_and_reenter_preserve_the_search_and_cancel_the_timer() {
        let start = Instant::now();
        let mut ui = Ui {
            visible: true,
            editing: true,
            focused: true,
            query: "R".into(),
            ..Ui::default()
        };
        ui.keyboard_leave(start);
        assert!(ui.editing);
        assert!(!ui.focused);
        assert_eq!(ui.next_deadline(), Some(start + FOCUS_LOSS_GRACE));
        assert_eq!(ui.keyboard_mode(), layer::KeyboardInteractivity::Exclusive);
        assert!(!ui.keyboard_enter(start + Duration::from_millis(1)));
        assert!(ui.focused && ui.editing);
        assert_eq!(ui.query, "R");
        assert_eq!(ui.next_deadline(), None);
        assert!(!ui.expire_focus_loss(start + FOCUS_LOSS_GRACE));
    }

    #[test]
    fn sustained_keyboard_loss_exits_and_timer_never_extends_on_repeated_leave() {
        let start = Instant::now();
        let mut ui = Ui {
            visible: true,
            editing: true,
            focused: true,
            query: "R".into(),
            ..Ui::default()
        };
        ui.keyboard_leave(start);
        ui.keyboard_leave(start + Duration::from_millis(2));
        let expires = start + FOCUS_LOSS_GRACE;
        assert_eq!(ui.next_deadline(), Some(expires));
        assert!(!ui.expire_focus_loss(expires - Duration::from_millis(1)));
        // A late Enter, even before the poll callback runs, cannot resurrect.
        assert!(ui.keyboard_enter(expires));
        assert!(!ui.focused && !ui.editing);
        assert!(ui.query.is_empty());
        assert_eq!(ui.keyboard_mode(), layer::KeyboardInteractivity::None);
        assert_eq!(ui.next_deadline(), Some(expires + HIDE));
        assert!(ui.tick(expires + HIDE));
        assert_eq!(ui.next_deadline(), None);
        // Ordinary hidden keyboard loss never wakes an idle process.
        ui.keyboard_leave(expires + HIDE);
        assert_eq!(ui.next_deadline(), None);
    }
    #[test]
    fn selectable_dwell_preserves_strict_gate() {
        let start = Instant::now();
        let short = dwell_policy(Some("60")).unwrap();
        let mut ui = Ui::default();
        ui.enter(start, short);
        assert!(!ui.tick(start + Duration::from_millis(59)));
        assert!(ui.tick(start + Duration::from_millis(60)));
        assert_eq!(dwell_policy(None).unwrap(), DWELL);
        assert!(dwell_policy(Some("0")).is_err());
    }

    #[test]
    fn configure_state_and_focus_modes_are_idempotent() {
        let mut width = 0;
        assert!(update_if_changed(&mut width, 640));
        assert!(!update_if_changed(&mut width, 640));
        assert!(update_if_changed(&mut width, 800));
        let mut ui = Ui::default();
        assert_eq!(ui.keyboard_mode(), layer::KeyboardInteractivity::None);
        ui.visible = true;
        assert_eq!(ui.keyboard_mode(), layer::KeyboardInteractivity::None);
        ui.editing = true;
        assert_eq!(ui.keyboard_mode(), layer::KeyboardInteractivity::Exclusive);
        ui.visible = false;
        assert_eq!(ui.keyboard_mode(), layer::KeyboardInteractivity::None);
    }
    #[test]
    fn brief_edge_contact_never_reveals() {
        let now = Instant::now();
        let mut ui = Ui::default();
        ui.enter(now, DWELL);
        ui.leave(now + Duration::from_millis(10));
        assert!(!ui.tick(now + DWELL));
    }
    #[test]
    fn virtual_device_map_can_assign_raw_one_to_letter_r() {
        let map = compile_keymap(r#"xkb_keymap {
            xkb_keycodes { minimum = 8; maximum = 255; <RKEY> = 9; <ESCP> = 10; <KENT> = 11; <BKSP> = 12; };
            xkb_types { type "ONE_LEVEL" { modifiers = None; level_name[Level1] = "Any"; }; };
            xkb_compatibility {};
            xkb_symbols {
                key <RKEY> { type = "ONE_LEVEL", [ r ] };
                key <ESCP> { type = "ONE_LEVEL", [ Escape ] };
                key <KENT> { type = "ONE_LEVEL", [ KP_Enter ] };
                key <BKSP> { type = "ONE_LEVEL", [ BackSpace ] };
            };
        };"#.to_string()).unwrap();
        assert_eq!(search_key(&map, 1), Some(SearchKey::Letter('R')));
        assert_eq!(search_key(&map, 2), Some(SearchKey::Escape));
        assert_eq!(search_key(&map, 3), Some(SearchKey::Submit));
        assert_eq!(search_key(&map, 4), Some(SearchKey::Backspace));
        assert_eq!(search_key(&map, u32::MAX), None);
    }
    #[test]
    fn rendered_cpu_pixels_and_query_results_change() {
        let mut ui = Ui::default();
        assert_eq!(ui.selected(), Some(("SHOW", "show")));
        let original = pixels(&ui, 640, 1, ui.selected().map(|(label, _)| label));
        assert_eq!(original.len(), 640 * 40 * 4);
        ui.editing = true;
        ui.focused = true;
        ui.query.push('R');
        assert_eq!(ui.selected(), Some(("RELOAD", "reload")));
        assert_ne!(original, pixels(&ui, 640, 1, ui.selected().map(|(label, _)| label)));
    }
}
