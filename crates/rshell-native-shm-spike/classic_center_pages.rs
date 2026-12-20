//! Optional control-center backends. Opening the panel itself starts no audio or
//! MPRIS connection. A painted action carries an exact backend receipt.
use crate::{
    classic_audio as audio,
    classic_audio_page::{AudioPage, Revision},
    classic_center_power::{Confirmation, PowerGate},
    classic_center_scene::{Extras, PowerIntent, Tab, Target},
    classic_endpoint::Endpoint,
    classic_power::Action as Power,
    live_native::Session,
    native_tray::session_bus,
};
use rshell_tray_core::{
    media::{MediaPage, PlayerKey, Snapshot},
    media_state::Command,
};
use std::{
    os::fd::RawFd,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Instant,
};

#[derive(Default)]
pub(crate) struct Pages {
    audio: Option<AudioPage>,
    media: Option<(MediaPage, Snapshot)>,
    attempted: bool,
    power: PowerGate,
    power_available: bool,
}

#[derive(Clone)]
pub(crate) enum Receipt {
    Audio(Revision, audio::Target, audio::Action),
    AudioRefresh,
    Media(u64, PlayerKey, Option<Command>),
    PowerChoose(PowerIntent),
    PowerAnswer(Confirmation, bool),
}

fn power_action(p: PowerIntent) -> Power {
    match p {
        PowerIntent::Sleep => Power::Sleep,
        PowerIntent::Restart => Power::Restart,
        PowerIntent::Shutdown => Power::Shutdown,
    }
}

fn power_intent(action: Power) -> Option<PowerIntent> {
    match action {
        Power::Sleep => Some(PowerIntent::Sleep),
        Power::Restart => Some(PowerIntent::Restart),
        Power::Shutdown => Some(PowerIntent::Shutdown),
        _ => None,
    }
}

impl Pages {
    pub fn leave(&mut self) {
        self.audio = None;
        self.media = None;
        self.attempted = false;
        self.power.cancel();
        self.power_available = false;
    }

    /// Starts only after Wayland has accepted the already painted page. On
    /// acquisition failure show an unavailable state, never busy-retry.
    pub fn after_submit(&mut self, tab: Tab, lab: bool) -> bool {
        if self.attempted || !matches!(tab, Tab::Audio | Tab::Media | Tab::Power) {
            return false;
        }
        self.attempted = true;
        match tab {
            Tab::Audio => {
                self.audio = if lab {
                    AudioPage::open_with_executor(AudioFixture::default())
                } else {
                    AudioPage::open()
                }
                .ok();
                self.audio.is_none()
            }
            Tab::Media => {
                let bus = if lab {
                    Endpoint::lab_connection().map(|(_, _, _, _, bus)| bus)
                } else {
                    Session::open().and_then(|session| session_bus(&session.runtime))
                };
                static NEXT: AtomicU64 = AtomicU64::new(1);
                self.media = bus
                    .ok()
                    .and_then(|bus| MediaPage::open(NEXT.fetch_add(1, Ordering::Relaxed), bus).ok())
                    .map(|page| {
                        let snapshot = page.snapshot();
                        (page, snapshot)
                    });
                true
            }
            Tab::Power => {
                // Authorization for each action is still made by systemd on
                // explicit confirmation. No power command is run as a probe.
                self.power_available = lab || std::path::Path::new("/run/systemd/system").is_dir();
                true
            }
            _ => false,
        }
    }

    pub fn wake_fd(&self) -> RawFd {
        self.audio
            .as_ref()
            .map(AudioPage::wake_fd)
            .or_else(|| self.media.as_ref().map(|(actor, _)| actor.wake_fd()))
            .unwrap_or(-1)
    }

    pub fn cancel_power_question(&mut self) -> bool {
        let pending = self.power.pending().is_some();
        self.power.cancel();
        pending
    }

    pub fn drain(&mut self) -> bool {
        if let Some(page) = &mut self.audio {
            return page.drain();
        }
        if let Some((actor, cached)) = &mut self.media
            && let Some(new) = actor.drain_changed()
            && *cached != new
        {
            *cached = new;
            return true;
        }
        false
    }

    pub fn extras(&self, tab: Tab) -> Extras<'_> {
        let audio = self.audio.as_ref();
        Extras {
            audio: audio.and_then(AudioPage::snapshot),
            audio_refresh: audio.is_some(),
            audio_loading: tab == Tab::Audio
                && (!self.attempted || audio.is_some_and(AudioPage::busy)),
            audio_error: audio.and_then(|page| page.action_error().or(page.model().error)),
            media: self.media.as_ref().map(|(_, snapshot)| snapshot),
            media_loading: tab == Tab::Media && !self.attempted,
            power_available: if self.power_available {
                &[
                    PowerIntent::Sleep,
                    PowerIntent::Restart,
                    PowerIntent::Shutdown,
                ]
            } else {
                &[]
            },
            power_confirm: self.power.pending().and_then(|p| power_intent(p.action)),
        }
    }

    /// Resolve positional drawing indexes into stable identities *now*, from
    /// the snapshot used to paint, never from a later reordered device list.
    pub fn receipt(&self, tab: Tab, target: Target) -> Option<Receipt> {
        match (tab, target) {
            (
                Tab::Audio,
                Target::Audio {
                    kind,
                    index,
                    action,
                },
            ) => {
                let page = self.audio.as_ref()?;
                let row = page.snapshot()?.rows(kind).get(index)?;
                row.allows(action)
                    .then(|| Receipt::Audio(page.revision(), row.target.clone(), action))
            }
            (Tab::Audio, Target::AudioRefresh) if self.audio.is_some() => {
                Some(Receipt::AudioRefresh)
            }
            (Tab::Media, Target::MediaSelect(index)) => {
                let (_, snapshot) = self.media.as_ref()?;
                let key = snapshot.players.get(index)?.key.clone();
                Some(Receipt::Media(snapshot.generation, key, None))
            }
            (Tab::Media, Target::MediaControl { index, command }) => {
                let (_, snapshot) = self.media.as_ref()?;
                let player = snapshot.players.get(index)?;
                (snapshot.selected.as_ref() == Some(&player.key) && player.available(command))
                    .then(|| Receipt::Media(snapshot.generation, player.key.clone(), Some(command)))
            }
            (Tab::Power, Target::PowerChoose(intent))
                if self.power_available && self.power.pending().is_none() =>
            {
                Some(Receipt::PowerChoose(intent))
            }
            (Tab::Power, Target::PowerConfirm(intent)) if self.power_available => {
                let shown = self
                    .power
                    .pending()
                    .filter(|p| p.action == power_action(intent))?;
                Some(Receipt::PowerAnswer(shown, true))
            }
            (Tab::Power, Target::PowerCancel) => {
                Some(Receipt::PowerAnswer(self.power.pending()?, false))
            }
            _ => None,
        }
    }

    pub fn activate(&mut self, tab: Tab, receipt: Receipt, lab: bool) -> bool {
        match (tab, receipt) {
            (Tab::Audio, Receipt::Audio(rev, target, action)) => self
                .audio
                .as_mut()
                .is_some_and(|p| p.action(rev, &target, action)),
            (Tab::Audio, Receipt::AudioRefresh) => {
                self.audio.as_mut().is_some_and(AudioPage::refresh)
            }
            (Tab::Media, Receipt::Media(generation, key, command)) => {
                self.media.as_mut().is_some_and(|(page, _)| match command {
                    Some(command) => page.command(generation, key, command),
                    None => page.select(generation, key),
                })
            }
            (Tab::Power, Receipt::PowerChoose(intent))
                if self.power_available && self.power.pending().is_none() =>
            {
                self.power.offer(power_action(intent)).is_some()
            }
            (Tab::Power, Receipt::PowerAnswer(shown, yes))
                if self.power.pending() == Some(shown) =>
            {
                if let Some(action) = self.power.decide(shown, yes && self.power_available) {
                    if lab {
                        println!("classic-center-mock-power action={action:?}");
                    } else {
                        // Only the explicit live scope and its still-current
                        // second confirmation can reach an action handler.
                        action.run();
                    }
                }
                true
            }
            _ => false,
        }
    }
}

/// Deterministic fixture only for the already authenticated hosted endpoint.
/// Even action tests here never connect to audio or call pactl.
#[derive(Default)]
struct AudioFixture {
    volume: [Option<u8>; 3],
    muted: [bool; 3],
}

impl audio::Executor for AudioFixture {
    fn run(
        &mut self,
        args: &[&str],
        _: Instant,
        cancelled: &AtomicBool,
    ) -> Result<Vec<u8>, audio::Error> {
        if cancelled.load(Ordering::Acquire) {
            return Err(audio::Error::Stale);
        }
        let item = |i: usize, index: u8, name: &str, description: &str| {
            let percent = u32::from(self.volume[i].unwrap_or([48, 61, 24][i]));
            serde_json::json!({
                "index": index, "name": name, "description": description, "sink": 3,
                "mute": self.muted[i],
                "channel_map": "mono",
                "volume": {"mono": {"value": (percent * 65_536 + 50) / 100}},
                "properties": {"application.name": "Fixture Player", "application.process.id": "4242",
                    "application.process.binary": "fixture-player", "application.id": "rshell.fixture"}
            })
        };
        let row = match args {
            ["info"] => {
                serde_json::json!({"cookie": "bc:42", "default_sink_name": "fixture-sink", "default_source_name": "fixture-mic"})
            }
            ["list", "sinks"] => {
                serde_json::json!([item(0, 3, "fixture-sink", "Fixture Speakers")])
            }
            ["list", "sources"] => {
                serde_json::json!([item(1, 4, "fixture-mic", "Fixture Microphone")])
            }
            ["list", "sink-inputs"] => {
                serde_json::json!([item(2, 21, "fixture-player", "Fixture Player")])
            }
            [verb, target, value] => {
                let i = match (*verb, *target) {
                    ("set-sink-volume" | "set-sink-mute", "fixture-sink") => 0,
                    ("set-source-volume" | "set-source-mute", "fixture-mic") => 1,
                    ("set-sink-input-volume" | "set-sink-input-mute", "21") => 2,
                    _ => return Err(audio::Error::CommandFailed),
                };
                if verb.ends_with("-mute") {
                    self.muted[i] = *value == "1";
                } else {
                    self.volume[i] = Some(
                        value
                            .strip_suffix('%')
                            .and_then(|s| s.parse().ok())
                            .ok_or(audio::Error::CommandFailed)?,
                    );
                }
                println!("classic-center-mock-audio {verb} {target} {value}");
                return Ok(Vec::new());
            }
            _ => return Err(audio::Error::CommandFailed),
        };
        serde_json::to_vec(&row).map_err(|_| audio::Error::InvalidResponse)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classic_audio::Executor;

    #[test]
    fn lab_volume_and_mute_only_change_fixture_values() {
        let mut f = AudioFixture::default();
        let token = AtomicBool::new(false);
        let now = Instant::now();
        f.run(&["set-sink-input-volume", "21", "29%"], now, &token)
            .unwrap();
        f.run(&["set-source-mute", "fixture-mic", "1"], now, &token)
            .unwrap();
        let sources: serde_json::Value =
            serde_json::from_slice(&f.run(&["list", "sources"], now, &token).unwrap()).unwrap();
        let mic = sources
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "fixture-mic")
            .unwrap();
        assert_eq!(mic["mute"].as_bool(), Some(true));
        let inputs: serde_json::Value =
            serde_json::from_slice(&f.run(&["list", "sink-inputs"], now, &token).unwrap()).unwrap();
        let stream = inputs
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["index"] == 21)
            .unwrap();
        assert_eq!(stream["channel_map"], "mono");
        assert_eq!(stream["volume"]["mono"]["value"].as_u64(), Some(19_005));
        assert!(
            f.run(&["set-sink-mute", "not-in-fixture", "1"], now, &token)
                .is_err()
        );
    }

    #[test]
    fn power_confirmation_cannot_follow_a_tab_leave_or_replay() {
        let mut p = Pages::default();
        assert!(p.after_submit(Tab::Power, true));
        let choice = p
            .receipt(Tab::Power, Target::PowerChoose(PowerIntent::Sleep))
            .unwrap();
        assert!(p.activate(Tab::Power, choice, true));
        let yes = p
            .receipt(Tab::Power, Target::PowerConfirm(PowerIntent::Sleep))
            .unwrap();
        p.leave();
        assert!(!p.activate(Tab::Power, yes.clone(), true));
        p.after_submit(Tab::Power, true);
        let choice = p
            .receipt(Tab::Power, Target::PowerChoose(PowerIntent::Sleep))
            .unwrap();
        assert!(p.activate(Tab::Power, choice, true));
        assert!(!p.activate(Tab::Power, yes, true));
        let current = p
            .receipt(Tab::Power, Target::PowerConfirm(PowerIntent::Sleep))
            .unwrap();
        assert!(p.activate(Tab::Power, current.clone(), true));
        assert!(!p.activate(Tab::Power, current, true));
    }
}
