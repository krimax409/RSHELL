//! Fast icon-theme lookup. The `freedesktop-icons` crate took ~1.3 s for 65 apps here
//! (it probes many paths per name); one directory walk of the active theme chain and
//! one hash lookup per app is a few milliseconds.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

const WANTED_SIZE: u32 = 64;

fn base_dirs() -> Vec<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let mut dirs = vec![home.join(".icons")];
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/share"));
    dirs.push(data_home.join("icons"));
    let data_dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    dirs.extend(data_dirs.split(':').filter(|s| !s.is_empty()).map(|d| Path::new(d).join("icons")));
    let mut seen = HashSet::new();
    dirs.retain(|d| d.is_dir() && seen.insert(d.clone()));
    dirs
}

fn pixmap_dirs() -> Vec<PathBuf> {
    let data_dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    data_dirs
        .split(':')
        .filter(|s| !s.is_empty())
        .map(|d| Path::new(d).join("pixmaps"))
        .filter(|d| d.is_dir())
        .collect()
}

/// The GTK icon theme name from settings.ini, defaulting to Adwaita.
fn gtk_theme() -> String {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    for file in [".config/gtk-4.0/settings.ini", ".config/gtk-3.0/settings.ini"] {
        if let Ok(text) = std::fs::read_to_string(home.join(file)) {
            for line in text.lines() {
                if let Some(v) = line.trim().strip_prefix("gtk-icon-theme-name") {
                    let v = v.trim_start_matches([' ', '=']).trim().trim_matches('"');
                    if !v.is_empty() {
                        return v.to_string();
                    }
                }
            }
        }
    }
    "Adwaita".into()
}

/// The theme and its `Inherits=` ancestors, ending with hicolor.
fn theme_chain(bases: &[PathBuf]) -> Vec<String> {
    let mut chain = Vec::new();
    let mut queue = vec![gtk_theme()];
    while let Some(theme) = queue.pop() {
        if chain.contains(&theme) || chain.len() > 8 {
            continue;
        }
        let inherits = bases.iter().find_map(|b| {
            let text = std::fs::read_to_string(b.join(&theme).join("index.theme")).ok()?;
            text.lines()
                .find_map(|l| l.strip_prefix("Inherits="))
                .map(|v| v.split(',').map(|s| s.trim().to_string()).collect::<Vec<_>>())
        });
        chain.push(theme);
        if let Some(parents) = inherits {
            queue.extend(parents.into_iter().rev());
        }
    }
    if !chain.iter().any(|t| t == "hicolor") {
        chain.push("hicolor".into());
    }
    chain
}

/// Lower is better: scalable first, then the raster size closest to 64 (bigger preferred).
fn size_score(path: &Path) -> u32 {
    for comp in path.components().rev().skip(1) {
        let c = comp.as_os_str().to_string_lossy();
        if c == "scalable" {
            return 0;
        }
        let px = c
            .split('@')
            .next()
            .and_then(|s| s.split('x').next())
            .and_then(|n| n.parse::<u32>().ok());
        if let Some(px) = px {
            return if px >= WANTED_SIZE { 1 + (px - WANTED_SIZE) / 16 } else { 100 + (WANTED_SIZE - px) };
        }
    }
    500
}

fn walk(dir: &Path, depth: u32, wanted: &HashSet<&str>, rank: u32, found: &mut HashMap<String, (u32, u32, PathBuf)>) {
    let Ok(read) = std::fs::read_dir(dir) else { return };
    for entry in read.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() || (kind.is_symlink() && path.is_dir()) {
            let name = entry.file_name();
            // Symbolic icons are monochrome glyphs, unusable as app icons on a dark menu.
            if depth < 3 && name != "symbolic" {
                walk(&path, depth + 1, wanted, rank, found);
            }
            continue;
        }
        let (Some(stem), Some(ext)) = (path.file_stem().and_then(|s| s.to_str()), path.extension().and_then(|e| e.to_str())) else {
            continue;
        };
        if !matches!(ext, "png" | "svg") || !wanted.contains(stem) {
            continue;
        }
        let score = size_score(&path);
        let better = match found.get(stem) {
            None => true,
            Some((r, s, _)) => (rank, score) < (*r, *s),
        };
        if better {
            found.insert(stem.to_string(), (rank, score, path));
        }
    }
}

/// Whether a name can be looked up as a plain themed icon name: no absolute path and no
/// directory separators, so an untrusted window class cannot point the lookup at a file.
fn is_themed_name(name: &str) -> bool {
    !Path::new(name).is_absolute() && !name.contains('/') && !name.contains('\\')
}

/// Resolves icon names (or absolute paths) to PNG/SVG files. Absolute paths are used by
/// `.desktop` `Icon=` entries; callers taking untrusted names should use
/// [`resolve_themed`] instead.
pub fn resolve(names: &[&str]) -> HashMap<String, PathBuf> {
    resolve_with(names, true)
}

/// Resolves only themed icon names, never absolute or path-like ones. Window classes come
/// from the compositor and are not trusted to name a file on disk.
pub fn resolve_themed(names: &[&str]) -> HashMap<String, PathBuf> {
    resolve_with(names, false)
}

fn resolve_with(names: &[&str], allow_absolute: bool) -> HashMap<String, PathBuf> {
    let mut out = HashMap::new();
    let mut wanted = HashSet::new();
    for &name in names {
        let p = Path::new(name);
        if p.is_absolute() {
            if !allow_absolute {
                continue;
            }
            let ok = p.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e, "png" | "svg" | "jpg" | "jpeg" | "webp"));
            if ok && p.exists() {
                out.insert(name.to_string(), p.to_path_buf());
            }
        } else if allow_absolute || is_themed_name(name) {
            wanted.insert(name);
        }
    }
    if wanted.is_empty() {
        return out;
    }
    let bases = base_dirs();
    let mut found = HashMap::new();
    for (rank, theme) in theme_chain(&bases).iter().enumerate() {
        for base in &bases {
            walk(&base.join(theme), 0, &wanted, rank as u32, &mut found);
        }
    }
    for dir in pixmap_dirs() {
        walk(&dir, 2, &wanted, u32::MAX - 1, &mut found);
    }
    out.extend(found.into_iter().map(|(name, (_, _, path))| (name, path)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_icon() -> PathBuf {
        let unique = format!(
            "rshell-icons-test-{}-{}.png",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        );
        let path = std::env::temp_dir().join(unique);
        std::fs::write(&path, b"test").unwrap();
        path
    }

    #[test]
    fn resolve_keeps_absolute_icon_paths() {
        let path = temp_icon();
        let name = path.to_str().unwrap();
        let found = resolve(&[name]);
        assert_eq!(found.get(name), Some(&path));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn resolve_themed_ignores_absolute_and_path_like_names() {
        let path = temp_icon();
        let name = path.to_str().unwrap();
        assert!(resolve_themed(&[name]).is_empty());
        assert!(resolve_themed(&["../SomeClass.png", "sub/icon.png"]).is_empty());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn themed_name_filter_accepts_plain_names() {
        assert!(is_themed_name("firefox"));
        assert!(is_themed_name("org.gnome.Nautilus"));
        assert!(!is_themed_name("/usr/share/icons/foo.png"));
        assert!(!is_themed_name("foo/bar"));
        assert!(!is_themed_name("..\\foo.png"));
    }
}
