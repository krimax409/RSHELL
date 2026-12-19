//! Strict live Hyprland preflight and native ownership of the standard RSHELL socket.
use crate::Result;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(crate) struct Session {
    pub runtime: PathBuf,
    pub display: String,
    pub compositor_pid: libc::pid_t,
    pub wayland: UnixStream,
}

fn regular_session_uid() -> Result<u32> {
    // SAFETY: Linux uid getters take no pointers.
    let (uid, effective) = unsafe { (libc::getuid(), libc::geteuid()) };
    if uid == 0 || uid != effective {
        return Err("native live mode requires an unprivileged current user".into());
    }
    Ok(uid)
}

fn display_name(name: &str) -> bool {
    name.strip_prefix("wayland-").is_some_and(|number| {
        !number.is_empty() && number.len() <= 16 && number.bytes().all(|c| c.is_ascii_digit())
    })
}

fn signature(name: &str) -> bool {
    !name.is_empty() && name.len() <= 96 && name != "." && name != ".."
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
}

fn validate_dir(path: &Path, uid: u32, exact_private: bool) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o022 != 0
        || exact_private && meta.mode() & 0o7777 != 0o700
        || path.canonicalize()? != path
    {
        return Err(format!("invalid live directory: {}", path.display()).into());
    }
    Ok(())
}

pub(crate) fn peer_credentials(stream: &UnixStream) -> io::Result<libc::ucred> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the kernel writes to the initialized writable ucred and length.
    let status = unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED,
        (&mut cred as *mut libc::ucred).cast(), &mut len) };
    if status < 0 { return Err(io::Error::last_os_error()); }
    if len as usize != std::mem::size_of::<libc::ucred>() || cred.pid <= 1 {
        return Err(io::Error::other("invalid Linux peer credentials"));
    }
    Ok(cred)
}

fn verified_socket(path: &Path, uid: u32) -> Result<(UnixStream, libc::ucred)> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_socket() || meta.uid() != uid {
        return Err(format!("not an owned live Unix socket: {}", path.display()).into());
    }
    let stream = UnixStream::connect(path)?;
    let cred = peer_credentials(&stream)?;
    if cred.uid != uid {
        return Err(format!("socket peer UID differs from the session: {}", path.display()).into());
    }
    Ok((stream, cred))
}

fn installed_hyprland(pid: libc::pid_t) -> Result<()> {
    let proc_exe = PathBuf::from(format!("/proc/{pid}/exe"));
    let path = fs::read_link(&proc_exe)?;
    let meta = fs::metadata(&proc_exe)?;
    // Nix wraps the executable in a package-owned .Hyprland-wrapped.
    let allowed_name = path.file_name().and_then(|f| f.to_str())
        .is_some_and(|name| matches!(name, "Hyprland" | ".Hyprland-wrapped" | "Hyprland-wrapped"));
    let installed_path = path.starts_with("/nix/store") || path.starts_with("/usr/bin");
    if !allowed_name || !installed_path || !meta.is_file() || meta.uid() != 0
        || meta.mode() & 0o022 != 0 || meta.mode() & 0o111 == 0
    {
        return Err(format!("peer PID {pid} is not a trusted installed Hyprland executable").into());
    }
    Ok(())
}

impl Session {
    pub(crate) fn open() -> Result<Self> {
        let uid = regular_session_uid()?;
        if env::vars_os().any(|(key, _)| {
            let key = key.to_string_lossy();
            matches!(&*key, "WAYLAND_SOCKET" | "CI" | "GITHUB_ACTIONS")
                || key.starts_with("RSHELL_SHM_SPIKE_")
                || key.starts_with("RSHELL_LAB_")
                || key.starts_with("RSHELL_CLASSIC_LAB_")
                || key.starts_with("RSHELL_LIVE_SLEEP_")
        }) {
            return Err("native live mode rejects inherited descriptors and lab/CI overrides".into());
        }
        let runtime = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?);
        let expected = format!("/run/user/{uid}");
        if runtime.as_os_str() != std::ffi::OsStr::new(&expected) {
            return Err("native live mode requires canonical /run/user/<uid>".into());
        }
        validate_dir(&runtime, uid, true)?;
        let display = env::var("WAYLAND_DISPLAY")?;
        if !display_name(&display) {
            return Err("unsafe native live WAYLAND_DISPLAY".into());
        }
        let instance = env::var("HYPRLAND_INSTANCE_SIGNATURE")?;
        if !signature(&instance) {
            return Err("unsafe native live Hyprland instance signature".into());
        }
        let hypr = runtime.join("hypr");
        validate_dir(&hypr, uid, false)?;
        let instance_path = hypr.join(instance);
        validate_dir(&instance_path, uid, false)?;
        let (wayland, wayland_peer) = verified_socket(&runtime.join(&display), uid)?;
        let (_hypr, hypr_peer) = verified_socket(&instance_path.join(".socket.sock"), uid)?;
        if wayland_peer.uid != hypr_peer.uid || wayland_peer.pid != hypr_peer.pid {
            return Err("Wayland and Hyprland IPC socket peer identities differ".into());
        }
        installed_hyprland(wayland_peer.pid)?;
        Ok(Self { runtime, display, compositor_pid: wayland_peer.pid, wayland })
    }
}

/// Compatible with start-menu/src/ipc.rs: line command, 64-byte envelope,
/// identical socket/flock names, and an ACK only after enqueue.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Command { Show, Toggle, Hide, Peek, Quit, Reload }

impl Command {
    pub(crate) fn parse(line: &[u8]) -> Option<Self> {
        match std::str::from_utf8(line).ok()?.trim() {
            "show" => Some(Self::Show), "toggle" => Some(Self::Toggle),
            "hide" => Some(Self::Hide), "peek" => Some(Self::Peek), "quit" => Some(Self::Quit),
            "reload" => Some(Self::Reload),
            _ => None,
        }
    }

    pub(crate) fn as_bytes(self) -> &'static [u8] {
        match self {
            Self::Show => b"show", Self::Toggle => b"toggle", Self::Hide => b"hide",
            Self::Peek => b"peek", Self::Quit => b"quit", Self::Reload => b"reload",
        }
    }
}

pub(crate) struct Ipc {
    pub wake: UnixDatagram,
    path: PathBuf,
    identity: (u64, u64),
    _lock: File,
    quit_ack: Arc<Mutex<()>>,
}

impl Drop for Ipc {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path).is_ok_and(|meta| {
            meta.file_type().is_socket() && (meta.dev(), meta.ino()) == self.identity
        }) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn handle_ipc(mut stream: UnixStream, sender: &UnixDatagram, quit_ack: &Mutex<()>, uid: u32, classic: bool) -> io::Result<()> {
    if peer_credentials(&stream)?.uid != uid {
        return Ok(());
    }
    let deadline = Instant::now() + Duration::from_millis(250);
    let mut line = [0; 64];
    let mut used = 0;
    while used < line.len() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() { return Ok(()); }
        stream.set_read_timeout(Some(remaining))?;
        let amount = stream.read(&mut line[used..])?;
        if amount == 0 { return Ok(()); }
        let end = used + amount;
        if let Some(newline) = line[used..end].iter().position(|byte| *byte == b'\n') {
            if let Some(cmd) = Command::parse(&line[..used + newline]).filter(|cmd| classic || *cmd != Command::Reload) {
                // Do not let Quit tear down this ACK before the thread writes it.
                let _ack = (cmd == Command::Quit).then(|| quit_ack.lock().unwrap_or_else(|e| e.into_inner()));
                sender.send(cmd.as_bytes())?;
                stream.set_write_timeout(Some(Duration::from_millis(250)))?;
                stream.write_all(b"ok\n")?;
            }
            return Ok(());
        }
        used = end;
    }
    Ok(())
}

impl Ipc {
    pub(crate) fn await_quit_ack(&self) {
        drop(self.quit_ack.lock().unwrap_or_else(|e| e.into_inner()));
    }

    pub(crate) fn bind(session: &Session) -> Result<Self> {
        Self::bind_verified_runtime(&session.runtime, &session.display, false)
    }

    /// The caller must first authenticate the compositor for its specific live/lab mode.
    pub(crate) fn bind_verified_runtime(runtime: &Path, display: &str, classic: bool) -> Result<Self> {
        let uid = regular_session_uid()?;
        validate_dir(runtime, uid, true)?;
        if !display_name(display) {
            return Err("invalid display name for native IPC".into());
        }
        let path = runtime.join(format!("rshell-start-menu-{display}.sock"));
        let lock = OpenOptions::new().read(true).write(true).create(true).truncate(false)
            .mode(0o600).custom_flags(libc::O_NOFOLLOW).open(path.with_extension("lock"))?;
        let meta = lock.metadata()?;
        if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o077 != 0 || meta.nlink() != 1 {
            return Err("not an owned private RSHELL IPC lock".into());
        }
        // SAFETY: file descriptor remains live in Ipc; flock takes integer arguments.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
        // Do not unlink or probe an existing endpoint, even with no owner lock.
        match fs::symlink_metadata(&path) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
            Ok(_) => return Err("existing RSHELL socket; refusing to replace it".into()),
        }
        let (wake, sender) = UnixDatagram::pair()?;
        let listener = UnixListener::bind(&path)?;
        let meta = fs::symlink_metadata(&path)?;
        let quit_ack = Arc::new(Mutex::new(()));
        let ipc = Self { wake, identity: (meta.dev(), meta.ino()), path, _lock: lock,
                         quit_ack: quit_ack.clone() };
        fs::set_permissions(&ipc.path, fs::Permissions::from_mode(0o600))?;
        ipc.wake.set_nonblocking(true)?;
        sender.set_write_timeout(Some(Duration::from_millis(50)))?;
        std::thread::Builder::new().name("native-live-ipc".into()).spawn(move || {
            loop {
                match listener.accept() {
                    Ok((client, _)) => { let _ = handle_ipc(client, &sender, &quit_ack, uid, classic); }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                    Err(err) => { eprintln!("native live IPC listener: {err}"); break; }
                }
            }
        })?;
        Ok(ipc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_non_component_session_identity() {
        assert!(display_name("wayland-1"));
        assert!(!display_name("/run/user/1000/wayland-1"));
        assert!(!display_name("wayland-"));
        assert!(signature("hash_1234_5678"));
        assert!(!signature(".."));
        assert!(!signature("a/b"));
    }

    #[test]
    fn supports_only_the_requested_standard_commands() {
        assert_eq!(Command::parse(b"toggle\r\n"), Some(Command::Toggle));
        assert_eq!(Command::parse(b"quit"), Some(Command::Quit));
        assert_eq!(Command::parse(b"peek"), Some(Command::Peek));
        assert_eq!(Command::parse(b"hide"), Some(Command::Hide));
        assert_eq!(Command::parse(b"show"), Some(Command::Show));
        assert_eq!(Command::parse(b"reload"), Some(Command::Reload));
        assert_eq!(Command::Reload.as_bytes(), b"reload");
        assert_eq!(Command::parse(b"show extra"), None);
    }
}

/// Check a preexisting lock without creating a socket, truncating a file or
/// stealing ownership. The caller has already authenticated its runtime.
pub(crate) fn startup_in_progress(path: &Path) -> io::Result<bool> {
    let lock = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path.with_extension("lock")) {
        Ok(lock) => lock,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let meta = lock.metadata()?;
    // SAFETY: Linux uid getters take no pointers.
    let uid = unsafe { libc::geteuid() };
    if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o077 != 0 || meta.nlink() != 1 {
        return Err(io::Error::other("not an owned private RSHELL IPC lock"));
    }
    // SAFETY: lock remains alive for this nonblocking call and is dropped immediately.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(false);
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::WouldBlock { Ok(true) } else { Err(error) }
}
