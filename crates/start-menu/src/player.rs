//! The Spotify side of a window preview: MPRIS state and playback controls.
//!
//! Spotify exposes the usual org.mpris.MediaPlayer2 interface (PlayPause, Next, Previous,
//! PlaybackStatus, Metadata). The preview card shows the current track and those buttons.
//! The connection is opened only when a Spotify preview opens; no Spotify, no strip.

use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

use futures::future::{Either, select};

use zbus::zvariant::OwnedValue;
pub use rshell_tray_core::media_state::{Command, State};

const DEST: &str = "org.mpris.MediaPlayer2.spotify";
const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const PROPS: &str = "org.freedesktop.DBus.Properties";

const BUS_TIMEOUT: Duration = Duration::from_secs(2);

async fn within<T>(timeout: Duration, operation: impl Future<Output = T>) -> Option<T> {
    let timer = async_io::Timer::after(timeout);
    futures::pin_mut!(operation, timer);
    match select(operation, timer).await {
        Either::Left((result, _)) => Some(result),
        Either::Right(_) => None,
    }
}

pub struct Player {
    conn: zbus::Connection,
    properties: zbus::Proxy<'static>,
}

impl Player {
    /// Opens the session bus and binds the properties proxy. None means there is no
    /// session bus.
    pub async fn new() -> Option<Self> {
        let conn = zbus::Connection::session().await.ok()?;
        let properties = zbus::Proxy::new_owned(conn.clone(), DEST, PATH, PROPS).await.ok()?;
        Some(Self { conn, properties })
    }

    /// Subscribes to PropertiesChanged on the already-bound proxy. Call this BEFORE
    /// taking a snapshot, so changes that happen while GetAll is in flight are queued in
    /// the stream instead of being lost.
    pub async fn subscribe(&self) -> Option<zbus::proxy::SignalStream<'static>> {
        self.properties.receive_signal("PropertiesChanged").await.ok()
    }

    /// Connects, subscribes first, and only then reads the current state. The returned
    /// stream must be consumed after this call: any signal emitted between subscribing
    /// and the snapshot (or after it) is buffered and reconciled by applying it on top of
    /// the snapshot. None means there is no Spotify on the session bus, so the card
    /// simply has no player strip.
    pub async fn connect() -> Option<(Self, State, zbus::proxy::SignalStream<'static>)> {
        within(BUS_TIMEOUT, async {
            let player = Self::new().await?;
            let changed = player.subscribe().await?;
            let state = player.state().await?;
            Some((player, state, changed))
        })
        .await
        .flatten()
    }

    pub async fn state(&self) -> Option<State> {
        let all: HashMap<String, OwnedValue> = self
            .properties
            .call_method("GetAll", &(PLAYER,))
            .await
            .ok()?
            .body()
            .deserialize()
            .ok()?;
        let mut state = State::default();
        state.apply(&all);
        Some(state)
    }

    pub fn connection(&self) -> &zbus::Connection {
        &self.conn
    }
}

/// Fire-and-forget: the next PropertiesChanged updates the card. A failed command only
/// means Spotify went away, and the strip stops changing.
pub async fn send(conn: &zbus::Connection, command: Command) {
    let _ = within(BUS_TIMEOUT, async {
        let Ok(player) = zbus::Proxy::new(conn, DEST, PATH, PLAYER).await else { return };
        let _ = player.call_method(command.method(), &()).await;
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn properties(values: &[(&str, OwnedValue)]) -> HashMap<String, OwnedValue> {
        values.iter().map(|(key, value)| (key.to_string(), value.clone())).collect()
    }

    fn string(value: &str) -> OwnedValue {
        OwnedValue::try_from(zbus::zvariant::Value::from(value)).unwrap()
    }

    fn strings(values: &[&str]) -> OwnedValue {
        let values: Vec<String> = values.iter().map(|value| (*value).to_string()).collect();
        OwnedValue::try_from(zbus::zvariant::Value::from(values)).unwrap()
    }

    fn metadata(values: &[(&str, OwnedValue)]) -> OwnedValue {
        OwnedValue::from(properties(values))
    }

    #[test]
    fn bus_timeout_can_cancel_and_does_not_discard_ready_results() {
        use futures::{executor::block_on, future};
        assert_eq!(
            block_on(within(Duration::from_secs(1), future::ready(7))),
            Some(7)
        );
        assert_eq!(
            block_on(within(Duration::from_millis(5), future::pending::<()>())),
            None
        );
    }

    #[test]
    fn applies_status_controls_and_metadata() {
        let mut state = State::default();
        state.apply(&properties(&[
            ("PlaybackStatus", string("Playing")),
            ("CanGoNext", OwnedValue::from(true)),
            ("CanGoPrevious", OwnedValue::from(true)),
            ("CanPlay", OwnedValue::from(true)),
            ("CanPause", OwnedValue::from(true)),
        ]));
        assert!(state.playing);
        assert!(state.can_next && state.can_previous && state.can_play && state.can_pause);

        let metadata: HashMap<String, OwnedValue> = [
            ("xesam:title".to_string(), string("rage is love")),
            ("xesam:artist".to_string(), strings(&["Kill Eva"])),
        ]
        .into_iter()
        .collect();
        state.apply(&properties(&[("Metadata", OwnedValue::from(metadata))]));
        assert_eq!(state.title, "rage is love");
        assert_eq!(state.artist, "Kill Eva");

        state.apply(&properties(&[("PlaybackStatus", string("Paused"))]));
        assert!(!state.playing);
        assert_eq!(state.title, "rage is love");
    }

    #[test]
    fn shortened_metadata_clears_omitted_fields() {
        let mut state = State::default();
        state.apply(&properties(&[(
            "Metadata",
            metadata(&[
                ("xesam:title", string("rage is love")),
                ("xesam:artist", strings(&["Kill Eva"])),
            ]),
        )]));
        assert_eq!(state.title, "rage is love");
        assert_eq!(state.artist, "Kill Eva");

        // A stream or advert may omit the artist entirely: the old artist must go.
        state.apply(&properties(&[(
            "Metadata",
            metadata(&[("xesam:title", string("Advert"))]),
        )]));
        assert_eq!(state.title, "Advert");
        assert_eq!(state.artist, "");

        // An empty Metadata map clears everything that was shown before.
        state.apply(&properties(&[("Metadata", metadata(&[]))]));
        assert_eq!(state.title, "");
        assert_eq!(state.artist, "");

        // Other properties in the same signal still apply normally.
        state.apply(&properties(&[
            ("PlaybackStatus", string("Playing")),
            ("Metadata", metadata(&[("xesam:artist", strings(&["A", "B"]))])),
        ]));
        assert!(state.playing);
        assert_eq!(state.title, "");
        assert_eq!(state.artist, "A, B");
    }

    #[test]
    fn commands_follow_capabilities() {
        let mut state = State::default();
        assert!(!Command::Next.available(&state));
        assert!(!Command::Previous.available(&state));
        assert!(!Command::PlayPause.available(&state));

        state.can_next = true;
        state.can_previous = true;
        assert!(Command::Next.available(&state));
        assert!(Command::Previous.available(&state));

        // Paused: PlayPause needs CanPlay, not CanPause.
        state.playing = false;
        state.can_pause = true;
        state.can_play = false;
        assert!(!Command::PlayPause.available(&state));
        state.can_play = true;
        state.can_pause = false;
        assert!(Command::PlayPause.available(&state));

        // Playing: PlayPause needs CanPause, not CanPlay.
        state.playing = true;
        assert!(!Command::PlayPause.available(&state));
        state.can_pause = true;
        state.can_play = false;
        assert!(Command::PlayPause.available(&state));
    }
}