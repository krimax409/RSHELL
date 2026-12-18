//! Pinned apps, folders and launch history, persisted as JSON in
//! `$XDG_STATE_HOME/rshell/start-menu.json`.
//!
//! `version: 3` adds folders: an entry of `pinned` is an app id or
//! `{"name": ..., "apps": [...]}`. Version 2 (ids only) is still read, so the first run
//! imports the Quickshell menu's state.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const VERSION: u32 = 3;
const MAX_RECENT: usize = 8;
pub const DEFAULT_FOLDER_NAME: &str = "Папка";
const DEFAULT_PINS: &[&str] = &[
    "firefox",
    "google-chrome",
    "kitty",
    "code",
    "dev.zed.Zed",
    "nemo",
    "org.telegram.desktop",
    "spotify",
    "steam",
];

/// One pinned entry. A folder always holds at least two apps: removing the second to last
/// turns it back into a plain pin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Pin {
    App(String),
    Folder { name: String, apps: Vec<String> },
}

impl Pin {
    fn contains(&self, id: &str) -> bool {
        match self {
            Pin::App(a) => a == id,
            Pin::Folder { apps, .. } => apps.iter().any(|a| a == id),
        }
    }
}

/// What is being dragged: an app (pinned, in a folder or from "All"), or a whole folder
/// named by one of its apps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dragged {
    App(String),
    Folder(String),
}

/// Where it is dropped. A target is a pin key: an app id that names the pin holding it.
/// App ids are unique across all pins, so any app of a folder names the folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DropAt {
    Before(String),
    After(String),
    /// Onto a pin: an app makes a new folder with it, a folder takes the app in.
    Into(String),
    /// After the last pin.
    End,
    /// Next to an app inside the same folder.
    InFolder { target: String, after: bool },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct State {
    pub version: u32,
    pub pinned: Vec<Pin>,
    #[serde(default)]
    pub recent: Vec<String>,
}

static JSON_LOCK: Mutex<()> = Mutex::new(());

/// Unique suffix for temporary and backup files: pid, a per-process counter and the
/// wall-clock time in nanoseconds.
fn unique_suffix() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{}-{}-{}", std::process::id(), counter, nanos)
}

fn sibling_file(path: &Path, suffix: &str) -> PathBuf {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    path.with_file_name(format!("{name}{suffix}"))
}

/// Writes all bytes to a uniquely named temp file in the same directory, fsyncs it,
/// renames it over `path`, and best-effort fsyncs the directory. Removes the temp file
/// on any failure.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent)?;
    let tmp = path.with_file_name(format!(
        ".{}.tmp-{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        unique_suffix()
    ));
    let result = (|| -> io::Result<()> {
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        if let Ok(dir) = fs::File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Moves a corrupt file aside to a unique `*.corrupt-*` sibling and logs
/// it. Returns `Ok(None)` if the file vanished on its own.
pub(crate) fn backup_corrupt(path: &Path, reason: &str) -> io::Result<Option<PathBuf>> {
    let backup = sibling_file(path, &format!(".corrupt-{}", unique_suffix()));
    match fs::rename(path, &backup) {
        Ok(()) => {
            eprintln!(
                "start-menu: {} is unreadable ({reason}); backed up to {}",
                path.display(),
                backup.display()
            );
            Ok(Some(backup))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => {
            eprintln!(
                "start-menu: {} is unreadable ({reason}); cannot back it up: {err}",
                path.display()
            );
            Err(err)
        }
    }
}

/// Read-modify-write one top-level key of a JSON object file, preserving every other key
/// (including unknown ones). Serialized within this process by a global mutex. A missing
/// file starts from an empty object. Invalid data is backed up as `*.corrupt-*`;
/// an I/O failure leaves the existing file alone.
pub(crate) fn update_json_key(path: &Path, key: &str, new_value: serde_json::Value) -> io::Result<()> {
    let _guard = JSON_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut map = match fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(serde_json::Value::Object(map)) => map,
            Ok(_) => {
                backup_corrupt(path, "not a JSON object")?;
                serde_json::Map::new()
            }
            Err(err) => {
                backup_corrupt(path, &format!("invalid JSON: {err}"))?;
                serde_json::Map::new()
            }
        },
        Err(err) if err.kind() == io::ErrorKind::NotFound => serde_json::Map::new(),
        Err(err) if err.kind() == io::ErrorKind::InvalidData => {
            backup_corrupt(path, "invalid UTF-8")?;
            serde_json::Map::new()
        }
        Err(err) => return Err(err),
    };
    map.insert(key.to_string(), new_value);
    let mut text = serde_json::to_string_pretty(&serde_json::Value::Object(map))
        .map_err(io::Error::other)?;
    text.push('\n');
    write_atomic(path, text.as_bytes())
}

fn write_state(path: &Path, state: &State) -> io::Result<()> {
    // Refuse to replace a file we could not read or that belongs to a newer
    // release. Also check here: the on-disk file can change after startup.
    let _ = read_state_file(path)?;
    let mut text = serde_json::to_string_pretty(state).map_err(io::Error::other)?;
    text.push('\n');
    write_atomic(path, text.as_bytes())
}

struct WriterShared {
    path: PathBuf,
    state: Mutex<WriterState>,
    cond: Condvar,
}

struct WriterState {
    pending: Option<State>,
    writing: bool,
    started: bool,
    last_save_ok: bool,
}

/// Single background writer: coalesces rapid saves to the latest snapshot and writes it
/// atomically. Started lazily on the first save.
struct StateWriter {
    shared: Arc<WriterShared>,
}

impl StateWriter {
    fn new(path: PathBuf) -> Self {
        Self {
            shared: Arc::new(WriterShared {
                path,
                state: Mutex::new(WriterState {
                    pending: None,
                    writing: false,
                    started: false,
                    last_save_ok: true,
                }),
                cond: Condvar::new(),
            }),
        }
    }

    fn save(&self, state: State) {
        let fallback = {
            let mut inner = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            inner.pending = Some(state);
            if inner.started {
                None
            } else {
                let shared = Arc::clone(&self.shared);
                match std::thread::Builder::new()
                    .name("state-writer".into())
                    .spawn(move || writer_loop(shared))
                {
                    Ok(_) => {
                        inner.started = true;
                        None
                    }
                    Err(err) => {
                        eprintln!("start-menu: cannot start state writer: {err}");
                        inner.pending.take()
                    }
                }
            }
        };
        if let Some(state) = fallback {
            let result = write_state(&self.shared.path, &state);
            if let Err(err) = &result {
                eprintln!("start-menu: cannot save {}: {err}", self.shared.path.display());
            }
            self.shared.state.lock().unwrap_or_else(|e| e.into_inner()).last_save_ok = result.is_ok();
        }
        self.shared.cond.notify_all();
    }

    fn flush(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut inner = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if inner.pending.is_none() && !inner.writing {
                return inner.last_save_ok;
            }
            let now = Instant::now();
            if now >= deadline {
                return inner.pending.is_none() && !inner.writing && inner.last_save_ok;
            }
            let remaining = deadline.saturating_duration_since(now);
            let (guard, _) = self
                .shared
                .cond
                .wait_timeout(inner, remaining)
                .unwrap_or_else(|e| e.into_inner());
            inner = guard;
        }
    }
}

fn writer_loop(shared: Arc<WriterShared>) {
    loop {
        let state = {
            let mut inner = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            while inner.pending.is_none() {
                inner = shared.cond.wait(inner).unwrap_or_else(|e| e.into_inner());
            }
            inner.writing = true;
            inner.pending.take().expect("pending is Some")
        };
        let result = write_state(&shared.path, &state);
        if let Err(err) = &result {
            eprintln!("start-menu: cannot save {}: {err}", shared.path.display());
        }
        let mut inner = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        inner.last_save_ok = result.is_ok();
        inner.writing = false;
        shared.cond.notify_all();
    }
}

fn writer() -> &'static StateWriter {
    static WRITER: OnceLock<StateWriter> = OnceLock::new();
    WRITER.get_or_init(|| StateWriter::new(path()))
}

fn state_home() -> PathBuf {
    crate::apps::xdg_home("XDG_STATE_HOME", ".local/state")
        .unwrap_or_else(|| PathBuf::from(".local/state"))
}

fn path() -> PathBuf {
    state_home().join("rshell/start-menu.json")
}

fn legacy_path() -> PathBuf {
    state_home().join("win11-start-menu/state.json")
}

fn default_state() -> State {
    State {
        version: VERSION,
        pinned: DEFAULT_PINS.iter().map(|s| Pin::App(s.to_string())).collect(),
        recent: Vec::new(),
    }
}

/// Corrupt data is recoverable after a backup. A read/backup error or unsupported
/// newer format must never authorize overwriting this path.
fn read_state_file(path: &Path) -> io::Result<Option<State>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    #[derive(Deserialize)]
    struct StateVersion {
        version: u32,
    }
    if let Ok(format) = serde_json::from_slice::<StateVersion>(&bytes)
        && format.version > VERSION
    {
        return Err(io::Error::other(format!(
            "version {} was written by a newer RSHELL", format.version,
        )));
    }
    match serde_json::from_slice::<State>(&bytes) {
        Ok(state) if matches!(state.version, 2 | VERSION) => Ok(Some(state)),
        Ok(state) => {
            backup_corrupt(path, &format!("unsupported version {}", state.version))?;
            Ok(None)
        }
        Err(err) => {
            backup_corrupt(path, &format!("invalid JSON: {err}"))?;
            Ok(None)
        }
    }
}

fn load_from(primary: &Path, legacy: &Path) -> State {
    fn load(path: &Path) -> Option<State> {
        match read_state_file(path) {
            Ok(state) => state,
            Err(err) => {
                eprintln!("start-menu: cannot read {}: {err}", path.display());
                None
            }
        }
    }
    let mut state = load(primary).or_else(|| load(legacy)).unwrap_or_else(default_state);
    state.version = VERSION;
    state.normalize();
    dedup(&mut state.recent);
    state.recent.truncate(MAX_RECENT);
    state
}

impl State {
    pub fn load() -> Self {
        load_from(&path(), &legacy_path())
    }

    /// Writes atomically (temp file + rename) on a single coalescing background writer.
    pub fn save(&self) {
        writer().save(self.clone());
    }

    /// Waits for queued writes. Returns false on timeout or a failed latest write.
    pub fn flush(timeout: Duration) -> bool {
        writer().flush(timeout)
    }

    /// Each app at most once, no empty ids, no folders of fewer than two apps.
    fn normalize(&mut self) {
        let mut seen = std::collections::HashSet::new();
        let mut keep = |id: &String| !id.is_empty() && seen.insert(id.clone());
        let mut pins = Vec::with_capacity(self.pinned.len());
        for pin in std::mem::take(&mut self.pinned) {
            match pin {
                Pin::App(id) => {
                    if keep(&id) {
                        pins.push(Pin::App(id));
                    }
                }
                Pin::Folder { name, mut apps } => {
                    apps.retain(&mut keep);
                    match apps.len() {
                        0 => {}
                        1 => pins.push(Pin::App(apps.remove(0))),
                        _ => pins.push(Pin::Folder { name, apps }),
                    }
                }
            }
        }
        self.pinned = pins;
    }

    pub fn is_pinned(&self, id: &str) -> bool {
        self.pinned.iter().any(|p| p.contains(id))
    }

    /// Unpins from wherever the app is (a folder too), or pins it at the end.
    pub fn toggle_pin(&mut self, id: &str) {
        if !self.take_app(id) {
            self.pinned.push(Pin::App(id.to_string()));
        }
    }

    pub fn record_launch(&mut self, id: &str) {
        self.recent.retain(|r| r != id);
        self.recent.insert(0, id.to_string());
        self.recent.truncate(MAX_RECENT);
    }

    /// The top-level index of the pin holding app `id`.
    fn index_of(&self, id: &str) -> Option<usize> {
        self.pinned.iter().position(|p| p.contains(id))
    }

    /// Removes app `id` from wherever it is pinned. A folder left with one app becomes
    /// that app, in the folder's place.
    fn take_app(&mut self, id: &str) -> bool {
        let Some(i) = self.index_of(id) else { return false };
        match &mut self.pinned[i] {
            Pin::App(_) => {
                self.pinned.remove(i);
            }
            Pin::Folder { apps, .. } => {
                apps.retain(|a| a != id);
                if apps.len() == 1 {
                    self.pinned[i] = Pin::App(apps.remove(0));
                }
            }
        }
        true
    }

    pub fn rename_folder(&mut self, key: &str, name: &str) {
        let name = name.trim();
        if let Some(Pin::Folder { name: n, .. }) = self.index_of(key).map(|i| &mut self.pinned[i]) {
            *n = if name.is_empty() { DEFAULT_FOLDER_NAME.to_string() } else { name.to_string() };
        }
    }

    /// Applies a drag and drop. Returns false when nothing changed.
    pub fn apply_drop(&mut self, dragged: &Dragged, at: &DropAt) -> bool {
        let target = match at {
            DropAt::Before(t) | DropAt::After(t) | DropAt::Into(t) => Some(t.as_str()),
            DropAt::InFolder { target, .. } => Some(target.as_str()),
            DropAt::End => None,
        };
        if let DropAt::InFolder { target, after } = at {
            let Dragged::App(id) = dragged else { return false };
            let Some(i) = self.index_of(target) else { return false };
            let Pin::Folder { apps, .. } = &mut self.pinned[i] else { return false };
            let Some(from) = apps.iter().position(|a| a == id) else { return false };
            let app = apps.remove(from);
            let to = apps.iter().position(|a| a == target).unwrap_or(apps.len()) + usize::from(*after);
            apps.insert(to, app);
            return true;
        }

        // Resolve the target before anything moves: a folder's key may be the very app
        // being dragged out of it.
        let mut target_index = match target {
            Some(t) => match self.index_of(t) {
                Some(i) => Some(i),
                None => return false,
            },
            None => None,
        };
        let into = matches!(at, DropAt::Into(_));
        let source = match dragged {
            Dragged::App(id) | Dragged::Folder(id) => self.index_of(id),
        };
        let pin = match dragged {
            Dragged::App(id) => {
                if let Some(s) = source
                    && target_index == Some(s)
                    && (into || matches!(self.pinned[s], Pin::App(_)))
                {
                    // Onto itself, or into the folder it is already in.
                    return false;
                }
                match source {
                    Some(s) if matches!(self.pinned[s], Pin::App(_)) => {
                        self.pinned.remove(s);
                        target_index = target_index.map(|t| if t > s { t - 1 } else { t });
                    }
                    // Out of a folder: the folder (or the app it dissolves into) keeps
                    // its place.
                    Some(_) => {
                        self.take_app(id);
                    }
                    None => {}
                }
                Pin::App(id.clone())
            }
            Dragged::Folder(_) => {
                // Folders do not nest.
                let Some(s) = source else { return false };
                if into || target_index == Some(s) {
                    return false;
                }
                target_index = target_index.map(|t| if t > s { t - 1 } else { t });
                self.pinned.remove(s)
            }
        };
        match (at, target_index) {
            (DropAt::Before(_), Some(i)) => self.pinned.insert(i, pin),
            (DropAt::After(_), Some(i)) => self.pinned.insert(i + 1, pin),
            (DropAt::Into(_), Some(i)) => {
                let Pin::App(id) = pin else { unreachable!("folders are rejected above") };
                match &mut self.pinned[i] {
                    Pin::Folder { apps, .. } => apps.push(id),
                    Pin::App(t) => {
                        self.pinned[i] = Pin::Folder {
                            name: DEFAULT_FOLDER_NAME.to_string(),
                            apps: vec![std::mem::take(t), id],
                        }
                    }
                }
            }
            _ => self.pinned.push(pin),
        }
        true
    }
}

fn dedup(ids: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    ids.retain(|id| !id.is_empty() && seen.insert(id.clone()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str) -> Pin {
        Pin::App(id.into())
    }

    fn folder(apps: &[&str]) -> Pin {
        Pin::Folder { name: DEFAULT_FOLDER_NAME.into(), apps: apps.iter().map(|s| s.to_string()).collect() }
    }

    fn state(pins: Vec<Pin>) -> State {
        State { version: VERSION, pinned: pins, recent: Vec::new() }
    }

    fn drag(s: &mut State, what: Dragged, at: DropAt) -> bool {
        s.apply_drop(&what, &at)
    }

    fn a(id: &str) -> Dragged {
        Dragged::App(id.into())
    }

    #[test]
    fn reads_version_2_and_writes_folders() {
        let v2: State = serde_json::from_str(r#"{"version":2,"pinned":["a","b"],"recent":[]}"#).unwrap();
        assert_eq!(v2.pinned, vec![app("a"), app("b")]);
        let json = serde_json::to_string(&state(vec![app("a"), folder(&["b", "c"])])).unwrap();
        assert!(json.contains(r#""pinned":["a",{"name":"Папка","apps":["b","c"]}]"#), "{json}");
        let back: State = serde_json::from_str(&json).unwrap();
        assert_eq!(back.pinned, vec![app("a"), folder(&["b", "c"])]);
    }

    #[test]
    fn normalize_dedups_and_dissolves_small_folders() {
        let mut s = state(vec![app("a"), folder(&["a", "b"]), folder(&["c", "c", "d"]), folder(&[])]);
        s.normalize();
        assert_eq!(s.pinned, vec![app("a"), app("b"), folder(&["c", "d"])]);
    }

    #[test]
    fn reorders_pins() {
        let mut s = state(vec![app("a"), app("b"), app("c")]);
        assert!(drag(&mut s, a("a"), DropAt::After("c".into())));
        assert_eq!(s.pinned, vec![app("b"), app("c"), app("a")]);
        assert!(drag(&mut s, a("a"), DropAt::Before("b".into())));
        assert_eq!(s.pinned, vec![app("a"), app("b"), app("c")]);
        assert!(!drag(&mut s, a("b"), DropAt::Before("b".into())));
        assert!(!drag(&mut s, a("b"), DropAt::Into("b".into())));
    }

    #[test]
    fn makes_and_fills_folders() {
        let mut s = state(vec![app("a"), app("b"), app("c")]);
        assert!(drag(&mut s, a("c"), DropAt::Into("a".into())));
        assert_eq!(s.pinned, vec![folder(&["a", "c"]), app("b")]);
        assert!(drag(&mut s, a("b"), DropAt::Into("a".into())));
        assert_eq!(s.pinned, vec![folder(&["a", "c", "b"])]);
        // An app from "All" goes straight into a folder.
        assert!(drag(&mut s, a("x"), DropAt::Into("c".into())));
        assert_eq!(s.pinned, vec![folder(&["a", "c", "b", "x"])]);
        // Into its own folder: nothing to do.
        assert!(!drag(&mut s, a("b"), DropAt::Into("a".into())));
    }

    #[test]
    fn moving_out_of_a_folder_dissolves_it_at_two() {
        let mut s = state(vec![folder(&["a", "b"]), app("c")]);
        assert!(drag(&mut s, a("a"), DropAt::After("c".into())));
        assert_eq!(s.pinned, vec![app("b"), app("c"), app("a")]);
        // Out next to its own folder, whose key is the dragged app itself.
        let mut s = state(vec![folder(&["a", "b", "c"])]);
        assert!(drag(&mut s, a("a"), DropAt::After("a".into())));
        assert_eq!(s.pinned, vec![folder(&["b", "c"]), app("a")]);
        let mut s = state(vec![folder(&["a", "b"])]);
        assert!(drag(&mut s, a("a"), DropAt::Before("a".into())));
        assert_eq!(s.pinned, vec![app("a"), app("b")]);
        let mut s = state(vec![folder(&["a", "b", "c"])]);
        assert!(drag(&mut s, a("b"), DropAt::Before("a".into())));
        assert_eq!(s.pinned, vec![app("b"), folder(&["a", "c"])]);
    }

    #[test]
    fn moves_folders_but_never_nests_them() {
        let mut s = state(vec![folder(&["a", "b"]), app("c"), folder(&["d", "e"])]);
        assert!(drag(&mut s, Dragged::Folder("a".into()), DropAt::End));
        assert_eq!(s.pinned, vec![app("c"), folder(&["d", "e"]), folder(&["a", "b"])]);
        assert!(!drag(&mut s, Dragged::Folder("a".into()), DropAt::Into("d".into())));
        assert!(!drag(&mut s, Dragged::Folder("a".into()), DropAt::Before("b".into())));
        assert!(drag(&mut s, Dragged::Folder("a".into()), DropAt::Before("c".into())));
        assert_eq!(s.pinned, vec![folder(&["a", "b"]), app("c"), folder(&["d", "e"])]);
    }

    #[test]
    fn reorders_inside_a_folder() {
        let mut s = state(vec![folder(&["a", "b", "c"])]);
        assert!(drag(&mut s, a("a"), DropAt::InFolder { target: "c".into(), after: true }));
        assert_eq!(s.pinned, vec![folder(&["b", "c", "a"])]);
        assert!(drag(&mut s, a("a"), DropAt::InFolder { target: "b".into(), after: false }));
        assert_eq!(s.pinned, vec![folder(&["a", "b", "c"])]);
    }

    #[test]
    fn unpin_from_a_folder_and_rename() {
        let mut s = state(vec![folder(&["a", "b"]), app("c")]);
        assert!(s.is_pinned("b"));
        s.toggle_pin("b");
        assert_eq!(s.pinned, vec![app("a"), app("c")]);
        s.toggle_pin("b");
        assert_eq!(s.pinned, vec![app("a"), app("c"), app("b")]);
        let mut s = state(vec![folder(&["a", "b"])]);
        s.rename_folder("b", "  Игры ");
        assert_eq!(s.pinned, vec![Pin::Folder { name: "Игры".into(), apps: vec!["a".into(), "b".into()] }]);
        s.rename_folder("a", "   ");
        assert_eq!(s.pinned, vec![folder(&["a", "b"])]);
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("rshell-state-test-{tag}-{}", unique_suffix()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn corrupt_backups(dir: &Path, name: &str) -> Vec<PathBuf> {
        let prefix = format!("{name}.corrupt-");
        let Ok(entry_iter) = fs::read_dir(dir) else { return Vec::new(); };
        let mut paths: Vec<PathBuf> = entry_iter
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(&prefix))
            })
            .collect();
        paths.sort();
        paths
    }

    fn dir_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn writes_state_atomically_without_leftover_temp_files() {
        let dir = TempDir::new("atomic");
        let path = dir.path().join("rshell/start-menu.json");
        let saved = state(vec![app("a"), folder(&["b", "c"])]);
        write_state(&path, &saved).unwrap();
        let loaded = load_from(&path, &dir.path().join("legacy.json"));
        assert_eq!(loaded.version, VERSION);
        assert_eq!(loaded.pinned, saved.pinned);
        assert!(fs::read_to_string(&path).unwrap().ends_with('\n'));
        assert_eq!(dir_names(path.parent().unwrap()), vec!["start-menu.json"]);
        assert!(corrupt_backups(path.parent().unwrap(), "start-menu.json").is_empty());
    }

    #[test]
    fn writer_flushes_latest_snapshot_under_concurrent_saves() {
        let dir = TempDir::new("writer");
        let path = dir.path().join("rshell/start-menu.json");
        let writer = Arc::new(StateWriter::new(path.clone()));
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let mut handles = Vec::new();
        for worker in 0..2 {
            let writer = Arc::clone(&writer);
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                for i in 0..250 {
                    writer.save(State {
                        version: VERSION,
                        pinned: vec![Pin::App(format!("{worker}-{i}"))],
                        recent: vec![format!("w{worker}-{i}")],
                    });
                }
            }));
        }
        barrier.wait();
        for handle in handles {
            handle.join().unwrap();
        }
        let final_state = State {
            version: VERSION,
            pinned: vec![app("final")],
            recent: vec!["final".into()],
        };
        writer.save(final_state.clone());
        assert!(writer.flush(Duration::from_secs(10)));
        let legacy = dir.path().join("legacy.json");
        let loaded = load_from(&path, &legacy);
        assert_eq!(loaded.version, VERSION);
        assert_eq!(loaded.pinned, final_state.pinned);
        assert_eq!(loaded.recent, final_state.recent);
        assert_eq!(dir_names(path.parent().unwrap()), vec!["start-menu.json"]);

        // The same writer can be used again after a flush.
        let next_state = State {
            version: VERSION,
            pinned: vec![app("after-flush")],
            recent: vec!["after".into()],
        };
        writer.save(next_state.clone());
        assert!(writer.flush(Duration::from_secs(10)));
        let loaded = load_from(&path, &legacy);
        assert_eq!(loaded.pinned, next_state.pinned);
        assert_eq!(loaded.recent, next_state.recent);
        assert!(corrupt_backups(path.parent().unwrap(), "start-menu.json").is_empty());
    }

    #[test]
    fn refuses_to_overwrite_a_newer_format_on_downgrade() {
        let dir = TempDir::new("future-version");
        let path = dir.path().join("start-menu.json");
        let future = br#"{"version":4,"pinned":[{"future":{"id":"first"}}]}"#;
        fs::write(&path, future).unwrap();
        let writer = StateWriter::new(path.clone());
        writer.save(default_state());
        assert!(!writer.flush(Duration::from_secs(2)));
        assert_eq!(fs::read(&path).unwrap(), future);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn read_failure_does_not_move_existing_directory() {
        let dir = TempDir::new("read-failure");
        let primary = dir.path().join("start-menu.json");
        fs::create_dir(&primary).unwrap();
        assert!(read_state_file(&primary).is_err());
        assert!(primary.is_dir());
        assert!(corrupt_backups(dir.path(), "start-menu.json").is_empty());
    }

    #[test]
    fn load_backs_up_corrupt_state_and_falls_back_to_default() {
        let dir = TempDir::new("corrupt");
        let primary_dir = dir.path().join("rshell");
        let primary = primary_dir.join("start-menu.json");
        let legacy = dir.path().join("win11-start-menu/state.json");

        // A missing file is not backed up.
        let loaded = load_from(&primary, &legacy);
        assert_eq!(loaded.version, VERSION);
        assert_eq!(loaded.pinned.len(), DEFAULT_PINS.len());
        assert!(corrupt_backups(&primary_dir, "start-menu.json").is_empty());

        // Invalid JSON is moved aside, then the default state is returned.
        fs::create_dir_all(&primary_dir).unwrap();
        fs::write(&primary, "{not json").unwrap();
        let loaded = load_from(&primary, &legacy);
        assert_eq!(loaded.version, VERSION);
        assert_eq!(loaded.pinned.len(), DEFAULT_PINS.len());
        let backups = corrupt_backups(&primary_dir, "start-menu.json");
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read_to_string(&backups[0]).unwrap(), "{not json");
        assert!(!primary.exists());

        // An obsolete older format can be backed up and migrated.
        fs::write(&primary, r#"{"version":1,"pinned":["x"]}"#).unwrap();
        let loaded = load_from(&primary, &legacy);
        assert_eq!(loaded.version, VERSION);
        assert_eq!(loaded.pinned.len(), DEFAULT_PINS.len());
        let backups = corrupt_backups(&primary_dir, "start-menu.json");
        assert_eq!(backups.len(), 2);
        assert!(backups.iter().any(|p| fs::read_to_string(p).unwrap() == r#"{"version":1,"pinned":["x"]}"#));
        assert!(!primary.exists());

        // A corrupt primary falls back to a valid legacy file.
        fs::write(&primary, "garbage").unwrap();
        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        fs::write(&legacy, r#"{"version":2,"pinned":["legacy-app"],"recent":["r"]}"#).unwrap();
        let loaded = load_from(&primary, &legacy);
        assert_eq!(loaded.version, VERSION);
        assert_eq!(loaded.pinned, vec![app("legacy-app")]);
        assert_eq!(loaded.recent, vec!["r"]);
        assert_eq!(corrupt_backups(&primary_dir, "start-menu.json").len(), 3);
    }

    #[test]
    fn round_trips_version_2_and_3() {
        let dir = TempDir::new("roundtrip");
        let primary = dir.path().join("start-menu.json");
        let legacy = dir.path().join("legacy.json");

        fs::write(&primary, r#"{"version":2,"pinned":["a","b"],"recent":["a"]}"#).unwrap();
        let v2 = load_from(&primary, &legacy);
        assert_eq!(v2.version, VERSION);
        assert_eq!(v2.pinned, vec![app("a"), app("b")]);
        assert_eq!(v2.recent, vec!["a"]);
        write_state(&primary, &v2).unwrap();
        let saved: serde_json::Value = serde_json::from_str(&fs::read_to_string(&primary).unwrap()).unwrap();
        assert_eq!(saved["version"], VERSION);

        let v3 = State {
            version: VERSION,
            pinned: vec![app("a"), folder(&["b", "c"])],
            recent: vec!["a".into(), "b".into()],
        };
        write_state(&primary, &v3).unwrap();
        let loaded = load_from(&primary, &legacy);
        assert_eq!(loaded.version, VERSION);
        assert_eq!(loaded.pinned, v3.pinned);
        assert_eq!(loaded.recent, v3.recent);
        assert!(corrupt_backups(dir.path(), "start-menu.json").is_empty());
    }

    #[test]
    fn update_json_key_preserves_unknown_keys_and_is_atomic() {
        let dir = TempDir::new("json-key");
        let path = dir.path().join("rshell/bar.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"{
  "autohide": true,
  "opacity": 0.78,
  "future_setting": {"nested": [1, 2, 3]},
  "tray_hidden": ["Throne"]
}"#,
        )
        .unwrap();
        update_json_key(&path, "seconds", serde_json::Value::Bool(true)).unwrap();
        let value: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(value["autohide"], true);
        assert_eq!(value["opacity"], 0.78);
        assert_eq!(value["future_setting"], serde_json::json!({"nested": [1, 2, 3]}));
        assert_eq!(value["tray_hidden"], serde_json::json!(["Throne"]));
        assert_eq!(value["seconds"], true);
        assert_eq!(dir_names(path.parent().unwrap()), vec!["bar.json"]);

        let missing = dir.path().join("rshell/new.json");
        update_json_key(&missing, "autohide", serde_json::Value::Bool(false)).unwrap();
        let value: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&missing).unwrap()).unwrap();
        assert_eq!(value, serde_json::json!({"autohide": false}));
        assert!(corrupt_backups(path.parent().unwrap(), "new.json").is_empty());
    }

    #[test]
    fn update_json_key_serializes_concurrent_writers() {
        let dir = TempDir::new("json-key-concurrent");
        let path = dir.path().join("bar.json");
        let mut handles = Vec::new();
        for key in ["autohide", "seconds"] {
            let path = path.clone();
            handles.push(std::thread::spawn(move || {
                for i in 0..25 {
                    update_json_key(&path, key, serde_json::Value::from(i % 2 == 0)).unwrap();
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        let value: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert!(value.get("autohide").is_some());
        assert!(value.get("seconds").is_some());
    }

    #[test]
    fn update_json_key_backs_up_corrupt_or_non_object_file() {
        let dir = TempDir::new("json-key-corrupt");
        let path = dir.path().join("bar.json");

        fs::write(&path, "{broken").unwrap();
        update_json_key(&path, "seconds", serde_json::Value::Bool(true)).unwrap();
        let backups = corrupt_backups(dir.path(), "bar.json");
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read_to_string(&backups[0]).unwrap(), "{broken");
        let value: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(value, serde_json::json!({"seconds": true}));

        fs::write(&path, "[]").unwrap();
        update_json_key(&path, "autohide", serde_json::Value::Bool(true)).unwrap();
        let backups = corrupt_backups(dir.path(), "bar.json");
        assert_eq!(backups.len(), 2);
        assert!(backups.iter().any(|p| fs::read_to_string(p).unwrap() == "[]"));
        let value: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(value, serde_json::json!({"autohide": true}));
    }
}
