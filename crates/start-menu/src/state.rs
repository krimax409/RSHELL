//! Pinned apps, folders and launch history, persisted as JSON in
//! `$XDG_STATE_HOME/rshell/start-menu.json`.
//!
//! `version: 3` adds folders: an entry of `pinned` is an app id or
//! `{"name": ..., "apps": [...]}`. Version 2 (ids only) is still read, so the first run
//! imports the Quickshell menu's state.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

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
    matches!(state.version, 2 | VERSION).then_some(state)
}

impl State {
    pub fn load() -> Self {
        let mut state = read(path())
            .or_else(|| read(state_home().join("win11-start-menu/state.json")))
            .unwrap_or_else(|| State {
                version: VERSION,
                pinned: DEFAULT_PINS.iter().map(|s| Pin::App(s.to_string())).collect(),
                recent: Vec::new(),
            });
        state.version = VERSION;
        state.normalize();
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
}
