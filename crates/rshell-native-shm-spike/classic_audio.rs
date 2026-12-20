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
                Action::SetVolume(_) => self.volume_percent.is_some(),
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
    /// Absolute volume capped to 100%; reading existing amplification does not alter it.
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
    let volume_percent = v["volume"].as_object().and_then(|vol| {
        let (sum, n) = vol
            .values()
            .take(32)
            .filter_map(|ch| {
                ch["value_percent"]
                    .as_str()?
                    .trim()
                    .strip_suffix('%')?
                    .parse::<u16>()
                    .ok()
            })
            .fold((0u32, 0), |(sum, n), pc| (sum + u32::from(pc), n + 1));
        (sum + n / 2).checked_div(n).map(|p| p as u16)
    });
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
    if !rows.iter().any(|row| row.target == *target) {
        return Err(Error::Stale);
    }
    let index = target.index.to_string();
    let arg = target.name.as_deref().unwrap_or(&index);
    let (cmd, value) = match (target.kind, action) {
        (Kind::Output, Action::Default) => ("set-default-sink", None),
        (Kind::Input, Action::Default) => ("set-default-source", None),
        (Kind::Playback, Action::Default) => return Err(Error::Stale),
        (kind, Action::SetMute(value)) => (
            match kind {
                Kind::Output => "set-sink-mute",
                Kind::Input => "set-source-mute",
                Kind::Playback => "set-sink-input-mute",
            },
            Some(if value { "1".into() } else { "0".into() }),
        ),
        (kind, Action::SetVolume(value)) => (
            match kind {
                Kind::Output => "set-sink-volume",
                Kind::Input => "set-source-volume",
                Kind::Playback => "set-sink-input-volume",
            },
            Some(format!("{}%", value.min(100))),
        ),
    };
    let mut args = vec![cmd, arg];
    args.extend(value.as_deref());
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
    use super::*;
    use std::collections::VecDeque;

    const INFO: &str =
        r#"{"cookie":"0001:20ab","default_sink_name":"out.1","default_source_name":"in.1"}"#;
    const OUT: &str = r#"[{"index":3,"name":"out.1","description":"Speakers","mute":false,
        "volume":{"front-left":{"value_percent":"48%"},"front-right":{"value_percent":"52%"}}}]"#;
    const IN: &str = r#"[{"index":7,"name":"in.1","description":"Microphone","mute":true,
        "volume":{"mono":{"value_percent":"106%"}}}]"#;
    const PLAYBACK: &str = r#"[{"index":21,"client":"9","owner_module":"1","sink":3,"mute":true,
       "volume":{"mono":{"value_percent":"20%"}},"properties":{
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
    fn read_upstream_json_devices_defaults_channels_and_playback() {
        let model = presented();
        let data = model.snapshot.as_ref().unwrap();
        assert!(data.outputs[0].is_default && data.inputs[0].is_default);
        assert_eq!(data.outputs[0].volume_percent, Some(50));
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
                vec!["set-sink-volume", "out.1", "45%"],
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
