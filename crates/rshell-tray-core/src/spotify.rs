//! An on-demand MPRIS client. No bus, threads, subscriptions or timers until
//! construction. The caller must pass a newly connected, verified session
//! socket, never clone a socket already being used by the tray transport.
pub use crate::media_state::{Command, State};
use futures::{
    StreamExt,
    channel::mpsc,
    future::{AbortHandle, Abortable, Either, select},
};
use std::{
    collections::HashMap,
    io,
    os::{
        fd::{AsRawFd, RawFd},
        unix::net::{UnixDatagram, UnixStream},
    },
    sync::{Arc, Mutex},
    time::Duration,
};
use zbus::{
    Connection, MatchRule, MessageStream, Proxy, fdo::DBusProxy, message::Type, names::BusName,
    zvariant::OwnedValue,
};

const SPOTIFY: &str = "org.mpris.MediaPlayer2.spotify";
const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const DBUS: &str = "org.freedesktop.DBus";
const WIRE_TIMEOUT: Duration = Duration::from_millis(750);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayerKey {
    pub bus_name: String,
    pub owner: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Player {
    pub key: PlayerKey,
    pub state: State,
    pub can_control: bool,
}

impl Player {
    pub fn available(&self, command: Command) -> bool {
        self.can_control && command.available(&self.state)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Loading,
    Ready,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub generation: u64,
    pub status: Status,
    pub player: Option<Player>,
}

impl Snapshot {
    fn new(generation: u64) -> Self {
        Self {
            generation,
            status: Status::Loading,
            player: None,
        }
    }

    pub fn selected_player(&self) -> Option<&Player> {
        self.player.as_ref()
    }

    fn accepts(&self, generation: u64, key: &PlayerKey, command: Command) -> bool {
        self.generation == generation
            && self.status == Status::Ready
            && self
                .player
                .as_ref()
                .is_some_and(|p| &p.key == key && p.available(command))
    }

    fn replace(&mut self, player: Option<Player>) {
        self.status = if player.is_some() {
            Status::Ready
        } else {
            Status::Unavailable
        };
        self.player = player;
    }
}

struct Intent(u64, PlayerKey, Command);

pub struct MediaPage {
    requests: mpsc::Sender<Intent>,
    latest: Arc<Mutex<Snapshot>>,
    wake: UnixDatagram,
    abort: AbortHandle,
}

impl MediaPage {
    /// Start one page generation. Drop it on tab close or generation change:
    /// pending bus work and the signal match streams are cancelled then.
    pub fn open_spotify(generation: u64, verified_bus: UnixStream) -> io::Result<Self> {
        Self::open_spotify_with(generation, move || Ok(verified_bus))
    }

    /// The caller must bound the synchronous authentication/connect operation.
    /// Drop cancels async work and discards a late connect; it cannot interrupt
    /// code currently running inside a synchronous acquire callback.
    pub fn open_spotify_with(
        generation: u64,
        acquire: impl FnOnce() -> io::Result<UnixStream> + Send + 'static,
    ) -> io::Result<Self> {
        Self::open_spotify_async(generation, async move { acquire() })
    }

    /// The authenticated connection future runs after the UI's first commit
    /// and is canceled together with the other async work on popup close.
    pub fn open_spotify_async(
        generation: u64,
        acquire: impl std::future::Future<Output = io::Result<UnixStream>> + Send + 'static,
    ) -> io::Result<Self> {
        let (wake, send) = UnixDatagram::pair()?;
        wake.set_nonblocking(true)?;
        send.set_nonblocking(true)?;
        let (requests, intents) = mpsc::channel(8);
        let model = Snapshot::new(generation);
        let latest = Arc::new(Mutex::new(model.clone()));
        let target = latest.clone();
        let (abort, registration) = AbortHandle::new_pair();
        let cancelled = abort.clone();
        std::thread::Builder::new()
            .name("classic-spotify-preview".into())
            .spawn(move || {
                futures::executor::block_on(Abortable::new(
                    async move {
                        let socket = acquire.await;
                        if cancelled.is_aborted() {
                            return;
                        }
                        match socket {
                            Ok(socket) => run(socket, intents, &target, &send, model).await,
                            Err(_) => {
                                let mut model = model;
                                model.replace(None);
                                publish(&target, &send, &model);
                            }
                        }
                    },
                    registration,
                ))
                .ok();
            })?;
        Ok(Self {
            requests,
            latest,
            wake,
            abort,
        })
    }

    pub fn wake_fd(&self) -> RawFd {
        self.wake.as_raw_fd()
    }

    pub fn snapshot(&self) -> Snapshot {
        self.latest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Avoid taking locks and cloning rows on Wayland events unrelated to MPRIS.
    pub fn drain_changed(&self) -> Option<Snapshot> {
        let mut changed = false;
        loop {
            match self.wake.recv(&mut [0; 64]) {
                Ok(_) => changed = true,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        changed.then(|| self.snapshot())
    }

    pub fn command(&mut self, generation: u64, key: PlayerKey, command: Command) -> bool {
        if !self
            .latest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .accepts(generation, &key, command)
        {
            return false;
        }
        self.requests
            .try_send(Intent(generation, key, command))
            .is_ok()
    }
}

impl Drop for MediaPage {
    fn drop(&mut self) {
        self.abort.abort();
    }
}

fn publish(out: &Mutex<Snapshot>, signal: &UnixDatagram, state: &Snapshot) {
    let mut slot = out.lock().unwrap_or_else(|e| e.into_inner());
    if &*slot == state {
        return;
    }
    *slot = state.clone();
    drop(slot);
    loop {
        match signal.send(&[1]) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            _ => break, // A full socket already guarantees a wake.
        }
    }
}

async fn timed<T>(operation: impl Future<Output = T>) -> Option<T> {
    let timer = async_io::Timer::after(WIRE_TIMEOUT);
    futures::pin_mut!(operation, timer);
    match select(operation, timer).await {
        Either::Left((result, _)) => Some(result),
        Either::Right(_) => None,
    }
}

/// Bounded, nonblocking Unix connect for the native caller's peer check.
/// This by itself does not authenticate the endpoint.
pub async fn connect_unix(path: &std::path::Path) -> io::Result<UnixStream> {
    let socket = timed(async_io::Async::<UnixStream>::connect(path))
        .await
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::TimedOut, "Spotify DBus connect timed out")
        })??;
    socket.into_inner()
}

async fn owner(bus: &DBusProxy<'_>) -> Option<String> {
    Some(
        bus.get_name_owner(BusName::try_from(SPOTIFY).ok()?)
            .await
            .ok()?
            .as_str()
            .to_owned(),
    )
}

async fn spotify(conn: &Connection, bus: &DBusProxy<'_>) -> Option<Player> {
    let owner = timed(owner(bus)).await??;
    read_player(
        conn,
        PlayerKey {
            bus_name: SPOTIFY.into(),
            owner,
        },
    )
    .await
}

fn affects_controls(name: &str) -> bool {
    matches!(
        name,
        "PlaybackStatus"
            | "Metadata"
            | "CanPlay"
            | "CanPause"
            | "CanGoPrevious"
            | "CanGoNext"
            | "CanControl"
    )
}

fn apply_change(player: &mut Player, changed: &HashMap<String, OwnedValue>) {
    if let Some(control) = changed
        .get("CanControl")
        .and_then(|v| bool::try_from(v).ok())
    {
        player.can_control = control;
    }
    player.state.apply(changed);
}

async fn read_player(conn: &Connection, key: PlayerKey) -> Option<Player> {
    timed(async {
        let props = Proxy::new(conn, key.owner.as_str(), PATH, PROPERTIES)
            .await
            .ok()?;
        let all: HashMap<String, OwnedValue> = props.call("GetAll", &(PLAYER,)).await.ok()?;
        let can_control = all
            .get("CanControl")
            .and_then(|v| bool::try_from(v).ok())
            .unwrap_or(false);
        let mut state = State::default();
        state.apply(&all);
        Some(Player {
            key,
            state,
            can_control,
        })
    })
    .await
    .flatten()
}

async fn command(conn: &Connection, bus: &DBusProxy<'_>, key: &PlayerKey, action: Command) {
    let _ = timed(async {
        // Never retarget a click addressed to a vanished unique owner.
        if owner(bus).await.as_deref() != Some(key.owner.as_str()) {
            return;
        }
        if let Ok(remote) = Proxy::new(conn, key.owner.as_str(), PATH, PLAYER).await {
            let _: zbus::Result<()> = remote.call(action.method(), &()).await;
        }
    })
    .await;
}

async fn run(
    socket: UnixStream,
    intents: mpsc::Receiver<Intent>,
    out: &Mutex<Snapshot>,
    wake: &UnixDatagram,
    mut model: Snapshot,
) {
    let _ = active(socket, intents, out, wake, &mut model).await;
    model.replace(None);
    publish(out, wake, &model);
}

async fn active(
    socket: UnixStream,
    mut intents: mpsc::Receiver<Intent>,
    out: &Mutex<Snapshot>,
    wake: &UnixDatagram,
    model: &mut Snapshot,
) -> Option<()> {
    let conn = timed(
        zbus::connection::Builder::async_io_unix_stream(socket)
            .auth_mechanism(zbus::AuthMechanism::External)
            .build(),
    )
    .await?
    .ok()?;
    let bus = timed(DBusProxy::new(&conn)).await?.ok()?;
    let signal = || MatchRule::builder().msg_type(Type::Signal);
    let owners = signal()
        .sender(DBUS)
        .ok()?
        .interface(DBUS)
        .ok()?
        .member("NameOwnerChanged")
        .ok()?
        .add_arg(SPOTIFY)
        .ok()?
        .build();
    let props = signal()
        .sender(SPOTIFY)
        .ok()?
        .path(PATH)
        .ok()?
        .interface(PROPERTIES)
        .ok()?
        .member("PropertiesChanged")
        .ok()?
        .add_arg(PLAYER)
        .ok()?
        .build();
    // Subscribe before the first snapshot: in-flight changes are queued.
    let mut owners = timed(MessageStream::for_match_rule(owners, &conn, Some(16)))
        .await?
        .ok()?;
    let mut props = timed(MessageStream::for_match_rule(props, &conn, Some(24)))
        .await?
        .ok()?;
    model.replace(spotify(&conn, &bus).await);
    publish(out, wake, model);
    loop {
        // Only broker signals and UI actions wake this loop. Driver timeouts
        // exist solely around an explicit query.
        match select(intents.next(), select(owners.next(), props.next())).await {
            Either::Right((Either::Left((msg, _)), _)) => {
                let _ = msg?.ok()?;
                model.replace(None);
                publish(out, wake, model);
                model.replace(spotify(&conn, &bus).await);
            }
            Either::Right((Either::Right((msg, _)), _)) => {
                let msg = msg?.ok()?;
                // Broker match plus an exact unique-sender comparison. Never
                // read properties from a bus name supplied in a signal.
                if let Some(player) = &mut model.player
                    && msg
                        .header()
                        .sender()
                        .is_some_and(|s| s.as_str() == player.key.owner)
                    && let Ok((interface, changed, invalidated)) =
                        msg.body()
                            .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
                    && interface == PLAYER
                {
                    // In the usual case the changed properties are already
                    // present in the signal. Unrelated position/volume
                    // signals never trigger an RPC, frame, or UI wakeup.
                    if invalidated.iter().any(|name| affects_controls(name)) {
                        if let Some(next) = read_player(&conn, player.key.clone()).await {
                            model.replace(Some(next));
                        } else {
                            player.state = State::default();
                            player.can_control = false;
                        }
                    } else if changed.keys().any(|name| affects_controls(name)) {
                        apply_change(player, &changed);
                    }
                }
            }
            Either::Left((intent, _)) => {
                let Intent(generation, key, action) = intent?;
                if model.accepts(generation, &key, action) {
                    command(&conn, &bus, &key, action).await;
                }
            }
        }
        publish(out, wake, model);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_worker_acquire_publishes_unavailable_and_wakes_the_caller() {
        let caller = std::thread::current().id();
        let page = MediaPage::open_spotify_with(19, move || {
            assert_ne!(std::thread::current().id(), caller);
            Err(io::Error::from(io::ErrorKind::NotFound))
        })
        .unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(snapshot) = page.drain_changed() {
                assert_eq!(snapshot.generation, 19);
                assert_eq!(snapshot.status, Status::Unavailable);
                assert!(snapshot.player.is_none());
                break;
            }
            assert!(std::time::Instant::now() < until);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn position_and_volume_do_not_invalidate_the_visual_controls() {
        for ignored in ["Volume", "Position", "Rate", "Shuffle", "LoopStatus"] {
            assert!(!affects_controls(ignored));
        }
        for visual in ["Metadata", "PlaybackStatus", "CanControl", "CanGoNext"] {
            assert!(affects_controls(visual));
        }
    }

    #[test]
    fn only_current_spotify_owner_generation_and_capability_are_accepted() {
        let spotify = |owner: &str| Player {
            key: PlayerKey {
                bus_name: SPOTIFY.into(),
                owner: owner.into(),
            },
            state: State {
                can_next: true,
                ..State::default()
            },
            can_control: true,
        };
        let mut snapshot = Snapshot::new(8);
        let first = spotify(":1.2");
        snapshot.replace(Some(first.clone()));
        assert!(snapshot.accepts(8, &first.key, Command::Next));
        assert!(!snapshot.accepts(7, &first.key, Command::Next));
        assert!(!snapshot.accepts(8, &first.key, Command::Previous));
        let stranger = PlayerKey {
            bus_name: "org.mpris.MediaPlayer2.other".into(),
            ..first.key.clone()
        };
        assert!(!snapshot.accepts(8, &stranger, Command::Next));
        snapshot.replace(None);
        assert!(!snapshot.accepts(8, &first.key, Command::Next));
        let next = spotify(":1.9");
        snapshot.replace(Some(next.clone()));
        assert!(!snapshot.accepts(8, &first.key, Command::Next));
        assert!(snapshot.accepts(8, &next.key, Command::Next));
        snapshot.player.as_mut().unwrap().can_control = false;
        assert!(!snapshot.accepts(8, &next.key, Command::Next));
    }
}
