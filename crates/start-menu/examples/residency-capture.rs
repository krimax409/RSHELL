//! Private UI lab: observe a color predicate without per-frame process startup.
//! wait OUTPUT x y w h RRGGBB min timeout_ms [ge|lt], one request per socket connection.
//! Times are CLOCK_MONOTONIC readback observations, NOT scanout or compositor timestamps.
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    env,
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Write},
    os::{
        fd::{AsFd, AsRawFd, FromRawFd},
        unix::{
            fs::{FileExt, FileTypeExt, MetadataExt},
            net::UnixListener,
        },
    },
    path::PathBuf,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_buffer, wl_output, wl_registry, wl_shm, wl_shm_pool},
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1 as frame, zwlr_screencopy_manager_v1 as manager,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Default)]
struct Output {
    name: String,
    extent: (i32, i32),
    scale: i32,
    normal: bool,
    done: bool,
}
#[derive(Default)]
struct State {
    outputs: HashMap<u32, Output>,
    spec: Option<(WEnum<wl_shm::Format>, u32, u32, u32)>,
    buffers_done: bool,
    result: Option<bool>,
}
delegate_noop!(State: ignore manager::ZwlrScreencopyManagerV1);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore wl_buffer::WlBuffer);
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        s: &mut Self,
        _: &wl_registry::WlRegistry,
        e: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::GlobalRemove { name } = e {
            s.outputs.remove(&name);
        }
    }
}
impl Dispatch<wl_output::WlOutput, u32> for State {
    fn event(
        s: &mut Self,
        _: &wl_output::WlOutput,
        e: wl_output::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let o = s.outputs.entry(*id).or_default();
        match e {
            wl_output::Event::Name { name } => o.name = name,
            wl_output::Event::Scale { factor } => o.scale = factor,
            wl_output::Event::Geometry { transform, .. } => {
                o.normal = transform == WEnum::Value(wl_output::Transform::Normal)
            }
            wl_output::Event::Mode {
                flags: WEnum::Value(flags),
                width,
                height,
                ..
            } if flags.contains(wl_output::Mode::Current) => o.extent = (width, height),
            wl_output::Event::Done => o.done = true,
            _ => {}
        }
    }
}
impl Dispatch<frame::ZwlrScreencopyFrameV1, ()> for State {
    fn event(
        s: &mut Self,
        _: &frame::ZwlrScreencopyFrameV1,
        e: frame::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            frame::Event::Buffer {
                format,
                width,
                height,
                stride,
            } => s.spec = Some((format, width, height, stride)),
            frame::Event::BufferDone => s.buffers_done = true,
            frame::Event::Ready { .. } => s.result = Some(true),
            frame::Event::Failed => s.result = Some(false),
            _ => {}
        }
    }
}
fn monotonic_ns() -> Result<u64> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: ts is initialized, writable and valid for this call.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64)
}
fn pump(
    queue: &mut EventQueue<State>,
    state: &mut State,
    until: Instant,
    ready: impl Fn(&State) -> bool,
) -> Result<()> {
    while !ready(state) {
        queue.dispatch_pending(state)?;
        if ready(state) {
            break;
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("screencopy deadline".into());
        }
        queue.flush()?;
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let mut fd = libc::pollfd {
            fd: guard.connection_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: fd is a valid one-element poll array; guard owns the live connection read.
        let n = unsafe { libc::poll(&mut fd, 1, left.as_millis() as i32 + 1) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err.into());
        }
        if n == 0 {
            return Err("screencopy deadline".into());
        }
        if fd.revents & libc::POLLIN == 0 {
            return Err("Wayland socket error".into());
        }
        guard.read()?;
    }
    Ok(())
}
struct Request {
    output: String,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    rgb: u32,
    count: usize,
    timeout: Duration,
    lt: bool,
}
impl Request {
    fn parse(line: &str) -> Result<Self> {
        let a: Vec<_> = line.split_whitespace().collect();
        if !(a.len() == 9 || a.len() == 10) || a[0] != "wait" {
            return Err("expected wait OUTPUT x y w h RRGGBB min timeout_ms [ge|lt]".into());
        }
        let p = Self {
            output: a[1].into(),
            x: a[2].parse()?,
            y: a[3].parse()?,
            w: a[4].parse()?,
            h: a[5].parse()?,
            rgb: u32::from_str_radix(a[6], 16)?,
            count: a[7].parse()?,
            timeout: Duration::from_millis(a[8].parse()?),
            lt: match a.get(9).copied().unwrap_or("ge") {
                "ge" => false,
                "lt" => true,
                _ => return Err("invalid predicate".into()),
            },
        };
        if p.x < 0
            || p.y < 0
            || !(1..=512).contains(&p.w)
            || !(1..=256).contains(&p.h)
            || a[6].len() != 6
            || p.count == 0
            || p.count > p.w as usize * p.h as usize
            || p.timeout.is_zero()
            || p.timeout > Duration::from_secs(10)
        {
            return Err("invalid crop/color/threshold/deadline".into());
        }
        Ok(p)
    }
}
struct Capture {
    queue: EventQueue<State>,
    state: State,
    qh: QueueHandle<State>,
    manager: manager::ZwlrScreencopyManagerV1,
    shm: wl_shm::WlShm,
    outputs: HashMap<u32, wl_output::WlOutput>,
}
impl Capture {
    fn capture(&mut self, p: &Request, until: Instant) -> Result<usize> {
        self.queue.dispatch_pending(&mut self.state)?;
        let mut matches = self
            .state
            .outputs
            .iter()
            .filter(|(_, o)| o.name == p.output);
        let (id, o) = matches.next().ok_or("unknown output")?;
        if matches.next().is_some()
            || !o.done
            || !o.normal
            || o.scale != 1
            || p.x.checked_add(p.w).is_none_or(|x| x > o.extent.0)
            || p.y.checked_add(p.h).is_none_or(|y| y > o.extent.1)
        {
            return Err("requires unclipped crop on one normal 1× output".into());
        }
        let id = *id;
        self.state.spec = None;
        self.state.buffers_done = false;
        self.state.result = None;
        let f = self.manager.capture_output_region(
            0,
            &self.outputs[&id],
            p.x,
            p.y,
            p.w,
            p.h,
            &self.qh,
            (),
        );
        let res = self.copy_frame(&f, p, until);
        f.destroy();
        if !self
            .state
            .outputs
            .get(&id)
            .is_some_and(|o| o.normal && o.scale == 1)
        {
            return Err("output changed during capture".into());
        }
        res
    }
    fn copy_frame(
        &mut self,
        f: &frame::ZwlrScreencopyFrameV1,
        p: &Request,
        until: Instant,
    ) -> Result<usize> {
        pump(&mut self.queue, &mut self.state, until, |s| {
            s.buffers_done || s.result.is_some()
        })?;
        if self.state.result.is_some() {
            return Err("screencopy failed before buffer".into());
        }
        let (format, w, h, stride) = self.state.spec.ok_or("no screencopy SHM format")?;
        let WEnum::Value(format @ (wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888)) = format
        else {
            return Err("unsupported screencopy format".into());
        };
        if w != p.w as u32 || h != p.h as u32 || stride < w * 4 || stride > 32768 {
            return Err("unexpected screencopy geometry or scale".into());
        }
        let len = (stride * h) as usize;
        // SAFETY: the C string is valid; on success ownership of the new FD is transferred once.
        let fd = unsafe { libc::memfd_create(c"rshell-lab-crop".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error().into());
        }
        let file = unsafe { File::from_raw_fd(fd) };
        file.set_len(len as u64)?;
        let pool = self.shm.create_pool(file.as_fd(), len as i32, &self.qh, ());
        let buf = pool.create_buffer(0, w as i32, h as i32, stride as i32, format, &self.qh, ());
        pool.destroy();
        f.copy(&buf);
        let copied = pump(&mut self.queue, &mut self.state, until, |s| {
            s.result.is_some()
        });
        // On expiry the run terminates; on ready/failed the compositor has finished with the buffer.
        buf.destroy();
        copied?;
        if self.state.result != Some(true) {
            return Err("screencopy failed".into());
        }
        let mut pixels = vec![0; len];
        file.read_exact_at(&mut pixels, 0)?;
        // XRGB/ARGB8888 use native-endian word order. Whole-crop counts are independent of Y_INVERT.
        Ok(pixels
            .chunks_exact(stride as usize)
            .flat_map(|row| row[..w as usize * 4].chunks_exact(4))
            .filter(|pixel| u32::from_ne_bytes((*pixel).try_into().unwrap()) & 0x00ff_ffff == p.rgb)
            .count())
    }
    fn wait(&mut self, p: &Request) -> Result<Value> {
        let until = Instant::now() + p.timeout;
        let mut last_negative = None;
        let mut attempts = 0u32;
        loop {
            let count = self.capture(p, until)?;
            let stamp = monotonic_ns()?;
            attempts += 1;
            if (count < p.count) == p.lt {
                return Ok(
                    json!({"observed_frame_ns":stamp,"last_negative_capture_ns":last_negative,"attempts":attempts,"matching_pixels":count}),
                );
            }
            last_negative = Some(stamp);
            if Instant::now() >= until {
                return Err("color predicate deadline".into());
            }
        }
    }
}
fn run() -> Result<()> {
    let root = PathBuf::from(env::var_os("RSHELL_LAB_DIR").ok_or("missing private lab")?);
    let r = root.join("r");
    let socket = PathBuf::from(env::args_os().nth(1).ok_or("expected socket path")?);
    let display = env::var("WAYLAND_DISPLAY")?;
    let private = |p: &std::path::Path| {
        fs::symlink_metadata(p).is_ok_and(|m| {
            m.is_dir() && m.mode() & 0o077==0
        // SAFETY: geteuid has no preconditions.
        && m.uid()==unsafe { libc::geteuid() }
        })
    };
    if env::var("GITHUB_ACTIONS").as_deref() != Ok("true")
        || env::var("RUNNER_ENVIRONMENT").as_deref() != Ok("github-hosted")
        || root.parent() != Some(std::path::Path::new("/tmp"))
        || !root
            .file_name()
            .is_some_and(|s| s.as_encoded_bytes().starts_with(b"rs-ui-"))
        || !private(&root)
        || !private(&r)
        || env::var_os("XDG_RUNTIME_DIR").as_deref() != Some(r.as_os_str())
        || socket.parent() != Some(r.as_path())
        || env::var_os("WAYLAND_SOCKET").is_some()
        || env::var_os("DISPLAY").is_some()
        || !display
            .strip_prefix("wayland-")
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        || !fs::symlink_metadata(r.join(display)).is_ok_and(|m| m.file_type().is_socket())
    {
        return Err("requires private GitHub-hosted UI lab".into());
    }
    let connection = Connection::connect_to_env()?;
    let (globals, queue) = registry_queue_init::<State>(&connection)?;
    let qh = queue.handle();
    let manager = globals.bind(&qh, 3..=3, ())?;
    let shm = globals.bind(&qh, 1..=1, ())?;
    let outputs = globals
        .contents()
        .clone_list()
        .into_iter()
        .filter(|g| g.interface == "wl_output" && g.version >= 4)
        .map(|g| (g.name, globals.registry().bind(g.name, 4, &qh, g.name)))
        .collect();
    let mut c = Capture {
        queue,
        state: State::default(),
        qh,
        manager,
        shm,
        outputs,
    };
    c.queue.roundtrip(&mut c.state)?;
    let listener = UnixListener::bind(socket)?;
    for conn in listener.incoming() {
        let mut conn = conn?;
        conn.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut line = String::new();
        (&mut BufReader::new(&conn))
            .take(256)
            .read_line(&mut line)?;
        match Request::parse(&line) {
            Ok(p) => match c.wait(&p) {
                Ok(v) => writeln!(conn, "{v}")?,
                Err(e) => {
                    writeln!(conn, "{}", json!({"error":e.to_string()}))?;
                    return Err(e);
                }
            },
            Err(e) => writeln!(conn, "{}", json!({"error":e.to_string()}))?,
        }
    }
    Ok(())
}
fn main() -> Result<()> {
    run()
}
