//! Optional user-session PulseAudio/PipeWire-Pulse adapter. No audio connection,
//! process, worker, or refresh timer is created until the Audio page asks.
use serde_json::Value;
use std::{
    env, fs,
    io::{self, Read},
    os::{fd::AsRawFd, unix::fs::FileTypeExt},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const MAX_JSON: usize = 384 * 1024;
const MAX_ROWS: usize = 128;
const REQUEST_TIME: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Error {
    Unavailable,
    Timeout,
    TooLarge,
    InvalidResponse,
    CommandFailed,
    Stale,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Kind {
    Output,
    Input,
    Playback,
}

impl Kind {
    fn list(self) -> &'static str {
        match self {
            Self::Output => "sinks",
            Self::Input => "sources",
            Self::Playback => "sink-inputs",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Target {
    kind: Kind,
    index: u32,
    // Use real immutable device names for writes, never human-facing labels.
    name: Option<String>,
    identity: [Option<String>; 5],
}

#[derive(Clone, Debug)]
pub(crate) struct Row {
    pub target: Target,
    pub label: String,
    pub volume_percent: Option<u16>,
    channels: Option<ChannelVolume>,
    pub muted: Option<bool>,
    pub is_default: bool,
    pub routed_output: Option<u32>,
}

impl Row {
    /// Share the write eligibility check with the scene. The controller still
    /// validates the exact target identity and revision at click time.
    pub fn allows(&self, action: Action) -> bool {
        let target = &self.target;
        let stable = target.kind != Kind::Playback
            || [0, 2, 3].into_iter().any(|i| target.identity[i].is_some());
        stable
            && match action {
                Action::SetVolume(value) => {
                    self.channels.as_ref().is_some_and(|c| c.can_scale(value))
                }
                Action::SetMute(_) => self.muted.is_some(),
                Action::Default => target.kind != Kind::Playback,
            }
    }
}

#[derive(Debug)]
pub(crate) struct Snapshot {
    cookie: String,
    pub outputs: Vec<Row>,
    pub inputs: Vec<Row>,
    pub playback: Vec<Row>,
}

impl Snapshot {
    pub fn rows(&self, k: Kind) -> &[Row] {
        match k {
            Kind::Output => &self.outputs,
            Kind::Input => &self.inputs,
            Kind::Playback => &self.playback,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Action {
    Default,
    SetMute(bool),
    /// Absolute peak channel level capped to 100%; preserve the channel ratio.
    SetVolume(u8),
}

pub(crate) trait Executor {
    fn run(
        &mut self,
        args: &[&str],
        deadline: Instant,
        cancelled: &AtomicBool,
    ) -> Result<Vec<u8>, Error>;
}

#[derive(Default)]
pub(crate) struct Pactl;

impl Executor for Pactl {
    fn run(
        &mut self,
        args: &[&str],
        deadline: Instant,
        cancelled: &AtomicBool,
    ) -> Result<Vec<u8>, Error> {
        check(deadline, cancelled)?;
        // An explicitly selected existing local socket avoids libpulse's
        // autodiscovery/autospawn and avoids unintended remote PULSE_SERVER.
        // Custom servers without this standard XDG socket are unsupported.
        let path = env::var_os("XDG_RUNTIME_DIR")
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or(Error::Unavailable)?
            .join("pulse/native");
        if !fs::metadata(&path).is_ok_and(|m| m.file_type().is_socket()) {
            return Err(Error::Unavailable);
        }
        let path = path
            .to_str()
            .filter(|p| !p.chars().any(|c| c.is_whitespace() || c.is_control()))
            .ok_or(Error::Unavailable)?;
        let child = Command::new("pactl")
            .arg(format!("--server=unix:{path}"))
            .args(["--format=json", "--"])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                if e.kind() == io::ErrorKind::NotFound {
                    Error::Unavailable
                } else {
                    Error::CommandFailed
                }
            })?;
        read_child(child, deadline, cancelled)
    }
}

fn check(deadline: Instant, cancelled: &AtomicBool) -> Result<(), Error> {
    if cancelled.load(Ordering::Acquire) {
        Err(Error::Stale)
    } else if Instant::now() >= deadline {
        Err(Error::Timeout)
    } else {
        Ok(())
    }
}

struct Reap(Child);

impl Drop for Reap {
    fn drop(&mut self) {
        // Only our direct helper, never an audio server or another process.
        // try_wait marks an already-exited child reaped before any signal.
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn read_child(child: Child, deadline: Instant, cancelled: &AtomicBool) -> Result<Vec<u8>, Error> {
    let mut child = Reap(child);
    let mut pipe = child.0.stdout.take().ok_or(Error::CommandFailed)?;
    let fd = pipe.as_raw_fd();
    // SAFETY: fd is owned by pipe for the duration; fcntl receives an integer flag.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(Error::CommandFailed);
    }
    let mut bytes = Vec::new();
    let mut buf = [0; 4096];
    loop {
        check(deadline, cancelled)?;
        match pipe.read(&mut buf) {
            Ok(0) => break,
            Ok(n) if bytes.len() + n <= MAX_JSON => bytes.extend_from_slice(&buf[..n]),
            Ok(_) => return Err(Error::TooLarge),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let mut p = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                let ms = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .clamp(1, 25) as libc::c_int;
                // SAFETY: p is one writable pollfd; pipe remains alive.
                if unsafe { libc::poll(&mut p, 1, ms) } < 0
                    && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
                {
                    return Err(Error::CommandFailed);
                }
            }
            Err(_) => return Err(Error::CommandFailed),
        }
    }
    loop {
        check(deadline, cancelled)?;
        if let Some(status) = child.0.try_wait().map_err(|_| Error::CommandFailed)? {
            return if status.success() {
                Ok(bytes)
            } else {
                Err(Error::CommandFailed)
            };
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn json(
    ex: &mut impl Executor,
    args: &[&str],
    deadline: Instant,
    cancelled: &AtomicBool,
) -> Result<Value, Error> {
    check(deadline, cancelled)?;
    let bytes = ex.run(args, deadline, cancelled)?;
    check(deadline, cancelled)?;
    if bytes.len() > MAX_JSON {
        return Err(Error::TooLarge);
    }
    serde_json::from_slice(&bytes).map_err(|_| Error::InvalidResponse)
}

fn device_name(v: &Value) -> Option<String> {
    let name = v.as_str()?;
    (!name.is_empty()
        && name.len() <= 255
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)))
    .then(|| name.to_owned())
}

fn display(s: &str) -> String {
    s.chars()
        .filter(|&c| {
            !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(100)
        .collect()
}

// The optional properties help distinguish a reused stream index without
// pretending pactl can atomically compare identity and write in one command.
fn identity(v: &Value) -> [Option<String>; 5] {
    let prop = &v["properties"];
    let integer_or_text = |v: &Value| {
        v.as_u64().map(|n| n.to_string()).or_else(|| {
            v.as_str()
                .filter(|s| !s.is_empty() && s.len() <= 128)
                .map(str::to_owned)
        })
    };
    [
        v.get("client").and_then(integer_or_text),
        v.get("owner_module").and_then(integer_or_text),
        integer_or_text(&prop["object.serial"]),
        integer_or_text(&prop["application.process.id"]),
        integer_or_text(&prop["application.id"]),
    ]
}

// PulseAudio raw scalar units (PA_VOLUME_NORM and PA_VOLUME_MAX).
const VOLUME_NORM: u32 = 65_536;
const VOLUME_MAX: u32 = u32::MAX / 2;

#[derive(Clone, Debug)]
struct ChannelVolume(Vec<u32>);

impl ChannelVolume {
    fn parse(v: &Value) -> Option<Self> {
        let map = v["channel_map"].as_str()?;
        let levels = v["volume"].as_object()?;
        if levels.is_empty() || levels.len() > 32 || map.len() > 32 * 64 {
            return None;
        }
        let mut names = Vec::with_capacity(levels.len());
        let mut raw = Vec::with_capacity(levels.len());
        for name in map.split(',').map(str::trim) {
            if name.is_empty()
                || name.len() > 63
                || names.contains(&name)
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            {
                return None;
            }
            let value = levels.get(name)?.get("value")?;
            let n = if let Some(raw) = value.as_u64() {
                u32::try_from(raw).ok()?
            } else {
                let digits = value.as_str()?;
                if digits.is_empty()
                    || digits.len() > 10
                    || !digits.bytes().all(|b| b.is_ascii_digit())
                {
                    return None;
                }
                digits.parse().ok()?
            };
            if n > VOLUME_MAX {
                return None;
            }
            names.push(name);
            raw.push(n);
        }
        (raw.len() == levels.len()).then_some(Self(raw))
    }

    fn peak(&self) -> u32 {
        self.0
            .iter()
            .copied()
            .max()
            .expect("nonempty mapped channels")
    }

    fn target_peak(value: u8) -> u32 {
        (u32::from(value.min(100)) * VOLUME_NORM + 50) / 100
    }

    fn scaled(raw: u32, peak: u32, next: u32) -> u32 {
        ((u64::from(raw) * u64::from(next) + u64::from(peak) / 2) / u64::from(peak)) as u32
    }

    fn can_scale(&self, value: u8) -> bool {
        if self.0.len() == 1 {
            return true;
        }
        let peak = self.peak();
        let next = Self::target_peak(value);
        // A genuine all-zero map has no measurable ratio to preserve:
        // an explicit nonzero step starts balanced. An unequal nonzero
        // map cannot be silenced numerically without forgetting its ratio.
        if peak == 0 {
            return true;
        }
        if next == 0 {
            return self.0.iter().all(|&raw| raw == peak);
        }
        self.0
            .iter()
            .all(|&raw| raw == 0 || Self::scaled(raw, peak, next) != 0)
    }

    fn args(&self, value: u8) -> Option<Vec<String>> {
        if !self.can_scale(value) {
            return None;
        }
        if self.0.len() == 1 {
            return Some(vec![format!("{}%", value.min(100))]);
        }
        let peak = self.peak();
        let next = Self::target_peak(value);
        if peak == 0 {
            return Some(vec![next.to_string(); self.0.len()]);
        }
        Some(
            self.0
                .iter()
                .map(|&raw| Self::scaled(raw, peak, next).to_string())
                .collect(),
        )
    }

    fn displayed_peak(&self) -> u16 {
        let peak =
            (u64::from(self.peak()) * 100 + u64::from(VOLUME_NORM) / 2) / u64::from(VOLUME_NORM);
        u16::try_from(peak).unwrap_or(u16::MAX)
    }
}

fn parse_row(v: &Value, kind: Kind, default: Option<&str>) -> Option<Row> {
    let index = u32::try_from(v["index"].as_u64()?).ok()?;
    if index == u32::MAX {
        return None;
    }
    let name = if kind == Kind::Playback {
        None
    } else {
        Some(device_name(&v["name"])?)
    };
    let is_default = name.as_deref().is_some_and(|n| Some(n) == default);
    let label = if kind == Kind::Playback {
        let properties = &v["properties"];
        ["application.name", "media.name"]
            .into_iter()
            .find_map(|p| properties[p].as_str().filter(|s| !s.is_empty()))
    } else {
        v["description"].as_str().or(name.as_deref())
    }
    .map(display)
    .filter(|s| !s.is_empty())
    .unwrap_or_else(|| format!("Audio {index}"));
    let channels = ChannelVolume::parse(v);
    let volume_percent = channels.as_ref().map(ChannelVolume::displayed_peak);
    let target = Target {
        kind,
        index,
        name,
        identity: if kind == Kind::Playback {
            identity(v)
        } else {
            Default::default()
        },
    };
    Some(Row {
        target,
        label,
        volume_percent,
        channels,
        muted: v["mute"].as_bool(),
        is_default,
        routed_output: v["sink"].as_u64().and_then(|i| u32::try_from(i).ok()),
    })
}

fn cookie(info: &Value) -> Result<String, Error> {
    info["cookie"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 32)
        .map(str::to_owned)
        .ok_or(Error::InvalidResponse)
}

fn list(
    ex: &mut impl Executor,
    kind: Kind,
    default: Option<&str>,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> Result<Vec<Row>, Error> {
    let value = json(ex, &["list", kind.list()], deadline, cancelled)?;
    let array = value.as_array().ok_or(Error::InvalidResponse)?;
    if array.len() > MAX_ROWS {
        return Err(Error::TooLarge);
    }
    let rows = array
        .iter()
        .filter_map(|v| parse_row(v, kind, default))
        .collect::<Vec<_>>();
    if (!array.is_empty() && rows.is_empty())
        || rows.iter().enumerate().any(|(i, a)| {
            rows[..i].iter().any(|b| {
                a.target.index == b.target.index
                    || a.target
                        .name
                        .as_ref()
                        .is_some_and(|name| Some(name) == b.target.name.as_ref())
            })
        })
    {
        return Err(Error::InvalidResponse);
    }
    Ok(rows)
}

fn refresh(
    ex: &mut impl Executor,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> Result<Snapshot, Error> {
    let info = json(ex, &["info"], deadline, cancelled)?;
    let identity = cookie(&info)?;
    let outputs = list(
        ex,
        Kind::Output,
        info["default_sink_name"].as_str(),
        deadline,
        cancelled,
    )?;
    let inputs = list(
        ex,
        Kind::Input,
        info["default_source_name"].as_str(),
        deadline,
        cancelled,
    )?;
    let playback = list(ex, Kind::Playback, None, deadline, cancelled)?;
    Ok(Snapshot {
        cookie: identity,
        outputs,
        inputs,
        playback,
    })
}

fn mutate(
    ex: &mut impl Executor,
    target: &Target,
    action: Action,
    expected_cookie: &str,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> Result<(), Error> {
    let info = json(ex, &["info"], deadline, cancelled)?;
    if cookie(&info)? != expected_cookie {
        return Err(Error::Stale);
    }
    let rows = list(ex, target.kind, None, deadline, cancelled)?;
    let row = rows
        .iter()
        .find(|row| row.target == *target)
        .ok_or(Error::Stale)?;
    let index = target.index.to_string();
    let arg = target.name.as_deref().unwrap_or(&index);
    let (cmd, value) = match (target.kind, action) {
        (Kind::Output, Action::Default) => ("set-default-sink", Vec::new()),
        (Kind::Input, Action::Default) => ("set-default-source", Vec::new()),
        (Kind::Playback, Action::Default) => return Err(Error::Stale),
        (kind, Action::SetMute(value)) => (
            match kind {
                Kind::Output => "set-sink-mute",
                Kind::Input => "set-source-mute",
                Kind::Playback => "set-sink-input-mute",
            },
            vec![if value { "1".into() } else { "0".into() }],
        ),
        (kind, Action::SetVolume(value)) => (
            match kind {
                Kind::Output => "set-sink-volume",
                Kind::Input => "set-source-volume",
                Kind::Playback => "set-sink-input-volume",
            },
            row.channels
                .as_ref()
                .and_then(|channels| channels.args(value))
                .ok_or(Error::InvalidResponse)?,
        ),
    };
    let mut args = vec![cmd, arg];
    args.extend(value.iter().map(String::as_str));
    check(deadline, cancelled)?;
    ex.run(&args, deadline, cancelled)?;
    check(deadline, cancelled)
}

enum Work {
    Refresh,
    Apply(Target, Action, String),
}

pub(crate) struct Request {
    sequence: u64,
    cancelled: Arc<AtomicBool>,
    work: Work,
}

pub(crate) struct Reply {
    sequence: u64,
    result: Result<Option<Snapshot>, Error>,
}

impl Request {
    pub fn run(self, ex: &mut impl Executor) -> Reply {
        let deadline = Instant::now() + REQUEST_TIME;
        let result = check(deadline, &self.cancelled).and_then(|()| match self.work {
            Work::Refresh => refresh(ex, deadline, &self.cancelled).map(Some),
            Work::Apply(target, action, cookie) => {
                mutate(ex, &target, action, &cookie, deadline, &self.cancelled).map(|()| None)
            }
        });
        Reply {
            sequence: self.sequence,
            result,
        }
    }
}

#[derive(Default)]
pub(crate) struct Model {
    visible: bool,
    sequence: u64,
    pending: Option<Arc<AtomicBool>>,
    pub snapshot: Option<Snapshot>,
    pub error: Option<Error>,
    pub needs_refresh: bool,
}

impl Model {
    pub fn set_visible(&mut self, visible: bool) {
        if visible == self.visible {
            return;
        }
        if let Some(old) = self.pending.take() {
            old.store(true, Ordering::Release);
        }
        self.visible = visible;
        self.sequence = self.sequence.wrapping_add(1);
        self.snapshot = None;
        self.error = None;
        self.needs_refresh = visible;
    }

    /// The generation paired with a painted row; after any accepted refresh
    /// or queued action, event handlers must not reuse old painted IDs.
    pub fn revision(&self) -> u64 {
        self.sequence
    }

    fn issue(&mut self, work: Work) -> Option<Request> {
        if !self.visible || self.pending.is_some() {
            return None;
        }
        self.sequence = self.sequence.wrapping_add(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        self.pending = Some(cancelled.clone());
        Some(Request {
            sequence: self.sequence,
            cancelled,
            work,
        })
    }

    pub fn request_refresh(&mut self) -> Option<Request> {
        let request = self.issue(Work::Refresh)?;
        self.needs_refresh = false;
        Some(request)
    }

    pub fn request_action(
        &mut self,
        revision: u64,
        target: &Target,
        action: Action,
    ) -> Option<Request> {
        if revision != self.sequence || self.needs_refresh {
            return None;
        }
        let snapshot = self.snapshot.as_ref()?;
        let row = snapshot
            .rows(target.kind)
            .iter()
            .find(|r| r.target == *target)?;
        if !row.allows(action) {
            return None;
        }
        self.issue(Work::Apply(target.clone(), action, snapshot.cookie.clone()))
    }

    pub fn accept(&mut self, reply: Reply) -> bool {
        if !self.visible || self.sequence != reply.sequence || self.pending.take().is_none() {
            return false;
        }
        self.error = reply.result.as_ref().err().copied();
        self.needs_refresh = matches!(reply.result, Ok(None) | Err(Error::Stale));
        self.snapshot = reply.result.ok().flatten();
        true
    }
}

impl Drop for Model {
    fn drop(&mut self) {
        if let Some(pending) = &self.pending {
            pending.store(true, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {

    fn fixture_index(value: &Value) -> Option<u32> {
        let index = if let Some(number) = value.as_u64() {
            u32::try_from(number).ok()?
        } else {
            let digits = value.as_str()?;
            if digits.is_empty() || digits.len() > 10 || !digits.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            digits.parse::<u32>().ok()?
        };
        (index != u32::MAX).then_some(index)
    }

    #[test]
    fn private_pactl_fixture_accepts_only_bounded_non_sentinel_module_indices() {
        for value in [serde_json::json!(42), serde_json::json!("42")] {
            assert_eq!(fixture_index(&value), Some(42));
        }
        for value in [
            serde_json::json!(u32::MAX),
            serde_json::json!("4294967295"),
            serde_json::json!("4294967296"),
            serde_json::json!(-1),
            serde_json::json!(1.25),
            serde_json::json!("+1"),
            serde_json::json!(" 1"),
            serde_json::json!("1x"),
            serde_json::json!("00000000001"),
            Value::Null,
        ] {
            assert_eq!(fixture_index(&value), None, "{value}");
        }
    }

    #[test]
    #[ignore = "requires scripts/test_classic_pactl.py and an owned private PulseAudio fixture"]
    fn real_pactl_private_null_audio() {
        use std::{
            os::unix::{
                fs::{FileTypeExt, MetadataExt},
                net::UnixStream,
            },
            path::PathBuf,
        };
        let root =
            PathBuf::from(env::var_os("RSHELL_PULSE_QA_ROOT").expect("private harness root"));
        let runtime = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").expect("private runtime"));
        let expected_pid: i32 = env::var("RSHELL_PULSE_QA_PID").unwrap().parse().unwrap();
        let private = |p: &std::path::Path| {
            let m = fs::symlink_metadata(p).unwrap();
            assert!(
                m.is_dir() && m.mode() & 0o777 == 0o700,
                "private fixture directory"
            );
            m.uid()
        };
        assert_eq!(root.parent(), Some(std::path::Path::new("/tmp")));
        assert!(
            root.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("rshell-pulse-qa.")
        );
        assert_eq!(root.canonicalize().unwrap(), root);
        let uid = private(&root);
        assert!(env::var_os("PULSE_SERVER").is_none());
        let mut ex = Pactl;
        let cancelled = AtomicBool::new(false);
        let now = || Instant::now() + REQUEST_TIME;
        if env::var_os("RSHELL_PULSE_QA_MISSING").is_some() {
            assert_eq!(runtime, root.join("missing"));
            assert_eq!(private(&runtime), uid);
            assert!(!runtime.join("pulse").exists());
            assert_eq!(
                refresh(&mut ex, now(), &cancelled).unwrap_err(),
                Error::Unavailable
            );
            return;
        }

        assert_eq!(runtime, root.join("runtime"));
        assert_eq!(private(&runtime), uid);
        assert_eq!(private(&runtime.join("pulse")), uid);
        let sock = runtime.join("pulse/native");
        let s = fs::symlink_metadata(&sock).unwrap();
        assert!(s.file_type().is_socket() && s.uid() == uid);
        let peer =
            crate::live_native::peer_credentials(&UnixStream::connect(&sock).unwrap()).unwrap();
        assert_eq!((peer.pid, peer.uid), (expected_pid, uid));
        let current = refresh(&mut ex, now(), &cancelled).unwrap();
        let names = |rows: &[Row]| {
            let mut keys: Vec<String> = rows
                .iter()
                .filter_map(|row| row.target.name.clone())
                .collect();
            keys.sort_unstable();
            keys
        };
        assert_eq!(names(&current.outputs), ["rshell_qa_a", "rshell_qa_b"]);
        assert_eq!(
            names(&current.inputs),
            ["rshell_qa_a.monitor", "rshell_qa_b.monitor"]
        );
        let a = current.outputs.iter().find(|row| row.is_default).unwrap();
        let b = current
            .outputs
            .iter()
            .find(|row| row.target.name.as_deref() == Some("rshell_qa_b"))
            .unwrap();
        let bm = current
            .inputs
            .iter()
            .find(|row| row.target.name.as_deref() == Some("rshell_qa_b.monitor"))
            .unwrap();
        assert_eq!(a.target.name.as_deref(), Some("rshell_qa_a"));
        assert_eq!(
            current
                .inputs
                .iter()
                .find(|r| r.is_default)
                .unwrap()
                .target
                .name
                .as_deref(),
            Some("rshell_qa_a.monitor")
        );
        assert_eq!(current.playback.len(), 1);
        let stream = &current.playback[0];
        assert_eq!(stream.label, "RSHELL-Pulse-QA");
        assert_eq!(stream.routed_output, Some(a.target.index));
        assert!(
            stream.target.identity[0]
                .as_deref()
                .is_some_and(|id| { id.parse::<u32>().is_ok_and(|index| index < u32::MAX) })
        );
        assert!(stream.allows(Action::SetMute(true)));
        assert!(!stream.allows(Action::Default));

        for (row, action) in [
            (b, Action::Default),
            (bm, Action::Default),
            (b, Action::SetMute(true)),
            (b, Action::SetVolume(42)),
            (bm, Action::SetVolume(51)),
            (stream, Action::SetMute(true)),
            (stream, Action::SetVolume(37)),
        ] {
            mutate(
                &mut ex,
                &row.target,
                action,
                &current.cookie,
                now(),
                &cancelled,
            )
            .unwrap();
        }
        let fresh = refresh(&mut ex, now(), &cancelled).unwrap();
        let b_new = fresh.outputs.iter().find(|r| r.is_default).unwrap();
        let bm_new = fresh.inputs.iter().find(|r| r.is_default).unwrap();
        assert_eq!(b_new.target, b.target);
        assert_eq!((b_new.volume_percent, b_new.muted), (Some(42), Some(true)));
        assert_eq!(bm_new.target, bm.target);
        assert_eq!(bm_new.volume_percent, Some(51));
        assert_eq!(
            (fresh.playback[0].volume_percent, fresh.playback[0].muted),
            (Some(37), Some(true))
        );

        ex.run(
            &["set-sink-volume", "rshell_qa_b", "0", "0"],
            now(),
            &cancelled,
        )
        .expect("seed real all-zero stereo");
        let zero = refresh(&mut ex, now(), &cancelled).unwrap();
        let zero = zero.outputs.iter().find(|r| r.target == b.target).unwrap();
        assert_eq!(zero.volume_percent, Some(0));
        assert!(zero.allows(Action::SetVolume(5)));
        mutate(
            &mut ex,
            &b.target,
            Action::SetVolume(5),
            &current.cookie,
            now(),
            &cancelled,
        )
        .expect("explicit +5 from known all-zero stereo");
        let step = refresh(&mut ex, now(), &cancelled).unwrap();
        let step = step.outputs.iter().find(|r| r.target == b.target).unwrap();
        assert_eq!(step.channels.as_ref().unwrap().0.as_slice(), [3_277, 3_277]);

        // A 2:1 imbalance on the real stock Pulse sink must survive the
        // ordinary +5 action as well as a subsequent cancelled/stale action.
        ex.run(
            &["set-sink-volume", "rshell_qa_b", "39322", "19661"],
            now(),
            &cancelled,
        )
        .expect("seed asymmetric volume on the owned null sink");
        let before = refresh(&mut ex, now(), &cancelled).unwrap();
        let before = before
            .outputs
            .iter()
            .find(|r| r.target == b.target)
            .unwrap();
        assert_eq!(before.volume_percent, Some(60));
        assert_eq!(
            before.channels.as_ref().unwrap().0.as_slice(),
            [39_322, 19_661]
        );
        mutate(
            &mut ex,
            &b.target,
            Action::SetVolume(65),
            &current.cookie,
            now(),
            &cancelled,
        )
        .expect("apply +5 with preserved channel balance");
        let after = refresh(&mut ex, now(), &cancelled).unwrap();
        let after = after.outputs.iter().find(|r| r.target == b.target).unwrap();
        assert_eq!(after.volume_percent, Some(65));
        assert_eq!(
            after.channels.as_ref().unwrap().0.as_slice(),
            [42_598, 21_299]
        );
        assert_eq!(after.muted, Some(true));
        assert!(!after.allows(Action::SetVolume(0)));

        let mut model = Model::default();
        model.set_visible(true);
        let refresh_work = model.request_refresh().unwrap();
        assert!(model.accept(refresh_work.run(&mut ex)) && model.error.is_none());
        let revision = model.revision();
        assert!(
            model
                .request_action(revision.wrapping_sub(1), &b.target, Action::SetVolume(9))
                .is_none()
        );
        let pending = model
            .request_action(revision, &b.target, Action::SetVolume(9))
            .unwrap();
        model.set_visible(false);
        let reply = pending.run(&mut ex);
        assert_eq!(reply.result.as_ref().unwrap_err(), &Error::Stale);
        assert!(!model.accept(reply));
        assert_eq!(
            mutate(
                &mut ex,
                &b.target,
                Action::SetVolume(9),
                "wrong-generation",
                now(),
                &cancelled
            ),
            Err(Error::Stale)
        );

        // PulseAudio v17 does not emit an index in JSON list modules.
        // Confirm the exact private null module there, and take its ID from
        // the live fixture sink's owner_module field instead.
        let modules = json(&mut ex, &["list", "modules"], now(), &cancelled)
            .expect("list the private Pulse modules");
        let mut null_a = modules
            .as_array()
            .expect("private module list should be a JSON array")
            .iter()
            .filter(|m| {
                m["name"] == "module-null-sink"
                    && m["argument"].as_str().is_some_and(|s| {
                        s.split_ascii_whitespace()
                            .any(|token| token == "sink_name=rshell_qa_a")
                    })
            });
        let module = null_a
            .next()
            .expect("private rshell_qa_a null-sink module missing");
        assert!(
            null_a.next().is_none(),
            "multiple rshell_qa_a null-sink modules"
        );

        let sinks = json(&mut ex, &["list", "sinks"], now(), &cancelled)
            .expect("list the private Pulse sinks");
        let mut sinks_a = sinks
            .as_array()
            .expect("private sink list should be a JSON array")
            .iter()
            .filter(|sink| sink["name"] == "rshell_qa_a");
        let sink = sinks_a.next().expect("private rshell_qa_a sink missing");
        assert!(sinks_a.next().is_none(), "multiple rshell_qa_a sinks");
        assert_eq!(
            fixture_index(&sink["index"]),
            Some(a.target.index),
            "private rshell_qa_a sink identity changed before unload"
        );
        let owner = fixture_index(&sink["owner_module"])
            .expect("private rshell_qa_a owner_module must be a non-sentinel u32");
        if let Some(index) = module.get("index") {
            assert_eq!(
                fixture_index(index),
                Some(owner),
                "private null module index disagrees with sink owner_module"
            );
        }
        let peer = crate::live_native::peer_credentials(
            &UnixStream::connect(&sock).expect("reconnect to owned Pulse fixture before unload"),
        )
        .expect("read Pulse fixture peer before unload");
        assert_eq!((peer.pid, peer.uid), (expected_pid, uid));
        ex.run(&["unload-module", &owner.to_string()], now(), &cancelled)
            .expect("unload only the owned rshell_qa_a null module");
        assert_eq!(
            mutate(
                &mut ex,
                &a.target,
                Action::SetMute(true),
                &current.cookie,
                now(),
                &cancelled
            ),
            Err(Error::Stale)
        );
        let last = refresh(&mut ex, now(), &cancelled).unwrap();
        assert_eq!(names(&last.outputs), ["rshell_qa_b"]);
        assert_eq!(last.outputs[0].volume_percent, Some(65));
        assert_eq!(
            last.outputs[0].channels.as_ref().unwrap().0.as_slice(),
            [42_598, 21_299]
        );
    }

    use super::*;
    use std::collections::VecDeque;

    const INFO: &str =
        r#"{"cookie":"0001:20ab","default_sink_name":"out.1","default_source_name":"in.1"}"#;
    const OUT: &str = r#"[{"index":3,"name":"out.1","description":"Speakers","mute":false,
        "channel_map":"front-left,front-right",
        "volume":{"front-right":{"value":34079},"front-left":{"value":31457}}}]"#;
    const IN: &str = r#"[{"index":7,"name":"in.1","description":"Microphone","mute":true,
        "channel_map":"mono","volume":{"mono":{"value":69468}}}]"#;
    const PLAYBACK: &str = r#"[{"index":21,"client":"9","owner_module":"1","sink":3,"mute":true,
       "channel_map":"mono","volume":{"mono":{"value":13107}},"properties":{
          "application.name":"Test player","object.serial":"40","application.process.id":"123"}},
       {"index":22,"client":null,"mute":false,"volume":{"error":"invalid"}}]"#;

    #[derive(Default)]
    struct Mock {
        results: VecDeque<Result<Vec<u8>, Error>>,
        calls: Vec<Vec<String>>,
    }

    impl Mock {
        fn from(responses: &[&str]) -> Self {
            Self {
                results: responses
                    .iter()
                    .map(|s| Ok(s.as_bytes().to_vec()))
                    .collect(),
                ..Self::default()
            }
        }
    }

    impl Executor for Mock {
        fn run(&mut self, args: &[&str], _: Instant, _: &AtomicBool) -> Result<Vec<u8>, Error> {
            self.calls.push(args.iter().map(|s| (*s).into()).collect());
            self.results.pop_front().expect("unexpected command")
        }
    }

    fn presented() -> Model {
        let mut model = Model::default();
        model.set_visible(true);
        assert!(model.needs_refresh);
        let mut ex = Mock::from(&[INFO, OUT, IN, PLAYBACK]);
        let request = model.request_refresh().unwrap();
        assert!(model.request_refresh().is_none());
        assert!(model.accept(request.run(&mut ex)));
        assert_eq!(
            ex.calls,
            [
                vec!["info"],
                vec!["list", "sinks"],
                vec!["list", "sources"],
                vec!["list", "sink-inputs"],
            ]
        );
        model
    }

    #[test]
    fn balance_uses_ordered_map_raw_values_and_rejects_ambiguous_or_silent_vectors() {
        let v = serde_json::json!({
            "channel_map": "front-right,front-left",
            "volume": {"front-left": {"value": 39_322}, "front-right":{"value": "19661"}},
        });
        let ch = ChannelVolume::parse(&v).unwrap();
        assert_eq!(ch.displayed_peak(), 60);
        assert_eq!(ch.args(65).unwrap(), ["21299", "42598"]);
        assert_eq!(ch.args(145).unwrap(), ["32768", "65536"]);
        assert!(ch.args(0).is_none());
        assert_eq!(ChannelVolume(vec![0]).args(5).unwrap(), ["5%"]);
        assert_eq!(ChannelVolume(vec![500]).args(0).unwrap(), ["0%"]);
        assert_eq!(
            ChannelVolume(vec![0, 13_107]).args(25).unwrap(),
            ["0", "16384"]
        );
        assert_eq!(ChannelVolume(vec![0, 0]).args(5).unwrap(), ["3277", "3277"]);
        assert_eq!(ChannelVolume(vec![10, 10]).args(0).unwrap(), ["0", "0"]);
        assert!(ChannelVolume(vec![1, VOLUME_NORM]).args(10).is_none());
        assert_eq!(ChannelVolume(vec![VOLUME_MAX]).displayed_peak(), u16::MAX);
        for map in [
            "front-left",
            "front-left,front-left",
            "front-left,wrong",
            "",
            "front-left,front-right,",
        ] {
            let mut bad = v.clone();
            bad["channel_map"] = serde_json::json!(map);
            assert!(ChannelVolume::parse(&bad).is_none(), "{map}");
        }
        let mut bad = v;
        for value in [
            serde_json::json!(u32::MAX),
            serde_json::json!("5%"),
            serde_json::json!(-1),
            Value::Null,
        ] {
            bad["volume"]["front-right"]["value"] = value;
            assert!(ChannelVolume::parse(&bad).is_none());
        }
    }

    #[test]
    fn invalid_fresh_channel_map_never_reaches_a_volume_write() {
        let model = presented();
        let target = &model.snapshot.as_ref().unwrap().outputs[0].target;
        let malformed = OUT.replace("front-left,front-right", "front-left,front-left");
        let mut ex = Mock::from(&[INFO, &malformed]);
        assert_eq!(
            mutate(
                &mut ex,
                target,
                Action::SetVolume(55),
                "0001:20ab",
                Instant::now() + REQUEST_TIME,
                &AtomicBool::new(false)
            ),
            Err(Error::InvalidResponse)
        );
        assert_eq!(ex.calls, [vec!["info"], vec!["list", "sinks"]]);
    }

    #[test]
    fn read_upstream_json_devices_defaults_channels_and_playback() {
        let model = presented();
        let data = model.snapshot.as_ref().unwrap();
        assert!(data.outputs[0].is_default && data.inputs[0].is_default);
        assert_eq!(data.outputs[0].volume_percent, Some(52));
        assert_eq!(data.inputs[0].volume_percent, Some(106));
        assert_eq!(data.playback[0].volume_percent, Some(20));
        assert_eq!(data.playback[0].muted, Some(true));
        assert_eq!(data.playback[0].routed_output, Some(3));
        assert_eq!(data.playback[0].label, "Test player");
        assert_eq!(data.playback[1].volume_percent, None);
    }

    #[test]
    fn all_writes_have_fixed_argv_and_validated_targets() {
        for (kind, action, list_data, command) in [
            (
                Kind::Output,
                Action::Default,
                OUT,
                vec!["set-default-sink", "out.1"],
            ),
            (
                Kind::Input,
                Action::Default,
                IN,
                vec!["set-default-source", "in.1"],
            ),
            (
                Kind::Output,
                Action::SetMute(true),
                OUT,
                vec!["set-sink-mute", "out.1", "1"],
            ),
            (
                Kind::Input,
                Action::SetMute(false),
                IN,
                vec!["set-source-mute", "in.1", "0"],
            ),
            (
                Kind::Output,
                Action::SetVolume(45),
                OUT,
                vec!["set-sink-volume", "out.1", "27222", "29491"],
            ),
            (
                Kind::Input,
                Action::SetVolume(33),
                IN,
                vec!["set-source-volume", "in.1", "33%"],
            ),
            (
                Kind::Playback,
                Action::SetMute(false),
                PLAYBACK,
                vec!["set-sink-input-mute", "21", "0"],
            ),
            (
                Kind::Playback,
                Action::SetVolume(145),
                PLAYBACK,
                vec!["set-sink-input-volume", "21", "100%"],
            ),
        ] {
            let mut model = presented();
            let revision = model.revision();
            let target = model.snapshot.as_ref().unwrap().rows(kind)[0]
                .target
                .clone();
            let mut ex = Mock::from(&[INFO, list_data, ""]);
            let request = model.request_action(revision, &target, action).unwrap();
            assert!(model.request_action(revision, &target, action).is_none());
            assert!(model.accept(request.run(&mut ex)));
            assert_eq!(ex.calls, [vec!["info"], vec!["list", kind.list()], command]);
            assert!(model.needs_refresh && model.snapshot.is_none() && model.error.is_none());
        }
    }

    #[test]
    fn closed_pages_removed_targets_reused_ids_and_restarts_do_not_write() {
        let mut model = presented();
        let revision = model.revision();
        let target = model.snapshot.as_ref().unwrap().playback[0].target.clone();
        let weak = model.snapshot.as_ref().unwrap().playback[1].target.clone();
        assert!(
            model
                .request_action(revision, &weak, Action::SetMute(false))
                .is_none()
        );
        assert!(
            model
                .request_action(revision, &target, Action::Default)
                .is_none()
        );
        let request = model
            .request_action(revision, &target, Action::SetMute(false))
            .unwrap();
        model.set_visible(false);
        let mut ex = Mock::default();
        assert!(!model.accept(request.run(&mut ex)));
        assert!(ex.calls.is_empty());
        assert!(model.request_refresh().is_none());

        for (list_data, server, reads) in [
            ("[]".to_owned(), INFO.to_owned(), 2),
            (
                PLAYBACK.replace("\"object.serial\":\"40\"", "\"object.serial\":\"99\""),
                INFO.to_owned(),
                2,
            ),
            (
                PLAYBACK.to_owned(),
                INFO.replace("0001:20ab", "0002:30ab"),
                1,
            ),
        ] {
            let mut model = presented();
            let mut ex = Mock::from(&[&server, &list_data]);
            let request = model
                .request_action(model.revision(), &target, Action::SetMute(false))
                .unwrap();
            assert!(model.accept(request.run(&mut ex)));
            assert_eq!(model.error, Some(Error::Stale));
            assert_eq!(ex.calls.len(), reads);
        }
    }

    #[test]
    fn unavailable_bad_schema_and_oversized_results_are_bounded_and_distinct() {
        for (response, expected) in [
            (Err(Error::Unavailable), Error::Unavailable),
            (Err(Error::Timeout), Error::Timeout),
            (Ok(b"not json".to_vec()), Error::InvalidResponse),
            (Ok(vec![b'x'; MAX_JSON + 1]), Error::TooLarge),
        ] {
            let mut model = Model::default();
            model.set_visible(true);
            let mut ex = Mock {
                results: [response].into(),
                calls: Vec::new(),
            };
            let request = model.request_refresh().unwrap();
            assert!(model.accept(request.run(&mut ex)));
            assert_eq!(model.error, Some(expected));
            assert!(model.snapshot.is_none() && !model.needs_refresh);
        }
        let mut ex = Mock::from(&[INFO, r#"[{"index":0,"name":"--server=malicious"}]"#]);
        let mut model = Model::default();
        model.set_visible(true);
        let request = model.request_refresh().unwrap();
        assert!(model.accept(request.run(&mut ex)));
        assert_eq!(model.error, Some(Error::InvalidResponse));
    }
}

#[cfg(test)]
pub(crate) fn scene_fixture() -> Snapshot {
    let row = |kind| Row {
        target: Target {
            kind,
            index: 8,
            name: (kind != Kind::Playback).then(|| "real-device".into()),
            identity: [Some("app".into()), None, None, None, None],
        },
        label: "Fixture audio".into(),
        volume_percent: Some(20),
        channels: Some(ChannelVolume(vec![13_107])),
        muted: Some(false),
        is_default: false,
        routed_output: None,
    };
    Snapshot {
        cookie: "real.test.cookie".into(),
        outputs: vec![row(Kind::Output)],
        inputs: Vec::new(),
        playback: vec![row(Kind::Playback)],
    }
}
