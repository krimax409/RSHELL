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
        m.is_file() && m.uid() == euid() && m.nlink() == 1
            && m.mode() & 0o022 == 0 && m.len() <= max
    })
}

pub(crate) struct Catalog {
    apps: Vec<apps::AppEntry>,
    index: Vec<search::SearchRow>,
    selected: Option<usize>,
    state: state::State,
    launch_mode: LaunchMode,
}

enum LaunchMode {
    Lab { bin: PathBuf, runtime: PathBuf, display: String },
    #[allow(dead_code)]
    ClassicLab { root: PathBuf },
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
            ("XDG_DATA_HOME", &data), ("XDG_DATA_DIRS", &empty), ("HOME", &home),
            ("XDG_CONFIG_HOME", &empty), ("XDG_STATE_HOME", &state_root), ("PATH", &bin),
        ] {
            if std::env::var_os(key).as_deref() != Some(expected.as_os_str()) || !private_dir(expected) {
                return Err(format!("{key} must name the exact private lab fixture directory").into());
            }
        }
        if !private_dir(&applications)
            || fs::read_dir(&empty)?.next().is_some()
        {
            return Err("isolated catalog requires a flat private applications folder and empty data fallback".into());
        }
        let mut count = 0;
        for entry in fs::read_dir(&applications)? {
            let path = entry?.path();
            count += 1;
            if count > 4096 || path.extension().is_none_or(|ext| ext != "desktop")
                || !private_file(&path, 1024 * 1024)
            {
                return Err("unexpected file in the isolated desktop catalogue".into());
            }
            // Do not allow metadata to probe TryExec on the host or claim D-Bus activation.
            let contents = fs::read_to_string(path)?;
            if contents.lines().filter_map(|line| line.split_once('='))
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
            apps: catalog, index, state, selected: None,
            launch_mode: LaunchMode::Lab { bin, runtime: runtime.to_owned(), display: display.to_owned() },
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
            || !root.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("rs-ui-"))
            || !private_dir(root) || !private_dir(&root.join("r"))
            || std::env::var("WAYLAND_DISPLAY").as_deref() != Ok(display)
            || std::env::var_os("WAYLAND_SOCKET").is_some()
        { return Err("invalid guarded Classic UI fixture root or display".into()); }
        for (key, path) in [
            ("HOME", root.to_owned()), ("XDG_RUNTIME_DIR", root.join("r")),
            ("XDG_DATA_HOME", root.join("data")), ("XDG_DATA_DIRS", root.join("data")),
            ("XDG_CONFIG_HOME", root.join("config")), ("XDG_CONFIG_DIRS", root.join("config")),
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
        for (i, entry) in fs::read_dir(applications)?.enumerate() {
            let path = entry?.path();
            if i >= 4096 || path.extension().is_none_or(|x| x != "desktop") || !private_file(&path, 1024*1024) {
                return Err("unexpected Classic fixture entry".into());
            }
            if fs::read_to_string(path)?.lines().filter_map(|line| line.split_once('='))
                .any(|(key,_)| matches!(key.trim(),"TryExec" | "DBusActivatable"))
            { return Err("Classic fixture cannot probe TryExec or activate D-Bus".into()); }
        }
        let mut apps = apps::load_apps();
        apps.retain(classic_fixture_exec);
        for app in &mut apps {
            app.icon_path = app.icon.as_ref().map(PathBuf::from).filter(|path| {
                path.parent() == Some(root) && path.extension().is_some_and(|ext| ext == "svg")
                    && private_file(path, 1024*1024)
            });
            // Do not expose a rejected raw icon path to a renderer fallback.
            if app.icon_path.is_none() { app.icon = None; }
        }
        let mut catalog = Self::session_catalog(apps)?;
        let state_path = state_dir.join("start-menu.json");
        if !private_file(&state_path, 1024*1024) { return Err("invalid Classic fixture state".into()); }
        catalog.state = classic_state(&state_path)?;
        catalog.launch_mode = LaunchMode::ClassicLab { root: root.to_owned() };
        catalog.update("");
        Ok(catalog)
    }

    #[allow(dead_code)] // Called by the separately built Classic surface.
    pub fn from_classic_session() -> Result<Self> {
        let path = apps::xdg_home("XDG_STATE_HOME", ".local/state")
            .ok_or("Classic requires XDG_STATE_HOME or HOME")?.join("rshell/start-menu.json");
        // The text catalogue is needed for search. Theme traversal and decode
        // are separate and only start once the first interactive frame is sent.
        let mut catalog = Self::session_catalog(apps::load_apps())?;
        catalog.state = classic_state(&path)?;
        catalog.update("");
        Ok(catalog)
    }

    #[allow(dead_code)]
    pub fn entries(&self) -> &[apps::AppEntry] { &self.apps }
    pub fn icon_seeds(&self) -> Vec<(String, Option<String>)> {
        self.apps.iter().map(|app| (app.id.clone(), app.icon.clone())).collect()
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

    /// In this opt-in experiment the input state stays read-only on disk.
    pub fn toggle_classic_pin(&mut self, index: usize) -> bool {
        let Some(app) = self.apps.get(index) else { return false; };
        self.state.toggle_pin(&app.id);
        true
    }

    #[allow(dead_code)]
    pub fn pins(&self) -> &[state::Pin] { &self.state.pinned }
    #[allow(dead_code)]
    pub fn recent(&self) -> &[String] { &self.state.recent }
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
            apps, index, selected: None,
            // The trial neither loads recovery/migration paths nor writes the ordinary
            // RSHELL state. Its launch history exists only for this process.
            state: state::State { version: 3, pinned: Vec::new(), recent: Vec::new() },
            launch_mode: LaunchMode::Session,
        };
        catalog.update("");
        Ok(catalog)
    }

    pub fn update(&mut self, query: &str) {
        if query.is_empty() {
            self.selected = self.state.recent.iter()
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
        let Some(i) = self.selected else { return Ok(false) };
        self.launch_index(i)
    }

    pub fn launch_index(&mut self, i: usize) -> io::Result<bool> {
        let Some(app) = self.apps.get(i) else { return Ok(false) };
        if let LaunchMode::ClassicLab { root } = &self.launch_mode {
            if !classic_fixture_exec(app) {
                return Err(io::Error::other("Classic fixture must use harmless /bin/true"));
            }
            let mut child = Command::new("/bin/true").env_clear().current_dir(root)
                .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
            std::thread::spawn(move || { let _ = child.wait(); });
            self.state.record_launch(&app.id);
            return Ok(true);
        }
        let LaunchMode::Lab { bin, runtime, display } = &self.launch_mode else {
            // Dispatch only from the user's existing click/Enter callback, using the
            // same terminal, scoped spawn/direct fallback, environment and cwd as RSHELL.
            apps::launch(app);
            self.state.record_launch(&app.id);
            return Ok(true);
        };
        if !authorized(app, bin) {
            return Err(io::Error::other("lab Exec changed since catalog load"));
        }
        // The ordinary launcher may use systemd-run and host activation sockets. This
        // lab-only runner starts the checked fixture command directly with an allowlist.
        let mut child = Command::new(&app.exec[0])
            .args(&app.exec[1..]).current_dir(runtime.join("home")).env_clear()
            .env("XDG_RUNTIME_DIR", runtime).env("WAYLAND_DISPLAY", display)
            .env("HOME", runtime.join("home")).env("PATH", bin)
            .env("XDG_DATA_HOME", runtime.join("catalog"))
            .env("XDG_DATA_DIRS", runtime.join("empty"))
            .env("XDG_CONFIG_HOME", runtime.join("empty"))
            .env("XDG_STATE_HOME", runtime.join("state"))
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
        // Never block the Wayland dispatch loop waiting for the launched app.
        std::thread::spawn(move || { let _ = child.wait(); });
        self.state.record_launch(&app.id);
        Ok(true)
    }
}

fn owned_dir(path: &Path) -> bool {
    path.canonicalize().is_ok_and(|p| p == path) && fs::symlink_metadata(path)
        .is_ok_and(|m| m.is_dir() && m.uid() == euid() && m.mode() & 0o022 == 0)
}
fn classic_fixture_exec(app: &apps::AppEntry) -> bool {
    !app.terminal && app.working_dir.is_none() && matches!(app.exec.as_slice(), [exe] if exe == "/bin/true")
}

fn classic_state(path: &Path) -> Result<state::State> {
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    const MAX_STATE: u64 = 1024 * 1024;
    let file = match fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let pinned = ["firefox", "google-chrome", "kitty", "code", "dev.zed.Zed",
                "nemo", "org.telegram.desktop", "spotify", "steam"]
                .into_iter().map(|id| state::Pin::App(id.to_owned())).collect();
            return Ok(state::State { version: 3, pinned, recent: Vec::new() });
        }
        Err(err) => return Err(err.into()),
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != euid() || meta.len() > MAX_STATE {
        return Err("invalid or oversized Classic state file".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_STATE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_STATE { return Err("Classic state grew past bound".into()); }
    let mut value: state::State = serde_json::from_slice(&bytes)?;
    if !matches!(value.version, 2 | 3) { return Err("unsupported Classic state version".into()); }
    value.recent.truncate(8);
    Ok(value)
}

fn authorized(app: &apps::AppEntry, bin: &Path) -> bool {
    let Some(program) = app.exec.first().map(Path::new) else { return false };
    !app.terminal && app.working_dir.is_none() && program.parent() == Some(bin)
        && private_file(program, 1024 * 1024)
        && fs::symlink_metadata(program).is_ok_and(|m| m.mode() & 0o7000 == 0 && m.mode() & 0o100 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    #[test]
    fn session_catalog_uses_shared_search_and_volatile_history() -> Result<()> {
        let entry = |id: &str, name: &str| apps::AppEntry {
            id: id.into(), name: name.into(), exec: vec!["/not-executed-by-construction".into()],
            ..Default::default()
        };
        let mut catalog = Catalog::session_catalog(vec![entry("writer", "Writer"), entry("report", "Report")])?;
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
        cat.launch_mode = LaunchMode::ClassicLab { root: PathBuf::from("/tmp") };
        assert!(!cat.launch_index(1).unwrap());
        assert!(cat.launch_index(0).is_err());
        cat.apps[0].exec = vec!["/bin/false".into()];
        assert!(cat.launch_index(0).is_err());
        assert!(cat.recent().is_empty());
    }

    #[test]
    fn classic_corrupt_state_is_not_recovered_or_written() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("rshell-classic-read-state-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let result = (|| {
            let path = dir.join("start-menu.json");
            fs::write(&path, "broken")?;
            assert!(classic_state(&path).is_err());
            assert_eq!(fs::read(&path)?, b"broken");
            assert_eq!(fs::read_dir(&dir)?.count(), 1);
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
            let mut app = apps::AppEntry { exec: vec![path.display().to_string()], ..Default::default() };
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
}
