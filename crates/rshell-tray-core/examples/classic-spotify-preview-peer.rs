//! Hosted Spotify preview fixture. Serve MPRIS over the authenticated disposable D-Bus only.
use std::{
    collections::HashMap,
    env, fs, io,
    os::{
        fd::AsRawFd,
        unix::{fs::PermissionsExt, net::UnixStream},
    },
    path::PathBuf,
};
use zbus::{
    object_server::SignalEmitter,
    zvariant::{OwnedValue, Value},
};

fn signal_failure(error: zbus::Error) -> zbus::fdo::Error {
    zbus::fdo::Error::Failed(error.to_string())
}
const NAME: &str = "org.mpris.MediaPlayer2.spotify";
const OBJECT: &str = "/org/mpris/MediaPlayer2";

#[derive(Default)]
struct Player {
    track: u32,
    playing: bool,
}

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    async fn next(
        &mut self,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.track += 1;
        println!("spotify-peer action=Next");
        self.metadata_changed(&emitter)
            .await
            .map_err(signal_failure)?;
        self.can_go_previous_changed(&emitter)
            .await
            .map_err(signal_failure)
    }

    async fn play_pause(
        &mut self,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.playing = !self.playing;
        println!("spotify-peer action=PlayPause");
        self.playback_status_changed(&emitter)
            .await
            .map_err(signal_failure)
    }

    fn previous(&self) {
        println!("spotify-peer action=Previous");
    }

    // Test-only signal stimulus after dismissal, no fake player action.
    async fn fixture_tick(
        &mut self,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.track += 1;
        self.metadata_changed(&emitter)
            .await
            .map_err(signal_failure)
    }

    #[zbus(property)]
    fn playback_status(&self) -> &str {
        println!("spotify-peer read=PlaybackStatus");
        if self.playing { "Playing" } else { "Paused" }
    }

    #[zbus(property)]
    fn can_play(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_pause(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_control(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        self.track > 0
    }

    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        println!("spotify-peer read=Metadata");
        let title = if self.track % 2 == 0 {
            "Fixture Track A"
        } else {
            "A Different Track B"
        };
        [
            (
                "xesam:title".into(),
                OwnedValue::try_from(Value::from(title)).unwrap(),
            ),
            (
                "xesam:artist".into(),
                OwnedValue::try_from(Value::from(vec!["Fixture Artist".to_owned()])).unwrap(),
            ),
        ]
        .into()
    }
}

fn private_socket() -> Result<UnixStream, Box<dyn std::error::Error>> {
    fn invalid(reason: &str) -> io::Error {
        io::Error::new(io::ErrorKind::PermissionDenied, reason)
    }
    if env::var("GITHUB_ACTIONS").as_deref() != Ok("true")
        || env::var("RUNNER_ENVIRONMENT").as_deref() != Ok("github-hosted")
        || env::var("RSHELL_SPOTIFY_PREVIEW_FIXTURE").as_deref() != Ok("1")
    {
        return Err(invalid("not an opted-in hosted Spotify fixture").into());
    }
    let root = PathBuf::from(env::var("RSHELL_LAB_DIR")?);
    let rt = root.join("r");
    let bus = rt.join("bus");
    if root.parent() != Some(std::path::Path::new("/tmp"))
        || !root
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("rs-ui-"))
        || root.canonicalize()? != root
        || rt.canonicalize()? != rt
        || env::var("XDG_RUNTIME_DIR")? != rt.to_string_lossy()
        || env::var("DBUS_SESSION_BUS_ADDRESS")? != format!("unix:path={}", bus.display())
    {
        return Err(invalid("expected a disposable lab bus").into());
    }
    for p in [&root, &rt] {
        let m = fs::metadata(p)?;
        if !m.is_dir() || m.permissions().mode() & 0o077 != 0 {
            return Err(invalid("unprotected runtime").into());
        }
    }
    let pid: libc::pid_t = env::var("RSHELL_CLASSIC_LAB_DBUS_PID")?.parse()?;
    let stream = UnixStream::connect(bus)?;
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: Linux fills the initialized ucred at the passed size for a live Unix fd.
    let matched = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut credentials).cast(),
            &mut len,
        ) == 0
            && len as usize == std::mem::size_of::<libc::ucred>()
            && pid > 1
            && credentials.pid == pid
            && credentials.uid == libc::geteuid()
    };
    if !matched {
        return Err(invalid("private bus peer mismatch").into());
    }
    Ok(stream)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let stream = private_socket()?;
    futures::executor::block_on(async {
        let _owned_bus = zbus::connection::Builder::async_io_unix_stream(stream)
            .auth_mechanism(zbus::AuthMechanism::External)
            .serve_at(OBJECT, Player::default())?
            .name(NAME)?
            .build()
            .await?;
        println!("spotify-peer ready");
        std::future::pending::<()>().await;
        Ok(())
    })
}
