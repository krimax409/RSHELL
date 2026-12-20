//! Native RSHELL catalogue/search with independent lab and opt-in session sources.
use crate::{Result, apps, search, state};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn euid() -> u32 {
    // SAFETY: Linux geteuid has no pointers or preconditions.
    unsafe { libc::geteuid() }
}

fn private_dir(path: &Path) -> bool {
    path.canonicalize().is_ok_and(|canonical| canonical == path)
        && fs::symlink_metadata(path)
            .is_ok_and(|m| m.is_dir() && m.uid() == euid() && m.mode() & 0o7777 == 0o700)
}

fn private_file(path: &Path, max: u64) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| {
        m.is_file()
            && m.uid() == euid()
            && m.nlink() == 1
            && m.mode() & 0o022 == 0
            && m.len() <= max
    })
}

pub(crate) struct Catalog {
    apps: Vec<apps::AppEntry>,
    index: Vec<search::SearchRow>,
    selected: Option<usize>,
    state: state::State,
    launch_mode: LaunchMode,
    recent_path: Option<PathBuf>,
    recent_first_run: bool,
}

/// A folder rename targets the original group, not its old row position.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FolderRenameTarget {
    name: String,
    ids: Vec<String>,
}

impl FolderRenameTarget {
    pub fn name(&self) -> &str {
        &self.name
    }
}

enum LaunchMode {
    Lab {
        bin: PathBuf,
        runtime: PathBuf,
        display: String,
    },
    #[allow(dead_code)]
    ClassicLab {
        root: PathBuf,
    },
    Session,
}

impl Catalog {
    pub fn from_lab(runtime: &Path, display: &str) -> Result<Self> {
        let data = runtime.join("catalog");
        let empty = runtime.join("empty");
        let bin = runtime.join("bin");
        let home = runtime.join("home");
        let state_root = runtime.join("state");
        let applications = data.join("applications");
        for (key, expected) in [
            ("XDG_DATA_HOME", &data),
            ("XDG_DATA_DIRS", &empty),
            ("HOME", &home),
            ("XDG_CONFIG_HOME", &empty),
            ("XDG_STATE_HOME", &state_root),
            ("PATH", &bin),
        ] {
            if std::env::var_os(key).as_deref() != Some(expected.as_os_str())
                || !private_dir(expected)
            {
                return Err(
                    format!("{key} must name the exact private lab fixture directory").into(),
                );
            }
        }
        if !private_dir(&applications) || fs::read_dir(&empty)?.next().is_some() {
            return Err("isolated catalog requires a flat private applications folder and empty data fallback".into());
        }
        let mut count = 0;
        for entry in fs::read_dir(&applications)? {
            let path = entry?.path();
            count += 1;
            if count > 4096
                || path.extension().is_none_or(|ext| ext != "desktop")
                || !private_file(&path, 1024 * 1024)
            {
                return Err("unexpected file in the isolated desktop catalogue".into());
            }
            // Do not allow metadata to probe TryExec on the host or claim D-Bus activation.
            let contents = fs::read_to_string(path)?;
            if contents
                .lines()
                .filter_map(|line| line.split_once('='))
                .any(|(key, _)| matches!(key.trim(), "TryExec" | "DBusActivatable"))
            {
                return Err("lab catalogue does not allow TryExec or D-Bus activation".into());
            }
        }
        let mut catalog = apps::load_apps();
        catalog.retain(|app| authorized(app, &bin));
        if catalog.is_empty() {
            return Err("no executable lab desktop entries".into());
        }
        let state_file = state_root.join("rshell/start-menu.json");
        if !private_dir(&state_root.join("rshell")) || !private_file(&state_file, 1024 * 1024) {
            return Err("missing private lab RSHELL state".into());
        }
        let state: state::State = serde_json::from_slice(&fs::read(state_file)?)?;
        if state.version != 3 {
            return Err("expected version 3 lab RSHELL state".into());
        }
        let index = catalog.iter().map(search::SearchRow::new).collect();
        let mut result = Self {
            apps: catalog,
            index,
            state,
            selected: None,
            recent_path: None,
            recent_first_run: false,
            launch_mode: LaunchMode::Lab {
                bin,
                runtime: runtime.to_owned(),
                display: display.to_owned(),
            },
        };
        result.update("");
        Ok(result)
    }

    // The dedicated live entry authenticates the compositor before calling this.
    // The isolated lab entry never consults this source.
    #[allow(dead_code)]
    pub fn from_session() -> Result<Self> {
        Self::session_catalog(apps::load_apps())
    }

    /// Separate stock-UI fixture source; never widens the spike's lab allowlist.
    #[allow(dead_code)]
    pub fn from_classic_lab(root: &Path, display: &str) -> Result<Self> {
        if root.parent() != Some(Path::new("/tmp"))
            || !root
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("rs-ui-"))
            || !private_dir(root)
            || !private_dir(&root.join("r"))
            || std::env::var("WAYLAND_DISPLAY").as_deref() != Ok(display)
            || std::env::var_os("WAYLAND_SOCKET").is_some()
        {
            return Err("invalid guarded Classic UI fixture root or display".into());
        }
        for (key, path) in [
            ("HOME", root.to_owned()),
            ("XDG_RUNTIME_DIR", root.join("r")),
            ("XDG_DATA_HOME", root.join("data")),
            ("XDG_DATA_DIRS", root.join("data")),
            ("XDG_CONFIG_HOME", root.join("config")),
            ("XDG_CONFIG_DIRS", root.join("config")),
            ("XDG_STATE_HOME", root.join("state")),
        ] {
            if std::env::var_os(key).as_deref() != Some(path.as_os_str()) || !owned_dir(&path) {
                return Err(format!("invalid fixture {key}").into());
            }
        }
        let applications = root.join("data/applications");
        let state_dir = root.join("state/rshell");
        let cfg_dir = root.join("config/rshell");
        if !owned_dir(&applications) || !owned_dir(&state_dir) || !owned_dir(&cfg_dir) {
            return Err("invalid Classic fixture directories".into());
        }
        // Diagnostic receipts exist only after the actual guarded CI root has
        // been authenticated. Never emit path/name data or touch the live path.
        let trace_boot = std::env::var_os("RSHELL_CLASSIC_LAB_BOOT_TRACE").is_some_and(|v| v == "1");
        let mut started = trace_boot.then(std::time::Instant::now);
        let mut stamp = |name: &str, entries: usize| {
            if let Some(before) = started {
                let now = std::time::Instant::now();
                eprintln!(
                    "classic-boot-catalog phase={name} elapsed_ns={} entries={entries}",
                    now.duration_since(before).as_nanos()
                );
                started = Some(std::time::Instant::now());
            }
        };
        let mut validated = 0;
        for (i, entry) in fs::read_dir(applications)?.enumerate() {
            let path = entry?.path();
            if i >= 4096
                || path.extension().is_none_or(|x| x != "desktop")
                || !private_file(&path, 1024 * 1024)
            {
                return Err("unexpected Classic fixture entry".into());
            }
            if fs::read_to_string(path)?
                .lines()
                .filter_map(|line| line.split_once('='))
                .any(|(key, _)| matches!(key.trim(), "TryExec" | "DBusActivatable"))
            {
                return Err("Classic fixture cannot probe TryExec or activate D-Bus".into());
            }
            validated = i + 1;
        }
        stamp("fixture-validation", validated);
        let mut apps = apps::load_apps();
        stamp("desktop-parse", apps.len());
        apps.retain(classic_fixture_exec);
        for app in &mut apps {
            app.icon_path = app.icon.as_ref().map(PathBuf::from).filter(|path| {
                path.parent() == Some(root)
                    && path.extension().is_some_and(|ext| ext == "svg")
                    && private_file(path, 1024 * 1024)
            });
            // Do not expose a rejected raw icon path to a renderer fallback.
            if app.icon_path.is_none() {
                app.icon = None;
            }
        }
        stamp("fixture-app-filter", apps.len());
        let mut catalog = Self::session_catalog(apps)?;
        stamp("catalog-model", catalog.entries().len());
        let state_path = state_dir.join("start-menu.json");
        if !private_file(&state_path, 1024 * 1024) {
            return Err("invalid Classic fixture state".into());
        }
        catalog.state = read_classic_state(&state_path)?.0;
        catalog.recent_path = Some(state_path);
        catalog.launch_mode = LaunchMode::ClassicLab {
            root: root.to_owned(),
        };
        catalog.update("");
        stamp("state-and-initial-query", catalog.entries().len());
        Ok(catalog)
    }

    #[allow(dead_code)] // Called by the separately built Classic surface.
    pub fn from_classic_session() -> Result<Self> {
        let path = apps::xdg_home("XDG_STATE_HOME", ".local/state")
            .ok_or("Classic requires XDG_STATE_HOME or HOME")?
            .join("rshell/start-menu.json");
        // The text catalogue is needed for search. Theme traversal and decode
        // are separate and only start once the first interactive frame is sent.
        let mut catalog = Self::session_catalog(apps::load_apps())?;
        let legacy = path
            .parent()
            .and_then(Path::parent)
            .map(|home| home.join("win11-start-menu/state.json"));
        catalog.state = match read_classic_state(&path) {
            Ok((value, _)) => {
                if value.version == 3 {
                    catalog.recent_path = Some(path.clone());
                }
                value
            }
            Err(_) => legacy
                .and_then(|path| read_classic_state(&path).ok().map(|(value, _)| value))
                .unwrap_or_else(|| {
                    if virgin_state(&path).is_ok() {
                        catalog.recent_path = Some(path.clone());
                        catalog.recent_first_run = true;
                    }
                    classic_defaults()
                }),
        };
        catalog.update("");
        Ok(catalog)
    }

    #[allow(dead_code)]
    pub fn entries(&self) -> &[apps::AppEntry] {
        &self.apps
    }
    pub fn icon_seeds(&self) -> Vec<(String, Option<String>)> {
        self.apps
            .iter()
            .map(|app| (app.id.clone(), app.icon.clone()))
            .collect()
    }

    pub fn receive_icon_paths(&mut self, paths: Vec<(String, Option<PathBuf>)>) -> bool {
        let mut changed = false;
        for (app, (id, path)) in self.apps.iter_mut().zip(paths) {
            if app.id == id && app.icon_path != path {
                app.icon_path = path;
                changed = true;
            }
        }
        changed
    }

    pub fn toggle_classic_pin(&mut self, index: usize) -> bool {
        let Some(app) = self.apps.get(index) else {
            return false;
        };
        let mut next = self.state.clone();
        next.toggle_pin(&app.id);
        self.install_pins(next.pinned)
    }

    pub fn drop_classic_pin(&mut self, dragged: &state::Dragged, at: &state::DropAt) -> bool {
        let mut next = self.state.clone();
        if !next.apply_drop(dragged, at) || next.pinned == self.state.pinned {
            return false;
        }
        self.install_pins(next.pinned)
    }

    pub fn folder_rename_target(&self, index: usize) -> Option<FolderRenameTarget> {
        self.recent_path.as_ref()?;
        if self.recent_first_run || self.state.version != 3 {
            return None;
        }
        let state::Pin::Folder { name, apps } = self.state.pinned.get(index)? else {
            return None;
        };
        let key = apps.first().filter(|id| !id.is_empty())?;
        // Do not let the shared rename select another pin in a manually
        // edited file where this member id appears in more than one group.
        let mut matches = self
            .state
            .pinned
            .iter()
            .enumerate()
            .filter(|(_, p)| match p {
                state::Pin::App(id) => id == key,
                state::Pin::Folder { apps, .. } => apps.iter().any(|id| id == key),
            });
        if matches.next().map(|(i, _)| i) != Some(index) || matches.next().is_some() {
            return None;
        }
        Some(FolderRenameTarget {
            name: name.clone(),
            ids: apps.clone(),
        })
    }

    /// True only when a changed name was persisted.
    pub fn commit_folder_rename(&mut self, target: &FolderRenameTarget, name: &str) -> bool {
        let name = name.trim();
        if name == target.name
            || name.chars().take(41).count() > 40
            || name.chars().any(char::is_control)
        {
            return false;
        }
        let Some(index) = self.state.pinned.iter().position(|pin| {
            matches!(pin, state::Pin::Folder { name, apps } if *name == target.name && *apps == target.ids)
        }) else {
            return false;
        };
        if self.folder_rename_target(index).as_ref() != Some(target) {
            return false;
        }
        let mut next = self.state.clone();
        next.rename_folder(&target.ids[0], name);
        next.pinned != self.state.pinned && self.install_pins_edit(next.pinned, Some(index))
    }

    fn install_pins(&mut self, pins: Vec<state::Pin>) -> bool {
        self.install_pins_edit(pins, None)
    }

    fn install_pins_edit(&mut self, pins: Vec<state::Pin>, renamed_folder: Option<usize>) -> bool {
        if let Some(path) = self.recent_path.as_deref() {
            let result = if self.recent_first_run {
                // Initial pins need the same private, atomic creation as a first launch.
                let mut next = classic_defaults();
                next.pinned = pins.clone();
                create_classic_document(path, &next)
            } else {
                persist_classic_document(path, |doc, validated| {
                    if validated.pinned != self.state.pinned {
                        return Err("pinned state changed since the launcher opened".into());
                    }
                    if let Some(index) = renamed_folder {
                        // Only the name changes; preserve other fields even
                        // inside the original raw pinned folder object.
                        let Some(state::Pin::Folder { name, .. }) = pins.get(index) else {
                            return Err("renamed pin is not a folder".into());
                        };
                        let slot = doc
                            .get_mut("pinned")
                            .and_then(serde_json::Value::as_array_mut)
                            .and_then(|pins| pins.get_mut(index))
                            .and_then(|folder| folder.get_mut("name"))
                            .ok_or("state folder name was not found")?;
                        *slot = serde_json::Value::String(name.clone());
                    } else {
                        doc["pinned"] = serde_json::to_value(&pins)?;
                    }
                    Ok(())
                })
            };
            if let Err(err) = result {
                eprintln!("start-menu: could not save pinned order: {err}");
                return false;
            }
            self.recent_first_run = false;
        }
        self.state.pinned = pins;
        true
    }

    #[allow(dead_code)]
    pub fn pins(&self) -> &[state::Pin] {
        &self.state.pinned
    }
    #[allow(dead_code)]
    pub fn recent(&self) -> &[String] {
        &self.state.recent
    }
    #[allow(dead_code)]
    pub fn ranked(&self, query: &str, limit: usize) -> Vec<usize> {
        let mut matches = search::search(&self.index, query);
        matches.truncate(limit);
        matches
    }

    #[cfg(test)]
    pub(crate) fn fixture(apps: Vec<apps::AppEntry>, pins: Vec<state::Pin>) -> Self {
        let mut catalog = Self::session_catalog(apps).unwrap();
        catalog.state.pinned = pins;
        catalog
    }

    fn session_catalog(apps: Vec<apps::AppEntry>) -> Result<Self> {
        if apps.is_empty() {
            return Err("no executable XDG desktop entries in this session".into());
        }
        let index = apps.iter().map(search::SearchRow::new).collect();
        let mut catalog = Self {
            apps,
            index,
            selected: None,
            // The trial neither loads recovery/migration paths nor writes the ordinary
            // RSHELL state. Its launch history exists only for this process.
            state: state::State {
                version: 3,
                pinned: Vec::new(),
                recent: Vec::new(),
            },
            recent_path: None,
            recent_first_run: false,
            launch_mode: LaunchMode::Session,
        };
        catalog.update("");
        Ok(catalog)
    }

    pub fn update(&mut self, query: &str) {
        if query.is_empty() {
            self.selected = self
                .state
                .recent
                .iter()
                .chain(self.state.pinned.iter().filter_map(|p| match p {
                    state::Pin::App(id) => Some(id),
                    state::Pin::Folder { .. } => None,
                }))
                .find_map(|id| self.apps.iter().position(|app| &app.id == id))
                .or(Some(0));
        } else {
            self.selected = search::search(&self.index, query).into_iter().next();
        }
    }

    pub fn label(&self) -> Option<&str> {
        self.selected.map(|i| self.apps[i].name.as_str())
    }

    pub fn launch(&mut self) -> io::Result<bool> {
        let Some(i) = self.selected else {
            return Ok(false);
        };
        self.launch_index(i)
    }

    pub fn launch_index(&mut self, i: usize) -> io::Result<bool> {
        let Some(app) = self.apps.get(i) else {
            return Ok(false);
        };
        if let LaunchMode::ClassicLab { root } = &self.launch_mode {
            if !classic_fixture_exec(app) {
                return Err(io::Error::other(
                    "Classic fixture must use harmless /bin/true",
                ));
            }
            let mut child = Command::new("/bin/true")
                .env_clear()
                .current_dir(root)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            self.state.record_launch(&app.id);
            return Ok(true);
        }
        let LaunchMode::Lab {
            bin,
            runtime,
            display,
        } = &self.launch_mode
        else {
            // Dispatch only from the user's existing click/Enter callback, using the
            // same terminal, scoped spawn/direct fallback, environment and cwd as RSHELL.
            apps::launch(app);
            self.state.record_launch(&app.id);
            if let Some(path) = self.recent_path.as_deref() {
                let result = if self.recent_first_run {
                    create_recent(path, &app.id)
                } else {
                    persist_recent(path, &app.id)
                };
                if result.is_ok() {
                    self.recent_first_run = false;
                }
                if let Err(err) = result {
                    eprintln!("start-menu: recent history kept in memory: {err}");
                }
            }
            return Ok(true);
        };
        if !authorized(app, bin) {
            return Err(io::Error::other("lab Exec changed since catalog load"));
        }
        // The ordinary launcher may use systemd-run and host activation sockets. This
        // lab-only runner starts the checked fixture command directly with an allowlist.
        let mut child = Command::new(&app.exec[0])
            .args(&app.exec[1..])
            .current_dir(runtime.join("home"))
            .env_clear()
            .env("XDG_RUNTIME_DIR", runtime)
            .env("WAYLAND_DISPLAY", display)
            .env("HOME", runtime.join("home"))
            .env("PATH", bin)
            .env("XDG_DATA_HOME", runtime.join("catalog"))
            .env("XDG_DATA_DIRS", runtime.join("empty"))
            .env("XDG_CONFIG_HOME", runtime.join("empty"))
            .env("XDG_STATE_HOME", runtime.join("state"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        // Never block the Wayland dispatch loop waiting for the launched app.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        self.state.record_launch(&app.id);
        Ok(true)
    }
}

fn owned_dir(path: &Path) -> bool {
    path.canonicalize().is_ok_and(|p| p == path)
        && fs::symlink_metadata(path)
            .is_ok_and(|m| m.is_dir() && m.uid() == euid() && m.mode() & 0o022 == 0)
}
fn classic_fixture_exec(app: &apps::AppEntry) -> bool {
    !app.terminal
        && app.working_dir.is_none()
        && matches!(app.exec.as_slice(), [exe] if exe == "/bin/true")
}

const MAX_STATE: u64 = 1024 * 1024;

fn classic_defaults() -> state::State {
    let pinned = [
        "firefox",
        "google-chrome",
        "kitty",
        "code",
        "dev.zed.Zed",
        "nemo",
        "org.telegram.desktop",
        "spotify",
        "steam",
    ]
    .into_iter()
    .map(|id| state::Pin::App(id.to_owned()))
    .collect();
    state::State {
        version: 3,
        pinned,
        recent: Vec::new(),
    }
}

fn read_classic_document(path: &Path) -> Result<(serde_json::Value, fs::Metadata)> {
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != euid() || meta.len() > MAX_STATE {
        return Err("invalid or oversized Classic state file".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_STATE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_STATE {
        return Err("Classic state grew past bound".into());
    }
    Ok((serde_json::from_slice(&bytes)?, meta))
}

fn read_classic_state(path: &Path) -> Result<(state::State, fs::Metadata)> {
    let (document, meta) = read_classic_document(path)?;
    let mut value: state::State = serde_json::from_value(document)?;
    if !matches!(value.version, 2 | 3) {
        return Err("unsupported Classic state version".into());
    }
    value.recent.truncate(8);
    Ok((value, meta))
}

fn absent(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

fn virgin_state(path: &Path) -> Result<()> {
    let dir = path.parent().ok_or("state has no parent")?;
    let home = dir.parent().ok_or("state has no home")?;
    if dir.file_name().and_then(|n| n.to_str()) != Some("rshell")
        || !home.is_absolute()
        || !owned_dir(home)
        || !absent(path)
        || !absent(&home.join("win11-start-menu"))
    {
        return Err("not an unoccupied owned state home".into());
    }
    if !absent(dir) && !private_dir(dir) {
        return Err("primary state directory is not private".into());
    }
    Ok(())
}

fn create_recent(path: &Path, id: &str) -> Result<()> {
    let mut state = classic_defaults();
    state.record_launch(id);
    create_classic_document(path, &state)
}

fn create_classic_document(path: &Path, state: &state::State) -> Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::{
        io::Write,
        os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    };
    static NEXT: AtomicU64 = AtomicU64::new(0);

    virgin_state(path)?;
    let dir = path.parent().ok_or("state has no parent")?;
    if absent(dir) {
        fs::DirBuilder::new().mode(0o700).create(dir)?;
    }
    if !private_dir(dir) {
        return Err("primary state directory is not private".into());
    }
    let before = fs::symlink_metadata(dir)?;
    let temp = dir.join(format!(
        ".classic-first-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = (|| -> Result<()> {
        serde_json::to_writer_pretty(&mut file, state)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        virgin_state(path)?;
        let after = fs::symlink_metadata(dir)?;
        if before.dev() != after.dev() || before.ino() != after.ino() {
            return Err("state directory changed before publication".into());
        }
        // A hard link publishes a fully written same-directory inode and
        // fails atomically if another writer created the state meanwhile.
        fs::hard_link(&temp, path)?;
        Ok(())
    })();
    let cleanup = fs::remove_file(&temp);
    result?;
    cleanup?;
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

// The launcher IPC lock excludes simultaneous stock/native daemons. Re-read the
// current file for each launch and fail closed on replacements during the write.
fn persist_recent(path: &Path, id: &str) -> Result<()> {
    persist_classic_document(path, |value, mut validated| {
        validated.record_launch(id);
        value["recent"] = serde_json::to_value(validated.recent)?;
        Ok(())
    })
}

fn persist_classic_document(
    path: &Path,
    edit: impl FnOnce(&mut serde_json::Value, state::State) -> Result<()>,
) -> Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);

    let parent = path.parent().ok_or("state has no parent")?;
    if !owned_dir(parent) {
        return Err("state parent is not an owned canonical directory".into());
    }
    let dir = fs::symlink_metadata(parent)?;
    let (mut value, meta) = read_classic_document(path)?;
    if meta.nlink() != 1 || meta.mode() & 0o222 == 0 || meta.mode() & 0o022 != 0 {
        return Err("managed state cannot be updated".into());
    }
    let validated: state::State = serde_json::from_value(value.clone())?;
    if validated.version != 3 {
        return Err("older or unknown state cannot be updated".into());
    }
    edit(&mut value, validated)?;
    let mut bytes = serde_json::to_vec_pretty(&value)?;
    bytes.push(b'\n');
    if bytes.len() as u64 > MAX_STATE {
        return Err("updated state exceeds the size limit".into());
    }
    let temp = parent.join(format!(
        ".classic-recent-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(meta.mode() & 0o700)
        .open(&temp)?;
    let result = (|| -> Result<()> {
        file.write_all(&bytes)?;
        file.sync_all()?;
        let same_identity =
            |a: &fs::Metadata, b: &fs::Metadata| a.dev() == b.dev() && a.ino() == b.ino();
        let latest = fs::symlink_metadata(path)?;
        if !owned_dir(parent)
            || !same_identity(&dir, &fs::symlink_metadata(parent)?)
            || !same_identity(&meta, &latest)
            || meta.ctime() != latest.ctime()
            || meta.ctime_nsec() != latest.ctime_nsec()
            || latest.nlink() != 1
        {
            return Err("state changed while updating its document".into());
        }
        fs::rename(&temp, path)?;
        fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn authorized(app: &apps::AppEntry, bin: &Path) -> bool {
    let Some(program) = app.exec.first().map(Path::new) else {
        return false;
    };
    !app.terminal
        && app.working_dir.is_none()
        && program.parent() == Some(bin)
        && private_file(program, 1024 * 1024)
        && fs::symlink_metadata(program)
            .is_ok_and(|m| m.mode() & 0o7000 == 0 && m.mode() & 0o100 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    #[test]
    fn session_catalog_uses_shared_search_and_volatile_history() -> Result<()> {
        let entry = |id: &str, name: &str| apps::AppEntry {
            id: id.into(),
            name: name.into(),
            exec: vec!["/not-executed-by-construction".into()],
            ..Default::default()
        };
        let mut catalog =
            Catalog::session_catalog(vec![entry("writer", "Writer"), entry("report", "Report")])?;
        assert!(matches!(catalog.launch_mode, LaunchMode::Session));
        assert_eq!(catalog.label(), Some("Writer"));
        catalog.update("rep");
        assert_eq!(catalog.label(), Some("Report"));
        catalog.state.record_launch("report");
        catalog.update("");
        assert_eq!(catalog.label(), Some("Report"));
        assert!(Catalog::session_catalog(vec![]).is_err());
        Ok(())
    }

    #[test]
    fn indexed_launch_cannot_fall_from_classic_fixture_into_host_route() {
        let app = apps::AppEntry {
            exec: vec!["/bin/true".into(), "--extra".into()],
            ..Default::default()
        };
        let mut cat = Catalog::fixture(vec![app], Vec::new());
        cat.launch_mode = LaunchMode::ClassicLab {
            root: PathBuf::from("/tmp"),
        };
        assert!(!cat.launch_index(1).unwrap());
        assert!(cat.launch_index(0).is_err());
        cat.apps[0].exec = vec!["/bin/false".into()];
        assert!(cat.launch_index(0).is_err());
        assert!(cat.recent().is_empty());
    }

    #[test]
    fn classic_corrupt_state_is_not_recovered_or_written() -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("rshell-classic-read-state-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let result = (|| {
            let path = dir.join("start-menu.json");
            fs::write(&path, "broken")?;
            assert!(read_classic_state(&path).is_err());
            assert_eq!(fs::read(&path)?, b"broken");
            assert_eq!(fs::read_dir(&dir)?.count(), 1);
            Ok(())
        })();
        let _ = fs::remove_dir_all(&dir);
        result
    }

    #[test]
    fn compatible_recent_preserves_pins_and_unknown_fields() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("rshell-recent-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let result = (|| {
            let path = dir.join("start-menu.json");
            let input = serde_json::json!({"version":3,"pinned":["a",{"name":"g","apps":["b","c"],"extra":1}],
                "recent":["x","a"],"unknown":{"preserve":true}});
            fs::write(&path, serde_json::to_vec(&input)?)?;
            persist_recent(&path, "a")?;
            let (mut output, _) = read_classic_document(&path)?;
            let (stock_type, _) = read_classic_state(&path)?;
            assert_eq!(stock_type.recent, ["a", "x"]);
            output["recent"] = input["recent"].clone();
            assert_eq!(input, output);
            assert_eq!(fs::read_dir(&dir)?.count(), 1);
            Ok(())
        })();
        let _ = fs::remove_dir_all(&dir);
        result
    }

    #[test]
    fn recent_refuses_incompatible_hardlinked_readonly_and_symlink_state() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("rshell-refuse-recent-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let result = (|| {
            let file = dir.join("state");
            for raw in [
                r#"{"version":4,"pinned":[],"recent":[]}"#,
                "{",
                r#"{"version":2,"pinned":[],"recent":[]}"#,
            ] {
                fs::write(&file, raw)?;
                assert!(persist_recent(&file, "a").is_err());
                assert_eq!(fs::read_to_string(&file)?, raw);
            }
            let valid = r#"{"version":3,"pinned":[],"recent":[]}"#;
            fs::write(&file, valid)?;
            let link = dir.join("link");
            symlink(&file, &link)?;
            assert!(persist_recent(&link, "a").is_err());
            fs::remove_file(&link)?;
            fs::hard_link(&file, &link)?;
            assert!(persist_recent(&file, "a").is_err());
            fs::remove_file(&link)?;
            fs::set_permissions(&file, fs::Permissions::from_mode(0o400))?;
            assert!(persist_recent(&file, "a").is_err());
            assert_eq!(fs::read_to_string(&file)?, valid);
            Ok(())
        })();
        let _ = fs::remove_dir_all(&dir);
        result
    }

    #[test]
    fn first_launch_creates_stock_state_and_later_launch_merges_recent() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("rshell-first-state-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let result = (|| {
            let path = dir.join("rshell/start-menu.json");
            create_recent(&path, "a")?;
            assert!(create_recent(&path, "raced").is_err());
            assert_eq!(read_classic_state(&path)?.0.recent, ["a"]);
            persist_recent(&path, "b")?;
            let (reopened, _) = read_classic_state(&path)?;
            assert_eq!(reopened.recent, ["b", "a"]);
            assert_eq!(reopened.pinned, classic_defaults().pinned);
            Ok(())
        })();
        let _ = fs::remove_dir_all(&dir);
        result
    }

    #[test]
    fn first_launch_refuses_legacy_and_dangling_primary_links() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("rshell-first-refuse-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let result = (|| {
            let path = dir.join("rshell/start-menu.json");
            let legacy = dir.join("win11-start-menu");
            fs::create_dir(&legacy)?;
            fs::write(legacy.join("state.json"), "old")?;
            assert!(create_recent(&path, "a").is_err());
            assert_eq!(fs::read(legacy.join("state.json"))?, b"old");
            fs::remove_dir_all(legacy)?;
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .mode(0o700)
                .create(path.parent().unwrap())?;
            symlink(dir.join("missing"), &path)?;
            assert!(create_recent(&path, "a").is_err());
            assert!(fs::symlink_metadata(&path)?.file_type().is_symlink());
            Ok(())
        })();
        let _ = fs::remove_dir_all(&dir);
        result
    }

    #[test]
    fn only_direct_owned_fixture_exec_can_launch() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("rshell-catalog-exec-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let result = (|| {
            let path = dir.join("fixture");
            fs::write(&path, "fixture")?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
            let mut app = apps::AppEntry {
                exec: vec![path.display().to_string()],
                ..Default::default()
            };
            assert!(authorized(&app, &dir));
            app.terminal = true;
            assert!(!authorized(&app, &dir));
            app.terminal = false;
            app.working_dir = Some("/".into());
            assert!(!authorized(&app, &dir));
            app.working_dir = None;
            let link = dir.join("link");
            symlink(&path, &link)?;
            app.exec[0] = link.display().to_string();
            assert!(!authorized(&app, &dir));
            app.exec[0] = "/bin/false".into();
            assert!(!authorized(&app, &dir));
            Ok(())
        })();
        let _ = fs::remove_dir_all(&dir);
        result
    }

    #[test]
    fn drag_order_reopens_and_keeps_recent_unknown_fields_and_external_changes() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("rshell-pins-reopen-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let result = (|| {
            let path = dir.join("start-menu.json");
            fs::write(
                &path,
                r#"{"version":3,"pinned":["a","b"],"recent":["z"],"extension":{"keep":true}}"#,
            )?;
            let app = |id: &str| apps::AppEntry {
                id: id.into(),
                name: id.into(),
                generic_name: None,
                comment: None,
                keywords: vec![],
                categories: vec![],
                icon: None,
                icon_path: None,
                exec: vec!["/bin/true".into()],
                terminal: false,
                working_dir: None,
                wm_class: None,
            };
            let first = read_classic_state(&path)?.0;
            let mut catalog = Catalog::fixture(vec![app("a"), app("b"), app("c")], first.pinned);
            catalog.recent_path = Some(path.clone());
            assert!(catalog.drop_classic_pin(
                &state::Dragged::App("c".into()),
                &state::DropAt::Before("a".into())
            ));
            assert!(catalog.drop_classic_pin(
                &state::Dragged::App("b".into()),
                &state::DropAt::Before("c".into())
            ));
            let resumed = read_classic_state(&path)?.0;
            assert_eq!(
                resumed.pinned,
                ["b", "c", "a"].map(|id| state::Pin::App(id.into()))
            );
            assert_eq!(resumed.recent, ["z"]);
            assert_eq!(read_classic_document(&path)?.0["extension"]["keep"], true);
            fs::write(
                &path,
                r#"{"version":3,"pinned":["external"],"recent":["z"]}"#,
            )?;
            assert!(
                !catalog.drop_classic_pin(&state::Dragged::App("b".into()), &state::DropAt::End)
            );
            assert_eq!(
                read_classic_state(&path)?.0.pinned,
                vec![state::Pin::App("external".into())]
            );
            Ok(())
        })();
        let _ = fs::remove_dir_all(&dir);
        result
    }

    #[test]
    fn folder_rename_updates_only_the_name_and_rejects_stale_or_read_only_targets() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("rshell-folder-rename-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let result = (|| {
            let path = dir.join("start-menu.json");
            let opening = r#"{"version":3,"pinned":["a",{"name":"Old","apps":["b","c"],"extra":42}],"recent":["r"],"extra":true}"#;
            fs::write(&path, opening)?;
            let app = apps::AppEntry {
                id: "a".into(),
                name: "A".into(),
                ..Default::default()
            };
            let mut catalog = Catalog::fixture(vec![app], read_classic_state(&path)?.0.pinned);
            assert!(catalog.folder_rename_target(1).is_none());
            catalog.recent_path = Some(path.clone());
            assert!(catalog.folder_rename_target(0).is_none());
            let first = catalog.folder_rename_target(1).unwrap();
            assert_eq!(first.name(), "Old");
            assert!(!catalog.commit_folder_rename(&first, "Old"));
            assert!(!catalog.commit_folder_rename(&first, "x\ty"));
            assert!(!catalog.commit_folder_rename(&first, &"🦀".repeat(41)));
            assert_eq!(fs::read_to_string(&path)?, opening);
            assert!(catalog.commit_folder_rename(&first, &format!("  {}  ", "🦀".repeat(40))));
            let renamed = catalog.folder_rename_target(1).unwrap();
            let document = read_classic_document(&path)?.0;
            assert_eq!(document["pinned"][0], "a");
            assert_eq!(document["pinned"][1]["extra"], 42);
            assert_eq!(document["pinned"][1]["apps"], serde_json::json!(["b", "c"]));
            assert_eq!(document["recent"], serde_json::json!(["r"]));
            assert_eq!(document["extra"], true);
            assert!(!catalog.commit_folder_rename(&first, "stale"));
            fs::set_permissions(&path, fs::Permissions::from_mode(0o400))?;
            let saved = fs::read(&path)?;
            assert!(!catalog.commit_folder_rename(&renamed, "blocked"));
            assert_eq!(fs::read(&path)?, saved);
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;

            assert!(catalog.commit_folder_rename(&renamed, "     "));
            let current = catalog.folder_rename_target(1).unwrap();
            assert_eq!(current.name(), state::DEFAULT_FOLDER_NAME);
            let external =
                r#"{"version":3,"pinned":[{"name":"New","apps":["b","d"]}],"recent":[]}"#;
            fs::write(&path, external)?;
            assert!(!catalog.commit_folder_rename(&current, "stale external"));
            assert_eq!(fs::read_to_string(&path)?, external);
            Ok(())
        })();
        let _ = fs::remove_dir_all(&dir);
        result
    }
}
