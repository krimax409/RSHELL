//! Hyprland IPC: the request socket (`.socket.sock`, one command per connection) for
//! snapshots and dispatches, and the event socket (`.socket2.sock`) for change events.
//!
//! The bar takes a full snapshot after every burst of structural events instead of
//! patching state event by event: a snapshot is a few JSON requests (~1 ms), and it can
//! never drift from what Hyprland actually has.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::time::Duration;

use futures::channel::mpsc::UnboundedSender;
use serde::Deserialize;

use crate::ipc::{check_private_dir, connect_socket, runtime_dir};

/// Rejects a Hyprland instance signature that is not a single safe path component.
fn validate_instance_signature(sig: &str) -> std::io::Result<()> {
    if sig.is_empty() {
        return Err(std::io::Error::other("HYPRLAND_INSTANCE_SIGNATURE is empty"));
    }
    if sig.len() > 128 || sig == "." || sig == ".." || sig.contains('/') || sig.contains('\0') {
        return Err(std::io::Error::other(
            "HYPRLAND_INSTANCE_SIGNATURE is not a safe path component",
        ));
    }
    Ok(())
}

/// The private Hyprland socket directory `$XDG_RUNTIME_DIR/hypr/<signature>`. Fails closed
/// instead of falling back to `/tmp`; the directory must be owned by the current user and
/// not writable by group or other.
fn socket_dir() -> std::io::Result<PathBuf> {
    let runtime = runtime_dir()?;
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").map_err(|_| {
        std::io::Error::other(
            "not running under Hyprland: HYPRLAND_INSTANCE_SIGNATURE is not set or not valid UTF-8",
        )
    })?;
    validate_instance_signature(&sig)?;
    let dir = runtime.join("hypr").join(sig);
    check_private_dir(&dir)?;
    Ok(dir)
}

/// Sends one request (e.g. `j/clients`) and returns the whole reply.
pub fn request(cmd: &str) -> std::io::Result<String> {
    let dir = socket_dir()?;
    let mut stream = connect_socket(&dir.join(".socket.sock"))?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    stream.write_all(cmd.as_bytes())?;
    let mut out = String::new();
    stream.read_to_string(&mut out)?;
    Ok(out)
}

fn json<T: for<'de> Deserialize<'de>>(cmd: &str) -> Option<T> {
    let text = request(cmd).ok()?;
    match serde_json::from_str(&text) {
        Ok(v) => Some(v),
        Err(err) => {
            if std::env::var_os("START_MENU_DEBUG").is_some() {
                eprintln!("hypr: cannot parse {cmd}: {err}");
            }
            None
        }
    }
}

/// Quotes a string for a Lua literal.
fn lua_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\n"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Bounded FIFO of dispatchers. A single background worker executes them in the order
/// the UI issued them, so focus/close/workspace sequences cannot be reordered by
/// per-command threads. The bounded queue keeps a stuck compositor from accumulating
/// an unbounded backlog.
static DISPATCH: OnceLock<SyncSender<String>> = OnceLock::new();

fn dispatch_queue() -> &'static SyncSender<String> {
    DISPATCH.get_or_init(|| {
        let (tx, rx) = sync_channel::<String>(64);
        let spawned = std::thread::Builder::new().name("hypr-dispatch".into()).spawn(move || {
            for expr in rx {
                match request(&format!("dispatch {expr}")) {
                    Ok(reply) if reply.trim() == "ok" => {}
                    Ok(reply) => {
                        if std::env::var_os("START_MENU_DEBUG").is_some() {
                            eprintln!("hypr: dispatch {expr} failed: {}", reply.trim());
                        }
                    }
                    Err(err) => {
                        eprintln!("hypr: dispatch {expr} failed: {err}");
                    }
                }
            }
        });
        if let Err(err) = spawned {
            eprintln!("hypr: cannot start dispatch worker: {err}");
        }
        tx
    })
}

/// Queues a dispatcher. Hyprland 0.57 with a Lua config takes Lua expressions here
/// (`hl.dsp.focus({...})`); the old `focuswindow address:…` syntax is rejected.
fn dispatch(expr: &str) {
    // Off the UI thread: Hyprland answers fast, but a stuck compositor must not freeze the bar.
    match dispatch_queue().try_send(expr.to_string()) {
        Ok(()) => {}
        Err(err) => eprintln!("hypr: dispatch queue unavailable for {expr}: {err}"),
    }
}

pub fn focus_window(address: &str) {
    let w = lua_str(&format!("address:{address}"));
    dispatch(&format!("hl.dsp.focus({{window = {w}}})"));
}

pub fn close_window(address: &str) {
    let w = lua_str(&format!("address:{address}"));
    dispatch(&format!("hl.dsp.window.close({{window = {w}}})"));
}

pub fn focus_workspace(id: i64) {
    dispatch(&format!("hl.dsp.focus({{workspace = {id}}})"));
}

pub fn next_layout() {
    std::thread::spawn(|| {
        let _ = request("switchxkblayout all next");
    });
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct WorkspaceRef {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub name: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Client {
    pub address: String,
    #[serde(default)]
    pub mapped: bool,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub class: String,
    #[serde(default)]
    pub initial_class: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub workspace: WorkspaceRef,
    /// Monitor id.
    #[serde(default)]
    pub monitor: i64,
    /// 0 none, 1 maximized, 2 fullscreen. Under the scrolling layout with
    /// `fullscreen_on_one_column` a lone window is "1", so only 2 counts as fullscreen.
    #[serde(default)]
    pub fullscreen: u8,
    #[serde(default)]
    pub pid: i64,
    /// Top-left corner in the global layout. Under the scrolling layout columns go left
    /// to right in x even when scrolled off screen, so this is the order Hyprland uses.
    #[serde(default)]
    pub at: [i32; 2],
    #[serde(default)]
    pub size: [i32; 2],
    /// The foreign-toplevel identifier, the key for window screenshots.
    #[serde(default)]
    pub stable_id: String,
}

impl Client {
    /// Real fullscreen (a game, a video), not the maximized state.
    pub fn is_fullscreen(&self) -> bool {
        self.fullscreen >= 2
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Monitor {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    #[serde(default)]
    pub width: i32,
    #[serde(default)]
    pub height: i32,
    #[serde(default = "one")]
    pub scale: f32,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub active_workspace: WorkspaceRef,
    #[serde(default)]
    pub special_workspace: WorkspaceRef,
}

fn one() -> f32 {
    1.
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Workspace {
    pub id: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub monitor: String,
    #[serde(default)]
    pub windows: i64,
}

#[derive(Deserialize)]
struct Devices {
    #[serde(default)]
    keyboards: Vec<Keyboard>,
}

#[derive(Deserialize)]
struct Keyboard {
    #[serde(default)]
    active_keymap: String,
    #[serde(default)]
    main: bool,
}

#[derive(Deserialize)]
struct OptionStr {
    #[serde(default)]
    str: String,
}

#[derive(Deserialize)]
struct ActiveWindow {
    #[serde(default)]
    address: String,
}

/// Everything the bar shows, as one value; equal snapshots skip a redraw.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub clients: Vec<Client>,
    pub monitors: Vec<Monitor>,
    pub workspaces: Vec<Workspace>,
    pub active_window: String,
    /// The active keymap name, e.g. "Russian".
    pub keymap: String,
    /// Configured layouts, e.g. ["us", "ru"].
    pub layouts: Vec<String>,
}

impl Snapshot {
    /// Blocking; call it off the UI thread.
    pub fn take() -> Self {
        let mut clients: Vec<Client> = json("j/clients").unwrap_or_default();
        // Special workspaces (scratchpads) have negative ids and stay off the taskbar.
        clients.retain(|c| c.mapped && !c.hidden && c.workspace.id > 0);
        // j/clients comes in creation order; the taskbar follows the layout instead:
        // columns left to right, windows in a column top to bottom (stable for ties).
        clients.sort_by_key(|c| (c.workspace.id, c.at[0], c.at[1]));
        let mut workspaces: Vec<Workspace> = json("j/workspaces").unwrap_or_default();
        workspaces.retain(|w| w.id > 0);
        workspaces.sort_by_key(|w| w.id);
        let keymap = json::<Devices>("j/devices")
            .and_then(|d| {
                let main = d.keyboards.iter().find(|k| k.main).or(d.keyboards.first())?;
                Some(main.active_keymap.clone())
            })
            .unwrap_or_default();
        let layouts = json::<OptionStr>("j/getoption input:kb_layout")
            .map(|o| o.str.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();
        Self {
            clients,
            monitors: json("j/monitors").unwrap_or_default(),
            workspaces,
            active_window: json::<ActiveWindow>("j/activewindow").map(|a| a.address).unwrap_or_default(),
            keymap,
            layouts,
        }
    }

    /// Whether the workspace shown on `monitor` has a real fullscreen window.
    pub fn fullscreen_on(&self, monitor: &Monitor) -> bool {
        let shown = [monitor.active_workspace.id, monitor.special_workspace.id];
        self.clients
            .iter()
            .any(|c| c.is_fullscreen() && c.monitor == monitor.id && shown.contains(&c.workspace.id) && c.workspace.id != 0)
    }

    /// Whether the focused window is a real fullscreen one on `monitor`. The bar keeps
    /// auto-hide suspended only while such a window is active, not merely present.
    pub fn active_fullscreen_on(&self, monitor: &Monitor) -> bool {
        let active = self.active_window.as_str();
        !active.is_empty()
            && self
                .clients
                .iter()
                .any(|c| c.address == active && c.monitor == monitor.id && c.is_fullscreen())
    }
}

/// A short label for a keymap: "English (US)" → "EN", "Russian" → "RU".
pub fn keymap_label(keymap: &str) -> String {
    let lower = keymap.to_lowercase();
    let known = [
        ("portuguese (brazil)", "BR"),
        ("portuguese", "PT"),
        ("english", "EN"),
        ("russian", "RU"),
        ("ukrainian", "UA"),
        ("german", "DE"),
        ("french", "FR"),
        ("spanish", "ES"),
        ("polish", "PL"),
        ("japanese", "JP"),
        ("swiss", "CH"),
    ];
    if let Some((_, label)) = known.iter().find(|(k, _)| lower.starts_with(k)) {
        return (*label).to_string();
    }
    keymap.chars().filter(|c| c.is_alphabetic()).take(2).collect::<String>().to_uppercase()
}

/// A layout code from `kb_layout` as a label: "us" → "EN", "ru" → "RU".
pub fn layout_code_label(code: &str) -> String {
    match code {
        "us" | "gb" => "EN".into(),
        "ua" => "UA".into(),
        "de" => "DE".into(),
        "fr" => "FR".into(),
        "es" | "latam" => "ES".into(),
        "pl" => "PL".into(),
        "jp" => "JP".into(),
        "pt" => "PT".into(),
        "br" => "BR".into(),
        "ch" => "CH".into(),
        other => other.chars().take(2).collect::<String>().to_uppercase(),
    }
}

/// What a raw event means for the bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Windows, workspaces or monitors changed: take a new snapshot.
    Changed,
    /// A window asks for attention.
    Urgent(String),
    /// The keyboard layout changed (keymap name).
    Layout(String),
    /// A layer surface opened or closed; used to follow Noctalia's toasts and panels.
    Layer { namespace: String, open: bool },
}

/// Maps one `.socket2.sock` line to an [`Event`]. Title changes are included too
/// (`windowtitlev2`): the status line and task tooltips show titles, so they follow
/// without waiting for another event.
pub fn parse_event(line: &str) -> Option<Event> {
    let (name, data) = line.split_once(">>")?;
    match name {
        "urgent" => Some(Event::Urgent(format!("0x{}", data.trim_start_matches("0x")))),
        "activelayout" => Some(Event::Layout(data.split_once(',').map(|(_, l)| l).unwrap_or(data).to_string())),
        "openlayer" | "closelayer" => Some(Event::Layer { namespace: data.to_string(), open: name == "openlayer" }),
        "workspace" | "workspacev2" | "focusedmon" | "focusedmonv2" | "activewindowv2" | "fullscreen"
        | "monitorremoved" | "monitorremovedv2" | "monitoradded" | "monitoraddedv2" | "createworkspacev2"
        | "destroyworkspacev2" | "moveworkspacev2" | "renameworkspace" | "activespecialv2" | "openwindow"
        | "closewindow" | "movewindowv2" | "changefloatingmode" | "minimized" | "windowtitlev2" => Some(Event::Changed),
        _ => None,
    }
}

/// Follows the event socket on a thread, reconnecting if Hyprland restarts its socket.
pub fn watch(tx: UnboundedSender<Event>) {
    let dir = match socket_dir() {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("hypr: cannot watch events: {err}");
            return;
        }
    };
    let _ = std::thread::Builder::new().name("hypr-events".into()).spawn(move || loop {
        if let Ok(stream) = connect_socket(&dir.join(".socket2.sock")) {
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                if let Some(event) = parse_event(&line)
                    && tx.unbounded_send(event).is_err()
                {
                    return;
                }
            }
        }
        if tx.is_closed() {
            return;
        }
        std::thread::sleep(Duration::from_secs(1));
        let _ = tx.unbounded_send(Event::Changed);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events() {
        assert_eq!(parse_event("workspacev2>>2,2"), Some(Event::Changed));
        assert_eq!(parse_event("urgent>>600d91499670"), Some(Event::Urgent("0x600d91499670".into())));
        assert_eq!(parse_event("activelayout>>usb-dongle,Russian"), Some(Event::Layout("Russian".into())));
        assert_eq!(
            parse_event("closelayer>>noctalia-notification"),
            Some(Event::Layer { namespace: "noctalia-notification".into(), open: false })
        );
        assert_eq!(parse_event("windowtitle>>600d"), None);
        assert_eq!(parse_event("garbage"), None);
    }

    #[test]
    fn labels() {
        assert_eq!(keymap_label("English (US)"), "EN");
        assert_eq!(keymap_label("Russian"), "RU");
        assert_eq!(keymap_label("Czech"), "CZ");
        assert_eq!(layout_code_label("us"), "EN");
        assert_eq!(layout_code_label("ru"), "RU");
        // The active-layout highlight compares keymap_label against layout_code_label.
        for (keymap_codes, code) in [
            ("English (US)", "us"),
            ("Russian", "ru"),
            ("Ukrainian", "ua"),
            ("German", "de"),
            ("French", "fr"),
            ("Spanish", "es"),
            ("Polish", "pl"),
            ("Japanese", "jp"),
            ("Portuguese", "pt"),
            ("Portuguese (Brazil)", "br"),
            ("Swiss German", "ch"),
        ] {
            assert_eq!(keymap_label(keymap_codes), layout_code_label(code), "{keymap_codes} vs {code}");
        }
    }

    #[test]
    fn lua_quoting() {
        assert_eq!(lua_str(r#"a"b\c"#), r#""a\"b\\c""#);
    }

    #[test]
    fn instance_signature_is_a_single_path_component() {
        assert!(validate_instance_signature("_1770000000_1234").is_ok());
        assert!(validate_instance_signature("agent-fake-a").is_ok());
        for bad in ["", ".", "..", "../x", "a/b", "a\0b", &"x".repeat(129)] {
            assert!(validate_instance_signature(bad).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn fullscreen_only_counts_mode_2() {
        let monitor = Monitor { id: 0, name: "A".into(), active_workspace: WorkspaceRef { id: 1, name: "1".into() }, ..Default::default() };
        let mut client = Client { address: "0x1".into(), mapped: true, monitor: 0, fullscreen: 1, workspace: WorkspaceRef { id: 1, name: "1".into() }, ..Default::default() };
        let mut snap = Snapshot { clients: vec![client.clone()], monitors: vec![monitor.clone()], ..Default::default() };
        assert!(!snap.fullscreen_on(&monitor));
        client.fullscreen = 2;
        snap.clients = vec![client.clone()];
        assert!(snap.fullscreen_on(&monitor));
        client.workspace.id = 2;
        snap.clients = vec![client];
        assert!(!snap.fullscreen_on(&monitor));
    }

    #[test]
    fn active_fullscreen_follows_the_focused_window() {
        let monitor = Monitor { id: 0, name: "A".into(), active_workspace: WorkspaceRef { id: 1, name: "1".into() }, ..Default::default() };
        let client = Client { address: "0x1".into(), mapped: true, monitor: 0, fullscreen: 2, workspace: WorkspaceRef { id: 1, name: "1".into() }, ..Default::default() };
        let mut snap = Snapshot {
            clients: vec![client.clone()],
            monitors: vec![monitor.clone()],
            active_window: "0x1".into(),
            ..Default::default()
        };
        assert!(snap.active_fullscreen_on(&monitor));
        snap.active_window = "0x2".into();
        assert!(!snap.active_fullscreen_on(&monitor));
        snap.active_window = "0x1".into();
        let mut windowed = client;
        windowed.fullscreen = 1;
        snap.clients = vec![windowed];
        assert!(!snap.active_fullscreen_on(&monitor));
    }
}
