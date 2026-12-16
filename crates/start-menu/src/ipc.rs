//! Single instance: the first process becomes the daemon and listens on a Unix socket;
//! later invocations (`start-menu toggle`, bound to a key) forward their command and exit.

use futures::channel::mpsc::UnboundedSender;
use std::ffi::OsString;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Toggle,
    Show,
    Hide,
    /// Briefly reveal the auto-hidden bar (keyboard focus jumps).
    Peek,
    Quit,
    /// Re-read the bar config.
    Reload,
}

impl Command {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "toggle" => Some(Self::Toggle),
            "show" => Some(Self::Show),
            "hide" => Some(Self::Hide),
            "peek" => Some(Self::Peek),
            "quit" => Some(Self::Quit),
            "reload" => Some(Self::Reload),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Toggle => "toggle",
            Self::Show => "show",
            Self::Hide => "hide",
            Self::Peek => "peek",
            Self::Quit => "quit",
            Self::Reload => "reload",
        }
    }
}

/// Current effective uid. All socket checks compare against this.
pub(crate) fn euid() -> u32 {
    unsafe { libc::geteuid() }
}

/// Checks that `dir` is a real directory (not a symlink) owned by the current effective uid
/// and not writable by group or other.
pub(crate) fn check_private_dir(dir: &Path) -> io::Result<()> {
    check_private_dir_for(dir, euid())
}

fn check_private_dir_for(dir: &Path, uid: u32) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(dir)
        .map_err(|err| io::Error::new(err.kind(), format!("{}: {err}", dir.display())))?;
    if !meta.file_type().is_dir() {
        return Err(io::Error::other(format!("{} is not a directory", dir.display())));
    }
    if meta.uid() != uid {
        return Err(io::Error::other(format!(
            "{} is not owned by the current user",
            dir.display()
        )));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(io::Error::other(format!(
            "{} is writable by group or other",
            dir.display()
        )));
    }
    Ok(())
}

fn runtime_dir_from(value: Option<OsString>) -> io::Result<PathBuf> {
    let value = value.ok_or_else(|| io::Error::other("XDG_RUNTIME_DIR is not set"))?;
    let path = PathBuf::from(value);
    if !path.is_absolute() {
        return Err(io::Error::other("XDG_RUNTIME_DIR is not an absolute path"));
    }
    check_private_dir(&path)?;
    Ok(path)
}

/// The private per-user runtime directory. Fails closed instead of falling back to `/tmp`.
pub(crate) fn runtime_dir() -> io::Result<PathBuf> {
    runtime_dir_from(std::env::var_os("XDG_RUNTIME_DIR"))
}

pub fn socket_path() -> io::Result<PathBuf> {
    let dir = runtime_dir()?;
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "wayland-0".into());
    if display.is_empty() || display.contains('/') || display.contains('\0') {
        return Err(io::Error::other("WAYLAND_DISPLAY is not a safe socket name component"));
    }
    Ok(dir.join(format!("rshell-start-menu-{display}.sock")))
}

/// Checks that `path` is a Unix socket owned by the current effective uid, without
/// following symlinks. `Ok(None)` means nothing exists there.
fn existing_socket(path: &Path) -> io::Result<Option<std::fs::Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.file_type().is_socket() {
                return Err(io::Error::other(format!(
                    "{} is not a Unix socket",
                    path.display()
                )));
            }
            if meta.uid() != euid() {
                return Err(io::Error::other(format!(
                    "{} is not owned by the current user",
                    path.display()
                )));
            }
            Ok(Some(meta))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Connects only to an existing Unix socket owned by the current effective uid.
pub(crate) fn connect_socket(path: &Path) -> io::Result<UnixStream> {
    if existing_socket(path)?.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} does not exist", path.display()),
        ));
    }
    UnixStream::connect(path)
}

/// Sends `cmd` to a running daemon. `false` means no daemon answered.
pub fn send(cmd: Command) -> bool {
    let Ok(path) = socket_path() else { return false };
    match connect_socket(&path) {
        Ok(mut stream) => stream
            .write_all(format!("{}\n", cmd.as_str()).as_bytes())
            .is_ok(),
        Err(_) => false,
    }
}

/// Whether a daemon answers on the socket.
pub fn alive() -> bool {
    let Ok(path) = socket_path() else { return false };
    connect_socket(&path).is_ok()
}

/// Binds the socket (replacing a stale one) and forwards commands from a listener thread.
pub fn listen(tx: UnboundedSender<Command>) -> io::Result<()> {
    let path = socket_path()?;
    if existing_socket(&path)?.is_some() {
        std::fs::remove_file(&path)
            .map_err(|err| io::Error::new(err.kind(), format!("{}: {err}", path.display())))?;
    }
    let listener = UnixListener::bind(&path)
        .map_err(|err| io::Error::new(err.kind(), format!("{}: {err}", path.display())))?;
    if let Err(err) = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)) {
        let _ = std::fs::remove_file(&path);
        return Err(io::Error::new(err.kind(), format!("{}: {err}", path.display())));
    }
    std::thread::Builder::new()
        .name("start-menu-ipc".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut line = String::new();
                if BufReader::new(stream).read_line(&mut line).is_ok()
                    && let Some(cmd) = Command::parse(&line)
                        && tx.unbounded_send(cmd).is_err() {
                            break;
                        }
            }
        })?;
    Ok(())
}

pub fn cleanup() {
    let Ok(path) = socket_path() else { return };
    if matches!(existing_socket(&path), Ok(Some(_))) {
        let _ = std::fs::remove_file(&path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rshell-ipc-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).expect("create temp dir");
        dir
    }

    fn set_mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    }

    #[test]
    fn parses_peek() {
        assert_eq!(Command::parse("peek"), Some(Command::Peek));
    }

    #[test]
    fn private_dir_accepts_owned_private_directory() {
        let dir = temp_dir();
        set_mode(&dir, 0o700);
        assert!(check_private_dir(&dir).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn private_dir_rejects_group_or_other_write() {
        let dir = temp_dir();
        set_mode(&dir, 0o770);
        assert!(check_private_dir(&dir).is_err());
        set_mode(&dir, 0o702);
        assert!(check_private_dir(&dir).is_err());
        set_mode(&dir, 0o700);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn private_dir_rejects_foreign_owner() {
        let dir = temp_dir();
        set_mode(&dir, 0o700);
        assert!(check_private_dir_for(&dir, euid().wrapping_add(1)).is_err());
        assert!(check_private_dir_for(&dir, euid()).is_ok());
        set_mode(&dir, 0o700);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn private_dir_rejects_missing_paths_and_regular_files() {
        let dir = temp_dir();
        let file = dir.join("file");
        std::fs::write(&file, b"x").expect("write file");
        assert!(check_private_dir(&dir.join("missing")).is_err());
        assert!(check_private_dir(&file).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn runtime_dir_requires_absolute_private_directory() {
        assert!(runtime_dir_from(None).is_err());
        assert!(runtime_dir_from(Some(OsString::from("relative/path"))).is_err());
        let dir = temp_dir();
        set_mode(&dir, 0o700);
        assert_eq!(
            runtime_dir_from(Some(dir.clone().into_os_string())).expect("valid runtime dir"),
            dir
        );
        set_mode(&dir, 0o777);
        assert!(runtime_dir_from(Some(dir.clone().into_os_string())).is_err());
        set_mode(&dir, 0o700);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
