//! Window thumbnails via the compositor's ext-image-copy-capture protocol.
//!
//! The taskbar preview needs the contents of a window, not of the output: a window can be
//! partly covered by another one, and grim's output copy would show the covering window.
//! Hyprland exports every client as an ext-foreign-toplevel (its identifier is the same
//! stableId as in hyprctl clients), and ext-image-copy-capture can capture that source.
//!
//! One worker thread owns the Wayland connection, the foreign-toplevel list and the
//! capture objects. A request names a stableId and the largest thumbnail it wants; the
//! worker copies the full-size frame into a shm buffer, shrinks it on the CPU and sends
//! the BGRA pixels back through a oneshot channel. The UI keeps showing its placeholder
//! until that arrives, and falls back to the old tooltip if the protocol is missing.
//!
//! Hyprland normally copies a window only when its box intersects the monitor it is on,
//! so a window scrolled out of the scrolling layout times out. A local compositor patch
//! can lift that gate for the bar; until then the bar keeps the window's last seen frame.

use std::collections::HashMap;
use std::ffi::CString;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use futures::channel::{mpsc, oneshot};
#[path = "capture/resample.rs"]
mod resample;

use resample::Filter;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_buffer, wl_registry, wl_shm, wl_shm_pool};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop, event_created_child};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_handle_v1::{
    self, ExtForeignToplevelHandleV1,
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_list_v1::{
    self, ExtForeignToplevelListV1,
};
use wayland_protocols::ext::image_capture_source::v1::client::ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1;
use wayland_protocols::ext::image_capture_source::v1::client::ext_image_capture_source_v1::ExtImageCaptureSourceV1;
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_frame_v1::{
    self, ExtImageCopyCaptureFrameV1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_manager_v1::{
    ExtImageCopyCaptureManagerV1, Options,
};
use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_session_v1::{
    self, ExtImageCopyCaptureSessionV1,
};

/// How long the compositor gets to describe a source and paint a frame. A visible window
/// is ready in ~27 ms; an occluded one that the compositor never paints must not hold the
/// single worker for seconds.
const CONSTRAINTS_TIMEOUT: Duration = Duration::from_millis(120);
const FRAME_TIMEOUT: Duration = Duration::from_millis(260);

/// Capture geometry comes from the compositor, so every buffer calculation treats it as
/// untrusted input. 16384 px per side covers ordinary and tiled displays (4K is 3840,
/// 5K is 5120, 8K is 7680 wide) while keeping width/height/stride far inside wire i32
/// fields and preventing absurd allocations. The byte cap is 128 MiB of BGRA (4 bytes per
/// pixel): a 4K surface is ~32 MiB and a 5K surface is ~59 MiB, so normal windows fit.
const MAX_CAPTURE_SIDE: u32 = 16384;
const MAX_CAPTURE_BYTES: usize = 128 * 1024 * 1024;
const BGRA_BYTES_PER_PIXEL: u32 = 4;
/// wl_shm format codes: XRGB8888 has no usable alpha, ARGB8888 is premultiplied.
const SHM_FORMAT_ARGB8888: u32 = 0;
const SHM_FORMAT_XRGB8888: u32 = 1;

/// Converts one captured BGRA pixel to straight-alpha BGRA. XRGB8888's fourth byte is
/// unused and becomes opaque; ARGB8888 is premultiplied, so the color channels are
/// unpremultiplied while its alpha is preserved.
#[inline]
fn straighten_pixel(pixel: &mut [u8], format: u32) {
    if format == SHM_FORMAT_ARGB8888 {
        let alpha = pixel[3] as u32;
        if alpha == 0 {
            pixel[..3].fill(0);
        } else if alpha != 255 {
            for channel in &mut pixel[..3] {
                *channel = (((*channel as u32) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    } else {
        pixel[3] = 255;
    }
}

/// Validates a BGRA capture geometry and returns `(stride, len)` using checked arithmetic.
/// Zero, oversized or overflowing dimensions are rejected before any memfd/ftruncate/mmap
/// or protocol calls are made.
fn checked_buffer_size(width: u32, height: u32) -> Result<(u32, usize), String> {
    if width == 0 || height == 0 {
        return Err(format!("invalid capture size {width}x{height}: dimensions must be nonzero"));
    }
    if width > MAX_CAPTURE_SIDE || height > MAX_CAPTURE_SIDE {
        return Err(format!(
            "capture size {width}x{height} exceeds side limit {MAX_CAPTURE_SIDE}"
        ));
    }
    let stride = width
        .checked_mul(BGRA_BYTES_PER_PIXEL)
        .ok_or_else(|| format!("capture size {width}x{height}: stride overflow"))?;
    let len = (stride as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| format!("capture size {width}x{height}: buffer length overflow"))?;
    if len > MAX_CAPTURE_BYTES {
        return Err(format!(
            "capture size {width}x{height}: {len} bytes exceeds limit {MAX_CAPTURE_BYTES}"
        ));
    }
    Ok((stride, len))
}

#[derive(Clone, Debug)]
pub struct Thumbnail {
    pub width: u32,
    pub height: u32,
    /// Straight-alpha BGRA, already at the size the card draws.
    pub bgra: Arc<Vec<u8>>,
}

struct Request {
    stable_id: String,
    max: (u32, u32),
    reply: oneshot::Sender<Result<Thumbnail, String>>,
}

/// The newest frame produced by a live capture stream.
#[derive(Default)]
pub struct Latest {
    frame: Mutex<Option<Thumbnail>>,
    error: Mutex<Option<String>>,
    version: AtomicU64,
}

impl Latest {
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    pub fn snapshot(&self) -> Option<Thumbnail> {
        self.frame.lock().unwrap().clone()
    }

    fn publish(&self, frame: Thumbnail) {
        *self.frame.lock().unwrap() = Some(frame);
        *self.error.lock().unwrap() = None;
        self.version.fetch_add(1, Ordering::Release);
    }

    fn publish_if_changed(&self, frame: Thumbnail) -> bool {
        let mut current = self.frame.lock().unwrap();
        if current.as_ref().is_some_and(|prior| {
            prior.width == frame.width && prior.height == frame.height && prior.bgra == frame.bgra
        }) {
            return false;
        }
        *current = Some(frame);
        drop(current);
        *self.error.lock().unwrap() = None;
        self.version.fetch_add(1, Ordering::Release);
        true
    }

    pub fn error(&self) -> Option<String> {
        self.error.lock().unwrap().clone()
    }

    fn fail(&self, message: String) {
        *self.error.lock().unwrap() = Some(message);
        self.version.fetch_add(1, Ordering::Release);
    }
}

/// Everything the card needs to consume a live stream.
pub struct Feed {
    pub latest: Arc<Latest>,
    pub wake: mpsc::Receiver<()>,
}

/// A running capture stream. Dropping it asks the worker to stop.
pub struct Live {
    stop: Arc<AtomicBool>,
    latest: Arc<Latest>,
    wake: Option<mpsc::Receiver<()>>,
}

impl Live {
    /// Hands the receiver to the card. The stream still publishes into `latest`.
    pub fn take_feed(&mut self) -> Option<Feed> {
        self.wake.take().map(|wake| Feed { latest: self.latest.clone(), wake })
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A handle to the one-shot capture worker. Back-pressure keeps stale preview
/// requests from queuing indefinitely when the compositor is slow.
pub struct Capture {
    tx: std::sync::mpsc::SyncSender<Request>,
}

impl Capture {
    pub fn start() -> Self {
        let (tx, rx) = std::sync::mpsc::sync_channel(8);
        let _ = std::thread::Builder::new()
            .name("rshell-preview-capture".into())
            .spawn(move || worker(rx));
        Self { tx }
    }

    /// Asks for stable_id scaled into max device pixels. On a compositor without the
    /// protocol this resolves to an error; initialization is retried on later requests.
    pub fn request(
        &self,
        stable_id: &str,
        max: (u32, u32),
    ) -> Option<oneshot::Receiver<Result<Thumbnail, String>>> {
        let (reply, result) = oneshot::channel();
        let request = Request { stable_id: stable_id.to_string(), max, reply };
        self.tx.try_send(request).ok()?;
        Some(result)
    }

    /// Starts a live capture stream for `stable_id`. One stream at a time is enough:
    /// the bar owns it while the pointer rests on a taskbar icon.
    pub fn live(&self, stable_id: &str, max: (u32, u32), fps: u32, poll: bool) -> Option<Live> {
        let latest = Arc::new(Latest::default());
        let (wake, wake_rx) = mpsc::channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker_latest = latest.clone();
        let stable_id = stable_id.to_string();
        let spawned = std::thread::Builder::new()
            .name("rshell-live-capture".into())
            .spawn(move || live_worker(stable_id, max, fps, poll, worker_latest, wake, worker_stop));
        if spawned.is_err() {
            return None;
        }
        Some(Live { stop, latest, wake: Some(wake_rx) })
    }
}

fn debug() -> bool {
    std::env::var_os("START_MENU_DEBUG").is_some()
}

fn worker(rx: std::sync::mpsc::Receiver<Request>) {
    let mut ctx: Option<Ctx> = None;
    while let Ok(request) = rx.recv() {
        if request.reply.is_canceled() {
            continue;
        }
        if ctx.is_none() {
            match Ctx::new() {
                Ok(new_ctx) => ctx = Some(new_ctx),
                Err(err) => {
                    if debug() {
                        eprintln!("preview: capture unavailable: {err}");
                    }
                    let _ = request.reply.send(Err(err));
                    continue;
                }
            }
        }
        let Some(ctx) = ctx.as_mut() else { continue };
        let result = ctx.capture(&request);
        if debug() {
            match &result {
                Ok(thumb) => eprintln!("preview: {} -> {}x{}", request.stable_id, thumb.width, thumb.height),
                Err(err) => eprintln!("preview: {}: {err}", request.stable_id),
            }
        }
        let _ = request.reply.send(result);
    }
}

#[derive(Default)]
struct State {
    trace_damage: bool,
    collect_damage: bool,
    capture_geometry_changed: bool,
    transform: Option<u32>,
    damages: Vec<[i32; 4]>,
    damage_count: usize,
    by_id: HashMap<String, ExtForeignToplevelHandleV1>,
    width: u32,
    height: u32,
    formats: Vec<u32>,
    constraints_done: bool,
    stopped: bool,
    ready: bool,
    failed: Option<u32>,
}

impl State {
    fn reset_capture(&mut self) {
        self.capture_geometry_changed = false;
        self.width = 0;
        self.height = 0;
        self.formats.clear();
        self.constraints_done = false;
        self.stopped = false;
        self.ready = false;
        self.failed = None;
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtForeignToplevelListV1,
        event: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = event {
            // The identifier event follows on the same handle, before the roundtrip ends.
            state.by_id.retain(|_, handle| handle != &toplevel);
            let _ = toplevel;
        }
    }

    event_created_child!(State, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &ExtForeignToplevelHandleV1,
        event: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_foreign_toplevel_handle_v1::Event;
        match event {
            Event::Identifier { identifier } => {
                state.by_id.insert(identifier, handle.clone());
            }
            Event::Closed => {
                state.by_id.retain(|_, stored| stored != handle);
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_session_v1::Event;
        match event {
            Event::BufferSize { width, height } => {
                if state.collect_damage && state.constraints_done
                    && (state.width, state.height) != (width, height)
                {
                    state.capture_geometry_changed = true;
                }
                state.width = width;
                state.height = height;
            }
            Event::ShmFormat { format } => state.formats.push(u32::from(format)),
            Event::Done => state.constraints_done = true,
            Event::Stopped => state.stopped = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_frame_v1::Event;
        match event {
            Event::Transform { transform } if state.collect_damage => {
                let t = u32::from(transform);
                state.transform = Some(if state.transform.is_none_or(|old| old == t) {
                    t
                } else {
                    u32::MAX // conflicting transform events: never partial
                });
            }
            Event::Damage { x, y, width, height } if state.collect_damage => {
                state.damage_count = state.damage_count.saturating_add(1);
                if state.damages.len() < 32 {
                    state.damages.push([x, y, width, height]);
                }
            }
            Event::Ready => state.ready = true,
            Event::Failed { reason } => state.failed = Some(u32::from(reason)),
            _ => {}
        }
    }
}

delegate_noop!(State: ignore ExtForeignToplevelImageCaptureSourceManagerV1);
delegate_noop!(State: ignore ExtImageCopyCaptureManagerV1);
delegate_noop!(State: ignore ExtImageCaptureSourceV1);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_buffer::WlBuffer);

struct Mapped {
    ptr: *mut u8,
    len: usize,
}

impl Drop for Mapped {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.ptr.cast(), self.len);
        }
    }
}

struct CaptureSession {
    source: ExtImageCaptureSourceV1,
    session: ExtImageCopyCaptureSessionV1,
    width: u32,
    height: u32,
    format: u32,
}

impl CaptureSession {
    fn destroy(self) {
        self.session.destroy();
        self.source.destroy();
    }
}

/// One attached shm buffer. The stream reuses it for every frame.
struct FrameBuffer {
    pool: wl_shm_pool::WlShmPool,
    buffer: wl_buffer::WlBuffer,
    mapped: Mapped,
    format: u32,
}

impl FrameBuffer {
    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.mapped.ptr, self.mapped.len) }
    }
}

impl Drop for FrameBuffer {
    fn drop(&mut self) {
        self.buffer.destroy();
        self.pool.destroy();
    }
}

struct Ctx {
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
    /// Kept alive for the lifetime of the worker: dropping it stops the toplevel events.
    _list: ExtForeignToplevelListV1,
    sources: ExtForeignToplevelImageCaptureSourceManagerV1,
    capture: ExtImageCopyCaptureManagerV1,
    shm: wl_shm::WlShm,
}

impl Ctx {
    fn new() -> Result<Self, String> {
        let conn = Connection::connect_to_env().map_err(|e| format!("no Wayland connection: {e}"))?;
        Self::from_connection(conn)
    }

    fn from_connection(conn: Connection) -> Result<Self, String> {
        let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(|e| format!("registry: {e}"))?;
        let qh = queue.handle();
        let list: ExtForeignToplevelListV1 =
            globals.bind(&qh, 1..=1, ()).map_err(|e| format!("ext-foreign-toplevel-list: {e}"))?;
        let sources: ExtForeignToplevelImageCaptureSourceManagerV1 = globals
            .bind(&qh, 1..=1, ())
            .map_err(|e| format!("ext-foreign-toplevel-image-capture-source: {e}"))?;
        let capture: ExtImageCopyCaptureManagerV1 =
            globals.bind(&qh, 1..=1, ()).map_err(|e| format!("ext-image-copy-capture: {e}"))?;
        let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).map_err(|e| format!("wl_shm: {e}"))?;
        let mut state = State::default();
        queue.roundtrip(&mut state).map_err(|e| format!("roundtrip: {e}"))?;
        Ok(Self { conn, queue, state, _list: list, sources, capture, shm })
    }

    fn source(&mut self, stable_id: &str) -> Result<ExtForeignToplevelHandleV1, String> {
        self.queue
            .roundtrip(&mut self.state)
            .map_err(|e| format!("roundtrip: {e}"))?;
        self.state.by_id.get(stable_id).cloned().ok_or_else(|| "no such toplevel".into())
    }

    /// Creates a source and its capture session, and waits for the buffer constraints.
    fn open(&mut self, handle: &ExtForeignToplevelHandleV1) -> Result<CaptureSession, String> {
        self.state.reset_capture();
        let qh = self.queue.handle();
        let source = self.sources.create_source(handle, &qh, ());
        let session = self.capture.create_session(&source, Options::empty(), &qh, ());
        let started = Instant::now();
        while !self.state.constraints_done && !self.state.stopped {
            if started.elapsed() > CONSTRAINTS_TIMEOUT {
                break;
            }
            self.queue
                .roundtrip(&mut self.state)
                .map_err(|e| format!("roundtrip: {e}"))?;
            std::thread::sleep(Duration::from_millis(2));
        }
        let (width, height) = (self.state.width, self.state.height);
        if width == 0 || height == 0 || self.state.stopped {
            session.destroy();
            source.destroy();
            return Err("capture source has no size".into());
        }
        if let Err(err) = checked_buffer_size(width, height) {
            session.destroy();
            source.destroy();
            return Err(err);
        }
        let format = if self.state.formats.contains(&SHM_FORMAT_XRGB8888) {
            SHM_FORMAT_XRGB8888
        } else if self.state.formats.contains(&SHM_FORMAT_ARGB8888) {
            SHM_FORMAT_ARGB8888
        } else {
            session.destroy();
            source.destroy();
            return Err(format!("unsupported formats {:?}", self.state.formats));
        };
        Ok(CaptureSession { source, session, width, height, format })
    }

    fn buffer(&mut self, session: &CaptureSession, name: &str) -> Result<FrameBuffer, String> {
        let wl_format = wl_shm::Format::try_from(session.format)
            .map_err(|_| format!("unsupported shm format {}", session.format))?;
        let (stride, len) = checked_buffer_size(session.width, session.height)?;
        let width_i32 = i32::try_from(session.width)
            .map_err(|_| format!("capture width {} does not fit i32", session.width))?;
        let height_i32 = i32::try_from(session.height)
            .map_err(|_| format!("capture height {} does not fit i32", session.height))?;
        let stride_i32 = i32::try_from(stride)
            .map_err(|_| format!("capture stride {stride} does not fit i32"))?;
        let len_i32 = i32::try_from(len)
            .map_err(|_| format!("capture buffer length {len} does not fit i32"))?;
        let len_i64 = i64::try_from(len)
            .map_err(|_| format!("capture buffer length {len} does not fit i64"))?;
        let name = CString::new(name).map_err(|e| e.to_string())?;
        let raw_fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
        if raw_fd < 0 {
            return Err(format!("memfd_create: {}", std::io::Error::last_os_error()));
        }
        let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        if unsafe { libc::ftruncate(fd.as_raw_fd(), len_i64) } != 0 {
            return Err(format!("ftruncate: {}", std::io::Error::last_os_error()));
        }
        let raw_ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if raw_ptr == libc::MAP_FAILED {
            return Err(format!("mmap: {}", std::io::Error::last_os_error()));
        }
        let mapped = Mapped { ptr: raw_ptr.cast(), len };
        let qh = self.queue.handle();
        let pool = self.shm.create_pool(fd.as_fd(), len_i32, &qh, ());
        let buffer = pool.create_buffer(
            0,
            width_i32,
            height_i32,
            stride_i32,
            wl_format,
            &qh,
            (),
        );
        Ok(FrameBuffer { pool, buffer, mapped, format: session.format })
    }

    /// Captures one frame into the already attached buffer and waits for `ready`.
    fn capture_frame(
        &mut self,
        session: &CaptureSession,
        buffer: &FrameBuffer,
        stop: Option<&AtomicBool>,
        timeout: Option<Duration>,
        refresh_all: bool,
    ) -> Result<(), String> {
        if self.state.stopped {
            return Err("capture session stopped".into());
        }
        checked_buffer_size(session.width, session.height)?;
        let width_i32 = i32::try_from(session.width)
            .map_err(|_| format!("capture width {} does not fit i32", session.width))?;
        let height_i32 = i32::try_from(session.height)
            .map_err(|_| format!("capture height {} does not fit i32", session.height))?;
        self.state.ready = false;
        self.state.failed = None;
        if self.state.collect_damage {
            self.state.transform = None;
            self.state.damages.clear();
            self.state.damage_count = 0;
        }
        let qh = self.queue.handle();
        let frame = session.session.create_frame(&qh, ());
        frame.attach_buffer(&buffer.buffer);
        if refresh_all {
            frame.damage_buffer(0, 0, width_i32, height_i32);
        }
        frame.capture();
        if let Err(err) = self.conn.flush() {
            frame.destroy();
            return Err(format!("flush: {err}"));
        }

        let started = Instant::now();
        while !self.state.ready && self.state.failed.is_none() && !self.state.stopped {
            if stop.is_some_and(|stop| stop.load(Ordering::Acquire)) {
                frame.destroy();
                return Err("stream stopped".into());
            }
            if let Some(timeout) = timeout {
                if started.elapsed() > timeout {
                    break;
                }
                if let Err(err) = self.queue.roundtrip(&mut self.state) {
                    frame.destroy();
                    return Err(format!("roundtrip: {err}"));
                }
                std::thread::sleep(Duration::from_millis(1));
            } else if let Err(err) = self.queue.blocking_dispatch(&mut self.state) {
                // A verified native caller shuts down its duplicate of this
                // connection to cancel an otherwise indefinite damage wait.
                frame.destroy();
                return Err(format!("dispatch: {err}"));
            }
        }
        let ready = self.state.ready;
        let failed = self.state.failed;
        let stopped = self.state.stopped;
        frame.destroy();
        if ready {
            if self.state.trace_damage {
                let t = self.state.transform.map_or(-1, i64::from);
                let full_rect = self.state.damages.contains(&[0, 0, width_i32, height_i32]);
                eprintln!("classic-preview-damage width={width_i32} height={height_i32} transform={t} requested_full={refresh_all} full_rect={full_rect} count={} rects={:?}",
                    self.state.damage_count, self.state.damages);
            }
            Ok(())
        } else {
            Err(match failed {
                Some(reason) => format!("capture failed: {reason}"),
                None if stopped => "capture stopped".into(),
                None => "capture timed out (off-screen?)".into(),
            })
        }
    }

    fn capture(&mut self, request: &Request) -> Result<Thumbnail, String> {
        let handle = self.source(&request.stable_id)?;
        let session = self.open(&handle)?;
        let buffer = match self.buffer(&session, "rshell-preview") {
            Ok(buffer) => buffer,
            Err(err) => {
                session.destroy();
                return Err(err);
            }
        };
        if let Err(err) = self.capture_frame(&session, &buffer, None, Some(FRAME_TIMEOUT), true) {
            drop(buffer);
            session.destroy();
            return Err(err);
        }
        let result = thumbnail_with_filter(
            session.width, session.height, buffer.bytes(), buffer.format, request.max,
            Filter::Lanczos3,
        )
        .ok_or_else(|| "cannot scale captured frame".into());
        drop(buffer);
        session.destroy();
        result
    }
}

/// Runs one live stream until the bar stops it or the source disappears.
fn live_worker(
    stable_id: String,
    max: (u32, u32),
    fps: u32,
    poll: bool,
    latest: Arc<Latest>,
    mut wake: mpsc::Sender<()>,
    stop: Arc<AtomicBool>,
) {
    let mut ctx = match Ctx::new() {
        Ok(ctx) => ctx,
        Err(err) => {
            if debug() {
                eprintln!("preview: live capture unavailable: {err}");
            }
            latest.fail(err);
            let _ = wake.try_send(());
            return;
        }
    };
    let result = if poll {
        poll_frames(&mut ctx, &stable_id, max, fps, &latest, &mut wake, &stop)
    } else {
        stream_frames(
            &mut ctx,
            &stable_id,
            max,
            fps,
            &latest,
            &mut || {
                let _ = wake.try_send(());
            },
            &stop,
            false,
        )
    };
    match result {
        Ok(()) => {
            if debug() {
                eprintln!("preview: live {stable_id} worker stopped");
            }
        }
        Err(err) => {
            if debug() {
                eprintln!("preview: live {stable_id}: {err}");
            }
            latest.fail(err);
            let _ =wake.try_send(());
        }
    }
}

/// Runs capture on an already authenticated connection. The caller retains a
/// duplicate of the fd to cancel either initial roundtrips or an indefinite
/// wait for source damage. A zero frame rate requests a single frame.
#[allow(dead_code, clippy::too_many_arguments)]
pub fn stream_verified(
    socket: std::os::unix::net::UnixStream,
    stable_id: &str,
    max: (u32, u32),
    fps: u32,
    trace_damage: bool,
    latest: &Latest,
    stop: &AtomicBool,
    mut wake: impl FnMut(),
) -> Result<(), String> {
    let conn = Connection::from_socket(socket).map_err(|err| err.to_string())?;
    let mut ctx = Ctx::from_connection(conn)?;
    ctx.state.trace_damage = trace_damage;
    ctx.state.collect_damage = fps != 0 || trace_damage;
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    stream_frames(&mut ctx, stable_id, max, fps, latest, &mut wake, stop, true)
}

/// One session for the whole hover: the compositor keeps sending frames for a window
/// that is on screen.
#[allow(clippy::too_many_arguments)]
fn stream_frames(
    ctx: &mut Ctx,
    stable_id: &str,
    max: (u32, u32),
    fps: u32,
    latest: &Latest,
    wake: &mut dyn FnMut(),
    stop: &AtomicBool,
    wait_for_damage: bool,
) -> Result<(), String> {
    let handle = ctx.source(stable_id)?;
    let session = match ctx.open(&handle) {
        Ok(session) => session,
        Err(err) => {
            handle.destroy();
            return Err(err);
        }
    };
    let buffer = match ctx.buffer(&session, "rshell-live") {
        Ok(buffer) => buffer,
        Err(err) => {
            session.destroy();
            handle.destroy();
            return Err(err);
        }
    };
    let interval = Duration::from_secs_f64(1. / fps.max(1) as f64);
    let result = (|| -> Result<(), String> {
        let mut timeout = Some(FRAME_TIMEOUT);
        let mut preceding_normal = false;
        while !stop.load(Ordering::Acquire) {
            let started = Instant::now();
            // The one native buffer is never written by the client. After
            // its first full capture, the compositor's own damage suffices.
            let refresh_all = !wait_for_damage || timeout.is_some();
            ctx.capture_frame(&session, &buffer, Some(stop), timeout, refresh_all)?;
            let captured = if wait_for_damage { Instant::now() } else { started };
            let normal = valid_damage_geometry(ctx.state.transform, ctx.state.stopped,
                ctx.state.capture_geometry_changed, (ctx.state.width, ctx.state.height),
                (session.width, session.height));
            // Each successful ready advances the source damage baseline.
            // Latest is the immediately preceding straight frame even if
            // publish_if_changed suppressed an identical result: those bytes match.
            let continuous = wait_for_damage && fps != 0 && !refresh_all;
            let maybe_partial = if continuous && preceding_normal && normal
                && ctx.state.damage_count != 0
                && ctx.state.damage_count == ctx.state.damages.len()
                && !ctx.state.damages.iter().any(|r| *r == [0, 0, session.width as i32, session.height as i32])
            {
                latest.snapshot().and_then(|previous| partial_thumbnail(
                    previous, session.width, session.height, buffer.bytes(),
                    buffer.format, max, &ctx.state.damages,
                ))
            } else {
                None
            };
            let mode = if maybe_partial.is_some() {
                "partial"
            } else if continuous {
                "fallback"
            } else {
                "full"
            };
            let thumbnail = maybe_partial.or_else(|| thumbnail_from_bgra(
                session.width, session.height, buffer.bytes(), buffer.format, max,
            )).ok_or("cannot scale captured frame")?;
            preceding_normal = normal;
            if ctx.state.trace_damage {
                eprintln!("classic-preview-resize mode={mode}");
            }
            if !stop.load(Ordering::Acquire) {
                if wait_for_damage {
                    if latest.publish_if_changed(thumbnail) {
                        wake();
                    }
                } else {
                    latest.publish(thumbnail);
                    wake();
                }
            }
            if fps == 0 {
                break;
            }
            if wait_for_damage {
                // The compositor may intentionally withhold further frames
                // until the content changes. Only successful frames are paced;
                // there is no timer while waiting for damage.
                timeout = None;
                if !stop.load(Ordering::Acquire) {
                    std::thread::sleep(interval.saturating_sub(captured.elapsed()));
                }
            } else {
                pace(started, interval, stop);
            }
        }
        Ok(())
    })();
    drop(buffer);
    session.destroy();
    handle.destroy();
    result
}

/// Off-screen windows are not painted by the compositor, so one long capture session
/// delivers a single frame and then waits forever. Open a fresh session per frame: the
/// patched compositor then paints the window on demand each time.
fn poll_frames(
    ctx: &mut Ctx,
    stable_id: &str,
    max: (u32, u32),
    fps: u32,
    latest: &Latest,
    wake: &mut mpsc::Sender<()>,
    stop: &AtomicBool,
) -> Result<(), String> {
    let interval = Duration::from_secs_f64(1. / fps.max(1) as f64);
    // The source handle stays alive across sessions; destroying it would leave a stale
    // object in the registry map and the next create_session call would panic.
    let handle = ctx.source(stable_id)?;
    // One shm buffer for the whole poll. Allocating a full 2534x1422 buffer per frame
    // would leave tens of MiB of mapped pages behind even though each FrameBuffer is
    // dropped; the card only needs the small scaled copy.
    let probe = ctx.open(&handle)?;
    let buffer = ctx.buffer(&probe, "rshell-live");
    probe.destroy();
    let result = (|| -> Result<(), String> {
        let buffer = buffer?;
        while !stop.load(Ordering::Acquire) {
            let started = Instant::now();
            let session = ctx.open(&handle)?;
            let frame = ctx.capture_frame(&session, &buffer, Some(stop), Some(FRAME_TIMEOUT), true);
            let scaled = frame.and_then(|()| {
                publish_frame(session.width, session.height, &buffer, max, latest, wake)
            });
            session.destroy();
            scaled?;
            pace(started, interval, stop);
        }
        Ok(())
    })();
    handle.destroy();
    result
}

fn publish_frame(
    width: u32,
    height: u32,
    buffer: &FrameBuffer,
    max: (u32, u32),
    latest: &Latest,
    wake: &mut mpsc::Sender<()>,
) -> Result<(), String> {
    let Some(thumb) = thumbnail_from_bgra(width, height, buffer.bytes(), buffer.format, max) else {
        return Err("cannot scale captured frame".into());
    };
    latest.publish(thumb);
    let _ = wake.try_send(());
    Ok(())
}

fn pace(started: Instant, interval: Duration, stop: &AtomicBool) {
    let next = started + interval;
    while Instant::now() < next {
        if stop.load(Ordering::Acquire) {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}
/// Scales a captured frame into `max` and returns straight-alpha BGRA. `format` is the
/// wl_shm format of `bytes`: XRGB8888 gets opaque alpha, ARGB8888 is unpremultiplied.
fn thumbnail_from_bgra(
    width: u32,
    height: u32,
    bytes: &[u8],
    format: u32,
    max: (u32, u32),
) -> Option<Thumbnail> {
    thumbnail_with_filter(width, height, bytes, format, max, Filter::Triangle)
}

fn valid_damage_geometry(
    transform: Option<u32>,
    stopped: bool,
    changed: bool,
    current: (u32, u32),
    session: (u32, u32),
) -> bool {
    transform == Some(0) && !stopped && !changed && current == session
}

fn thumb_size(width: u32, height: u32, max: (u32, u32)) -> Option<(u32, u32)> {
    if max.0 == 0 || max.1 == 0 || width == 0 || height == 0 {
        return None;
    }
    let scale = (max.0 as f64 / width as f64)
        .min(max.1 as f64 / height as f64)
        .min(1.0);
    Some((
        ((width as f64 * scale).round() as u32).clamp(1, max.0),
        ((height as f64 * scale).round() as u32).clamp(1, max.1),
    ))
}

#[inline(never)]
fn partial_thumbnail(
    mut frame: Thumbnail, width: u32, height: u32, bytes: &[u8], format: u32,
    max: (u32, u32), damage: &[[i32; 4]],
) -> Option<Thumbnail> {
    let (out_w, out_h) = thumb_size(width, height, max)?;
    if (frame.width, frame.height) != (out_w, out_h)
        || ![SHM_FORMAT_XRGB8888, SHM_FORMAT_ARGB8888].contains(&format)
    {
        return None;
    }
    let damage = damage.iter().map(|&[x, y, w, h]| {
        Some(resample::Region {
            x: usize::try_from(x).ok()?..usize::try_from(x.checked_add(w)?).ok()?,
            y: usize::try_from(y).ok()?..usize::try_from(y.checked_add(h)?).ok()?,
        })
    }).collect::<Option<Vec<_>>>()?;
    let region = resample::resize_damage(
        bytes, width, height, out_w, out_h, Filter::Triangle, &damage, &mut frame.bgra,
    )?;
    let stride = out_w as usize * 4;
    let bytes = Arc::make_mut(&mut frame.bgra);
    for y in region.y {
        for pixel in bytes[(y*stride + region.x.start*4)..(y*stride + region.x.end*4)]
            .as_chunks_mut::<4>().0
        {
            straighten_pixel(pixel, format);
        }
    }
    Some(frame)
}

fn thumbnail_with_filter(
    width: u32,
    height: u32,
    bytes: &[u8],
    format: u32,
    max: (u32, u32),
    filter: Filter,
) -> Option<Thumbnail> {
    let (_, expected) = checked_buffer_size(width, height).ok()?;
    if max.0 == 0 || max.1 == 0 {
        return None;
    }
    let source = bytes.get(..expected)?;
    let scale = (max.0 as f64 / width as f64)
        .min(max.1 as f64 / height as f64)
        .min(1.0);
    let out_width = ((width as f64 * scale).round() as u32).clamp(1, max.0);
    let out_height = ((height as f64 * scale).round() as u32).clamp(1, max.1);
    let mut bgra = if (out_width, out_height) == (width, height) {
        source.to_vec()
    } else {
        // resize only samples channels; their order is immaterial. Keep Wayland's
        // premultiplied samples while filtering to avoid dark transparent edges,
        // then straighten only the small output, not the entire capture.
        resample::resize(source, width, height, out_width, out_height, filter)?
    };
    for pixel in bgra.as_chunks_mut::<4>().0 {
        straighten_pixel(pixel, format);
    }
    Some(Thumbnail { width: out_width, height: out_height, bgra: Arc::new(bgra) })
}

#[cfg(test)]
mod tests {
    #[test]
    fn client_socket_shutdown_wakes_damage_dispatch() {
        use std::{net::Shutdown, os::unix::net::UnixStream, sync::mpsc as channels};

        let (client, peer) = UnixStream::pair().unwrap();
        let cancel = client.try_clone().unwrap();
        let (entered, waiting) = channels::channel();
        let (done, result) = channels::channel();
        let worker = std::thread::spawn(move || {
            let conn = Connection::from_socket(client).unwrap();
            let mut queue = conn.new_event_queue::<State>();
            let mut state = State::default();
            entered.send(()).unwrap();
            done.send(queue.blocking_dispatch(&mut state).is_err()).unwrap();
        });
        let limit = Duration::from_secs(2);
        waiting.recv_timeout(limit).unwrap();
        assert_eq!(
            result.recv_timeout(Duration::from_millis(30)),
            Err(channels::RecvTimeoutError::Timeout)
        );
        cancel.shutdown(Shutdown::Both).unwrap();
        let stopped = result.recv_timeout(limit);
        drop(peer);
        worker.join().unwrap();
        assert_eq!(stopped, Ok(true));
    }

    use super::*;


    #[test]
    fn native_identical_thumbnail_does_not_schedule_a_frame() {
        let latest = Latest::default();
        let frame = |value| Thumbnail { width: 1, height: 1, bgra: Arc::new(vec![value, 4, 8, 255]) };
        assert!(latest.publish_if_changed(frame(2)));
        assert!(!latest.publish_if_changed(frame(2)));
        assert_eq!(latest.version(), 1);
        assert!(latest.publish_if_changed(frame(3)));
        assert_eq!(latest.version(), 2);
        assert_eq!(latest.snapshot().unwrap().bgra[0], 3);
    }

    #[test]
    fn checked_buffer_size_accepts_4k_and_boundary() {
        let (stride, len) = checked_buffer_size(3840, 2160).unwrap();
        assert_eq!(stride, 3840 * 4);
        assert_eq!(len, 3840 * 2160 * 4);
        let (stride, len) = checked_buffer_size(5120, 2880).unwrap();
        assert_eq!(stride, 5120 * 4);
        assert_eq!(len, 5120 * 2880 * 4);
        let (_stride, len) = checked_buffer_size(8192, 4096).unwrap();
        assert_eq!(len, MAX_CAPTURE_BYTES);
    }

    #[test]
    fn checked_buffer_size_rejects_zero_and_oversized() {
        assert!(checked_buffer_size(0, 100).is_err());
        assert!(checked_buffer_size(100, 0).is_err());
        assert!(checked_buffer_size(MAX_CAPTURE_SIDE + 1, 1).is_err());
        assert!(checked_buffer_size(1, MAX_CAPTURE_SIDE + 1).is_err());
        assert!(checked_buffer_size(u32::MAX, u32::MAX).is_err());
        assert!(checked_buffer_size(16384, 16384).is_err());
        assert!(checked_buffer_size(16384, 8192).is_err());
    }

    #[test]
    fn thumbnail_fills_alpha_and_keeps_bgra_order() {
        let bytes = [10, 20, 30, 0, 40, 50, 60, 0];
        let thumb = thumbnail_from_bgra(2, 1, &bytes, SHM_FORMAT_XRGB8888, (2, 1)).unwrap();
        assert_eq!((thumb.width, thumb.height), (2, 1));
        // Without a resize the BGRA order is preserved; XRGB alpha becomes opaque.
        assert_eq!(&*thumb.bgra, &[10, 20, 30, 255, 40, 50, 60, 255]);
    }

    #[test]
    fn thumbnail_downscales_with_triangle_and_restores_bgra() {
        let bytes = [10u8, 20, 30, 0].repeat(8 * 4);
        let thumb = thumbnail_from_bgra(8, 4, &bytes, SHM_FORMAT_XRGB8888, (4, 4)).unwrap();
        assert_eq!((thumb.width, thumb.height), (4, 2));
        assert_eq!(thumb.bgra.len(), 4 * 2 * 4);
        // resize works on RGBA, so the small output has its red and blue swapped back.
        assert_eq!(&thumb.bgra[..4], &[10, 20, 30, 255]);
    }

    #[test]
    fn resize_preserves_alpha_weighted_color() {
        let bytes = [0, 0, 255, 255, 0, 0, 0, 0];
        let thumb = thumbnail_from_bgra(2, 1, &bytes, SHM_FORMAT_ARGB8888, (1, 1)).unwrap();
        assert_eq!(&thumb.bgra[..3], &[0, 0, 255]);
        assert!((126..=129).contains(&thumb.bgra[3]));
    }

    #[test]
    fn thumbnail_respects_one_pixel_limit_difference_and_zero_targets() {
        let bytes = vec![0; 2048 * 4];
        let thumb = thumbnail_from_bgra(2048, 1, &bytes, SHM_FORMAT_XRGB8888, (2047, 1)).unwrap();
        assert_eq!((thumb.width, thumb.height), (2047, 1));
        assert!(thumbnail_from_bgra(2048, 1, &bytes, SHM_FORMAT_XRGB8888, (0, 1)).is_none());
    }

    #[test]
    fn both_capture_formats_and_filters_match_reference() {
        use image::{ImageBuffer, Rgba, imageops};
        for (w, h, limit) in [
            (960, 360, (448, 250)),
            (77, 99, (32, 31)),
            (1, 19, (1, 8)),
            (65, 7, (32, 7)),
        ] {
            for format in [SHM_FORMAT_XRGB8888, SHM_FORMAT_ARGB8888] {
                let mut bytes = vec![0; (w * h * 4) as usize];
                let mut rng = 43_u32;
                for pixel in bytes.as_chunks_mut::<4>().0 {
                    for channel in pixel.iter_mut() {
                        rng ^= rng << 13;
                        rng ^= rng >> 17;
                        rng ^= rng << 5;
                        *channel = rng as u8;
                    }
                    if format == SHM_FORMAT_ARGB8888 {
                        let alpha = pixel[3];
                        for channel in &mut pixel[..3] {
                            *channel = (u16::from(*channel) * u16::from(alpha) / 255) as u8;
                        }
                    }
                }
                let input = ImageBuffer::<Rgba<u8>, _>::from_raw(w, h, bytes.as_slice()).unwrap();
                for (filter, reference) in [
                    (Filter::Triangle, imageops::FilterType::Triangle),
                    (Filter::Lanczos3, imageops::FilterType::Lanczos3),
                ] {
                    let actual =
                        thumbnail_with_filter(w, h, &bytes, format, limit, filter).unwrap();
                    let mut expected =
                        imageops::resize(&input, actual.width, actual.height, reference).into_raw();
                    for pixel in expected.as_chunks_mut::<4>().0 {
                        straighten_pixel(pixel, format);
                    }
                    assert_eq!(&*actual.bgra, &expected);
                }
            }
        }
    }
    #[test]
    fn partial_ready_matches_full_straight_alpha_even_after_identical_ready() {
        for format in [SHM_FORMAT_ARGB8888, SHM_FORMAT_XRGB8888] {
            let (w,h) = (144, 96);
            let max = (75,43);
            let mut raw = [30, 20, 10, 64].repeat((w*h) as usize);
            let latest = Latest::default();
            latest.publish(thumbnail_from_bgra(w,h,&raw,format,max).unwrap());
            for (step, rects) in [
                (0, vec![[0,0,9,5], [12,7,5,7]]),
                (1, vec![[0,0,9,5], [12,7,5,7]]),
                (2, vec![[135,87,9,9]]),
            ] {
                for &[x,y,rw,rh] in &rects {
                    for yy in y..y+rh {
                        for xx in x..x+rw {
                            let at = (yy as usize*w as usize + xx as usize)*4;
                            raw[at..at+4].copy_from_slice(&[50, 45, 40, 100]);
                        }
                    }
                }
                let partial = partial_thumbnail(latest.snapshot().unwrap(), w,h,&raw,format,max,&rects).unwrap();
                let full = thumbnail_from_bgra(w,h,&raw,format,max).unwrap();
                assert_eq!(partial.bgra, full.bgra);
                assert_eq!(latest.publish_if_changed(partial), step != 1);
            }
            for bad in [vec![], vec![[0,0,144,96]], vec![[144,0,1,1]],
                vec![[0,0,0,1]], vec![[i32::MAX,0,2,1]]] {
                assert!(partial_thumbnail(latest.snapshot().unwrap(),w,h,&raw,format,max,&bad).is_none());
            }
            assert!(partial_thumbnail(latest.snapshot().unwrap(),w,h,&raw,format,(20,20),&[[1,1,2,2]]).is_none());
        }
    }

    #[test]
    fn damage_requires_normal_transform_and_unchanged_live_geometry() {
        let size = (960,360);
        assert!(valid_damage_geometry(Some(0), false, false, size, size));
        for transform in [None, Some(1), Some(u32::MAX)] {
            assert!(!valid_damage_geometry(transform, false, false, size, size));
        }
        assert!(!valid_damage_geometry(Some(0), false, true, size, size));
        assert!(!valid_damage_geometry(Some(0), true, false, size, size));
        assert!(!valid_damage_geometry(Some(0), false, false, (960,361), size));
    }

}
