//! Installed applications: XDG `.desktop` entries, their icons, and launching.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

/// Directory traversal bounds, applied across the whole [`load_apps`] scan.
/// 16 levels covers Nix profile symlink farms (typically 2-4 hops) and nested
/// applications directories while keeping pathological trees bounded.
const MAX_SCAN_DEPTH: usize = 16;
/// Ordinary systems ship at most a few hundred entries; 4096 leaves ample room
/// for large package sets without letting a huge tree grow the file vector.
const MAX_DESKTOP_FILES: usize = 4096;
/// A .desktop entry is normally well under 16 KiB; 1 MiB is generous for
/// legitimate localized entries while preventing large-file memory blowups.
const MAX_DESKTOP_FILE_SIZE: u64 = 1024 * 1024;

#[derive(Clone, Debug, Default)]
pub struct AppEntry {
    /// Desktop file ID without the `.desktop` suffix, e.g. `org.telegram.desktop`.
    pub id: String,
    pub name: String,
    pub generic_name: Option<String>,
    pub comment: Option<String>,
    pub keywords: Vec<String>,
    pub categories: Vec<String>,
    pub icon: Option<String>,
    /// Resolved icon file (PNG or SVG), filled in by [`resolve_icons`].
    pub icon_path: Option<PathBuf>,
    pub exec: Vec<String>,
    pub terminal: bool,
    pub working_dir: Option<String>,
    /// `StartupWMClass`, matched against window classes on the taskbar.
    pub wm_class: Option<String>,
}

pub(crate) fn xdg_home(key: &str, fallback: &str) -> Option<PathBuf> {
    std::env::var_os(key).map(PathBuf::from).filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME").map(PathBuf::from).filter(|p| p.is_absolute())
                .map(|home| home.join(fallback))
        })
}

pub(crate) fn system_data_dirs() -> Vec<PathBuf> {
    let value = std::env::var_os("XDG_DATA_DIRS")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    std::env::split_paths(&value).filter(|dir| dir.is_absolute()).collect()
}

fn data_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<_> = xdg_home("XDG_DATA_HOME", ".local/share").into_iter().collect();
    dirs.extend(system_data_dirs());
    let mut seen = HashSet::new();
    dirs.retain(|d| seen.insert(d.clone()));
    dirs
}

/// Locale suffixes to try for localized keys, most specific first.
fn locale_keys() -> Vec<String> {
    let raw = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.is_empty())
        .unwrap_or_default();
    locale_candidates(&raw)
}

fn locale_candidates(raw: &str) -> Vec<String> {
    let (main, modifier) = raw.split_once('@').unwrap_or((raw, ""));
    let base = main.split('.').next().unwrap_or("");
    if matches!(base, "" | "C" | "POSIX") {
        return Vec::new();
    }
    let lang = base.split_once('_').map_or(base, |(lang, _)| lang);
    let mut keys = Vec::new();
    if !modifier.is_empty() {
        keys.push(format!("{base}@{modifier}"));
    }
    keys.push(base.to_string());
    if lang != base {
        if !modifier.is_empty() {
            keys.push(format!("{lang}@{modifier}"));
        }
        keys.push(lang.to_string());
    }
    keys
}

/// Scans every `applications/` directory. Earlier data dirs win, as the XDG spec requires.
pub fn load_apps() -> Vec<AppEntry> {
    let locales = locale_keys();
    let desktops: Vec<String> = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();

    let mut seen = HashSet::new();
    let mut apps = Vec::new();
    // Shared across every XDG data dir so symlinked or repeated trees are
    // never walked twice and the total number of candidates stays bounded.
    let mut visited = HashSet::new();
    let mut remaining = MAX_DESKTOP_FILES;
    for dir in data_dirs() {
        if remaining == 0 { break; }
        let root = dir.join("applications");
        let mut files = Vec::new();
        collect_desktop_files(&root, 0, &mut visited, &mut files, &mut remaining);
        files.sort();
        for file in files {
            let Ok(rel) = file.strip_prefix(&root) else { continue };
            let Some(name) = rel.to_str().and_then(|path| path.strip_suffix(".desktop")) else {
                continue;
            };
            let id = name.replace('/', "-");
            if !seen.insert(id.clone()) {
                continue;
            }
            let Some(text) = read_desktop_file(&file) else { continue };
            if let Some(app) = parse_entry(&id, &file, &text, &locales, &desktops, &path_dirs) {
                apps.push(app);
            }
        }
    }
    apps.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    apps
}

/// Recursively collects `.desktop` paths under `dir`. Symlinks are followed
/// (Nix profiles are symlink farms), but each directory is entered at most
/// once per scan via its `(dev, ino)` identity, so symlink cycles terminate.
/// Metadata/read_dir errors (broken links, ELOOP, permissions) skip the entry.
fn collect_desktop_files(
    dir: &Path,
    depth: usize,
    visited: &mut HashSet<(u64, u64)>,
    out: &mut Vec<PathBuf>,
    remaining: &mut usize,
) {
    if depth > MAX_SCAN_DEPTH || *remaining == 0 {
        return;
    }
    let Ok(meta) = std::fs::metadata(dir) else { return };
    if !meta.is_dir() || !visited.insert((meta.dev(), meta.ino())) {
        return;
    }
    let Ok(read) = std::fs::read_dir(dir) else { return };
    for entry in read.flatten() {
        if *remaining == 0 {
            return;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if meta.is_dir() {
            collect_desktop_files(&path, depth + 1, visited, out, remaining);
        } else if meta.is_file() && path.extension().is_some_and(|e| e == "desktop") {
            *remaining -= 1;
            out.push(path);
        }
    }
}

/// Reads a `.desktop` file with a hard byte cap; files over the limit are
/// skipped instead of pulling unbounded data into memory.
fn read_desktop_file(path: &Path) -> Option<String> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_DESKTOP_FILE_SIZE {
        return None;
    }
    let mut buf = Vec::new();
    file.take(MAX_DESKTOP_FILE_SIZE + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > MAX_DESKTOP_FILE_SIZE {
        return None;
    }
    String::from_utf8(buf).ok()
}

fn unescape_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn split_list(value: &str) -> Vec<String> {
    let mut list = Vec::new();
    let mut item = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            ';' => {
                if !item.trim().is_empty() {
                    list.push(unescape_value(item.trim()));
                }
                item.clear();
            }
            '\\' => match chars.next() {
                Some(';') => item.push(';'),
                Some(other) => {
                    item.push('\\');
                    item.push(other);
                }
                None => item.push('\\'),
            },
            _ => item.push(c),
        }
    }
    if !item.trim().is_empty() {
        list.push(unescape_value(item.trim()));
    }
    list
}

fn parse_entry(
    id: &str,
    file: &Path,
    text: &str,
    locales: &[String],
    desktops: &[String],
    path_dirs: &[PathBuf],
) -> Option<AppEntry> {
    let mut in_main = false;
    let mut fields: HashMap<&str, &str> = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if !in_main {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            fields.entry(k.trim()).or_insert(v.trim());
        }
    }

    let get = |key: &str| fields.get(key).map(|v| unescape_value(v));
    let localized_raw = |key: &str| {
        locales
            .iter()
            .find_map(|l| fields.get(format!("{key}[{l}]").as_str()).copied().filter(|v| !v.is_empty()))
            .or_else(|| fields.get(key).copied().filter(|v| !v.is_empty()))
    };
    let localized = |key: &str| localized_raw(key).map(unescape_value);
    let is_true = |key: &str| fields.get(key).is_some_and(|v| *v == "true");

    if fields.get("Type").copied() != Some("Application") || is_true("NoDisplay") || is_true("Hidden") {
        return None;
    }
    if let Some(only) = fields.get("OnlyShowIn") {
        let list = split_list(only);
        if !list.iter().any(|d| desktops.contains(&d.to_ascii_lowercase())) {
            return None;
        }
    }
    if let Some(not) = fields.get("NotShowIn")
        && split_list(not).iter().any(|d| desktops.contains(&d.to_ascii_lowercase())) {
            return None;
        }
    if let Some(try_exec) = get("TryExec")
        && !program_exists(&try_exec, path_dirs) {
            return None;
        }

    let name = localized("Name").unwrap_or_else(|| id.to_string());
    let icon = get("Icon").filter(|s| !s.is_empty());
    let exec = parse_exec(&get("Exec")?, &name, icon.as_deref(), file);
    if exec.first().is_none_or(|program| program.is_empty()) {
        return None;
    }
    Some(AppEntry {
        id: id.to_string(),
        name,
        generic_name: localized("GenericName"),
        comment: localized("Comment"),
        keywords: localized_raw("Keywords").map(split_list).unwrap_or_default(),
        categories: fields.get("Categories").map(|v| split_list(v)).unwrap_or_default(),
        icon,
        icon_path: None,
        exec,
        terminal: is_true("Terminal"),
        working_dir: get("Path").filter(|s| !s.is_empty()),
        wm_class: get("StartupWMClass").filter(|s| !s.is_empty()),
    })
}

fn program_exists(program: &str, path_dirs: &[PathBuf]) -> bool {
    let p = Path::new(program);
    let executable = |path: &Path| {
        std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.mode() & 0o111 != 0)
    };
    if p.is_absolute() {
        return executable(p);
    }
    !program.is_empty() && path_dirs.iter().any(|d| executable(&d.join(program)))
}

/// Splits an `Exec` value into argv and expands field codes (Desktop Entry spec, "The Exec key").
/// The menu passes no files or URLs, so standalone `%f %F %u %U` and deprecated codes are dropped.
pub fn parse_exec(exec: &str, name: &str, icon: Option<&str>, file: &Path) -> Vec<String> {
    // Tokenize: double quotes group, and inside them \" \` \$ \\ are escapes.
    // Explicit empty quotes are kept as an empty argument.
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut quoted = false;
    let mut chars = exec.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' => quoted = false,
                '\\' => match chars.peek() {
                    Some('"' | '`' | '$' | '\\') => cur.push(chars.next().unwrap()),
                    _ => cur.push('\\'),
                },
                _ => cur.push(c),
            }
        } else if c == '"' {
            quoted = true;
            in_token = true;
        } else if c.is_whitespace() {
            if in_token {
                tokens.push(std::mem::take(&mut cur));
                in_token = false;
            }
        } else {
            cur.push(c);
            in_token = true;
        }
    }
    if quoted {
        return Vec::new();
    }
    if in_token {
        tokens.push(cur);
    }

    let mut argv = Vec::new();
    for token in tokens {
        match token.as_str() {
            "%f" | "%F" | "%u" | "%U" | "%d" | "%D" | "%n" | "%N" | "%v" | "%m" => continue,
            "%i" => {
                if let Some(icon) = icon {
                    argv.push("--icon".into());
                    argv.push(icon.into());
                }
                continue;
            }
            _ => {}
        }
        let mut out = String::new();
        let mut it = token.chars();
        while let Some(c) = it.next() {
            if c != '%' {
                out.push(c);
                continue;
            }
            match it.next() {
                Some('%') => out.push('%'),
                Some('c') => out.push_str(name),
                Some('k') => out.push_str(&file.to_string_lossy()),
                Some('f' | 'F' | 'u' | 'U' | 'd' | 'D' | 'n' | 'N' | 'v' | 'm') => {}
                Some(other) => {
                    out.push('%');
                    out.push(other);
                }
                None => out.push('%'),
            }
        }
        if !out.is_empty() || token.is_empty() {
            argv.push(out);
        }
    }
    argv
}

/// Resolves icon names to files through the icon theme; falls back to the desktop ID.
pub fn resolve_icons(apps: &mut [AppEntry]) {
    let mut names: Vec<&str> = Vec::new();
    for app in apps.iter() {
        names.extend(app.icon.as_deref());
        names.push(&app.id);
    }
    let found = crate::icons::resolve(&names);
    for app in apps.iter_mut() {
        app.icon_path = app
            .icon
            .as_deref()
            .and_then(|i| found.get(i))
            .or_else(|| found.get(&app.id))
            .cloned();
    }
}

/// Systemd unit names allow `[A-Za-z0-9:_.-]`, but `-` is escaped to `\x2d`
/// to match the drop-in names in nixos-config (`app-discord\x2dcanary-.scope.d`).
/// Every byte outside `[A-Za-z0-9:_.]` becomes `\xNN`; a leading `.` becomes `\x2e`.
fn escape_unit_part(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'.') {
            out.push(b as char);
        } else {
            out.push_str(&format!("\\x{b:02x}"));
        }
    }
    if let Some(rest) = out.strip_prefix('.') {
        out = format!("\\x2e{rest}");
    }
    out
}

/// The daemon inherits its Nix wrapper's `LD_LIBRARY_PATH` (GPUI loads Vulkan,
/// Wayland, xkbcommon and fonts from it). Launched apps must not inherit that:
/// the paths point at the menu's libraries, and some clients treat any
/// `LD_LIBRARY_PATH` as a foreign environment — Sunbird's loader aborts with the
/// misleading "XDG_RUNTIME_DIR is not set". Every app has its own wrapper or
/// RUNPATH, so a clean environment is the safe default.
fn with_app_env(mut cmd: Command, working_dir: Option<&str>) -> Command {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
    cmd.current_dir(working_dir.unwrap_or(&home))
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("RSHELL_LIVE_SLEEP_DIR")
        .env_remove("RSHELL_LIVE_SLEEP_SUPERVISOR_PID")
        .env_remove("RSHELL_LIVE_SLEEP_HYPRLAND_PID")
        .env_remove("RSHELL_LIVE_SLEEP_INITIAL_INTENT")
        .env_remove("RSHELL_LIVE_SLEEP_SPECULATIVE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

fn scoped_command(unit: &str, argv: &[String], working_dir: Option<&str>) -> Command {
    let mut cmd = Command::new("systemd-run");
    cmd.args([
        "--user",
        "--scope",
        "--quiet",
        "--collect",
        "--slice=app-graphical.slice",
    ])
    .arg(format!("--unit={unit}"))
    .arg("--")
    .args(argv);
    with_app_env(cmd, working_dir)
}

fn direct_command(argv: &[String], working_dir: Option<&str>) -> Command {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    with_app_env(cmd, working_dir)
}

/// Starts `argv` in its own transient systemd scope (`app-<id>-<rand>.scope`), so the app
/// outlives the menu and per-app drop-ins apply. Falls back to a plain spawn.
pub fn spawn_scoped(id: &str, argv: &[String], working_dir: Option<&str>) {
    if argv.is_empty() {
        return;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let unit = format!("app-{}-{:x}.scope", escape_unit_part(id), nanos & 0xffff_ffff);
    let child = scoped_command(&unit, argv, working_dir)
        .spawn()
        .or_else(|_| direct_command(argv, working_dir).spawn());
    match child {
        // Reap it when it exits so a long-running menu daemon collects no zombies.
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(err) => eprintln!("start-menu: failed to launch {id}: {err}"),
    }
}

pub fn launch(app: &AppEntry) {
    let mut argv = Vec::new();
    if app.terminal {
        argv.extend(["kitty".to_string(), "-e".to_string()]);
    }
    argv.extend(app.exec.iter().cloned());
    spawn_scoped(&app.id, &argv, app.working_dir.as_deref());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

    /// Minimal unique temp directory that removes itself (including symlinks)
    /// on drop, so tests never touch global environment variables.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default();
            let dir = std::env::temp_dir().join(format!(
                "rshell-apps-test-{label}-{}-{n}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_desktop(path: &Path, name: &str) {
        let text = format!("[Desktop Entry]\nType=Application\nName={name}\nExec=true\n");
        fs::write(path, text).unwrap();
    }

    #[test]
    fn scan_follows_symlinks_without_cycles_or_duplicates() {
        let tmp = TempDir::new("scan");
        let root = tmp.0.join("applications");
        let real = root.join("real");
        fs::create_dir_all(&real).unwrap();
        write_desktop(&real.join("demo.desktop"), "Demo");

        // Repeated symlink to the same directory: must only be walked once.
        symlink(&real, root.join("alias")).unwrap();
        symlink(&real, root.join("alias2")).unwrap();
        // Direct self/parent cycle: metadata resolves to an already visited dir.
        symlink(&root, root.join("cycle")).unwrap();
        symlink("..", real.join("up")).unwrap();
        // Mutual symlink loop: metadata fails with ELOOP and is skipped.
        symlink("b", root.join("a")).unwrap();
        symlink("a", root.join("b")).unwrap();

        let mut visited = HashSet::new();
        let mut files = Vec::new();
        let mut remaining = MAX_DESKTOP_FILES;
        collect_desktop_files(&root, 0, &mut visited, &mut files, &mut remaining);

        assert_eq!(files.len(), 1, "unexpected files: {files:?}");
        assert_eq!(files[0].file_name().unwrap(), "demo.desktop");
        let text = read_desktop_file(&files[0]).expect("valid desktop file");
        let app = parse_entry("demo", &files[0], &text, &[], &[], &[]).unwrap();
        assert_eq!(app.name, "Demo");
    }

    #[test]
    fn oversized_desktop_file_is_skipped() {
        let tmp = TempDir::new("oversize");
        let small = tmp.0.join("small.desktop");
        write_desktop(&small, "Small");
        assert!(read_desktop_file(&small).is_some());

        let big = tmp.0.join("big.desktop");
        let mut bytes = b"[Desktop Entry]\nType=Application\nName=Big\nExec=true\n#".to_vec();
        bytes.resize(MAX_DESKTOP_FILE_SIZE as usize + 1, b'x');
        fs::write(&big, bytes).unwrap();
        assert!(read_desktop_file(&big).is_none());

        // Exactly at the cap is still accepted.
        let edge = tmp.0.join("edge.desktop");
        let mut bytes = b"[Desktop Entry]\nType=Application\nName=Edge\nExec=true\n#".to_vec();
        bytes.resize(MAX_DESKTOP_FILE_SIZE as usize, b'x');
        fs::write(&edge, bytes).unwrap();
        assert!(read_desktop_file(&edge).is_some());
    }

    #[test]
    fn scan_respects_depth_limit() {
        let tmp = TempDir::new("depth");
        let mut dir = tmp.0.clone();
        for _ in 0..=MAX_SCAN_DEPTH {
            dir = dir.join("d");
            fs::create_dir_all(&dir).unwrap();
        }
        // Placed one level beyond the allowed depth: must not be collected.
        write_desktop(&dir.join("deep.desktop"), "Deep");
        let mut visited = HashSet::new();
        let mut files = Vec::new();
        let mut remaining = MAX_DESKTOP_FILES;
        collect_desktop_files(&tmp.0, 0, &mut visited, &mut files, &mut remaining);
        assert!(files.is_empty(), "unexpected files: {files:?}");
    }

    #[test]
    fn scan_respects_one_budget_for_multiple_roots() {
        let first = TempDir::new("first-root");
        let second = TempDir::new("second-root");
        write_desktop(&first.0.join("first.desktop"), "First");
        write_desktop(&second.0.join("second.desktop"), "Second");
        let mut visited = HashSet::new();
        let mut remaining = 1;
        let mut first_files = Vec::new();
        collect_desktop_files(&first.0, 0, &mut visited, &mut first_files, &mut remaining);
        let mut second_files = Vec::new();
        collect_desktop_files(&second.0, 0, &mut visited, &mut second_files, &mut remaining);
        assert_eq!(first_files.len(), 1);
        assert!(second_files.is_empty());
    }

    #[test]
    fn list_preserves_escaped_semicolons_and_spaces() {
        assert_eq!(split_list(r"one\;two;three\sfour;"), ["one;two", "three four"]);
    }

    #[test]
    fn try_exec_requires_an_executable_regular_file() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = TempDir::new("tryexec");
        let file = tmp.0.join("program");
        fs::write(&file, "").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!program_exists("program", std::slice::from_ref(&tmp.0)));
        assert!(!program_exists(tmp.0.to_str().unwrap(), &[]));
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(program_exists("program", std::slice::from_ref(&tmp.0)));
    }

    #[test]
    fn locale_keeps_modifier_after_removing_encoding() {
        assert_eq!(locale_candidates("sr_RS.UTF-8@latin"), ["sr_RS@latin", "sr_RS", "sr@latin", "sr"]);
        assert_eq!(locale_candidates("be@latin"), ["be@latin", "be"]);
        assert!(locale_candidates("C.UTF-8").is_empty());
    }

    #[test]
    fn exec_rejects_an_unclosed_quote() {
        assert!(parse_exec("kitty \"unfinished", "", None, Path::new("x.desktop")).is_empty());
    }

    #[test]
    fn exec_field_codes_and_quotes() {
        let f = Path::new("/x/a.desktop");
        assert_eq!(parse_exec("firefox %u", "Firefox", None, f), ["firefox"]);
        assert_eq!(
            parse_exec(r#""/opt/My App/bin" --name "%c" %F"#, "Foo", None, f),
            ["/opt/My App/bin", "--name", "Foo"]
        );
        assert_eq!(parse_exec("app %i", "A", Some("ico"), f), ["app", "--icon", "ico"]);
        assert_eq!(parse_exec("printf 100%%", "A", None, f), ["printf", "100%"]);
    }

    #[test]
    fn exec_keeps_empty_quoted_arguments() {
        let f = Path::new("/x/a.desktop");
        assert_eq!(parse_exec(r#"foo "" bar"#, "A", None, f), ["foo", "", "bar"]);
        assert_eq!(parse_exec(r#"foo "" "#, "A", None, f), ["foo", ""]);
        assert_eq!(parse_exec(r#""""#, "A", None, f), [""]);
        // An explicitly empty argument survives even when a field code is dropped.
        assert_eq!(parse_exec(r#"foo "" %f"#, "A", None, f), ["foo", ""]);
    }

    #[test]
    fn exec_field_codes_are_expanded_or_preserved() {
        let f = Path::new("/x/a.desktop");
        assert_eq!(parse_exec("foo --file=%f", "App", None, f), ["foo", "--file="]);
        assert_eq!(parse_exec("foo --file=%u %x", "App", None, f), ["foo", "--file=", "%x"]);
        assert_eq!(parse_exec("foo %c", "App", None, f), ["foo", "App"]);
        assert_eq!(parse_exec("foo %k", "App", None, f), ["foo", "/x/a.desktop"]);
        assert_eq!(parse_exec("foo %i", "App", Some("ico"), f), ["foo", "--icon", "ico"]);
        assert_eq!(parse_exec("foo %i", "App", None, f), ["foo"]);
        assert_eq!(parse_exec("foo %x", "App", None, f), ["foo", "%x"]);
        assert_eq!(parse_exec("foo %", "App", None, f), ["foo", "%"]);
        // A token emptied only by dropping field codes is omitted.
        assert_eq!(parse_exec("foo %f%u", "App", None, f), ["foo"]);
    }

    #[test]
    fn localized_falls_back_past_empty_values() {
        let file = Path::new("/x/a.desktop");
        let locales = vec!["ru".to_string()];
        let text = "[Desktop Entry]\nType=Application\nName=Base\nName[ru]=\nComment=Comment\nComment[ru]=\nExec=true\n";
        let app = parse_entry("fallback-id", file, text, &locales, &[], &[]).unwrap();
        assert_eq!(app.name, "Base");
        assert_eq!(app.comment.as_deref(), Some("Comment"));
        assert_eq!(app.generic_name, None);

        let text = "[Desktop Entry]\nType=Application\nName[ru]=\nExec=true\n";
        let app = parse_entry("my-id", file, text, &locales, &[], &[]).unwrap();
        assert_eq!(app.name, "my-id");

        let text = "[Desktop Entry]\nType=Application\nName=Base\nName[ru]=Локаль\nExec=true\n";
        let app = parse_entry("id", file, text, &locales, &[], &[]).unwrap();
        assert_eq!(app.name, "Локаль");
    }

    #[test]
    fn unit_escaping() {
        assert_eq!(escape_unit_part("org.telegram.desktop"), "org.telegram.desktop");
        // `-` is escaped to match nixos-config drop-ins such as
        // `app-discord\x2dcanary-.scope.d` and `app-com.google.Chrome-.scope.d`.
        assert_eq!(escape_unit_part("dev-zed"), "dev\\x2dzed");
        assert_eq!(escape_unit_part("google-chrome"), "google\\x2dchrome");
        assert_eq!(escape_unit_part(".hidden"), "\\x2ehidden");
    }

    #[test]
    fn launched_apps_do_not_inherit_the_wrapper_library_path() {
        let argv = vec!["/bin/true".to_string()];
        for cmd in [
            scoped_command("app-test-1.scope", &argv, None),
            direct_command(&argv, None),
        ] {
            let removed = cmd
                .get_envs()
                .any(|(key, value)| key.to_str() == Some("LD_LIBRARY_PATH") && value.is_none());
            assert!(removed, "launched apps must not inherit LD_LIBRARY_PATH");
        }
    }
}

#[cfg(test)]
mod timing {
    #[test]
    #[ignore]
    fn catalog_timing() {
        let t = std::time::Instant::now();
        let mut apps = super::load_apps();
        let t1 = t.elapsed();
        super::resolve_icons(&mut apps);
        let t2 = t.elapsed();
        let missing: Vec<_> = apps.iter().filter(|a| a.icon_path.is_none()).map(|a| (a.id.clone(), a.icon.clone())).collect();
        eprintln!("apps={} parse={t1:?} icons={:?} missing={missing:?}", apps.len(), t2 - t1);
    }
}
