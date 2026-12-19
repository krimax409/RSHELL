//! Temporary one-output RSHELL sleeper with an unchanged public IPC wire protocol.
mod wake;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    env,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::{
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
            net::{UnixListener, UnixStream},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command},
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum,
    backend::{ObjectId, WaylandError},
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
use wake::{EdgeLaunch, Mode, Policy, Preparation};

#[derive(Clone, Copy)]
struct Trace(bool);

impl Trace {
    fn event(self, event: &'static str) {
        if !self.0 {
            return;
        }
        let mut stamp = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: Linux monotonic timestamp; stamp is a valid, writable timespec.
        if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut stamp) } == 0 {
            let ns = i128::from(stamp.tv_sec) * 1_000_000_000 + i128::from(stamp.tv_nsec);
            eprintln!("rshell-wake {{\"event\":\"{event}\",\"t_ns\":{ns}}}");
        }
    }
}

fn would_block(err: &WaylandError) -> bool {
    matches!(err, WaylandError::Io(io) if io.kind() == io::ErrorKind::WouldBlock)
}

struct Strip {
    surface: wl_surface::WlSurface,
    _role: layer::ZwlrLayerSurfaceV1,
    _output: wl_output::WlOutput,
    buffer: Option<wl_buffer::WlBuffer>,
}

struct Edges {
    compositor: wl_compositor::WlCompositor,
    shm: wl_shm::WlShm,
    dir: PathBuf,
    strips: HashMap<u32, Strip>,
    pointers: HashMap<ObjectId, wl_pointer::WlPointer>,
    hovering: HashSet<ObjectId>,
    enabled: bool,
    entered: Option<Instant>,
    trace: Trace,
    failure: Option<String>,
    known: HashSet<u32>,
}

delegate_noop!(Edges: ignore wl_compositor::WlCompositor);
delegate_noop!(Edges: ignore wl_shm::WlShm);
delegate_noop!(Edges: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Edges: ignore wl_region::WlRegion);
delegate_noop!(Edges: ignore wl_surface::WlSurface);
delegate_noop!(Edges: ignore wl_buffer::WlBuffer);
delegate_noop!(Edges: ignore wl_output::WlOutput);
delegate_noop!(Edges: ignore shell::ZwlrLayerShellV1);

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Edges {
    fn event(
        state: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name, interface, ..
            } if !state.known.contains(&name)
                && matches!(interface.as_str(), "wl_output" | "wl_seat") =>
            {
                state.failure = Some("new output/seat appeared; aborting temporary mode".into())
            }
            wl_registry::Event::GlobalRemove { name } if state.known.contains(&name) => {
                state.failure =
                    Some("required Wayland global removed; aborting temporary mode".into())
            }
            _ => {}
        }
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
                state.failure = Some("seat pointer removed".into());
                state.hovering.remove(&pointer.id());
                if state.hovering.is_empty() {
                    state.entered = None;
                }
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
            wl_pointer::Event::Enter { surface, .. }
                if state.enabled && state.strips.values().any(|strip| strip.surface == surface) =>
            {
                if state.hovering.is_empty() {
                    state.entered = Some(Instant::now());
                    state.trace.event("edge_enter");
                }
                state.hovering.insert(pointer.id());
            }
            wl_pointer::Event::Leave { .. } => {
                let left_edge = state.hovering.remove(&pointer.id());
                if state.hovering.is_empty() {
                    state.entered = None;
                    if left_edge {
                        state.trace.event("edge_leave");
                    }
                }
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
                state.failure = Some(format!("configured live output {output} disappeared"));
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
        if enabled == self.enabled {
            return;
        }
        self.enabled = enabled;
        self.entered = None;
        self.hovering.clear();
        // Keep the 2px surface mapped but make it non-interactive when the
        // worker owns focus/clicks. Never pass a received Wayland serial.
        let empty = self.compositor.create_region(qh, ());
        for strip in self.strips.values() {
            strip.surface.set_input_region((!enabled).then_some(&empty));
            strip.surface.commit();
        }
        empty.destroy();
    }
}

const IDLE: Duration = Duration::from_secs(2);
const STARTUP: Duration = Duration::from_secs(8);
const STOP: Duration = Duration::from_secs(4);
const POLL_ACTIVE_MS: i32 = 50;
const PUBLIC_CLIENTS: usize = 8;
const PUBLIC_LINE: usize = 64;
const CLIENT_TIMEOUT: Duration = Duration::from_millis(250);
const COMMAND_LIMIT: usize = 16;

fn uid() -> u32 {
    // SAFETY: geteuid has no input.
    unsafe { libc::geteuid() }
}

fn protected_dir(path: &Path) -> Outcome<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.uid() != uid() || meta.mode() & 0o077 != 0 {
        return Err(format!("not a private real directory: {}", path.display()).into());
    }
    Ok(())
}

fn socket_meta(path: &Path) -> io::Result<fs::Metadata> {
    use std::os::unix::fs::FileTypeExt;
    let m = fs::symlink_metadata(path)?;
    if !m.file_type().is_socket() || m.uid() != uid() {
        return Err(io::Error::other(format!(
            "not a user-owned socket: {}",
            path.display()
        )));
    }
    Ok(m)
}

fn peer(s: &UnixStream) -> io::Result<libc::ucred> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: live descriptor plus a buffer and length of the documented Linux ucred type.
    let rc = unsafe {
        libc::getsockopt(
            s.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if len as usize != std::mem::size_of::<libc::ucred>() {
        return Err(io::Error::other("unexpected Unix peer credential size"));
    }
    Ok(cred)
}

fn pinned_connect(path: &Path, pid: u32) -> Outcome<UnixStream> {
    socket_meta(path)?;
    let conn = UnixStream::connect(path)?;
    let who = peer(&conn)?;
    if who.uid != uid() || u32::try_from(who.pid).ok() != Some(pid) {
        return Err(format!("unexpected peer on {}", path.display()).into());
    }
    Ok(conn)
}

struct Session {
    root: PathBuf,
    runtime: PathBuf,
    wayland: PathBuf,
    hypr: PathBuf,
    public: PathBuf,
    display: String,
    hypr_pid: u32,
}

impl Session {
    fn read() -> Outcome<Self> {
        if env::var_os("WAYLAND_SOCKET").is_some() {
            return Err("inherited Wayland descriptor is not supported".into());
        }
        let runtime = PathBuf::from(env::var("XDG_RUNTIME_DIR")?);
        if !runtime.is_absolute() {
            return Err("XDG_RUNTIME_DIR must be absolute".into());
        }
        protected_dir(&runtime)?;
        let root = PathBuf::from(env::var("RSHELL_LIVE_SLEEP_DIR")?);
        if root.parent() != Some(runtime.as_path())
            || !root.file_name().and_then(|v| v.to_str()).is_some_and(|v| {
                v.starts_with("rshell-live-sleep-") && v.len() > "rshell-live-sleep-".len()
            })
        {
            return Err("live directory must be a private direct runtime child".into());
        }
        protected_dir(&root)?;
        if fs::symlink_metadata(&root)?.mode() & 0o777 != 0o700 {
            return Err("live directory must have mode 0700".into());
        }
        let display = env::var("WAYLAND_DISPLAY")?;
        if !display
            .strip_prefix("wayland-")
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
        {
            return Err("expected a single Wayland socket basename".into());
        }
        let signature = env::var("HYPRLAND_INSTANCE_SIGNATURE")?;
        if signature.is_empty()
            || signature.len() > 128
            || signature == "."
            || signature == ".."
            || signature.contains('/')
            || signature.contains('\0')
        {
            return Err("invalid Hyprland signature".into());
        }
        let hypr = runtime.join("hypr");
        let hm = fs::symlink_metadata(&hypr)?;
        if !hm.is_dir() || hm.uid() != uid() || hm.mode() & 0o022 != 0 {
            return Err("unsafe Hyprland namespace directory".into());
        }
        let hypr = hypr.join(signature);
        let hm = fs::symlink_metadata(&hypr)?;
        if !hm.is_dir() || hm.uid() != uid() || hm.mode() & 0o022 != 0 {
            return Err("unsafe Hyprland instance directory".into());
        }
        let hypr = hypr.join(".socket.sock");
        let hypr_pid = env::var("RSHELL_LIVE_SLEEP_HYPRLAND_PID")?.parse::<u32>()?;
        if hypr_pid <= 1 || hypr_pid > i32::MAX as u32 {
            return Err("invalid expected Hyprland PID".into());
        }
        let wayland = runtime.join(&display);
        let public = runtime.join(format!("rshell-start-menu-{display}.sock"));
        Ok(Self {
            root,
            runtime,
            wayland,
            hypr,
            public,
            display,
            hypr_pid,
        })
    }

    fn verify_peers(&self) -> Outcome<UnixStream> {
        drop(pinned_connect(&self.hypr, self.hypr_pid)?);
        pinned_connect(&self.wayland, self.hypr_pid)
    }
}

fn publish(root: &Path, word: &str) -> Outcome<()> {
    let temp = root.join(format!(".health-{}", std::process::id()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temp)?;
    let result = (|| -> io::Result<()> {
        writeln!(file, "{word}")?;
        drop(file);
        fs::rename(&temp, root.join("health"))
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result?;
    Ok(())
}

struct Public {
    listener: UnixListener,
    path: PathBuf,
    inode: (u64, u64),
    _lock: File,
}

fn lock_public(path: &Path) -> Outcome<File> {
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path.with_extension("lock"))?;
    let meta = lock.metadata()?;
    if !meta.is_file() || meta.uid() != uid() {
        return Err("unsafe public daemon lock".into());
    }
    // SAFETY: descriptor is owned here for the lifetime of the public daemon.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(lock)
}

impl Public {
    fn bind(path: &Path) -> Outcome<Self> {
        let lock = lock_public(path)?;
        match socket_meta(path) {
            Ok(_) => match UnixStream::connect(path) {
                Ok(_) => return Err("a public RSHELL server is still accepting clients".into()),
                Err(err) if err.kind() == io::ErrorKind::ConnectionRefused => {
                    fs::remove_file(path)?
                }
                Err(err) => return Err(err.into()),
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        let listener = UnixListener::bind(path).map_err(|e| {
            io::Error::new(e.kind(), format!("bind public {}: {e}", path.display()))
        })?;
        let m = socket_meta(path)?;
        let this = Self {
            listener,
            path: path.into(),
            inode: (m.dev(), m.ino()),
            _lock: lock,
        };
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        this.listener.set_nonblocking(true)?;
        Ok(this)
    }
}

impl Drop for Public {
    fn drop(&mut self) {
        if socket_meta(&self.path).is_ok_and(|m| (m.dev(), m.ino()) == self.inode) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PublicCommand {
    Toggle,
    Show,
    Peek,
    Hide,
    Reload,
    Quit,
}

impl PublicCommand {
    fn parse(line: &[u8]) -> Option<Self> {
        match std::str::from_utf8(line).ok()?.trim() {
            "toggle" => Some(Self::Toggle),
            "show" => Some(Self::Show),
            "peek" => Some(Self::Peek),
            "hide" => Some(Self::Hide),
            "reload" => Some(Self::Reload),
            "quit" => Some(Self::Quit),
            _ => None,
        }
    }
    fn wakes(self) -> bool {
        matches!(self, Self::Toggle | Self::Show | Self::Peek)
    }
    fn wire(self) -> &'static str {
        match self {
            Self::Toggle => "toggle",
            Self::Show => "show",
            Self::Peek => "peek",
            Self::Hide => "hide",
            Self::Reload => "reload",
            Self::Quit => "quit",
        }
    }
}

struct PublicClient {
    socket: UnixStream,
    input: Vec<u8>,
    deadline: Instant,
}

impl PublicClient {
    fn accept(public: &Public) -> Option<Self> {
        let (socket, _) = public.listener.accept().ok()?;
        if peer(&socket).ok()?.uid != uid() || socket.set_nonblocking(true).is_err() {
            return None;
        }
        Some(Self {
            socket,
            input: Vec::new(),
            deadline: Instant::now() + CLIENT_TIMEOUT,
        })
    }

    fn read(&mut self) -> Option<Option<PublicCommand>> {
        let mut bytes = [0; PUBLIC_LINE];
        match self.socket.read(&mut bytes) {
            Ok(0) => Some(None),
            Ok(n) => {
                let piece = &bytes[..n];
                let end = piece.iter().position(|byte| *byte == b'\n');
                self.input.extend_from_slice(&piece[..end.unwrap_or(n)]);
                if self.input.len() >= PUBLIC_LINE {
                    return Some(None);
                }
                end.map(|_| PublicCommand::parse(&self.input))
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => None,
            Err(_) => Some(None),
        }
    }
}

#[derive(Clone, Copy)]
enum WorkerState {
    Starting(Instant),
    Ready,
    Sleeping(Option<Instant>),
    Quitting(Instant),
}

#[derive(Clone, Copy)]
enum Launch {
    Queued,
    Edge,
    Speculative(Instant),
    Initial(PublicCommand),
}

struct Worker {
    child: Child,
    state: WorkerState,
    idle_since: Option<Instant>,
    launch: Launch,
}

impl Worker {
    fn spawn(s: &Session, binary: &Path, launch: Launch) -> Outcome<Self> {
        drop(s.verify_peers()?);
        for name in ["state", "sleep-refused", "initial-intent", "worker.sock"] {
            let p = s.root.join(name);
            match fs::symlink_metadata(&p) {
                Ok(m) if name != "worker.sock" && m.is_file() && m.uid() == uid() => {
                    fs::remove_file(p)?
                }
                Ok(_) if name == "worker.sock" => {
                    socket_meta(&p)?;
                    match UnixStream::connect(&p) {
                        Ok(_) => {
                            return Err("stale worker path is occupied by a live listener".into());
                        }
                        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
                            fs::remove_file(p)?
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
                Ok(_) => return Err("unexpected state file type".into()),
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }
        let mut command = Command::new(binary);
        command
            .arg("daemon")
            .env("XDG_RUNTIME_DIR", &s.runtime)
            .env("WAYLAND_DISPLAY", &s.display)
            .env("RSHELL_LIVE_SLEEP_DIR", &s.root)
            .env(
                "RSHELL_LIVE_SLEEP_SUPERVISOR_PID",
                std::process::id().to_string(),
            )
            .env("RSHELL_LIVE_SLEEP_HYPRLAND_PID", s.hypr_pid.to_string())
            .env_remove("WAYLAND_SOCKET")
            .env_remove("START_MENU_NO_BAR")
            .env_remove("START_MENU_PREVIEW")
            .env_remove("RSHELL_EXPERIMENT_PREPARED_LAUNCHER")
            .env_remove("RSHELL_LIVE_SLEEP_INITIAL_INTENT")
            .env_remove("RSHELL_LIVE_SLEEP_SPECULATIVE");
        match launch {
            Launch::Initial(initial) => {
                command.env("RSHELL_LIVE_SLEEP_INITIAL_INTENT", initial.wire());
            }
            Launch::Speculative(_) => {
                command.env("RSHELL_LIVE_SLEEP_SPECULATIVE", "1");
            }
            Launch::Queued | Launch::Edge => {}
        }
        let parent = std::process::id() as libc::pid_t;
        // SAFETY: this pre-exec hook calls only async-signal-safe Linux libc functions.
        // On unexpected listener death only its own renderer gets SIGTERM.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(
                    libc::PR_SET_PDEATHSIG,
                    libc::SIGTERM as libc::c_ulong,
                    0 as libc::c_ulong,
                    0 as libc::c_ulong,
                    0 as libc::c_ulong,
                ) < 0
                {
                    return Err(io::Error::last_os_error());
                }
                if libc::getppid() != parent {
                    return Err(io::Error::from_raw_os_error(libc::ECHILD));
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        Ok(Self {
            child,
            state: WorkerState::Starting(Instant::now() + STARTUP),
            idle_since: None,
            launch,
        })
    }

    fn command(&self, s: &Session, word: &str) -> Outcome<()> {
        let mut stream = pinned_connect(&s.root.join("worker.sock"), self.child.id())?;
        // Receiving ok acknowledges enqueue, never the requested transition.
        stream.set_read_timeout(Some(Duration::from_millis(500)))?;
        stream.set_write_timeout(Some(Duration::from_millis(500)))?;
        writeln!(stream, "{word}")?;
        let mut ack = [0; 3];
        stream.read_exact(&mut ack)?;
        if &ack != b"ok\n" {
            return Err(format!("unexpected worker ACK for {word}").into());
        }
        Ok(())
    }

    fn refused(s: &Session) -> Outcome<bool> {
        let marker = s.root.join("sleep-refused");
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(marker)
        {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        let m = file.metadata()?;
        if !m.is_file() || m.uid() != uid() || m.mode() & 0o022 != 0 || m.len() != 8 {
            return Err("unsafe worker refusal marker".into());
        }
        let mut bytes = Vec::new();
        file.take(9).read_to_end(&mut bytes)?;
        if bytes != b"refused\n" {
            return Err("invalid worker refusal record".into());
        }
        Ok(true)
    }

    fn request_sleep(&mut self, s: &Session, now: Instant) -> Outcome<()> {
        if Self::refused(s)? {
            fs::remove_file(s.root.join("sleep-refused"))?;
        }
        self.command(s, "sleep-if-idle")?;
        self.state = WorkerState::Sleeping(Some(now + STOP));
        Ok(())
    }

    fn verify_initial(s: &Session, initial: PublicCommand) -> Outcome<()> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(s.root.join("initial-intent"))?;
        let meta = file.metadata()?;
        let expected = format!("{}\n", initial.wire());
        if !meta.is_file()
            || meta.uid() != uid()
            || meta.mode() & 0o077 != 0
            || meta.len() != expected.len() as u64
        {
            return Err("unsafe or unexpected initial-intent marker".into());
        }
        let mut bytes = Vec::new();
        file.take(8).read_to_end(&mut bytes)?;
        if bytes != expected.as_bytes() {
            return Err("unexpected initial worker intent".into());
        }
        Ok(())
    }

    fn readiness(s: &Session) -> Outcome<Option<bool>> {
        let path = s.root.join("state");
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let m = file.metadata()?;
        if !m.is_file() || m.uid() != uid() || m.mode() & 0o022 != 0 || m.len() > 32 {
            return Err("unsafe worker readiness file".into());
        }
        let mut buf = Vec::new();
        file.take(33).read_to_end(&mut buf)?;
        match buf.as_slice() {
            b"ready-idle\n" => Ok(Some(true)),
            b"ready-active\n" => Ok(Some(false)),
            _ => Err("invalid worker readiness record".into()),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn check_failure(edges: &mut Edges) -> Outcome<()> {
    if let Some(message) = edges.failure.take() {
        return Err(message.into());
    }
    Ok(())
}

fn check_live(s: &Session) -> Outcome<()> {
    // No lock, binding, surface, input object, or process is created.
    let conn = Connection::from_socket(s.verify_peers()?)?;
    let (registry, _queue) = registry_queue_init::<Edges>(&conn)?;
    let globals = registry.contents().clone_list();
    for interface in [
        "wl_output",
        "wl_seat",
        "wl_shm",
        "wl_compositor",
        "zwlr_layer_shell_v1",
    ] {
        if globals.iter().filter(|g| g.interface == interface).count() != 1 {
            return Err(format!("expected exactly one {interface} global").into());
        }
    }
    Ok(())
}

fn service(s: &Session, binary: &Path, policy: Policy, trace: Trace) -> Outcome<()> {
    let conn = Connection::from_socket(s.verify_peers()?)?;
    let (registry, mut queue) = registry_queue_init::<Edges>(&conn)?;
    let qh = queue.handle();
    let globals = registry.contents().clone_list();
    let wanted = |interface: &str| globals.iter().filter(|g| g.interface == interface).count();
    if wanted("wl_output") != 1 || wanted("wl_seat") != 1 {
        return Err("temporary mode requires exactly one output and one seat".into());
    }
    let layer_shell: shell::ZwlrLayerShellV1 = registry.bind(&qh, 1..=4, ())?;
    let known = globals
        .iter()
        .filter(|g| {
            matches!(
                g.interface.as_str(),
                "wl_output" | "wl_seat" | "wl_compositor" | "wl_shm" | "zwlr_layer_shell_v1"
            )
        })
        .map(|g| g.name)
        .collect();
    let mut state = Edges {
        compositor: registry.bind(&qh, 1..=5, ())?,
        shm: registry.bind(&qh, 1..=1, ())?,
        dir: s.root.clone(),
        strips: HashMap::new(),
        pointers: HashMap::new(),
        hovering: HashSet::new(),
        enabled: true,
        entered: None,
        trace,
        failure: None,
        known,
    };
    let mut seats = Vec::<wl_seat::WlSeat>::new();
    for g in globals {
        if g.interface == "wl_output" {
            let output: wl_output::WlOutput =
                registry.registry().bind(g.name, g.version.min(4), &qh, ());
            let surface = state.compositor.create_surface(&qh, ());
            let role = layer_shell.get_layer_surface(
                &surface,
                Some(&output),
                shell::Layer::Overlay,
                "rshell-edge-live".into(),
                &qh,
                g.name,
            );
            role.set_anchor(layer::Anchor::Left | layer::Anchor::Right | layer::Anchor::Bottom);
            role.set_size(0, EDGE);
            role.set_exclusive_zone(-1);
            role.set_keyboard_interactivity(layer::KeyboardInteractivity::None);
            surface.commit();
            state.strips.insert(
                g.name,
                Strip {
                    surface,
                    _role: role,
                    _output: output,
                    buffer: None,
                },
            );
        } else if g.interface == "wl_seat" {
            seats.push(registry.registry().bind(g.name, g.version.min(7), &qh, ()));
        }
    }
    queue.roundtrip(&mut state)?;
    queue.roundtrip(&mut state)?;
    check_failure(&mut state)?;
    if state.strips.values().any(|strip| strip.buffer.is_none()) || state.pointers.is_empty() {
        return Err("edge or pointer did not configure".into());
    }
    let public = Public::bind(&s.public)?;
    publish(&s.root, "off")?;
    trace.event("off");
    let mut worker = None::<Worker>;
    let mut backlog = VecDeque::<PublicCommand>::new();
    let mut clients = Vec::<PublicClient>::new();
    let mut quit = false;
    loop {
        queue.dispatch_pending(&mut state)?;
        check_failure(&mut state)?;
        let now = Instant::now();
        if let Some(Launch::Speculative(for_enter)) = worker.as_ref().map(|w| w.launch) {
            let next_launch = if quit {
                Preparation::Cancel
            } else {
                policy.preparation(
                    for_enter,
                    state.entered,
                    backlog.iter().any(|cmd| cmd.wakes()),
                    now,
                )
            };
            match next_launch {
                Preparation::Wait => {}
                Preparation::Cancel => {
                    // This guarded worker has not received a user action and
                    // cannot have exposed/activated UI yet. Reap only our child.
                    drop(worker.take());
                    publish(&s.root, "off")?;
                    trace.event("cancel");
                    trace.event("off");
                }
                Preparation::CommitEdge | Preparation::CommitIpc => {
                    let chosen = if next_launch == Preparation::CommitEdge {
                        Launch::Edge
                    } else {
                        Launch::Queued
                    };
                    worker.as_mut().expect("preparing worker").launch = chosen;
                    state.entered = None;
                    trace.event("intent");
                }
            }
        }
        if let Some(active) = &mut worker {
            if let Some(exit) = active.child.try_wait()? {
                if !exit.success()
                    || !matches!(
                        active.state,
                        WorkerState::Sleeping(_) | WorkerState::Quitting(_)
                    )
                {
                    return Err(format!("unexpected worker exit {exit}").into());
                }
                worker = None;
                if quit {
                    return Ok(());
                }
                state.set_enabled(true, &qh);
                publish(&s.root, "off")?;
                trace.event("off");
            } else if quit && matches!(active.state, WorkerState::Ready | WorkerState::Sleeping(_))
            {
                active.command(s, "quit")?;
                active.state = WorkerState::Quitting(now + STOP);
            } else {
                match active.state {
                    WorkerState::Starting(deadline) => {
                        if !matches!(active.launch, Launch::Speculative(_))
                            && Worker::readiness(s)?.is_some()
                        {
                            match active.launch {
                                Launch::Initial(initial) => {
                                    Worker::verify_initial(s, initial)?;
                                    drop(pinned_connect(
                                        &s.root.join("worker.sock"),
                                        active.child.id(),
                                    )?);
                                }
                                Launch::Queued | Launch::Edge if !quit => {
                                    if let Some(command) = backlog.pop_front() {
                                        active.command(s, command.wire())?;
                                    } else if matches!(active.launch, Launch::Edge) {
                                        active.command(s, "peek")?;
                                    }
                                }
                                _ => {}
                            }
                            state.set_enabled(false, &qh);
                            active.state = WorkerState::Ready;
                            trace.event("initial_ready");
                        } else if now >= deadline {
                            return Err("worker readiness timeout".into());
                        }
                    }
                    WorkerState::Ready => {
                        if let Some(command) = backlog.pop_front() {
                            active.command(s, command.wire())?;
                            active.idle_since = None;
                        } else if policy.mode != Mode::Hot && Worker::readiness(s)? == Some(true) {
                            if now.duration_since(*active.idle_since.get_or_insert(now)) >= IDLE {
                                active.request_sleep(s, now)?;
                            }
                        } else {
                            active.idle_since = None;
                        }
                    }
                    WorkerState::Sleeping(deadline) => {
                        if Worker::refused(s)? {
                            active.state = WorkerState::Ready;
                            active.idle_since = None;
                        } else if deadline.is_some_and(|at| now >= at) {
                            // Unknown outcome is not a refusal. Do not kill or
                            // send queued wake commands behind the pending sleep.
                            eprintln!(
                                "rshell-live-sleeper: sleep outcome pending; leaving worker live"
                            );
                            active.state = WorkerState::Sleeping(None);
                        }
                    }
                    WorkerState::Quitting(deadline) if now >= deadline => {
                        return Err("worker quit timeout".into());
                    }
                    WorkerState::Quitting(_) => {}
                }
            }
        }
        if worker.is_none() {
            if quit {
                return Ok(());
            }
            let input = backlog.iter().position(|cmd| cmd.wakes());
            let edge = policy.edge_launch(state.entered, now);
            let launch = if let Some(index) = input {
                Some(if policy.mode == Mode::Direct {
                    Launch::Initial(backlog.remove(index).expect("known first wake"))
                } else {
                    Launch::Queued
                })
            } else {
                match (edge, state.entered) {
                    (Some(EdgeLaunch::Commit), _) => Some(if policy.mode == Mode::Direct {
                        Launch::Initial(PublicCommand::Peek)
                    } else {
                        Launch::Edge
                    }),
                    (Some(EdgeLaunch::Prepare), Some(enter)) => Some(Launch::Speculative(enter)),
                    _ => None,
                }
            };
            if let Some(launch) = launch {
                if !matches!(launch, Launch::Speculative(_)) {
                    state.entered = None;
                    trace.event("intent");
                }
                publish(&s.root, "wake")?;
                worker = Some(Worker::spawn(s, binary, launch)?);
                trace.event("spawn");
            } else {
                backlog.clear();
            }
        }
        if matches!(worker.as_ref().map(|w| w.state), Some(WorkerState::Ready))
            && !backlog.is_empty()
        {
            continue;
        }
        let flush_waiting = match conn.flush() {
            Ok(()) => false,
            Err(err) if would_block(&err) => true,
            Err(err) => return Err(err.into()),
        };
        let Some(read) = queue.prepare_read() else {
            continue;
        };
        let mut fds = Vec::with_capacity(clients.len() + 2);
        fds.push(libc::pollfd {
            fd: read.connection_fd().as_raw_fd(),
            events: libc::POLLIN | if flush_waiting { libc::POLLOUT } else { 0 },
            revents: 0,
        });
        fds.push(libc::pollfd {
            fd: public.listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        fds.extend(clients.iter().map(|c| libc::pollfd {
            fd: c.socket.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }));
        let preparing = matches!(
            worker.as_ref().map(|w| w.launch),
            Some(Launch::Speculative(_))
        );
        let edge_alarm = if worker.is_none() || preparing {
            policy.next_edge(state.entered, preparing)
        } else {
            None
        };
        let next = clients.iter().map(|c| c.deadline).chain(edge_alarm).min();
        let clock =
            next.map(|t| t.saturating_duration_since(Instant::now()).as_millis() as i32 + 1);
        let worker_timeout = worker.as_ref().map(|w| {
            if matches!(w.state, WorkerState::Starting(_)) {
                10
            } else {
                POLL_ACTIVE_MS
            }
        });
        let timeout = match (worker_timeout, clock) {
            (Some(poll), Some(t)) => t.min(poll),
            (Some(poll), None) => poll,
            (None, Some(t)) => t,
            (None, None) => -1, // Off means no timer polling whatsoever.
        };
        // SAFETY: fds contains exactly the initialized descriptors counted here.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if n < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error.into());
        }
        let errors = libc::POLLHUP | libc::POLLERR | libc::POLLNVAL;
        if fds[0].revents & errors != 0 || fds[1].revents & errors != 0 {
            return Err("Wayland or public listener disconnected".into());
        }
        if fds[0].revents & libc::POLLIN != 0 {
            if let Err(err) = read.read()
                && !would_block(&err)
            {
                return Err(err.into());
            }
        } else {
            drop(read);
        }
        for (i, mut client) in std::mem::take(&mut clients).into_iter().enumerate() {
            let revents = fds[i + 2].revents;
            let response = if revents & libc::POLLIN != 0 {
                client.read()
            } else {
                None
            };
            if let Some(command) = response {
                if let Some(command) = command {
                    if command == PublicCommand::Quit {
                        backlog.clear();
                        quit = true;
                        let _ = client.socket.write_all(b"ok\n");
                    } else if !quit && backlog.len() < COMMAND_LIMIT {
                        // Off hide/reload are compatible ACK/no-op; once a wake is
                        // queued, retain order for any subsequent hide/reload.
                        if (worker.is_some() || !backlog.is_empty()) || command.wakes() {
                            backlog.push_back(command);
                        }
                        let _ = client.socket.write_all(b"ok\n");
                    }
                }
            } else if revents & errors == 0 && Instant::now() < client.deadline {
                clients.push(client);
            }
        }
        if fds[1].revents & libc::POLLIN != 0 {
            if clients.len() < PUBLIC_CLIENTS {
                if let Some(client) = PublicClient::accept(&public) {
                    clients.push(client);
                }
            } else {
                let _ = public.listener.accept();
            }
        }
    }
}

fn main() {
    let setup = (|| -> Outcome<(Session, Option<PathBuf>)> {
        let mut args = env::args_os().skip(1);
        let mode = args
            .next()
            .ok_or("usage: rshell-live-sleeper --check-live|ABSOLUTE_WORKER")?;
        if args.next().is_some() {
            return Err("only a single mode or worker path is accepted".into());
        }
        let session = Session::read()?;
        if mode == "--check-live" {
            return Ok((session, None));
        }
        let binary = PathBuf::from(mode);
        if !binary.is_absolute() {
            return Err("only an absolute worker path is accepted".into());
        }
        let binary = binary.canonicalize()?;
        let meta = fs::metadata(&binary)?;
        if !meta.is_file() || meta.mode() & 0o111 == 0 || meta.mode() & 0o022 != 0 {
            return Err("worker must be an executable not writable by other users".into());
        }
        Ok((session, Some(binary)))
    })();
    match setup {
        Ok((session, Some(binary))) => {
            let policy = Policy::parse(
                env::var("RSHELL_LIVE_SLEEP_POLICY").ok().as_deref(),
                env::var("RSHELL_LIVE_SLEEP_DWELL_MS").ok().as_deref(),
            );
            let trace = Trace(env::var("RSHELL_LIVE_SLEEP_TRACE").as_deref() == Ok("1"));
            if let Err(err) = policy
                .map_err(Into::into)
                .and_then(|p| service(&session, &binary, p, trace))
            {
                let _ = publish(&session.root, "failure");
                eprintln!("rshell-live-sleeper: {err}");
                std::process::exit(1);
            }
        }
        Ok((session, None)) => match check_live(&session) {
            Ok(()) => println!("ok"),
            Err(err) => {
                eprintln!("rshell-live-sleeper: {err}");
                std::process::exit(2);
            }
        },
        Err(err) => {
            eprintln!("rshell-live-sleeper: {err}");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Temp {
            static N: AtomicU32 = AtomicU32::new(0);
            let dir = Path::new("/tmp").join(format!(
                "rshell-listener-test-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
            Temp(dir)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn private_sleep_command_is_not_public() {
        assert!(PublicCommand::parse(b"sleep-if-idle\n").is_none());
        assert_eq!(
            PublicCommand::parse(b" \ttoggle\n").unwrap().wire(),
            "toggle"
        );
        assert!(!PublicCommand::parse(b"reload").unwrap().wakes());
    }

    #[test]
    fn flock_excludes_other_owner_and_persists_after_release() {
        let temp = Temp::new();
        let path = temp.0.join("rshell-start-menu-wayland-9.sock");
        let first = lock_public(&path).unwrap();
        assert!(lock_public(&path).is_err());
        drop(first);
        assert!(path.with_extension("lock").is_file());
        drop(lock_public(&path).unwrap());
    }

    #[test]
    #[ignore = "requires Unix socket bind; run explicitly outside restricted cloud environments"]
    fn public_lock_excludes_and_outlives_socket() {
        let temp = Temp::new();
        let path = temp.0.join("rshell-start-menu-wayland-9.sock");
        let first = Public::bind(&path).unwrap();
        assert!(Public::bind(&path).is_err());
        assert!(pinned_connect(&path, std::process::id()).is_ok());
        assert!(pinned_connect(&path, std::process::id() + 1).is_err());
        drop(first);
        assert!(path.with_extension("lock").is_file() && !path.exists());
        drop(Public::bind(&path).unwrap());
    }

    #[test]
    fn health_replaces_record_atomically() {
        let temp = Temp::new();
        publish(&temp.0, "wake").unwrap();
        publish(&temp.0, "off").unwrap();
        assert_eq!(fs::read(temp.0.join("health")).unwrap(), b"off\n");
    }
}
