//! Only authenticated live Wayland or the existing private CI fixture can enter Classic.
use crate::{
    Result,
    classic_bar_data::{BarSettings, ClassicBarData},
    classic_preview_media::CheckedBus,
    live_native::{Ipc, Session, peer_credentials},
    native_catalog::Catalog,
    native_tray::session_bus,
};
use std::env;
use std::fs;
use std::os::unix::{
    fs::{FileTypeExt, MetadataExt},
    net::UnixStream,
};
use std::path::{Path, PathBuf};

pub(crate) struct Endpoint {
    pub wayland: UnixStream,
    pub bus: UnixStream,
    pub spotify_bus: Option<CheckedBus>,
    pub ipc: Ipc,
    pub bar: ClassicBarData,
    pub catalog: Catalog,
    pub settings: BarSettings,
    pub menu: MenuSettings,
    pub config_home: Option<PathBuf>,
    pub lab: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct MenuSettings {
    pub opacity: f32,
    pub scale: f32,
    pub user: String,
}
impl MenuSettings {
    pub fn load(config: Option<&Path>) -> Self {
        let json = config.and_then(|home| {
            let path = home.join("rshell/start-menu.json");
            use std::{io::Read, os::unix::fs::OpenOptionsExt};
            let resolved = path.canonicalize().ok()?;
            let managed_store = resolved.starts_with("/nix/store");
            // SAFETY: geteuid has no inputs or side effects.
            let user = unsafe { libc::geteuid() };
            let file = fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
                .open(resolved)
                .ok()?;
            let info = file.metadata().ok()?;
            // Follow intentionally managed config links, but read only a bounded
            // regular file from this user or a system owner, never a FIFO/device.
            if !info.is_file()
                || (![0, user].contains(&info.uid())
                    && !(managed_store && info.mode() & 0o222 == 0))
                || info.mode() & 0o022 != 0
                || info.len() > 256 * 1024
            {
                return None;
            }
            let mut bytes = Vec::new();
            file.take(256 * 1024 + 1).read_to_end(&mut bytes).ok()?;
            if bytes.len() > 256 * 1024 {
                return None;
            }
            serde_json::from_slice::<serde_json::Value>(&bytes).ok()
        });
        let value = |key| {
            json.as_ref()
                .and_then(|v| v.get(key))
                .and_then(serde_json::Value::as_f64)
                .filter(|x| x.is_finite())
                .map(|x| x as f32)
        };
        let login = env::var("USER").unwrap_or_else(|_| "user".into());
        let user = json
            .as_ref()
            .and_then(|v| v.get("user_name"))
            .and_then(serde_json::Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .map(str::to_owned)
            .or_else(|| {
                fs::read_to_string("/etc/passwd")
                    .ok()?
                    .lines()
                    .find_map(|line| {
                        let mut fields = line.split(':');
                        if fields.next()? != login {
                            return None;
                        }
                        fields
                            .nth(3)?
                            .split(',')
                            .next()
                            .filter(|n| !n.trim().is_empty())
                            .map(str::to_owned)
                    })
            })
            .unwrap_or(login);
        Self {
            opacity: value("opacity").map_or(0.78, |x| x.clamp(0.55, 1.)),
            scale: value("scale").map_or(1., |x| x.clamp(0.75, 1.25)),
            user: user.chars().take(80).filter(|c| !c.is_control()).collect(),
        }
    }
}

fn display_is_component(name: &str) -> bool {
    name.strip_prefix("wayland-").is_some_and(|tail| {
        !tail.is_empty() && tail.len() <= 16 && tail.bytes().all(|b| b.is_ascii_digit())
    })
}

fn owned_runtime(path: &Path, uid: u32) -> bool {
    path.canonicalize().is_ok_and(|p| p == path)
        && fs::symlink_metadata(path)
            .is_ok_and(|m| m.is_dir() && m.uid() == uid && m.mode() & 0o7777 == 0o700)
}

fn lab_peer(path: &Path, key: &str, uid: u32) -> Result<UnixStream> {
    let pid: libc::pid_t = env::var(key)?.parse()?;
    let info = fs::symlink_metadata(path)?;
    if pid <= 1 || !info.file_type().is_socket() || info.uid() != uid {
        return Err("invalid guarded Classic fixture socket".into());
    }
    let stream = UnixStream::connect(path)?;
    let peer = peer_credentials(&stream)?;
    if peer.pid != pid || peer.uid != uid {
        return Err("Classic fixture socket owner mismatch".into());
    }
    Ok(stream)
}

impl Endpoint {
    pub fn live() -> Result<Self> {
        let session = Session::open()?;
        let bar = ClassicBarData::live(&session)?;
        let bus = session_bus(&session.runtime)?;
        let spotify_bus = CheckedBus::for_preview(&session.runtime, &bus);
        let ipc = Ipc::bind_verified_runtime(&session.runtime, &session.display, true)?;
        let config = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
        let menu = MenuSettings::load(config.as_deref());
        let settings = BarSettings::live();
        let catalog = Catalog::from_classic_session()?;
        Ok(Self {
            wayland: session.wayland,
            ipc,
            bus,
            spotify_bus,
            bar,
            catalog,
            settings,
            menu,
            config_home: config,
            lab: false,
        })
    }

    pub(crate) fn lab_connection() -> Result<(PathBuf, PathBuf, String, UnixStream, UnixStream)> {
        // This entry uses only the existing hosted fixture and never accepts a real
        // login runtime or unverified external peers, even if run with user env.
        if env::var("GITHUB_ACTIONS").as_deref() != Ok("true")
            || env::var("RUNNER_ENVIRONMENT").as_deref() != Ok("github-hosted")
            || env::var_os("WAYLAND_SOCKET").is_some()
        {
            return Err("Classic lab requires its private hosted CI fixture".into());
        }
        // SAFETY: Linux uid getters have no inputs or side effects.
        let uid = unsafe { libc::geteuid() };
        let root =
            PathBuf::from(env::var_os("RSHELL_LAB_DIR").ok_or("missing Classic fixture root")?);
        let runtime = root.join("r");
        let display = env::var("WAYLAND_DISPLAY")?;
        let instance = runtime.join("hypr/agent-fake-ui");
        if uid == 0
            || root.parent() != Some(Path::new("/tmp"))
            || !root
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.starts_with("rs-ui-"))
            || !owned_runtime(&root, uid)
            || !owned_runtime(&runtime, uid)
            || !display_is_component(&display)
            || env::var_os("XDG_RUNTIME_DIR").as_deref() != Some(runtime.as_os_str())
            || env::var("DBUS_SESSION_BUS_ADDRESS")?
                != format!("unix:path={}", runtime.join("bus").display())
            || env::var("HYPRLAND_INSTANCE_SIGNATURE").as_deref() != Ok("agent-fake-ui")
            || instance.canonicalize()? != instance
        {
            return Err("not an isolated Classic fixture runtime".into());
        }
        let wayland = lab_peer(
            &runtime.join(&display),
            "RSHELL_CLASSIC_LAB_COMPOSITOR_PID",
            uid,
        )?;
        let bus = lab_peer(&runtime.join("bus"), "RSHELL_CLASSIC_LAB_DBUS_PID", uid)?;
        Ok((root, runtime, display, wayland, bus))
    }

    pub fn lab() -> Result<Self> {
        let (root, runtime, display, wayland, bus) = Self::lab_connection()?;
        let spotify_bus = CheckedBus::for_preview(&runtime, &bus);
        let pid = env::var("RSHELL_CLASSIC_LAB_HYPR_PID")?.parse()?;
        let bar = ClassicBarData::lab(&runtime, pid)?;
        let catalog = Catalog::from_classic_lab(&root, &display)?;
        let config = root.join("config");
        let settings = BarSettings::from_config_home(&config);
        let menu = MenuSettings::load(Some(&config));
        let ipc = Ipc::bind_verified_runtime(&runtime, &display, true)?;
        Ok(Self {
            wayland,
            bus,
            spotify_bus,
            ipc,
            bar,
            catalog,
            settings,
            menu,
            config_home: Some(config),
            lab: true,
        })
    }
}
