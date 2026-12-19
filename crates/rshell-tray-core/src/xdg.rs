//! Common XDG paths for desktop entries and tray icon lookup.

use std::path::PathBuf;

pub fn xdg_home(key: &str, fallback: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|home| home.join(fallback))
        })
}

pub fn system_data_dirs() -> Vec<PathBuf> {
    let value = std::env::var_os("XDG_DATA_DIRS")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    std::env::split_paths(&value)
        .filter(|dir| dir.is_absolute())
        .collect()
}
