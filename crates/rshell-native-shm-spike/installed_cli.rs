//! Installed native Classic CLI. Never spawn the legacy renderer implicitly.
use crate::{
    Result,
    classic_endpoint::Endpoint,
    classic_wayland,
    live_native::{Command, Session, peer_credentials},
};
use std::{
    env,
    ffi::OsString,
    fs,
    io::{self, Read, Write},
    os::unix::{
        fs::{FileTypeExt, MetadataExt},
        net::UnixStream,
    },
    path::Path,
    time::{Duration, Instant},
};

const HELP: &str = "usage: start-menu [toggle|show|hide|peek|quit|reload|daemon [--no-bar]|help]\n    Native Classic requires an authenticated Hyprland session.\n    For legacy GPUI, including tray-dump, select the explicit flake package #gpui.";

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Help,
    Daemon,
    Command(Command),
}

fn parse(args: impl Iterator<Item = OsString>) -> Result<(Action, bool, bool)> {
    let (mut word, mut no_bar, mut lab) = (None, false, false);
    for arg in args {
        match arg.to_str() {
            Some("--no-bar") if !no_bar => no_bar = true,
            Some("--classic-lab") if !lab => lab = true,
            Some(cmd) if word.is_none() => word = Some(cmd.to_owned()),
            _ => return Err(format!("unexpected argument {arg:?}; try --help").into()),
        }
    }
    let action = match word.as_deref().unwrap_or("toggle") {
        "help" | "--help" | "-h" => Action::Help,
        "daemon" => Action::Daemon,
        cmd @ ("tray-dump" | "--blur-helper") => {
            return Err(
                format!("{cmd} is not available in native Classic; see start-menu --help").into(),
            );
        }
        cmd => Action::Command(
            Command::parse(cmd.as_bytes())
                .ok_or_else(|| format!("unknown command {cmd:?}; try --help"))?,
        ),
    };
    if no_bar && action != Action::Daemon {
        return Err("--no-bar is only valid with daemon".into());
    }
    Ok((action, no_bar, lab))
}

fn exchange(stream: &mut UnixStream, cmd: Command) -> io::Result<()> {
    // SAFETY: Linux uid getters take no pointers.
    if peer_credentials(stream)?.uid != unsafe { libc::geteuid() } {
        return Err(io::Error::other(
            "RSHELL socket peer does not belong to this user",
        ));
    }
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.write_all(cmd.as_bytes())?;
    stream.write_all(b"\n")?;
    let mut ack = [0; 3];
    stream.read_exact(&mut ack)?;
    if &ack != b"ok\n" {
        return Err(io::Error::other("invalid RSHELL IPC acknowledgement"));
    }
    Ok(())
}

fn send(runtime: &Path, display: &str, cmd: Command) -> io::Result<bool> {
    let path = runtime.join(format!("rshell-start-menu-{display}.sock"));
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        // SAFETY: Linux uid getters take no pointers.
        let uid = unsafe { libc::geteuid() };
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_socket() && meta.uid() == uid => {
                let mut stream = UnixStream::connect(&path)?;
                exchange(&mut stream, cmd)?;
                return Ok(true);
            }
            Ok(_) => return Err(io::Error::other("not an owned RSHELL IPC socket")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if !crate::live_native::startup_in_progress(&path)? {
                    return Ok(false);
                }
                if Instant::now() >= deadline {
                    return Err(io::Error::other(
                        "timed out waiting for the RSHELL IPC socket",
                    ));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(error) => return Err(error),
        }
    }
}

pub(crate) fn run(args: impl Iterator<Item = OsString>) -> Result<()> {
    let (action, no_bar, lab) = parse(args)?;
    if action == Action::Help {
        println!("{HELP}");
        return Ok(());
    }
    let mut show_now = false;
    if let Action::Command(cmd) = action {
        let (runtime, display) = if lab {
            let (_, runtime, display, _, _) = Endpoint::lab_connection()?;
            (runtime, display)
        } else {
            let session = Session::open()?;
            (session.runtime, session.display)
        };
        if send(&runtime, &display, cmd)? {
            return Ok(());
        }
        show_now = matches!(cmd, Command::Show | Command::Toggle);
        if !show_now {
            return Ok(());
        }
    }

    let endpoint = if lab {
        Endpoint::lab()?
    } else {
        Endpoint::live()?
    };
    classic_wayland::run_with_options(
        endpoint,
        show_now,
        no_bar || (!lab && env::var_os("START_MENU_NO_BAR").is_some()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn args(argv: &[&str]) -> Result<(Action, bool, bool)> {
        parse(argv.iter().copied().map(OsString::from))
    }

    #[test]
    fn supported_legacy_cli_and_guarded_fixture_switch_are_unambiguous() {
        assert_eq!(
            args(&[]).unwrap(),
            (Action::Command(Command::Toggle), false, false)
        );
        assert_eq!(
            args(&["--no-bar", "daemon"]).unwrap(),
            (Action::Daemon, true, false)
        );
        assert_eq!(
            args(&["toggle", "--classic-lab"]).unwrap(),
            (Action::Command(Command::Toggle), false, true)
        );
        assert_eq!(
            args(&["reload"]).unwrap(),
            (Action::Command(Command::Reload), false, false)
        );
        for invalid in [
            &["daemon", "--no-bar", "--no-bar"][..],
            &["toggle", "--no-bar"][..],
            &["tray-dump"][..],
            &["--blur-helper"][..],
            &["--classic-lab", "--classic-lab"][..],
        ] {
            assert!(args(invalid).is_err());
        }
    }
}
