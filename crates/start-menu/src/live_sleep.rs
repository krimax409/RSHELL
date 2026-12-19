//! Guarded private transport for the temporary, one-output live sleeper.
//! Normal RSHELL does not read or write this transport.
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

struct Worker {
    dir: PathBuf,
    supervisor: libc::pid_t,
    published: AtomicU8,
    speculative: AtomicBool,
}

static WORKER: OnceLock<Worker> = OnceLock::new();
const UNPUBLISHED: u8 = 0;
const ACTIVE: u8 = 1;
const IDLE: u8 = 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InitialIntent {
    Peek,
    Show,
    Toggle,
}

impl InitialIntent {
    pub(crate) fn opens_launcher(self) -> bool {
        matches!(self, Self::Show | Self::Toggle)
    }

    fn signal(self) -> &'static [u8] {
        match self {
            Self::Peek => b"peek\n",
            Self::Show => b"show\n",
            Self::Toggle => b"toggle\n",
        }
    }
}

fn parse_initial_intent(value: Option<&OsStr>, authenticated: bool) -> io::Result<Option<InitialIntent>> {
    let Some(value) = value else { return Ok(None) };
    if !authenticated {
        return Err(io::Error::other("initial wake intent requires an authenticated worker"));
    }
    let intent = match value.to_str() {
        Some("peek") => InitialIntent::Peek,
        Some("show") => InitialIntent::Show,
        Some("toggle") => InitialIntent::Toggle,
        _ => return Err(io::Error::other("invalid RSHELL_LIVE_SLEEP_INITIAL_INTENT")),
    };
    Ok(Some(intent))
}

fn parse_preparation(raw: Option<&OsStr>, authenticated: bool, initial: Option<InitialIntent>) -> io::Result<bool> {
    match raw {
        None => Ok(false),
        Some(value) if value == "1" && authenticated && initial.is_none() => Ok(true),
        _ => Err(io::Error::other("speculative wake requires an authenticated worker without a committed intent")),
    }
}

fn pid(name: &str) -> io::Result<libc::pid_t> {
    std::env::var(name).ok().and_then(|s| s.parse().ok()).filter(|p| *p > 1)
        .ok_or_else(|| io::Error::other(format!("invalid {name}")))
}

pub(crate) fn init(no_bar: bool, is_client: bool) -> io::Result<Option<InitialIntent>> {
    let initial_intent = std::env::var_os("RSHELL_LIVE_SLEEP_INITIAL_INTENT");
    let preparation = std::env::var_os("RSHELL_LIVE_SLEEP_SPECULATIVE");
    let dir = std::env::var_os("RSHELL_LIVE_SLEEP_DIR");
    let other_env = std::env::var_os("RSHELL_LIVE_SLEEP_SUPERVISOR_PID").is_some()
        || std::env::var_os("RSHELL_LIVE_SLEEP_HYPRLAND_PID").is_some();
    let Some(dir) = dir.map(PathBuf::from) else {
        if other_env {
            return Err(io::Error::other("incomplete live sleeper environment"));
        }
        parse_preparation(preparation.as_deref(), false, None)?;
        return parse_initial_intent(initial_intent.as_deref(), false);
    };
    if no_bar || is_client || std::env::var_os("RSHELL_LAB_DIR").is_some()
        || std::env::var_os("WAYLAND_SOCKET").is_some()
    {
        return Err(io::Error::other("live sleeper requires a bar daemon on the real Wayland socket"));
    }
    let runtime = crate::ipc::runtime_dir()?;
    if dir.parent() != Some(runtime.as_path())
        || !dir.file_name().and_then(|name| name.to_str()).is_some_and(|name| {
            name.strip_prefix("rshell-live-sleep-").is_some_and(|suffix| !suffix.is_empty())
        })
    {
        return Err(io::Error::other("live sleeper path is not a named direct XDG_RUNTIME_DIR child"));
    }
    crate::ipc::check_private_dir(&dir)?;
    if fs::symlink_metadata(&dir)?.mode() & 0o7777 != 0o700 {
        return Err(io::Error::other("live sleeper directory mode is not 0700"));
    }
    let supervisor = pid("RSHELL_LIVE_SLEEP_SUPERVISOR_PID")?;
    let hyprland = pid("RSHELL_LIVE_SLEEP_HYPRLAND_PID")?;
    if supervisor != parent_pid() || supervisor == hyprland {
        return Err(io::Error::other("live sleeper supervisor must be the worker's direct parent"));
    }
    let display = std::env::var("WAYLAND_DISPLAY")
        .map_err(|_| io::Error::other("live sleeper requires WAYLAND_DISPLAY"))?;
    if display.is_empty() || display == "." || display == ".." || display.contains(['/', '\0']) {
        return Err(io::Error::other("invalid live sleeper WAYLAND_DISPLAY"));
    }
    require_peer(&runtime.join(display), hyprland)?;
    crate::ipc::check_private_dir(&runtime.join("hypr"))?;
    let hypr_dir = crate::hypr::socket_dir()?;
    require_peer(&hypr_dir.join(".socket.sock"), hyprland)?;
    require_peer(&hypr_dir.join(".socket2.sock"), hyprland)?;
    let intent = parse_initial_intent(initial_intent.as_deref(), true)?;
    let speculative = parse_preparation(preparation.as_deref(), true, intent)?;
    WORKER.set(Worker {
        dir, supervisor, published: AtomicU8::new(UNPUBLISHED), speculative: AtomicBool::new(speculative),
    })
        .map_err(|_| io::Error::other("live sleeper initialized twice"))?;
    Ok(intent)
}

fn parent_pid() -> libc::pid_t {
    // SAFETY: getppid has no pointers or preconditions.
    unsafe { libc::getppid() }
}

fn matches_peer(stream: &UnixStream, expected: libc::pid_t) -> bool {
    let mut credentials = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: credentials and len are live writable objects of the stated size.
    let rc = unsafe {
        libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED,
            (&mut credentials as *mut libc::ucred).cast(), &mut len)
    };
    rc == 0 && len as usize == std::mem::size_of::<libc::ucred>()
        && credentials.pid == expected && credentials.uid == crate::ipc::euid()
}

fn require_peer(path: &Path, expected: libc::pid_t) -> io::Result<()> {
    let stream = crate::ipc::connect_socket(path)?;
    if matches_peer(&stream, expected) {
        Ok(())
    } else {
        Err(io::Error::other(format!("unexpected live sleeper peer: {}", path.display())))
    }
}

pub(crate) fn socket_path() -> Option<PathBuf> {
    WORKER.get().map(|worker| worker.dir.join("worker.sock"))
}

pub(crate) fn active() -> bool {
    WORKER.get().is_some()
}

pub(crate) fn allows_client(stream: &UnixStream) -> bool {
    WORKER.get().is_none_or(|worker| {
        parent_pid() == worker.supervisor && matches_peer(stream, worker.supervisor)
    })
}

pub(crate) fn speculative() -> bool {
    WORKER.get().is_some_and(|worker| worker.speculative.load(Ordering::Relaxed))
}

pub(crate) fn commit_preparation() {
    if let Some(worker) = WORKER.get() {
        worker.speculative.store(false, Ordering::Relaxed);
    }
}

pub(crate) fn ready() -> bool {
    WORKER.get().is_some_and(|worker| worker.published.load(Ordering::Relaxed) != UNPUBLISHED)
}

pub(crate) fn needs_publish(idle: bool) -> bool {
    let desired = if idle { IDLE } else { ACTIVE };
    WORKER.get().is_some_and(|worker| worker.published.load(Ordering::Relaxed) != desired)
}

/// Only called on the GPUI thread after a configured bar render has completed its effect.
pub(crate) fn publish(idle: bool) {
    let Some(worker) = WORKER.get() else { return };
    let value = if idle { IDLE } else { ACTIVE };
    if worker.published.load(Ordering::Relaxed) == value {
        return;
    }
    match write_signal(worker, "state", if idle { b"ready-idle\n" } else { b"ready-active\n" }) {
        Ok(()) => worker.published.store(value, Ordering::Relaxed),
        Err(err) => eprintln!("start-menu: cannot publish live sleeper state: {err}"),
    }
}

/// Registration, not a frame or keyboard-focus acknowledgment.
pub(crate) fn acknowledge_initial_intent(intent: InitialIntent) {
    if let Some(worker) = WORKER.get()
        && let Err(err) = write_signal(worker, "initial-intent", intent.signal())
    {
        eprintln!("start-menu: cannot acknowledge initial wake intent: {err}");
    }
}

pub(crate) fn refuse_sleep() {
    if let Some(worker) = WORKER.get()
        && let Err(err) = write_signal(worker, "sleep-refused", b"refused\n")
    {
        eprintln!("start-menu: cannot publish live sleep refusal: {err}");
    }
}

fn write_signal(worker: &Worker, name: &str, body: &[u8]) -> io::Result<()> {
    let tmp = worker.dir.join(format!(".{name}-{}.tmp", std::process::id()));
    let mut file = OpenOptions::new().create_new(true).write(true).mode(0o600).open(&tmp)?;
    let result = file.write_all(body).and_then(|()| fs::rename(&tmp, worker.dir.join(name)));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_guarded_uncommitted_worker_can_prepare() {
        let one = Some(OsStr::new("1"));
        assert!(!parse_preparation(None, false, None).unwrap());
        assert!(parse_preparation(one, false, None).is_err());
        assert!(parse_preparation(one, true, Some(InitialIntent::Peek)).is_err());
        assert!(parse_preparation(Some(OsStr::new("yes")), true, None).is_err());
        assert!(parse_preparation(one, true, None).unwrap());
    }

    #[test]
    fn initial_intent_requires_authenticated_worker_and_is_exact() {
        use std::ffi::OsStr;
        assert_eq!(parse_initial_intent(None, false).unwrap(), None);
        for (text, intent, opens) in [
            ("peek", InitialIntent::Peek, false),
            ("show", InitialIntent::Show, true),
            ("toggle", InitialIntent::Toggle, true),
        ] {
            let value = Some(OsStr::new(text));
            assert!(parse_initial_intent(value, false).is_err());
            assert_eq!(parse_initial_intent(value, true).unwrap(), Some(intent));
            assert_eq!(intent.opens_launcher(), opens);
            assert_eq!(intent.signal(), format!("{text}\n").as_bytes());
        }
        for bad in ["", "hide", "peek\n", "PEEK", "toggle "] {
            assert!(parse_initial_intent(Some(OsStr::new(bad)), true).is_err());
        }
    }

    #[test]
    fn rejects_different_peer_pid() {
        let (one, _two) = UnixStream::pair().unwrap();
        let own = std::process::id() as libc::pid_t;
        assert!(matches_peer(&one, own));
        assert!(!matches_peer(&one, own.saturating_add(1)));
    }
}
