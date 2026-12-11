//! The Spotify side of a window preview: MPRIS state and playback controls.
//!
//! Spotify exposes the usual org.mpris.MediaPlayer2 interface (PlayPause, Next, Previous,
//! PlaybackStatus, Metadata). The preview card shows the current track and those buttons.
//! The connection is opened only when a Spotify preview opens; no Spotify, no strip.

use std::collections::HashMap;

use zbus::zvariant::OwnedValue;

const DEST: &str = "org.mpris.MediaPlayer2.spotify";
const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const PROPS: &str = "org.freedesktop.DBus.Properties";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub playing: bool,
    pub can_play: bool,
    pub can_pause: bool,
    pub can_next: bool,
    pub can_previous: bool,
    pub title: String,
    pub artist: String,
}

impl State {
    /// Merges the properties a PropertiesChanged signal carries. Metadata arrives as a
    /// whole a{sv} value; the rest are plain strings and booleans.
    pub fn apply(&mut self, changed: &HashMap<String, OwnedValue>) {
        if let Some(value) = changed.get("PlaybackStatus")
            && let Ok(status) = <&str>::try_from(value)
        {
            self.playing = status == "Playing";
        }
        self.can_play = boolean(changed, "CanPlay").unwrap_or(self.can_play);
        self.can_pause = boolean(changed, "CanPause").unwrap_or(self.can_pause);
        self.can_next = boolean(changed, "CanGoNext").unwrap_or(self.can_next);
        self.can_previous = boolean(changed, "CanGoPrevious").unwrap_or(self.can_previous);

        let Some(metadata) = changed.get("Metadata") else { return };
        let Ok(cloned) = metadata.try_clone() else { return };
        let Ok(metadata) = HashMap::<String, OwnedValue>::try_from(cloned) else { return };
        if let Some(title) = metadata.get("xesam:title").and_then(text) {
            self.title = title.to_string();
        }
        if let Some(artist) = metadata.get("xesam:artist").and_then(artists) {
            self.artist = artist;
        }
    }
}

fn boolean(properties: &HashMap<String, OwnedValue>, key: &str) -> Option<bool> {
    properties.get(key).and_then(|value| bool::try_from(value).ok())
}

fn text(value: &OwnedValue) -> Option<&str> {
    <&str>::try_from(value).ok()
}

fn artists(value: &OwnedValue) -> Option<String> {
    let cloned = value.try_clone().ok()?;
    let names = Vec::<String>::try_from(cloned).ok()?;
    Some(names.join(", "))
}

pub struct Player {
    conn: zbus::Connection,
}

impl Player {
    /// Connects, reads the current state and returns both. None means there is no Spotify
    /// on the session bus, so the card simply has no player strip.
    pub async fn connect() -> Option<(Self, State)> {
        let conn = zbus::Connection::session().await.ok()?;
        let player = Self { conn };
        let state = player.state().await?;
        Some((player, state))
    }

    pub async fn state(&self) -> Option<State> {
        let properties = self.properties().await?;
        let all: HashMap<String, OwnedValue> = properties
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

    /// PropertiesChanged for the player interface. The stream keeps its own connection.
    pub async fn changed(&self) -> Option<zbus::proxy::SignalStream<'static>> {
        self.properties().await?.receive_signal("PropertiesChanged").await.ok()
    }

    async fn properties(&self) -> Option<zbus::Proxy<'static>> {
        zbus::Proxy::new_owned(self.conn.clone(), DEST, PATH, PROPS).await.ok()
    }

    pub fn connection(&self) -> &zbus::Connection {
        &self.conn
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    PlayPause,
    Next,
    Previous,
}

impl Command {
    fn method(self) -> &'static str {
        match self {
            Self::PlayPause => "PlayPause",
            Self::Next => "Next",
            Self::Previous => "Previous",
        }
    }
}

/// Fire-and-forget: the next PropertiesChanged updates the card. A failed command only
/// means Spotify went away, and the strip stops changing.
pub async fn send(conn: &zbus::Connection, command: Command) {
    let Ok(player) = zbus::Proxy::new(conn, DEST, PATH, PLAYER).await else { return };
    let _ = player.call_method(command.method(), &()).await;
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
}