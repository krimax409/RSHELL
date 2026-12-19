//! Test-only transparent Wayland edge and restartable RSHELL worker.
//! Deliberately not a replacement daemon: `sleep` is legal only after the
//! benchmark verifies all output bars and the menu are hidden. No cross-client
//! event/serial replay, no graphics renderer, and no global live-session use.

use std::{
    collections::HashMap,
    env,
    fs::{self, OpenOptions},
    io::{self, BufRead, BufReader, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::{
            fs::{MetadataExt, PermissionsExt},
            net::{UnixDatagram, UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command},
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum,
    backend::ObjectId,
    delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer, wl_compositor, wl_output, wl_pointer, wl_region, wl_registry, wl_seat, wl_shm,
        wl_shm_pool, wl_surface,
    },
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1 as shell, zwlr_layer_surface_v1 as layer,
};

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;
const EDGE: u32 = 2;
const DWELL: Duration = Duration::from_millis(80);
// Sweeping across the bottom must not produce an unbounded spawn/kill loop.
// A completed dwell always overrides the cooldown; only speculation waits.
const SPEC_RETRY: Duration = Duration::from_millis(250);

struct Strip {
    surface: wl_surface::WlSurface,
    _role: layer::ZwlrLayerSurfaceV1,
    _output: wl_output::WlOutput,
    buffer: Option<wl_buffer::WlBuffer>,
    output: Option<uuid::Uuid>,
    enabled: bool,
}

struct Edges {
    compositor: wl_compositor::WlCompositor,
    shm: wl_shm::WlShm,
    dir: PathBuf,
    strips: HashMap<u32, Strip>,
    pointers: HashMap<ObjectId, wl_pointer::WlPointer>,
    hovering: HashMap<ObjectId, (ObjectId, u32, Instant)>,
    enabled: bool,
    failure: Option<String>,
}

delegate_noop!(Edges: ignore wl_compositor::WlCompositor);
delegate_noop!(Edges: ignore wl_shm::WlShm);
delegate_noop!(Edges: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Edges: ignore wl_region::WlRegion);
delegate_noop!(Edges: ignore wl_surface::WlSurface);
delegate_noop!(Edges: ignore wl_buffer::WlBuffer);
impl Dispatch<wl_output::WlOutput, u32> for Edges {
    fn event(
        state: &mut Self, _: &wl_output::WlOutput, event: wl_output::Event, global: &u32,
        _: &Connection, _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event
            && let Some(strip) = state.strips.get_mut(global)
        {
            // Match gpui-fast-linux WaylandDisplay::uuid, not its per-client ObjectId.
            let output = uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_DNS, name.as_bytes());
            eprintln!("rshell-edge: output name {name}, uuid {output}");
            strip.output = Some(output);
        }
    }
}
delegate_noop!(Edges: ignore shell::ZwlrLayerShellV1);

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Edges {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // Test outputs are installed before launch. A production owner needs
        // dynamic registry/hotplug handling, not a transparent unowned strip.
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Edges {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        {
            let id = seat.id();
            if capabilities.contains(wl_seat::Capability::Pointer) {
                state
                    .pointers
                    .entry(id)
                    .or_insert_with(|| seat.get_pointer(qh, ()));
            } else if let Some(pointer) = state.pointers.remove(&id) {
                state.hovering.remove(&pointer.id());
                if pointer.version() >= 3 {
                    pointer.release();
                }
            }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Edges {
    fn event(
        state: &mut Self,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter { surface, .. } if state.enabled => {
                if let Some((&global, _)) = state.strips.iter()
                    .find(|(_, strip)| strip.enabled && strip.surface == surface)
                {
                    state.hovering.insert(pointer.id(), (surface.id(), global, Instant::now() + DWELL));
                }
            }
            wl_pointer::Event::Leave { surface, .. } => {
                if state.hovering.get(&pointer.id())
                    .is_some_and(|(previous, _, _)| *previous == surface.id())
                {
                    state.hovering.remove(&pointer.id());
                }
            }
            wl_pointer::Event::Button { .. } if state.enabled => {
                eprintln!("rshell-edge: click seen on transparent listener; not replayed");
            }
            _ => {}
        }
    }
}

impl Dispatch<layer::ZwlrLayerSurfaceV1, u32> for Edges {
    fn event(
        state: &mut Self,
        role: &layer::ZwlrLayerSurfaceV1,
        event: layer::Event,
        output: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            layer::Event::Configure { serial, width, .. } => {
                role.ack_configure(serial);
                if let Err(err) = state.configure(*output, width, qh) {
                    state.failure = Some(err.to_string());
                }
            }
            layer::Event::Closed => {
                state.failure = Some(format!("configured test output {output} disappeared"));
            }
            _ => {}
        }
    }
}

impl Edges {
    fn configure(&mut self, output: u32, width: u32, qh: &QueueHandle<Self>) -> Outcome<()> {
        if !(1..=32768).contains(&width) {
            return Err(format!("invalid strip width {width}").into());
        }
        let bytes = (width * EDGE * 4) as i32;
        let path = self
            .dir
            .join(format!("edge-backing-{}", std::process::id()));
        let backing = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&path)?;
        fs::remove_file(path)?;
        backing.set_len(bytes as u64)?;
        let pool = self.shm.create_pool(backing.as_fd(), bytes, qh, ());
        let buffer = pool.create_buffer(
            0,
            width as i32,
            EDGE as i32,
            (width * 4) as i32,
            wl_shm::Format::Argb8888,
            qh,
            (),
        );
        pool.destroy();
        let strip = self.strips.get_mut(&output).ok_or("untracked output")?;
        strip.surface.attach(Some(&buffer), 0, 0);
        strip.surface.damage(0, 0, width as i32, EDGE as i32);
        strip.surface.commit();
        if let Some(old) = strip.buffer.replace(buffer) {
            old.destroy();
        }
        Ok(())
    }

    fn set_enabled(&mut self, enabled: bool, qh: &QueueHandle<Self>) {
        self.enabled = enabled;
        self.hovering.clear();
        let outputs: Vec<_> = self.strips.keys().copied().collect();
        for output in outputs {
            self.set_output_enabled(output, enabled, qh);
        }
    }

    fn set_output_enabled(&mut self, output: u32, enabled: bool, qh: &QueueHandle<Self>) {
        let Some(strip) = self.strips.get_mut(&output) else { return };
        if strip.enabled == enabled {
            return;
        }
        strip.enabled = enabled;
        self.hovering.retain(|_, (_, hover, _)| *hover != output);
        let empty = self.compositor.create_region(qh, ());
        strip.surface.set_input_region((!enabled).then_some(&empty));
        strip.surface.commit();
        empty.destroy();
    }
}

struct Worker {
    binary: PathBuf,
    socket: PathBuf,
    child: Option<Child>,
    peek_pending: Option<Instant>,
    marker: Option<PathBuf>,
    runtime: PathBuf,
    frame_wait: HashMap<u32, (uuid::Uuid, Instant)>,
    output_uuids: Vec<uuid::Uuid>,
    intent: bool,
    reaping: bool,
    published: bool,
    speculate_after: Instant,
}

impl Worker {
    fn start(&mut self) -> Outcome<()> {
        if self.child.is_none() {
            self.published = false;
            let frame_markers = self.output_uuids.iter().map(|output| self.frame_marker(*output));
            for marker in self.marker.iter().cloned().chain(frame_markers) {
                match fs::remove_file(marker) {
                    Ok(()) => {}
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err.into()),
                }
            }
            self.child = Some(Command::new(&self.binary).arg("daemon").spawn()?);
            self.peek_pending = Some(Instant::now() + Duration::from_secs(8));
            eprintln!("rshell-edge: worker started");
        }
        Ok(())
    }

    fn command(&self, command: &str) -> Outcome<()> {
        let mut stream = UnixStream::connect(&self.socket)?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        writeln!(stream, "{command}")?;
        let mut reply = String::new();
        BufReader::new(stream).read_line(&mut reply)?;
        if reply.trim() != "ok" {
            return Err(format!("worker refused {command}: {reply}").into());
        }
        Ok(())
    }

    fn cancel_preflight(&mut self) -> Outcome<()> {
        if let Some(child) = &mut self.child && !self.reaping && !self.published {
            if child.try_wait()?.is_none() {
                child.kill()?;
            }
            self.reaping = true;
            self.speculate_after = Instant::now() + SPEC_RETRY;
            self.peek_pending = None;
            eprintln!("rshell-edge: speculative worker canceled");
        }
        Ok(())
    }

    fn step(&mut self, permitted: bool) -> Outcome<bool> {
        if let Some(child) = &mut self.child
            && let Some(status) = child.try_wait()?
        {
            if self.reaping {
                self.child = None;
                self.reaping = false;
                return Ok(false);
            }
            return Err(format!("render worker exited unexpectedly: {status}").into());
        }
        if let Some(deadline) = self.peek_pending {
            if permitted && self.socket.exists() && self.marker.as_ref().is_none_or(|marker| marker.is_file()) {
                self.peek_pending = None;
                self.published = !self.intent;
                return Ok(true);
            }
            if Instant::now() > deadline {
                return Err("worker IPC or model readiness startup deadline".into());
            }
        }
        Ok(false)
    }

    fn waiting_for_frame(&self) -> bool {
        !self.frame_wait.is_empty()
    }

    fn frame_marker(&self, output: uuid::Uuid) -> PathBuf {
        self.runtime.join(format!("edge-worker-frame-{}", output.simple()))
    }

    fn authorize_output(&mut self, global: u32, output: uuid::Uuid) -> Outcome<()> {
        self.command(&format!("edge-peek {output}"))?;
        self.published = true;
        self.frame_wait.insert(global, (output, Instant::now() + Duration::from_secs(8)));
        eprintln!("rshell-edge: dwell authorized output {output}");
        Ok(())
    }

    fn finish_handoff(&mut self) -> Outcome<Vec<u32>> {
        let mut completed = Vec::new();
        for (global, (output, deadline)) in &self.frame_wait {
            if self.frame_marker(*output).is_file() {
                eprintln!("rshell-edge: visible frame submitted on output {output}");
                completed.push(*global);
            } else if Instant::now() >= *deadline {
                return Err(format!("worker submitted no visible frame for output {output}").into());
            }
        }
        for global in &completed {
            self.frame_wait.remove(global);
        }
        Ok(completed)
    }

    fn sleep(&mut self) -> Outcome<()> {
        if self.child.is_none() {
            return Ok(());
        }
        if self.reaping {
            if let Some(mut child) = self.child.take() { child.wait()?; }
            self.reaping = false;
            return Ok(());
        }
        if self.intent && !self.published {
            self.cancel_preflight()?;
            return self.sleep();
        }
        if self.peek_pending.is_some() || self.waiting_for_frame() {
            return Err("refusing to sleep a worker during activation".into());
        }
        self.command("quit")?;
        if let Some(mut child) = self.child.take() {
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                if let Some(status) = child.try_wait()? {
                    if !status.success() {
                        return Err(format!("worker quit failed: {status}").into());
                    }
                    break;
                }
                if Instant::now() >= deadline {
                    child.kill()?;
                    child.wait()?;
                    return Err("worker did not exit gracefully".into());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        eprintln!("rshell-edge: worker fully exited");
        Ok(())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn private_dir(path: &Path) -> bool {
    // SAFETY: geteuid has no inputs or side effects.
    let uid = unsafe { libc::geteuid() };
    fs::symlink_metadata(path).is_ok_and(|meta| {
        meta.is_dir() && meta.uid() == uid && meta.permissions().mode() & 0o077 == 0
    })
}

fn lab_path() -> Outcome<(PathBuf, String)> {
    let dir = PathBuf::from(env::var("RSHELL_LAB_DIR")?);
    let runtime = dir.join("r");
    let display = env::var("WAYLAND_DISPLAY")?;
    if env::var("GITHUB_ACTIONS").as_deref() != Ok("true")
        || env::var("RUNNER_ENVIRONMENT").as_deref() != Ok("github-hosted")
        || dir.parent() != Some(Path::new("/tmp"))
        || !dir
            .file_name()
            .and_then(|v| v.to_str())
            .is_some_and(|v| v.starts_with("rs-ui-"))
        || !private_dir(&dir)
        || !private_dir(&runtime)
        || env::var_os("XDG_RUNTIME_DIR").as_deref() != Some(runtime.as_os_str())
        || env::var_os("WAYLAND_SOCKET").is_some()
        || !display
            .strip_prefix("wayland-")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err("residency-edge runs only inside an isolated hosted RSHELL lab".into());
    }
    Ok((dir, display))
}

fn run() -> Outcome<()> {
    let (dir, display) = lab_path()?;
    let ctl = dir.join("r/edge-control");
    if env::args().nth(1).as_deref() == Some("quit") {
        let mut conn = UnixStream::connect(ctl)?;
        conn.set_read_timeout(Some(Duration::from_secs(6)))?;
        writeln!(conn, "quit")?;
        let mut reply = String::new();
        BufReader::new(conn).read_line(&mut reply)?;
        return if reply.trim() == "ok" {
            Ok(())
        } else {
            Err(reply.into())
        };
    }
    let binary =
        PathBuf::from(env::var_os("RSHELL_EDGE_TEST_WORKER").ok_or("missing test worker")?);
    let intent = env::var_os("RSHELL_EDGE_TEST_INTENT").is_some();
    if intent && env::var_os("RSHELL_EDGE_TEST_GUARDED").is_none() {
        return Err("intent prewarm requires the guarded fixture".into());
    }
    let mut worker = Worker {
        binary,
        socket: dir.join(format!("r/rshell-start-menu-{display}.sock")),
        child: None,
        peek_pending: None,
        marker: env::var_os("RSHELL_EDGE_TEST_GUARDED").map(|_| dir.join("r/edge-worker-ready")),
        runtime: dir.join("r"),
        frame_wait: HashMap::new(),
        output_uuids: Vec::new(),
        intent,
        reaping: false,
        published: false,
        speculate_after: Instant::now(),
    };
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<Edges>(&conn)?;
    let qh = queue.handle();
    let layer_shell: shell::ZwlrLayerShellV1 = globals.bind(&qh, 1..=4, ())?;
    let mut state = Edges {
        compositor: globals.bind(&qh, 1..=5, ())?,
        shm: globals.bind(&qh, 1..=1, ())?,
        dir: dir.clone(),
        strips: HashMap::new(),
        pointers: HashMap::new(),
        hovering: HashMap::new(),
        enabled: true,
        failure: None,
    };
    let mut seats = Vec::<wl_seat::WlSeat>::new();
    for global in globals.contents().clone_list() {
        let name = global.name;
        match global.interface.as_str() {
            "wl_output" => {
                let output: wl_output::WlOutput =
                    globals
                        .registry()
                        .bind(name, global.version.min(4), &qh, name);
                let surface = state.compositor.create_surface(&qh, ());
                let role = layer_shell.get_layer_surface(
                    &surface,
                    Some(&output),
                    if worker.marker.is_some() {
                        shell::Layer::Overlay
                    } else {
                        shell::Layer::Top
                    },
                    "rshell-edge-research".into(),
                    &qh,
                    name,
                );
                role.set_anchor(layer::Anchor::Left | layer::Anchor::Right | layer::Anchor::Bottom);
                role.set_size(0, EDGE);
                role.set_exclusive_zone(-1);
                role.set_keyboard_interactivity(layer::KeyboardInteractivity::None);
                surface.commit();
                state.strips.insert(
                    name,
                    Strip {
                        surface,
                        _role: role,
                        _output: output,
                        buffer: None,
                        output: None,
                        enabled: true,
                    },
                );
            }
            "wl_seat" => seats.push(
                globals
                    .registry()
                    .bind(name, global.version.min(7), &qh, ()),
            ),
            _ => {}
        }
    }
    if state.strips.is_empty() || seats.is_empty() {
        return Err("test requires at least one output and seat".into());
    }
    queue.roundtrip(&mut state)?;
    queue.roundtrip(&mut state)?;
    if let Some(err) = state.failure.take() {
        return Err(err.into());
    }
    if state.strips.values().any(|strip| strip.buffer.is_none()) {
        return Err("test output did not configure the edge".into());
    }
    if intent {
        for strip in state.strips.values() {
            let Some(output) = strip.output else {
                return Err("targeted intent requires each output's wl_output v4 name".into());
            };
            worker.output_uuids.push(output);
        }
    }
    let listener = UnixListener::bind(&ctl)?;
    let notifications = if worker.intent {
        let path = dir.join("r/edge-notify");
        let socket = UnixDatagram::bind(path)?;
        socket.set_nonblocking(true)?;
        Some(socket)
    } else {
        None
    };
    eprintln!("rshell-edge: ready outputs={}", state.strips.len());
    loop {
        queue.dispatch_pending(&mut state)?;
        if let Some(err) = state.failure.take() {
            return Err(err.into());
        }
        let next = state.hovering.values()
            .filter(|(_, output, _)| !worker.frame_wait.contains_key(output))
            .min_by_key(|(_, _, deadline)| *deadline)
            .map(|(_, output, deadline)| (*output, *deadline));
        let permitted = next.filter(|(_, deadline)| Instant::now() >= *deadline);
        if worker.intent && state.enabled && state.hovering.is_empty() {
            worker.cancel_preflight()?;
        }
        if worker.step(!worker.intent || permitted.is_some())? && !worker.intent {
            state.set_enabled(false, &qh);
            conn.flush()?;
            worker.command("peek")?;
        }
        if worker.intent && let Some((output, _)) = permitted
            && worker.child.is_some() && worker.peek_pending.is_none() && !worker.reaping
        {
            let uuid = state.strips[&output].output.ok_or("named output vanished")?;
            worker.authorize_output(output, uuid)?;
        }
        for output in worker.finish_handoff()? {
            state.set_output_enabled(output, false, &qh);
        }
        if !worker.intent && permitted.is_some() {
            state.hovering.clear();
            if worker.marker.is_none() {
                state.set_enabled(false, &qh);
            }
            worker.start()?;
        }
        if worker.intent && state.enabled && !state.hovering.is_empty()
            && (permitted.is_some() || Instant::now() >= worker.speculate_after)
        {
            worker.start()?;
        }
        let deadline = next.map(|(_, deadline)| deadline);
        conn.flush()?;
        let Some(read) = queue.prepare_read() else {
            continue;
        };
        let coalesce = if worker.reaping || worker.peek_pending.is_some() || worker.waiting_for_frame() {
            10
        } else {
            -1
        };
        let timeout = if let Some(deadline) = deadline.filter(|x| *x > Instant::now()) {
            let dwell_ms = deadline.saturating_duration_since(Instant::now()).as_millis() as i32 + 1;
            if coalesce < 0 { dwell_ms } else { dwell_ms.min(coalesce) }
        } else {
            coalesce // Fully idle hidden state has no periodic polling.
        };
        let mut fds = [
            libc::pollfd {
                fd: read.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: notifications.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: the initialized array has exactly nfds entries and both
        // descriptors are borrowed from still-live owners through this call.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err.into());
        }
        if fds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
            return Err("test Wayland connection closed".into());
        }
        if fds[0].revents & libc::POLLIN != 0 {
            read.read()?;
        } else {
            drop(read);
        }
        if fds[2].revents & libc::POLLIN != 0 && let Some(socket) = &notifications {
            let mut buffer = [0; 8];
            loop {
                match socket.recv(&mut buffer) {
                    Ok(_) => {}
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                    Err(err) => return Err(err.into()),
                }
            }
        }
        if fds[1].revents & libc::POLLIN != 0 {
            let (mut client, _) = listener.accept()?;
            client.set_read_timeout(Some(Duration::from_secs(2)))?;
            let mut word = String::new();
            BufReader::new(&client).read_line(&mut word)?;
            match word.trim() {
                "sleep" => {
                    worker.sleep()?;
                    state.set_enabled(true, &qh);
                }
                "quit" => {
                    worker.sleep()?;
                    writeln!(client, "ok")?;
                    return Ok(());
                }
                _ => {
                    writeln!(client, "unknown lab command")?;
                    continue;
                }
            }
            writeln!(client, "ok")?;
        }
    }
}

fn main() {
    if let Err(err) = run() {
        eprintln!("residency-edge: {err}");
        std::process::exit(1);
    }
}
