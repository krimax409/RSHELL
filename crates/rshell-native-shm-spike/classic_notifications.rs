//! Noctalia's status/controls and authenticated Hyprland toast layer events.
use std::{
    io::Read,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct NotificationState {
    pub dnd: Option<bool>,
    pub unread: u8,
}

impl NotificationState {
    pub fn toasts(&mut self, count: u8) {
        if self.dnd != Some(true) {
            self.unread = self.unread.saturating_add(count).min(100);
        }
    }

    pub fn opened(&mut self) {
        self.unread = 0;
    }
}

pub(crate) struct Noctalia(Option<PathBuf>);

impl Noctalia {
    pub fn new(lab: bool) -> Self {
        let path = if lab {
            std::env::var_os("RSHELL_LAB_DIR")
                .map(PathBuf::from)
                .map(|p| p.join("notification-noctalia"))
                .filter(|p| {
                    // The surrounding lab has already authenticated its private runtime.
                    p.symlink_metadata().is_ok_and(|m| {
                        m.is_file()
                            && m.uid() == unsafe { libc::geteuid() }
                            && m.mode() & 0o022 == 0
                            && m.mode() & 0o100 != 0
                    })
                })
        } else {
            Some(PathBuf::from("noctalia"))
        };
        Self(path)
    }

    fn call(&self, args: &[&str], read: bool) -> Option<String> {
        let mut child = Command::new(self.0.as_ref()?)
            .env_remove("LD_LIBRARY_PATH")
            .arg("msg")
            .args(args)
            .stdin(Stdio::null())
            .stdout(if read { Stdio::piped() } else { Stdio::null() })
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let until = Instant::now() + Duration::from_millis(350);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        return None;
                    }
                    if !read {
                        return Some(String::new());
                    }
                    // Don't wait on a pipe that a descendant may have inherited.
                    use std::os::fd::AsRawFd;
                    let out = child.stdout.take()?;
                    // SAFETY: this is the owned stdout pipe of the child.
                    if unsafe { libc::fcntl(out.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0
                    {
                        return None;
                    }
                    let mut text = String::new();
                    out.take(64).read_to_string(&mut text).ok()?;
                    return Some(text);
                }
                Ok(None) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
    }

    pub fn query(&self) -> Option<bool> {
        parse_status(&self.call(&["notification-dnd-status"], true)?)
    }

    pub fn toggle(&self) -> Option<bool> {
        // A failed toggle may mean the provider disappeared; a successful
        // command can still be followed by an unavailable status response.
        // In either case do not retain a stale confirmed value.
        let _ = self.call(&["notification-dnd-toggle"], false);
        self.query()
    }

    pub fn open(&self) -> bool {
        self.call(&["panel-toggle", "control-center", "notifications"], false)
            .is_some()
    }
}

fn parse_status(text: &str) -> Option<bool> {
    match text.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "enabled" => Some(true),
        "off" | "false" | "disabled" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_toasts_only_outside_dnd_and_resets_explicitly() {
        let mut state = NotificationState::default();
        state.toasts(2);
        state.dnd = Some(true);
        state.toasts(99);
        assert_eq!(state.unread, 2);
        state.dnd = Some(false);
        state.toasts(255);
        assert_eq!(state.unread, 100);
        state.opened();
        assert_eq!(state.unread, 0);
    }

    #[test]
    fn unknown_and_error_answers_are_not_dnd_off() {
        assert_eq!(parse_status(" Enabled \n"), Some(true));
        assert_eq!(parse_status("disabled"), Some(false));
        assert_eq!(parse_status("permission denied"), None);
    }
}
