//! Single instance: the first process becomes the daemon and listens on a Unix socket;
//! later invocations (`start-menu toggle`, bound to a key) forward their command and exit.

use futures::channel::mpsc::UnboundedSender;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Toggle,
    Show,
    Hide,
    /// Briefly reveal the auto-hidden bar (keyboard focus jumps).
    Peek,
    Quit,
    /// Re-read the bar config.
    Reload,
}

impl Command {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "toggle" => Some(Self::Toggle),
            "show" => Some(Self::Show),
            "hide" => Some(Self::Hide),
            "peek" => Some(Self::Peek),
            "quit" => Some(Self::Quit),
            "reload" => Some(Self::Reload),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Toggle => "toggle",
            Self::Show => "show",
            Self::Hide => "hide",
            Self::Peek => "peek",
            Self::Quit => "quit",
            Self::Reload => "reload",
        }
    }
}

pub fn socket_path() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "wayland-0".into());
    dir.join(format!("rshell-start-menu-{display}.sock"))
}

/// Sends `cmd` to a running daemon. `false` means no daemon answered.
pub fn send(cmd: Command) -> bool {
    match UnixStream::connect(socket_path()) {
        Ok(mut stream) => stream
            .write_all(format!("{}\n", cmd.as_str()).as_bytes())
            .is_ok(),
        Err(_) => false,
    }
}

/// Whether a daemon answers on the socket.
pub fn alive() -> bool {
    UnixStream::connect(socket_path()).is_ok()
}

/// Binds the socket (replacing a stale one) and forwards commands from a listener thread.
pub fn listen(tx: UnboundedSender<Command>) -> std::io::Result<()> {
    let path = socket_path();
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    std::thread::Builder::new()
        .name("start-menu-ipc".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut line = String::new();
                if BufReader::new(stream).read_line(&mut line).is_ok()
                    && let Some(cmd) = Command::parse(&line)
                        && tx.unbounded_send(cmd).is_err() {
                            break;
                        }
            }
        })?;
    Ok(())
}

pub fn cleanup() {
    let _ = std::fs::remove_file(socket_path());
}

#[cfg(test)]
mod tests {
    use super::Command;

    #[test]
    fn parses_peek() {
        assert_eq!(Command::parse("peek"), Some(Command::Peek));
    }
}
