//! Single instance: the first process becomes the daemon and listens on a Unix socket;
//! later invocations (`start-menu toggle`, bound to a key) forward their command and exit.

use futures::channel::mpsc::UnboundedSender;
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Maximum IPC request line, including the trailing newline.
const MAX_LINE_BYTES: usize = 64;
/// Maximum number of clients served concurrently; excess connections are closed immediately.
const MAX_ACTIVE_CONNECTIONS: usize = 8;
/// Client-side read timeout while waiting for the daemon's ACK.
const ACK_READ_TIMEOUT: Duration = Duration::from_secs(2);
/// Client-side write timeout while sending a command.
const CLIENT_WRITE_TIMEOUT: Duration = Duration::from_secs(1);
/// Server-side timeout for reading one request line from a client.
const SERVER_READ_TIMEOUT: Duration = Duration::from_secs(2);
/// Server-side timeout for writing the ACK.
const SERVER_WRITE_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Toggle,
    Show,
    Hide,
    /// Briefly reveal the auto-hidden bar (keyboard focus jumps).
    Peek,
    Quit,
    SleepIfIdle,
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
            Self::SleepIfIdle => "sleep-if-idle",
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
    if let Some(path) = crate::live_sleep::socket_path() {
        return Ok(path);
    }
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

const ACK: &[u8] = b"ok\n";

struct DaemonState {
    lock: File,
    socket_dev: u64,
    socket_ino: u64,
}

static DAEMON: Mutex<Option<DaemonState>> = Mutex::new(None);

fn lock_path(path: &Path) -> PathBuf {
    path.with_extension("lock")
}

fn open_lock_file(lock: &Path, create: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).custom_flags(libc::O_NOFOLLOW);
    if create {
        options.create(true).mode(0o600);
    }
    let file = options
        .open(lock)
        .map_err(|err| io::Error::new(err.kind(), format!("{}: {err}", lock.display())))?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() || meta.uid() != euid() {
        return Err(io::Error::other(format!(
            "{} is not a lock file owned by the current user",
            lock.display()
        )));
    }
    Ok(file)
}

fn try_lock_file(lock: &Path) -> io::Result<File> {
    let file = open_lock_file(lock, true)?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        return Ok(file);
    }
    let err = io::Error::last_os_error();
    if err.kind() == io::ErrorKind::WouldBlock {
        Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            format!("{} is locked by another daemon", lock.display()),
        ))
    } else {
        Err(err)
    }
}

fn lock_held_at(lock: &Path) -> bool {
    let Ok(file) = open_lock_file(lock, false) else { return false; };
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        unsafe {
            libc::flock(file.as_raw_fd(), libc::LOCK_UN);
        }
        false
    } else {
        io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock
    }
}

pub(crate) fn daemon_lock_held() -> bool {
    socket_path()
        .map(|path| lock_held_at(&lock_path(&path)))
        .unwrap_or(false)
}

/// Distinguishes a daemon that is not listening yet from an uncertain delivery.
#[derive(Debug)]
pub enum SendError {
    NotListening(io::Error),
    Unacknowledged(io::Error),
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotListening(err) => write!(f, "cannot connect: {err}"),
            Self::Unacknowledged(err) => write!(f, "no acknowledgement: {err}"),
        }
    }
}

fn read_line(stream: &mut UnixStream, limit: usize, timeout: Duration) -> io::Result<String> {
    let deadline = Instant::now() + timeout;
    let mut line = Vec::new();
    let mut chunk = [0; MAX_LINE_BYTES];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "incomplete IPC line"));
        }
        stream.set_read_timeout(Some(left))?;
        let n = match stream.read(&mut chunk) {
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "incomplete IPC line"));
        }
        let end = chunk[..n].iter().position(|&b| b == b'\n');
        let used = end.map_or(n, |i| i + 1);
        if line.len() + used > limit {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "IPC line exceeds limit"));
        }
        line.extend_from_slice(&chunk[..used]);
        if end.is_some() {
            return String::from_utf8(line).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err));
        }
    }
}

/// Sends a command only once. An ACK acknowledges enqueueing, not completion.
pub fn send(cmd: Command) -> Result<(), SendError> {
    fn exchange(mut stream: UnixStream, cmd: Command) -> io::Result<()> {
        stream.set_write_timeout(Some(CLIENT_WRITE_TIMEOUT))?;
        stream.write_all(format!("{}\n", cmd.as_str()).as_bytes())?;
        if read_line(&mut stream, 16, ACK_READ_TIMEOUT)?.as_bytes() == ACK {
            Ok(())
        } else {
            Err(io::Error::new(io::ErrorKind::InvalidData, "unexpected IPC acknowledgement"))
        }
    }
    let stream = socket_path().and_then(|path| connect_socket(&path)).map_err(SendError::NotListening)?;
    exchange(stream, cmd).map_err(SendError::Unacknowledged)
}

/// Requests made while the daemon is binding should wait briefly without replaying
/// a command that the daemon might already have accepted.
pub fn send_wait(cmd: Command, timeout: Duration) -> Result<(), SendError> {
    let deadline = Instant::now() + timeout;
    loop {
        match send(cmd) {
            Err(SendError::NotListening(err))
                if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused)
                    && daemon_lock_held() && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            result => return result,
        }
    }
}

fn handle_client(mut stream: UnixStream, tx: &UnboundedSender<Command>) {
    if !crate::live_sleep::allows_client(&stream) || stream.set_write_timeout(Some(SERVER_WRITE_TIMEOUT)).is_err() {
        return;
    }
    let Ok(line) = read_line(&mut stream, MAX_LINE_BYTES, SERVER_READ_TIMEOUT) else { return };
    let cmd = if crate::live_sleep::active() && line == "sleep-if-idle\n" {
        Command::SleepIfIdle
    } else {
        let Some(cmd) = Command::parse(&line) else { return };
        cmd
    };
    if tx.unbounded_send(cmd).is_ok() {
        let _ = stream.write_all(ACK);
    }
}

/// Binds the socket (replacing a stale one) and forwards commands from a listener thread.
pub fn listen(tx: UnboundedSender<Command>) -> io::Result<()> {
    let path = socket_path()?;
    let lock = try_lock_file(&lock_path(&path))?;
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
    let meta = std::fs::symlink_metadata(&path)?;
    if !meta.file_type().is_socket() || meta.uid() != euid() {
        let _ = std::fs::remove_file(&path);
        return Err(io::Error::other(format!("{} is not our socket", path.display())));
    }
    *DAEMON
        .lock()
        .map_err(|_| io::Error::other("daemon state lock poisoned"))? =
        Some(DaemonState { lock, socket_dev: meta.dev(), socket_ino: meta.ino() });
    std::thread::Builder::new()
        .name("start-menu-ipc".into())
        .spawn(move || {
            let active = Arc::new(AtomicUsize::new(0));
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue; };
                if active.load(Ordering::Acquire) >= MAX_ACTIVE_CONNECTIONS {
                    drop(stream);
                    continue;
                }
                active.fetch_add(1, Ordering::AcqRel);
                let tx = tx.clone();
                let guard = Arc::clone(&active);
                let spawned = std::thread::Builder::new()
                    .name("start-menu-ipc-client".into())
                    .spawn(move || {
                        handle_client(stream, &tx);
                        guard.fetch_sub(1, Ordering::AcqRel);
                    });
                if spawned.is_err() {
                    active.fetch_sub(1, Ordering::AcqRel);
                }
            }
        })?;
    Ok(())
}

pub fn cleanup() {
    let state = match DAEMON.lock() {
        Ok(mut guard) => guard.take(),
        Err(poisoned) => poisoned.into_inner().take(),
    };
    let Some(DaemonState { lock, socket_dev, socket_ino }) = state else { return; };
    if let Ok(path) = socket_path()
        && let Ok(Some(meta)) = existing_socket(&path)
        && meta.dev() == socket_dev
        && meta.ino() == socket_ino
    {
        let _ = std::fs::remove_file(&path);
    }
    unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_UN); }
    drop(lock);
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
    fn client_receives_ack_when_command_is_queued() {
        let (mut client, daemon) = UnixStream::pair().expect("socket pair");
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        client.write_all(b"show\n").expect("write command");
        handle_client(daemon, &tx);
        assert_eq!(rx.try_recv().expect("queued command"), Command::Show);
        assert_eq!(read_line(&mut client, 16, ACK_READ_TIMEOUT).expect("ack").as_bytes(), ACK);
    }

    #[test]
    fn sleep_command_is_not_public() {
        let (mut client, daemon) = UnixStream::pair().expect("socket pair");
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        client.write_all(b"sleep-if-idle\n").expect("write command");
        handle_client(daemon, &tx);
        assert!(Command::parse("sleep-if-idle").is_none());
        assert!(rx.try_recv().is_err());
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

    #[test]
    fn lock_file_is_exclusive_and_released() {
        let dir = temp_dir();
        set_mode(&dir, 0o700);
        let lock = lock_path(&dir.join("rshell-test.sock"));
        let held = try_lock_file(&lock).expect("first lock");
        assert!(lock_held_at(&lock));
        let err = try_lock_file(&lock).expect_err("second lock must fail");
        assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
        drop(held);
        assert!(!lock_held_at(&lock));
        let again = try_lock_file(&lock).expect("lock after release");
        drop(again);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
