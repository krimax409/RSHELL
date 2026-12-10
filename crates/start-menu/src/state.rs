//! Pinned apps and launch history, persisted as JSON in `$XDG_STATE_HOME/rshell/start-menu.json`.
//! On first run it imports the Quickshell menu's state (same `version: 2` format).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const MAX_RECENT: usize = 8;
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

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct State {
    pub version: u32,
    pub pinned: Vec<String>,
    #[serde(default)]
    pub recent: Vec<String>,
}

fn state_home() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state")
        })
}

fn path() -> PathBuf {
    state_home().join("rshell/start-menu.json")
}

fn read(path: PathBuf) -> Option<State> {
    let state: State = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    (state.version == 2).then_some(state)
}

impl State {
    pub fn load() -> Self {
        let mut state = read(path())
            .or_else(|| read(state_home().join("win11-start-menu/state.json")))
            .unwrap_or_else(|| State {
                version: 2,
                pinned: DEFAULT_PINS.iter().map(|s| s.to_string()).collect(),
                recent: Vec::new(),
            });
        dedup(&mut state.pinned);
        dedup(&mut state.recent);
        state.recent.truncate(MAX_RECENT);
        state
    }

    /// Writes atomically (temp file + rename) on a background thread.
    pub fn save(&self) {
        let state = self.clone();
        std::thread::spawn(move || {
            let path = path();
            let result = (|| -> std::io::Result<()> {
                std::fs::create_dir_all(path.parent().unwrap())?;
                let tmp = path.with_extension("json.tmp");
                std::fs::write(&tmp, serde_json::to_string_pretty(&state)? + "\n")?;
                std::fs::rename(tmp, &path)
            })();
            if let Err(err) = result {
                eprintln!("start-menu: cannot save {}: {err}", path.display());
            }
        });
    }

    pub fn is_pinned(&self, id: &str) -> bool {
        self.pinned.iter().any(|p| p == id)
    }

    pub fn toggle_pin(&mut self, id: &str) {
        if self.is_pinned(id) {
            self.pinned.retain(|p| p != id);
        } else {
            self.pinned.push(id.to_string());
        }
    }

    pub fn record_launch(&mut self, id: &str) {
        self.recent.retain(|r| r != id);
        self.recent.insert(0, id.to_string());
        self.recent.truncate(MAX_RECENT);
    }
}

fn dedup(ids: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    ids.retain(|id| !id.is_empty() && seen.insert(id.clone()));
}
