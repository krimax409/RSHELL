//! `start-menu`: a Windows 11 style Start menu for Hyprland on GPUI Fast.
//!
//! The first invocation stays resident as a daemon (so opening is instant); later
//! invocations forward their command over a Unix socket:
//!
//!   start-menu            toggle (starts the daemon and opens the menu if none runs)
//!   start-menu show|hide|toggle|quit
//!   start-menu daemon     start resident without opening the menu

mod apps;
mod assets;
mod icons;
mod ipc;
mod search;
mod state;
mod ui;

use futures::StreamExt as _;
use gpui::AppContext as _;
use ipc::Command;

fn main() {
    let arg = std::env::args().nth(1).unwrap_or_else(|| "toggle".into());
    let command = match arg.as_str() {
        "daemon" => None,
        "-h" | "--help" | "help" => {
            println!("usage: start-menu [toggle|show|hide|quit|daemon]");
            return;
        }
        other => match Command::parse(other) {
            Some(cmd) => Some(cmd),
            None => {
                eprintln!("start-menu: unknown command {other:?}; try --help");
                std::process::exit(2);
            }
        },
    };

    match command {
        Some(cmd) if ipc::send(cmd) => return,
        Some(Command::Hide | Command::Quit) => return,
        // `daemon` replaces a running daemon (e.g. after an upgrade): ask it to quit and
        // wait until its socket is gone, so the two never share it.
        None if ipc::alive() => {
            ipc::send(Command::Quit);
            for _ in 0..100 {
                if !ipc::alive() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        _ => {}
    }
    let show_now = matches!(command, Some(Command::Toggle | Command::Show));

    let (tx, mut rx) = futures::channel::mpsc::unbounded();
    if let Err(err) = ipc::listen(tx) {
        eprintln!("start-menu: cannot listen on {}: {err}", ipc::socket_path().display());
        std::process::exit(1);
    }

    gpui_platform::application()
        .with_assets(assets::Assets)
        // A daemon: closing the menu's last window must not end the process.
        .with_quit_mode(gpui::QuitMode::Explicit)
        .run(move |cx| {
            let shell = cx.new(|_| ui::Shell::new());
            ui::reload_catalog(&shell, show_now, cx);
            cx.spawn(async move |cx| {
                while let Some(cmd) = rx.next().await {
                    let quit = cx.update(|cx| match cmd {
                        Command::Toggle => {
                            ui::toggle(&shell, cx);
                            false
                        }
                        Command::Show => {
                            ui::show(&shell, cx);
                            false
                        }
                        Command::Hide => {
                            ui::hide(&shell, cx);
                            false
                        }
                        Command::Quit => true,
                    });
                    if quit {
                        break;
                    }
                }
                ipc::cleanup();
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
}
