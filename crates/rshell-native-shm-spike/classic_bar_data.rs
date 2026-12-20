//! Event-driven, authenticated Hyprland data for the native Classic bar.
#![allow(dead_code)]

use crate::classic_notifications::{Noctalia, NotificationState};
use crate::{hypr, live_native::Session};
use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const TIMEOUT: Duration = Duration::from_secs(2);
const MAX_REPLY: usize = 8 * 1024 * 1024;
const MAX_EVENT: usize = 128 * 1024;
const MAX_CONFIG: u64 = 256 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LivePreview {
    #[default]
    Auto,
    Always,
    Never,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BarSettings {
    pub autohide: bool,
    pub opacity: f32,
    pub seconds: bool,
    pub tray_hidden: Vec<String>,
    pub offscreen_preview: bool,
    pub live_preview: LivePreview,
}

impl Default for BarSettings {
    fn default() -> Self {
        Self {
            autohide: false,
            opacity: 0.78,
            seconds: false,
            tray_hidden: Vec::new(),
            offscreen_preview: false,
            live_preview: LivePreview::Auto,
        }
    }
}

impl BarSettings {
    pub fn from_json(v: &serde_json::Value) -> Self {
        let d = Self::default();
        Self {
            autohide: v
                .get("autohide")
                .and_then(|v| v.as_bool())
                .unwrap_or(d.autohide),
            opacity: v
                .get("opacity")
                .and_then(|v| v.as_f64())
                .map(|x| (x as f32).clamp(0.4, 1.0))
                .unwrap_or(d.opacity),
            seconds: v
                .get("seconds")
                .and_then(|v| v.as_bool())
                .unwrap_or(d.seconds),
            tray_hidden: v
                .get("tray_hidden")
                .and_then(|v| v.as_array())
                .map(|ids| {
                    ids.iter()
                        .filter_map(|id| id.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
            offscreen_preview: v
                .get("offscreen_preview")
                .and_then(|v| v.as_bool())
                .unwrap_or(d.offscreen_preview),
            live_preview: match v.get("live_preview").and_then(|v| v.as_str()) {
                Some("always") => LivePreview::Always,
                Some("never") => LivePreview::Never,
                _ => LivePreview::Auto,
            },
        }
    }

    pub fn from_config_home(home: &Path) -> Self {
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(home.join("rshell/bar.json"))
            .ok()
            .and_then(|f| {
                if !f.metadata().ok()?.is_file() {
                    return None;
                }
                let mut bytes = Vec::new();
                f.take(MAX_CONFIG + 1).read_to_end(&mut bytes).ok()?;
                if bytes.len() as u64 > MAX_CONFIG {
                    return None;
                }
                serde_json::from_slice(&bytes).ok()
            })
            .map_or_else(Self::default, |v| Self::from_json(&v))
    }

    pub fn live() -> Self {
        let path = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
        path.as_deref()
            .map_or_else(Self::default, Self::from_config_home)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Clock {
    pub time: String,
    pub date: String,
    pub long_date: String,
}

impl Clock {
    pub fn now(seconds: bool) -> Self {
        // SAFETY: localtime_r writes into our initialized local buffer.
        let tm = unsafe {
            let time = libc::time(std::ptr::null_mut());
            let mut tm: libc::tm = std::mem::zeroed();
            libc::localtime_r(&time, &mut tm);
            tm
        };
        let day =
            ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"][tm.tm_wday.clamp(0, 6) as usize];
        let month = [
            "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
        ][tm.tm_mon.clamp(0, 11) as usize];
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

    /// The caller sets this deadline only while the bar is visible.
    pub fn until_next(seconds: bool) -> Duration {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let period = if seconds { 1000 } else { 60_000 };
        Duration::from_millis(period - (now.as_millis() % period as u128) as u64 + 15)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct BarSnapshot {
    /// False until the first full authenticated snapshot and again after disconnect.
    pub connected: bool,
    pub hypr: hypr::Snapshot,
    pub urgent: BTreeSet<String>,
    pub notifications: NotificationState,
}

impl BarSnapshot {
    pub fn output_info(&self, wl_output_name: &str) -> Option<OutputInfo<'_>> {
        let monitor = self
            .hypr
            .monitors
            .iter()
            .find(|m| m.name == wl_output_name)?;
        let scale = if monitor.scale.is_finite() && monitor.scale > 0. {
            monitor.scale
        } else {
            1.
        };
        Some(OutputInfo {
            monitor,
            logical_bounds: [
                monitor.x as f32,
                monitor.y as f32,
                monitor.width as f32 / scale,
                monitor.height as f32 / scale,
            ],
        })
    }

    pub fn current_layout(&self) -> String {
        hypr::keymap_label(&self.hypr.keymap)
    }
    pub fn layout_codes(&self) -> impl Iterator<Item = String> + '_ {
        self.hypr
            .layouts
            .iter()
            .map(|code| hypr::layout_code_label(code))
    }
}

pub(crate) struct OutputInfo<'a> {
    pub monitor: &'a hypr::Monitor,
    /// Global logical x/y, then untransformed reported physical width/height divided by scale.
    pub logical_bounds: [f32; 4],
}

impl OutputInfo<'_> {
    pub fn workspaces(&self, snap: &BarSnapshot) -> Vec<i64> {
        let mut ids: Vec<_> = snap
            .hypr
            .workspaces
            .iter()
            .filter(|w| w.monitor == self.monitor.name)
            .map(|w| w.id)
            .collect();
        if self.monitor.active_workspace.id > 0 {
            ids.push(self.monitor.active_workspace.id);
        }
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    pub fn tasks<'a>(&self, snap: &'a BarSnapshot) -> impl Iterator<Item = &'a hypr::Client> {
        let id = self.monitor.id;
        let workspace = self.monitor.active_workspace.id;
        snap.hypr
            .clients
            .iter()
            .filter(move |c| c.monitor == id && c.workspace.id == workspace)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum BarAction {
    Workspace(i64),
    Focus(String),
    Close(String),
    NextLayout,
    OpenNotifications,
    ToggleDnd,
}

fn valid_address(s: &str) -> bool {
    s.strip_prefix("0x")
        .is_some_and(|s| !s.is_empty() && s.len() <= 16 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn action_command(action: &BarAction, snap: &BarSnapshot) -> Option<String> {
    if !snap.connected {
        return None;
    }
    match action {
        BarAction::Workspace(id)
            if *id > 0
                && (snap.hypr.workspaces.iter().any(|w| w.id == *id)
                    || snap
                        .hypr
                        .monitors
                        .iter()
                        .any(|m| m.active_workspace.id == *id)) =>
        {
            Some(format!("dispatch hl.dsp.focus({{workspace = {id}}})"))
        }
        BarAction::Focus(addr) | BarAction::Close(addr)
            if valid_address(addr) && snap.hypr.clients.iter().any(|c| c.address == *addr) =>
        {
            let function = if matches!(action, BarAction::Focus(_)) {
                "focus"
            } else {
                "window.close"
            };
            Some(format!(
                "dispatch hl.dsp.{function}({{window = \"address:{addr}\"}})"
            ))
        }
        BarAction::NextLayout => Some("switchxkblayout all next".into()),
        _ => None,
    }
}

struct Endpoint {
    instance: PathBuf,
    uid: u32,
    pid: i32,
}

fn owner_dir(path: &Path, uid: u32, exact_private: bool) -> io::Result<()> {
    let m = fs::symlink_metadata(path)?;
    if !m.is_dir()
        || m.uid() != uid
        || m.mode() & 0o022 != 0
        || (exact_private && m.mode() & 0o7777 != 0o700)
        || path.canonicalize()? != path
    {
        return Err(io::Error::other("invalid compositor IPC directory"));
    }
    Ok(())
}

fn signature_ok(sig: &str, lab: bool) -> bool {
    if lab
        && !sig.strip_prefix("agent-fake-").is_some_and(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        })
    {
        return false;
    }
    !sig.is_empty()
        && sig.len() <= 96
        && sig != "."
        && sig != ".."
        && sig
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

impl Endpoint {
    fn new(runtime: &Path, pid: i32, lab: bool) -> io::Result<Self> {
        // SAFETY: caller credential queries take no pointers.
        let (uid, euid) = unsafe { (libc::getuid(), libc::geteuid()) };
        if pid <= 1 || uid == 0 || uid != euid {
            return Err(io::Error::other("invalid compositor identity"));
        }
        let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").unwrap_or_default();
        if !signature_ok(&sig, lab) {
            return Err(io::Error::other("invalid compositor signature"));
        }
        owner_dir(runtime, uid, true)?;
        let hypr = runtime.join("hypr");
        owner_dir(&hypr, uid, false)?;
        let instance = hypr.join(sig);
        owner_dir(&instance, uid, false)?;
        Ok(Self { instance, uid, pid })
    }

    fn connect(&self, basename: &str) -> io::Result<UnixStream> {
        owner_dir(&self.instance, self.uid, false)?;
        let path = self.instance.join(basename);
        let m = fs::symlink_metadata(&path)?;
        if !m.file_type().is_socket() || m.uid() != self.uid {
            return Err(io::Error::other("not an owned compositor socket"));
        }
        let stream = UnixStream::connect(path)?;
        let creds = crate::live_native::peer_credentials(&stream)?;
        if creds.uid != self.uid || creds.pid != self.pid {
            return Err(io::Error::other("wrong compositor socket peer"));
        }
        Ok(stream)
    }

    fn request(&self, cmd: &str) -> io::Result<String> {
        let mut stream = self.connect(".socket.sock")?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        stream.write_all(cmd.as_bytes())?;
        let deadline = Instant::now() + TIMEOUT;
        let mut result = Vec::new();
        let mut part = [0; 8192];
        loop {
            let time = deadline.saturating_duration_since(Instant::now());
            if time.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            stream.set_read_timeout(Some(time))?;
            match stream.read(&mut part) {
                Ok(0) => {
                    return String::from_utf8(result)
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e));
                }
                Ok(n) if result.len() + n <= MAX_REPLY => result.extend_from_slice(&part[..n]),
                Ok(_) => return Err(io::Error::other("oversized compositor reply")),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }
}

#[derive(Default)]
struct PublishedBarData {
    snapshot: Arc<BarSnapshot>,
    task_revision: u64,
}

pub(crate) struct ClassicBarData {
    current: Arc<Mutex<PublishedBarData>>,
    wake: UnixDatagram,
    commands: SyncSender<BarAction>,
    command_wake: UnixDatagram,
    stop: Arc<AtomicBool>,
}

fn datagrams() -> io::Result<(UnixDatagram, UnixDatagram)> {
    let (a, b) = UnixDatagram::pair()?;
    a.set_nonblocking(true)?;
    b.set_nonblocking(true)?;
    Ok((a, b))
}

fn signal(fd: &UnixDatagram) -> io::Result<()> {
    loop {
        match fd.send(&[1]) {
            Ok(_) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

fn drain(fd: &UnixDatagram) -> bool {
    let mut any = false;
    loop {
        match fd.recv(&mut [0; 64]) {
            Ok(_) => any = true,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return any,
        }
    }
}

impl ClassicBarData {
    pub fn live(session: &Session) -> io::Result<Self> {
        // Session::open already checked the trusted installed Wayland executable.
        Self::start(
            Endpoint::new(&session.runtime, session.compositor_pid, false)?,
            false,
        )
    }

    pub fn lab(runtime: &Path, expected_fake_pid: i32) -> io::Result<Self> {
        let lab = std::env::var_os("RSHELL_LAB_DIR")
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::other("missing isolated UI lab"))?;
        // SAFETY: geteuid has no pointers.
        let uid = unsafe { libc::geteuid() };
        owner_dir(&lab, uid, true)?;
        if lab.parent() != Some(Path::new("/tmp"))
            || !lab
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("rs-ui-"))
            || runtime != lab.join("r")
            || std::env::var_os("XDG_RUNTIME_DIR").as_deref() != Some(runtime.as_os_str())
            || std::env::var("HYPRLAND_INSTANCE_SIGNATURE").as_deref() != Ok("agent-fake-ui")
            || std::env::var_os("WAYLAND_SOCKET").is_some()
        {
            return Err(io::Error::other(
                "Classic fake compositor is restricted to the private UI lab",
            ));
        }
        Self::start(Endpoint::new(runtime, expected_fake_pid, true)?, true)
    }

    fn start(endpoint: Endpoint, lab: bool) -> io::Result<Self> {
        // Subscribe first so changes during the first snapshot are not missed.
        let events = endpoint.connect(".socket2.sock")?;
        events.set_nonblocking(true)?;
        let (wake, notify) = datagrams()?;
        let (command_wake, inbox) = datagrams()?;
        let (commands, rx) = mpsc::sync_channel(32);
        let current = Arc::new(Mutex::new(PublishedBarData::default()));
        let out = current.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        std::thread::Builder::new()
            .name("classic-hypr-events".into())
            .spawn(move || {
                worker(
                    endpoint,
                    events,
                    rx,
                    inbox,
                    notify,
                    out,
                    stopped,
                    Noctalia::new(lab),
                );
            })?;
        Ok(Self {
            current,
            wake,
            commands,
            command_wake,
            stop,
        })
    }

    pub fn wake_fd(&self) -> RawFd {
        self.wake.as_raw_fd()
    }
    pub fn drain(&self) -> bool {
        drain(&self.wake)
    }
    pub fn snapshot(&self) -> Arc<BarSnapshot> {
        self.current
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot
            .clone()
    }

    /// Notification-only publications wake the UI but do not invalidate task popups.
    pub fn task_revision(&self) -> u64 {
        self.current
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .task_revision
    }

    pub fn action(&self, action: BarAction) -> io::Result<()> {
        self.commands.try_send(action).map_err(|e| match e {
            TrySendError::Full(_) => io::ErrorKind::WouldBlock,
            TrySendError::Disconnected(_) => io::ErrorKind::NotConnected,
        })?;
        signal(&self.command_wake)
    }
}

impl Drop for ClassicBarData {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = signal(&self.command_wake);
    }
}

fn publish(out: &Mutex<PublishedBarData>, notify: &UnixDatagram, value: &BarSnapshot) {
    let mut slot = out.lock().unwrap_or_else(|e| e.into_inner());
    let previous = slot.snapshot.as_ref();
    let tasks_changed = previous.connected != value.connected
        || previous.hypr != value.hypr
        || previous.urgent != value.urgent;
    if tasks_changed || previous.notifications != value.notifications {
        if tasks_changed {
            slot.task_revision = slot.task_revision.wrapping_add(1);
        }
        slot.snapshot = Arc::new(value.clone());
        drop(slot);
        let _ = signal(notify);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum RefreshKind {
    #[default]
    None,
    Titles,
    Full,
}

/// Compare all tracked fields except the title, including order and membership.
/// Move the Strings out and back: don't allocate or forget newly added fields.
fn same_except_titles(old: &mut [hypr::Client], new: &mut [hypr::Client]) -> bool {
    old.len() == new.len()
        && old.iter_mut().zip(new).all(|(a, b)| {
            if a == b {
                return true;
            }
            let old_title = std::mem::take(&mut a.title);
            let new_title = std::mem::take(&mut b.title);
            let equal = a == b;
            a.title = old_title;
            b.title = new_title;
            equal
        })
}

fn refresh(
    snap: &mut BarSnapshot,
    kind: RefreshKind,
    request: &mut impl FnMut(&str) -> io::Result<String>,
) {
    let candidate = match kind {
        RefreshKind::None => return,
        RefreshKind::Titles if snap.connected => {
            let Some(mut clients) = hypr::Snapshot::read_clients_with(&mut *request) else {
                // In the old full refresh the initial j/clients failure also
                // stopped immediately and kept the last valid snapshot.
                snap.connected = false;
                return;
            };
            // Use the canonical client JSON, not the event's title payload.
            // A title-triggered rule can also change the layout, visibility or
            // fullscreen: finish the ordinary full refresh in that case.
            if same_except_titles(&mut snap.hypr.clients, &mut clients) {
                for (current, new) in snap.hypr.clients.iter_mut().zip(clients) {
                    if current.title != new.title {
                        current.title = new.title;
                    }
                }
                return;
            }
            hypr::Snapshot::read_with_clients(clients, request)
        }
        RefreshKind::Titles | RefreshKind::Full => hypr::Snapshot::read_with(request),
    };
    if let Some(value) = candidate {
        snap.connected = true;
        snap.hypr = value;
        snap.urgent.retain(|address| {
            address != &snap.hypr.active_window
                && snap.hypr.clients.iter().any(|c| &c.address == address)
        });
    } else {
        snap.connected = false;
    }
}

#[derive(Debug, Default)]
struct ToastBurst {
    refresh_dnd: bool,
    opened: u8,
}

fn event_line(line: &[u8], snap: &mut BarSnapshot, toasts: &mut ToastBurst) -> RefreshKind {
    let Ok(line) = std::str::from_utf8(line) else {
        return RefreshKind::None;
    };
    let line = line.trim_end_matches('\r');
    if let Some((addr, _)) = line
        .strip_prefix("windowtitlev2>>")
        .and_then(|v| v.split_once(','))
    {
        let addr = addr.strip_prefix("0x").unwrap_or(addr);
        if !addr.is_empty() && addr.len() <= 16 && addr.bytes().all(|b| b.is_ascii_hexdigit()) {
            return RefreshKind::Titles;
        }
    }
    match hypr::parse_event(line) {
        Some(hypr::Event::Changed) => RefreshKind::Full,
        Some(hypr::Event::Layer { namespace, open }) if namespace.starts_with("noctalia") => {
            toasts.refresh_dnd = true;
            if open && namespace == "noctalia-notification" {
                toasts.opened = toasts.opened.saturating_add(1);
            }
            RefreshKind::None
        }
        Some(hypr::Event::Layout(map)) => {
            snap.hypr.keymap = map;
            RefreshKind::None
        }
        Some(hypr::Event::Urgent(addr)) if valid_address(&addr) => {
            if snap.hypr.clients.iter().any(|c| c.address == addr)
                && addr != snap.hypr.active_window
            {
                snap.urgent.insert(addr);
            }
            RefreshKind::None
        }
        _ => RefreshKind::None,
    }
}

fn collect_events(
    events: &mut UnixStream,
    pending: &mut Vec<u8>,
    snap: &mut BarSnapshot,
) -> io::Result<(RefreshKind, ToastBurst)> {
    let mut kind = RefreshKind::None;
    let mut toasts = ToastBurst::default();
    let mut buf = [0; 8192];
    // Service at most one bounded burst before queued actions get a turn.
    for _ in 0..16 {
        let got = match events.read(&mut buf) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) => return Err(e),
        };
        for part in buf[..got].split_inclusive(|byte| *byte == b'\n') {
            if part.len() + pending.len() > MAX_EVENT {
                return Err(io::Error::other("oversized compositor event"));
            }
            pending.extend_from_slice(part);
            if pending.last() == Some(&b'\n') {
                kind = kind.max(event_line(&pending[..pending.len() - 1], snap, &mut toasts));
                pending.clear();
            }
        }
    }
    Ok((kind, toasts))
}

fn worker(
    endpoint: Endpoint,
    mut events: UnixStream,
    actions: Receiver<BarAction>,
    inbox: UnixDatagram,
    notify: UnixDatagram,
    out: Arc<Mutex<PublishedBarData>>,
    stop: Arc<AtomicBool>,
    noctalia: Noctalia,
) {
    let mut snap = BarSnapshot::default();
    let mut pending = Vec::new();
    let mut request = |cmd: &str| endpoint.request(cmd);
    refresh(&mut snap, RefreshKind::Full, &mut request);
    publish(&out, &notify, &snap);
    snap.notifications.dnd = noctalia.query();
    publish(&out, &notify, &snap);
    while !stop.load(Ordering::Acquire) {
        let mut fds = [
            libc::pollfd {
                fd: events.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: inbox.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: both owned fds remain valid while a two-element pollfd slice is polled.
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) } < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if stop.load(Ordering::Acquire) {
            break;
        }
        let dead = libc::POLLERR | libc::POLLHUP | libc::POLLNVAL;
        if fds.iter().any(|fd| fd.revents & dead != 0) {
            break;
        }
        if fds[0].revents & libc::POLLIN != 0 {
            match collect_events(&mut events, &mut pending, &mut snap) {
                Ok((kind, toasts)) => {
                    refresh(&mut snap, kind, &mut request);
                    if toasts.refresh_dnd {
                        snap.notifications.dnd = noctalia.query();
                    }
                    snap.notifications.toasts(toasts.opened);
                }
                Err(_) => break,
            }
            publish(&out, &notify, &snap);
        }
        if fds[1].revents & libc::POLLIN != 0 {
            drain(&inbox);
            while !stop.load(Ordering::Acquire) {
                match actions.try_recv() {
                    Ok(BarAction::OpenNotifications) => {
                        if noctalia.open() {
                            snap.notifications.opened();
                            publish(&out, &notify, &snap);
                        }
                    }
                    Ok(BarAction::ToggleDnd) => {
                        snap.notifications.dnd = noctalia.toggle();
                        publish(&out, &notify, &snap);
                    }
                    Ok(action) => {
                        if let Some(cmd) = action_command(&action, &snap) {
                            if endpoint.request(&cmd).is_err() {
                                snap.connected = false;
                                publish(&out, &notify, &snap);
                            }
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => return,
                }
            }
        }
    }
    snap.connected = false;
    publish(&out, &notify, &snap);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const REFRESH_COMMANDS: &[&str] = &[
        "j/clients",
        "j/monitors",
        "j/workspaces",
        "j/activewindow",
        "j/devices",
        "j/getoption input:kb_layout",
    ];

    fn title_reply(title: &str, x: i32) -> String {
        json!([{
            "address": "0xabc", "mapped": true, "title": title,
            "workspace": {"id": 7, "name": "7"}, "monitor": 8, "at": [x, 0],
        }])
        .to_string()
    }

    fn refresh_with_fixture(snap: &mut BarSnapshot, kind: RefreshKind, reply: &str) -> Vec<String> {
        let mut calls = Vec::new();
        refresh(snap, kind, &mut |cmd| {
            calls.push(cmd.to_string());
            Ok(match cmd {
                "j/clients" => reply,
                "j/monitors" | "j/workspaces" => "[]",
                "j/activewindow" => r#"{"address":"0xabc"}"#,
                "j/devices" | "j/getoption input:kb_layout" => "{}",
                _ => panic!("unexpected command: {cmd}"),
            }
            .to_string())
        });
        calls
    }

    #[test]
    fn title_only_replies_use_one_read_and_keep_the_canonical_title() {
        let mut snap = BarSnapshot::default();
        assert_eq!(
            refresh_with_fixture(&mut snap, RefreshKind::Full, &title_reply("old", 0)),
            REFRESH_COMMANDS
        );
        assert!(snap.connected);
        snap.hypr.keymap = "Russian".into();
        assert_eq!(
            refresh_with_fixture(
                &mut snap,
                RefreshKind::Titles,
                &title_reply("新, título", 0)
            ),
            ["j/clients"]
        );
        assert_eq!(snap.hypr.clients[0].title, "新, título");
        assert_eq!(snap.hypr.keymap, "Russian");
        assert_eq!(snap.hypr.active_window, "0xabc");

        // A title-triggered change in geometry must check the other state too,
        // reusing the completed client read exactly once.
        assert_eq!(
            refresh_with_fixture(&mut snap, RefreshKind::Titles, &title_reply("next", 16)),
            REFRESH_COMMANDS
        );
        assert_eq!(snap.hypr.clients[0].title, "next");
        assert_eq!(snap.hypr.clients[0].at, [16, 0]);
        assert!(snap.hypr.keymap.is_empty());
    }

    #[test]
    fn malformed_client_reply_preserves_last_good_state_then_requires_full_recovery() {
        let mut snap = BarSnapshot::default();
        refresh_with_fixture(&mut snap, RefreshKind::Full, &title_reply("old", 0));
        assert_eq!(
            refresh_with_fixture(&mut snap, RefreshKind::Titles, "!"),
            ["j/clients"]
        );
        assert!(!snap.connected);
        assert_eq!(snap.hypr.clients[0].title, "old");
        assert_eq!(
            refresh_with_fixture(&mut snap, RefreshKind::Titles, &title_reply("new", 0)),
            REFRESH_COMMANDS
        );
        assert!(snap.connected);
        assert_eq!(snap.hypr.clients[0].title, "new");
    }

    #[test]
    fn title_events_are_narrow_only_when_well_formed_and_never_beat_a_full_event() -> io::Result<()>
    {
        let mut snap = BarSnapshot::default();
        let mut toasts = ToastBurst::default();
        for line in [
            b"windowtitlev2>>abc,title, with comma".as_slice(),
            b"windowtitlev2>>0xabc,",
        ] {
            assert_eq!(
                event_line(line, &mut snap, &mut toasts),
                RefreshKind::Titles
            );
        }
        for line in [
            b"windowtitlev2>>abc".as_slice(),
            b"windowtitlev2>>bogus,title",
            b"fullScreen>>1",
        ] {
            if line == b"fullScreen>>1" {
                assert_eq!(event_line(line, &mut snap, &mut toasts), RefreshKind::None);
            } else {
                assert_eq!(event_line(line, &mut snap, &mut toasts), RefreshKind::Full);
            }
        }
        let (mut client, mut peer) = UnixStream::pair()?;
        client.set_nonblocking(true)?;
        let mut pending = Vec::new();
        peer.write_all(b"windowtitlev2>>abc,example\n")?;
        assert_eq!(
            collect_events(&mut client, &mut pending, &mut snap)?.0,
            RefreshKind::Titles
        );
        peer.write_all(
            b"windowtitlev2>>abc,example\nactivewindowv2>>abc\nwindowtitlev2>>abc,other\n",
        )?;
        assert_eq!(
            collect_events(&mut client, &mut pending, &mut snap)?.0,
            RefreshKind::Full
        );
        Ok(())
    }

    #[test]
    fn notification_only_publications_do_not_invalidate_tasks() {
        let current = Arc::new(Mutex::new(PublishedBarData::default()));
        let (wake, notify) = datagrams().unwrap();
        let (command_wake, _inbox) = datagrams().unwrap();
        let (commands, _rx) = mpsc::sync_channel(1);
        let data = ClassicBarData {
            current: current.clone(),
            wake,
            commands,
            command_wake,
            stop: Arc::new(AtomicBool::new(false)),
        };

        let mut next = BarSnapshot::default();
        publish(&current, &notify, &next);
        assert!(!data.drain());
        assert_eq!(data.task_revision(), 0);

        next.notifications.dnd = Some(false);
        next.notifications.toasts(2);
        publish(&current, &notify, &next);
        assert!(data.drain());
        assert_eq!(data.snapshot().notifications, next.notifications);
        assert_eq!(data.task_revision(), 0);

        next.connected = true;
        publish(&current, &notify, &next);
        next.hypr.active_window = "0xabc".into();
        publish(&current, &notify, &next);
        next.urgent.insert("0xdef".into());
        publish(&current, &notify, &next);
        assert!(data.drain()); // Multiple coalesced updates still invalidate.
        assert_eq!(data.task_revision(), 3);
    }

    fn sample() -> BarSnapshot {
        BarSnapshot {
            connected: true,
            hypr: hypr::Snapshot {
                monitors: vec![hypr::Monitor {
                    id: 8,
                    name: "DP-8".into(),
                    x: -1920,
                    y: 120,
                    width: 2560,
                    height: 1440,
                    scale: 1.25,
                    active_workspace: hypr::WorkspaceRef {
                        id: 7,
                        name: "7".into(),
                    },
                    ..Default::default()
                }],
                clients: vec![
                    hypr::Client {
                        address: "0xabc".into(),
                        monitor: 8,
                        workspace: hypr::WorkspaceRef {
                            id: 7,
                            name: "7".into(),
                        },
                        ..Default::default()
                    },
                    hypr::Client {
                        address: "0xdef".into(),
                        monitor: 9,
                        workspace: hypr::WorkspaceRef {
                            id: 7,
                            name: "7".into(),
                        },
                        ..Default::default()
                    },
                ],
                workspaces: vec![
                    hypr::Workspace {
                        id: 11,
                        monitor: "DP-8".into(),
                        ..Default::default()
                    },
                    hypr::Workspace {
                        id: 3,
                        monitor: "DP-9".into(),
                        ..Default::default()
                    },
                ],
                keymap: "Russian".into(),
                layouts: vec!["us".into(), "ru".into()],
                ..Default::default()
            },
            urgent: BTreeSet::new(),
            notifications: NotificationState::default(),
        }
    }

    #[test]
    fn exact_output_name_and_logical_coords_never_substitute_a_monitor() {
        let s = sample();
        assert!(s.output_info("DP-9").is_none());
        let output = s.output_info("DP-8").unwrap();
        assert_eq!(output.logical_bounds, [-1920., 120., 2048., 1152.]);
        assert_eq!(output.workspaces(&s), [7, 11]);
        assert_eq!(
            output
                .tasks(&s)
                .map(|p| p.address.as_str())
                .collect::<Vec<_>>(),
            ["0xabc"]
        );
        assert_eq!(s.current_layout(), "RU");
        assert_eq!(s.layout_codes().collect::<Vec<_>>(), ["EN", "RU"]);
    }

    #[test]
    fn settings_model_matches_stock_defaults_and_invalid_fields() {
        assert_eq!(BarSettings::from_json(&json!(null)), BarSettings::default());
        let config = BarSettings::from_json(&json!({"autohide":true,"opacity":0.1,"seconds":true,
            "tray_hidden":["one",0,"two"],"live_preview":"never","offscreen_preview":true}));
        assert_eq!(
            config,
            BarSettings {
                autohide: true,
                opacity: 0.4,
                seconds: true,
                tray_hidden: vec!["one".into(), "two".into()],
                live_preview: LivePreview::Never,
                offscreen_preview: true
            }
        );
        assert_eq!(BarSettings::from_json(&json!({"opacity":1.5})).opacity, 1.);
    }

    #[test]
    fn actions_only_target_known_real_records_and_admit_no_raw_commands() {
        let mut s = sample();
        assert_eq!(
            action_command(&BarAction::Workspace(7), &s).unwrap(),
            "dispatch hl.dsp.focus({workspace = 7})"
        );
        assert_eq!(
            action_command(&BarAction::Focus("0xabc".into()), &s).unwrap(),
            "dispatch hl.dsp.focus({window = \"address:0xabc\"})"
        );
        assert!(action_command(&BarAction::Workspace(99), &s).is_none());
        assert!(action_command(&BarAction::Close("0x11".into()), &s).is_none());
        assert!(action_command(&BarAction::Close("0xabc\nfoo".into()), &s).is_none());
        s.connected = false;
        assert!(action_command(&BarAction::NextLayout, &s).is_none());
    }

    #[test]
    fn event_stream_accepts_fragmented_lines_and_preserves_no_data_state() -> io::Result<()> {
        let (mut client, mut server) = UnixStream::pair()?;
        client.set_nonblocking(true)?;
        let mut snap = sample();
        let mut pending = Vec::new();
        server.write_all(b"activelayout>>keyboard,English (")?;
        assert_eq!(
            collect_events(&mut client, &mut pending, &mut snap)?.0,
            RefreshKind::None
        );
        assert_eq!(snap.current_layout(), "RU");
        server.write_all(b"US)\nurgent>>abc\nwindowtitlev2>>abc,title\n")?;
        assert_eq!(
            collect_events(&mut client, &mut pending, &mut snap)?.0,
            RefreshKind::Titles
        );
        assert_eq!(snap.current_layout(), "EN");
        assert!(snap.urgent.contains("0xabc"));
        assert!(pending.is_empty());
        drop(server);
        assert_eq!(
            collect_events(&mut client, &mut pending, &mut snap)
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert!(!BarSnapshot::default().connected);
        Ok(())
    }

    #[test]
    fn lab_signature_never_accepts_production_or_path_components() {
        assert!(signature_ok("agent-fake-ui", true));
        assert!(!signature_ok("hyprland_123", true));
        for sig in ["", ".", "..", "a/b", "agent-fake-a/b", "agent-fake-"] {
            assert!(!signature_ok(sig, true));
        }
    }
}
