//! Shared MPRIS property decoder and capability rules for GPUI and native Classic.
use std::collections::HashMap;
use zbus::zvariant::{Array, Dict, OwnedValue};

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

        // Metadata is a complete replacement property, not a patch: fields omitted by a
        // new track must be cleared instead of keeping the previous track's values.
        let Some(metadata) = changed.get("Metadata") else {
            return;
        };
        let Ok(metadata) = <&Dict>::try_from(metadata) else {
            return;
        };
        self.title.clear();
        self.artist.clear();
        for (key, value) in metadata.iter() {
            match key.downcast_ref::<&str>() {
                Ok("xesam:title") => {
                    if let Ok(title) = value.downcast_ref::<&str>() {
                        push_text(&mut self.title, title);
                    }
                }
                Ok("xesam:artist") => {
                    if let Ok(list) = value.downcast_ref::<&Array>() {
                        for value in list.inner().iter().take(12) {
                            if let Ok(artist) = value.downcast_ref::<&str>()
                                && !artist.is_empty()
                                && self.artist.len() < MAX_TEXT_BYTES - 2
                            {
                                if !self.artist.is_empty() {
                                    self.artist.push_str(", ");
                                }
                                push_text(&mut self.artist, artist);
                            }
                        }
                    }
                }
                _ => {} // Album art/URLs and other values are never retained.
            }
        }
    }
}

fn boolean(properties: &HashMap<String, OwnedValue>, key: &str) -> Option<bool> {
    properties
        .get(key)
        .and_then(|value| bool::try_from(value).ok())
}

const MAX_TEXT_BYTES: usize = 512;

fn push_text(dst: &mut String, text: &str) {
    // Limit scanning too: a value made of control characters must not walk its
    // entire length just to produce an empty label.
    for ch in text.chars().take(MAX_TEXT_BYTES) {
        if dst.len() + ch.len_utf8() > MAX_TEXT_BYTES {
            break;
        }
        dst.push(if ch.is_control() { ' ' } else { ch });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    PlayPause,
    Next,
    Previous,
}

impl Command {
    /// Whether the player currently advertises this command as available. The UI uses
    /// the same check for the disabled look and for gating clicks.
    pub fn available(self, state: &State) -> bool {
        match self {
            Self::PlayPause => {
                if state.playing {
                    state.can_pause
                } else {
                    state.can_play
                }
            }
            Self::Next => state.can_next,
            Self::Previous => state.can_previous,
        }
    }

    pub fn method(self) -> &'static str {
        match self {
            Self::PlayPause => "PlayPause",
            Self::Next => "Next",
            Self::Previous => "Previous",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::Value;

    #[test]
    fn metadata_replaces_fields_and_bounds_untrusted_text() {
        let title = "界".repeat(900);
        let artists = vec!["A".to_owned(), "B".to_owned()];
        let metadata: HashMap<String, OwnedValue> = [
            (
                "xesam:title".into(),
                OwnedValue::try_from(Value::from(title)).unwrap(),
            ),
            (
                "xesam:artist".into(),
                OwnedValue::try_from(Value::from(artists)).unwrap(),
            ),
        ]
        .into();
        let mut state = State::default();
        state.apply(&HashMap::from([("Metadata".into(), metadata.into())]));
        assert!(!state.title.is_empty() && state.title.len() <= MAX_TEXT_BYTES);
        assert!(state.title.chars().all(|c| c == '界'));
        assert_eq!(state.artist, "A, B");
        state.apply(&HashMap::from([(
            "Metadata".into(),
            OwnedValue::from(HashMap::<String, OwnedValue>::new()),
        )]));
        assert!(state.title.is_empty() && state.artist.is_empty());
    }
}
