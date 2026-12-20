//! An on-demand MPRIS client. No bus, threads, subscriptions or timers until
//! construction. The caller must pass a newly connected, verified session
//! socket, never clone a socket already being used by the tray transport.
use crate::media_state::{Command, State};
use futures::{
    StreamExt,
    channel::mpsc,
    future::{AbortHandle, Abortable, Either, join_all, select},
};
use std::{
    collections::{HashMap, HashSet},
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

const PLAYER_PREFIX: &str = "org.mpris.MediaPlayer2";
const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const DBUS: &str = "org.freedesktop.DBus";
const WIRE_TIMEOUT: Duration = Duration::from_millis(750);
const MAX_PLAYERS: usize = 16;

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
    pub players: Vec<Player>,
    pub selected: Option<PlayerKey>,
}

impl Snapshot {
    fn new(generation: u64) -> Self {
        Self {
            generation,
            status: Status::Loading,
            players: Vec::new(),
            selected: None,
        }
    }

    pub fn selected_player(&self) -> Option<&Player> {
        self.players
            .iter()
            .find(|player| Some(&player.key) == self.selected.as_ref())
    }

    fn set_players(&mut self, players: Vec<Player>) {
        self.players = players;
        if self.selected_player().is_none() {
            self.selected = self
                .players
                .iter()
                .find(|player| player.state.playing)
                .or_else(|| self.players.first())
                .map(|player| player.key.clone());
        }
    }

    fn command_target(&self, key: &PlayerKey, command: Command) -> Option<&PlayerKey> {
        let player = self.selected_player()?;
        (key == &player.key && player.available(command)).then_some(&player.key)
    }
}

enum Intent {
    Select(PlayerKey),
    Command(PlayerKey, Command),
}

pub struct MediaPage {
    requests: mpsc::Sender<Intent>,
    latest: Arc<Mutex<Snapshot>>,
    wake: UnixDatagram,
    abort: AbortHandle,
}

impl MediaPage {
    /// Start one page generation. Drop it on tab close or generation change:
    /// pending bus work and the signal match streams are cancelled then.
    pub fn open(generation: u64, verified_bus: UnixStream) -> io::Result<Self> {
        let (wake, send) = UnixDatagram::pair()?;
        wake.set_nonblocking(true)?;
        send.set_nonblocking(true)?;
        let (requests, intents) = mpsc::channel(8);
        let model = Snapshot::new(generation);
        let latest = Arc::new(Mutex::new(model.clone()));
        let target = latest.clone();
        let (abort, registration) = AbortHandle::new_pair();
        std::thread::Builder::new()
            .name("classic-mpris".into())
            .spawn(move || {
                futures::executor::block_on(Abortable::new(
                    run(verified_bus, intents, &target, &send, model),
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

    /// The queue is a single coalesced snapshot; read latest even if signals
    /// were combined in a full wake socket.
    pub fn drain(&self) -> Snapshot {
        loop {
            match self.wake.recv(&mut [0; 64]) {
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        self.snapshot()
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

    pub fn select(&mut self, generation: u64, key: PlayerKey) -> bool {
        if !self.accepts(generation, &key) {
            return false;
        }
        self.requests.try_send(Intent::Select(key)).is_ok()
    }

    pub fn command(&mut self, generation: u64, key: PlayerKey, command: Command) -> bool {
        if !self.accepts(generation, &key) {
            return false;
        }
        self.requests
            .try_send(Intent::Command(key, command))
            .is_ok()
    }

    fn accepts(&self, generation: u64, key: &PlayerKey) -> bool {
        let latest = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        latest.generation == generation && latest.players.iter().any(|player| &player.key == key)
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

fn mpris_name(name: &str) -> bool {
    name.strip_prefix(PLAYER_PREFIX)
        .and_then(|tail| tail.strip_prefix('.'))
        .is_some_and(|tail| !tail.is_empty())
}

async fn owner(bus: &DBusProxy<'_>, name: &str) -> Option<String> {
    Some(
        bus.get_name_owner(BusName::try_from(name).ok()?)
            .await
            .ok()?
            .as_str()
            .to_owned(),
    )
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

async fn players(conn: &Connection, bus: &DBusProxy<'_>) -> Option<Vec<Player>> {
    let names = timed(bus.list_names()).await?.ok()?;
    let mut names: Vec<_> = names
        .into_iter()
        .filter(|name| mpris_name(name.as_str()))
        .collect();
    names.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    names.truncate(MAX_PLAYERS);
    let list = join_all(names.into_iter().map(|name| async move {
        let owner = timed(owner(bus, name.as_str())).await??;
        read_player(
            conn,
            PlayerKey {
                bus_name: name.as_str().to_owned(),
                owner,
            },
        )
        .await
    }))
    .await;
    let mut seen = HashSet::new();
    Some(
        list.into_iter()
            .flatten()
            .filter(|player| seen.insert(player.key.owner.clone()))
            .collect(),
    )
}

async fn command(conn: &Connection, bus: &DBusProxy<'_>, key: &PlayerKey, action: Command) {
    let _ = timed(async {
        // Never retarget a click addressed to a vanished unique owner.
        if owner(bus, &key.bus_name).await.as_deref() != Some(key.owner.as_str()) {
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
    model.status = Status::Unavailable;
    model.set_players(Vec::new());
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
        .arg0ns(PLAYER_PREFIX)
        .ok()?
        .build();
    let props = signal()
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
    model.set_players(players(&conn, &bus).await?);
    model.status = Status::Ready;
    publish(out, wake, model);
    loop {
        // No deadline when waiting for input; timeouts only exist around explicit bus work.
        let next = select(intents.next(), select(owners.next(), props.next())).await;
        match next {
            Either::Right((Either::Left((msg, _)), _)) => {
                let _ = msg?.ok()?;
                if let Some(players) = players(&conn, &bus).await {
                    model.status = Status::Ready;
                    model.set_players(players);
                } else {
                    model.status = Status::Unavailable;
                    model.set_players(Vec::new());
                }
            }
            Either::Right((Either::Right((msg, _)), _)) => {
                let msg = msg?.ok()?;
                if let Some(sender) = msg.header().sender()
                    && let Some(index) = model
                        .players
                        .iter()
                        .position(|p| p.key.owner == sender.as_str())
                {
                    let key = model.players[index].key.clone();
                    // A complete refresh also reconciles invalidated properties.
                    if let Some(player) = read_player(&conn, key).await {
                        model.players[index] = player;
                    } else {
                        // Disable controls and clear old metadata, but accept a later
                        // update from this owner if the error was transient.
                        let player = &mut model.players[index];
                        player.can_control = false;
                        player.state = State::default();
                    }
                }
            }
            Either::Left((intent, _)) => match intent? {
                Intent::Select(key) if model.players.iter().any(|p| p.key == key) => {
                    model.selected = Some(key);
                }
                Intent::Command(key, action) => {
                    if let Some(target) = model.command_target(&key, action) {
                        command(&conn, &bus, target, action).await;
                    }
                }
                _ => {}
            },
        }
        publish(out, wake, model);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player(name: &str, owner: &str, playing: bool) -> Player {
        Player {
            key: PlayerKey {
                bus_name: name.into(),
                owner: owner.into(),
            },
            state: State {
                playing,
                can_play: true,
                can_pause: false,
                can_next: true,
                ..State::default()
            },
            can_control: true,
        }
    }

    #[test]
    fn selection_and_actions_are_tied_to_unique_owner_and_capabilities() {
        let alpha = player("org.mpris.MediaPlayer2.alpha", ":1.4", false);
        let beta = player("org.mpris.MediaPlayer2.beta", ":1.5", true);
        let mut page = Snapshot::new(9);
        page.set_players(vec![alpha.clone(), beta.clone()]);
        assert_eq!(page.selected.as_ref(), Some(&beta.key));
        assert_eq!(page.command_target(&beta.key, Command::PlayPause), None);
        assert!(page.command_target(&beta.key, Command::Next).is_some());
        assert_eq!(page.command_target(&alpha.key, Command::Next), None);

        page.selected = Some(alpha.key.clone());
        page.set_players(vec![beta.clone(), alpha.clone()]);
        assert_eq!(page.selected.as_ref(), Some(&alpha.key));
        assert!(
            page.command_target(&alpha.key, Command::PlayPause)
                .is_some()
        );
        let mut replacement = player(&alpha.key.bus_name, ":1.19", true);
        replacement.can_control = false;
        page.set_players(vec![replacement.clone()]);
        assert_eq!(page.selected.as_ref(), Some(&replacement.key));
        assert_eq!(page.command_target(&alpha.key, Command::Next), None);
        assert_eq!(page.command_target(&replacement.key, Command::Next), None);
        page.set_players(Vec::new());
        assert!(page.selected_player().is_none());
    }

    #[test]
    fn discovery_only_matches_mpris_well_known_namespace() {
        assert!(mpris_name("org.mpris.MediaPlayer2.demo.instance"));
        assert!(!mpris_name("org.mpris.MediaPlayer2"));
        assert!(!mpris_name("org.mpris.MediaPlayer2Again.demo"));
        assert!(!mpris_name(":1.23"));
    }
}

#[cfg(test)]
mod private_bus_test {
    use super::*;
    use std::{
        fs,
        os::unix::fs::DirBuilderExt,
        path::{Path, PathBuf},
        process::{Child, Command as Process, Stdio},
        sync::atomic::{AtomicUsize, Ordering},
        thread,
        time::{Instant, SystemTime, UNIX_EPOCH},
    };
    use zbus::zvariant::Value;

    const NAME: &str = "org.mpris.MediaPlayer2.rshell_fixture";

    struct PrivateBus {
        path: PathBuf,
        directory: PathBuf,
        child: Child,
    }

    impl PrivateBus {
        fn start() -> Self {
            let suffix = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let directory =
                Path::new("/tmp").join(format!("rshell-mpris-{}-{suffix}", std::process::id()));
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&directory)
                .unwrap();
            let path = directory.join("bus");
            let child = Process::new("dbus-daemon")
                .args(["--session", "--nofork", "--nopidfile"])
                .arg(format!("--address=unix:path={}", path.display()))
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap())
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            let mut bus = Self {
                path,
                directory,
                child,
            };
            wait(|| {
                assert!(
                    bus.child.try_wait().unwrap().is_none(),
                    "private bus exited"
                );
                UnixStream::connect(&bus.path).is_ok()
            });
            bus
        }

        fn socket(&self) -> UnixStream {
            UnixStream::connect(&self.path).unwrap()
        }
    }

    impl Drop for PrivateBus {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = fs::remove_dir_all(&self.directory);
        }
    }

    fn wait(mut ready: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(5);
        while !ready() {
            assert!(Instant::now() < until, "private media fixture timed out");
            thread::sleep(Duration::from_millis(10));
        }
    }

    struct Fixture {
        title: &'static str,
        next: Arc<AtomicUsize>,
    }

    #[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
    impl Fixture {
        fn next(&self) {
            self.next.fetch_add(1, Ordering::SeqCst);
        }
        #[zbus(property)]
        fn playback_status(&self) -> &str {
            "Paused"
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
        fn metadata(&self) -> HashMap<String, OwnedValue> {
            [
                (
                    "xesam:title".into(),
                    OwnedValue::try_from(Value::from(self.title)).unwrap(),
                ),
                (
                    "xesam:artist".into(),
                    OwnedValue::try_from(Value::from(vec!["Fixture".to_owned()])).unwrap(),
                ),
            ]
            .into()
        }
    }

    async fn serve(bus: &PrivateBus, title: &'static str, next: Arc<AtomicUsize>) -> Connection {
        zbus::connection::Builder::async_io_unix_stream(bus.socket())
            .auth_mechanism(zbus::AuthMechanism::External)
            .serve_at(PATH, Fixture { title, next })
            .unwrap()
            .name(NAME)
            .unwrap()
            .build()
            .await
            .unwrap()
    }

    #[test]
    #[ignore = "requires a private Unix socket and dbus-daemon; never uses the session environment"]
    fn media_controls_and_rejects_replaced_owner_on_a_real_private_bus() {
        let bus = PrivateBus::start();
        futures::executor::block_on(async {
            let old_commands = Arc::new(AtomicUsize::new(0));
            let original = serve(&bus, "Original", old_commands.clone()).await;
            let mut page = MediaPage::open(42, bus.socket()).unwrap();
            wait(|| page.snapshot().selected.is_some());
            let state = page.drain();
            let player = state.selected_player().unwrap();
            assert_eq!(player.state.title, "Original");
            assert_eq!(player.state.artist, "Fixture");
            let old_key = player.key.clone();
            assert!(!page.command(41, old_key.clone(), Command::Next));
            assert!(page.command(42, old_key.clone(), Command::Next));
            wait(|| old_commands.load(Ordering::SeqCst) == 1);

            original.release_name(NAME).await.unwrap();
            wait(|| page.snapshot().players.is_empty());
            let new_commands = Arc::new(AtomicUsize::new(0));
            let _replacement = serve(&bus, "Replacement", new_commands.clone()).await;
            wait(|| page.snapshot().selected.is_some());
            let state = page.drain();
            let player = state.selected_player().unwrap();
            assert_eq!(player.state.title, "Replacement");
            assert_ne!(player.key.owner, old_key.owner);
            // The UI's stale-key rejection is not the only check. Simulate an
            // already queued call: the old unique connection still lives, and
            // the name is now held by the replacement.
            let request = zbus::connection::Builder::async_io_unix_stream(bus.socket())
                .auth_mechanism(zbus::AuthMechanism::External)
                .build()
                .await
                .unwrap();
            let broker = DBusProxy::new(&request).await.unwrap();
            command(&request, &broker, &old_key, Command::Next).await;
            assert_eq!(old_commands.load(Ordering::SeqCst), 1);
            assert_eq!(new_commands.load(Ordering::SeqCst), 0);
            assert!(!page.command(42, old_key, Command::Next));
            assert!(page.command(42, player.key.clone(), Command::Next));
            wait(|| new_commands.load(Ordering::SeqCst) == 1);
            assert_eq!(old_commands.load(Ordering::SeqCst), 1);
            drop(page);
        });
    }
}
