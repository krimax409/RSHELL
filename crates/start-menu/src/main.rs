//! `start-menu`: the RSHELL daemon for Hyprland on GPUI Fast — a RhinE archive-style
//! Start menu and the taskbar along the bottom of every output.
//!
//! The first invocation stays resident as a daemon (so opening is instant); later
//! invocations forward their command over a Unix socket:
//!
//!   start-menu            toggle the menu (starts the daemon if none runs)
//!   start-menu show|hide|peek|toggle|quit
//!   start-menu reload     re-read the bar config (~/.config/rshell/bar.json)
//!   start-menu daemon     start resident without opening the menu; `--no-bar` leaves
//!                         the taskbar out (also via START_MENU_NO_BAR for toggle/show)
//!   start-menu help       print usage (`--help` / `-h` also work)
//!   start-menu tray-dump  print tray items and their menus, read-only

mod apps;
mod assets;
mod bar;
mod capture;
mod hypr;
mod live_sleep;
mod player;
mod popup;
mod power;
mod preview;
mod ipc;
mod raster;
mod search;
mod state;
mod theme;
mod ui;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use gpui::AppContext as _;
use ipc::Command;
use rshell_tray_core::{icons, tray};

#[derive(Debug, PartialEq, Eq)]
enum Cli {
    Help,
    TrayDump,
    Daemon { no_bar: bool },
    Command(Command),
}

fn usage() -> &'static str {
    "usage: start-menu [toggle|show|hide|peek|quit|reload|daemon [--no-bar]|tray-dump|help]"
}

fn parse_args(args: &[String]) -> Result<Cli, String> {
    let mut command: Option<String> = None;
    let mut no_bar = false;
    for arg in args {
        if arg == "--no-bar" {
            if no_bar {
                return Err("--no-bar was given more than once".into());
            }
            no_bar = true;
        } else if arg.starts_with('-') {
            if arg == "-h" || arg == "--help" {
                if command.is_some() && command.as_deref() != Some("help") {
                    return Err(format!("unexpected argument {arg:?}"));
                }
                command = Some("help".into());
            } else {
                return Err(format!("unknown option {arg:?}"));
            }
        } else if command.is_some() {
            return Err(format!("unexpected argument {arg:?}"));
        } else {
            command = Some(arg.clone());
        }
    }
    let word = command.unwrap_or_else(|| "toggle".into());
    let cli = match word.as_str() {
        "-h" | "--help" | "help" => Cli::Help,
        "tray-dump" => Cli::TrayDump,
        "daemon" => Cli::Daemon { no_bar },
        other => match Command::parse(other) {
            Some(cmd) => Cli::Command(cmd),
            None => return Err(format!("unknown command {other:?}")),
        },
    };
    if no_bar && !matches!(cli, Cli::Daemon { .. }) {
        return Err("--no-bar is only valid with daemon".into());
    }
    Ok(cli)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cli = match parse_args(&args) {
        Ok(cli) => cli,
        Err(err) => {
            eprintln!("start-menu: {err}; try --help");
            std::process::exit(2);
        }
    };
    let env_no_bar = std::env::var_os("START_MENU_NO_BAR").is_some();
    let (no_bar, command) = match cli {
        Cli::Help => {
            println!("{}", usage());
            return;
        }
        Cli::TrayDump => {
            tray_dump();
            return;
        }
        Cli::Daemon { no_bar } => (no_bar || env_no_bar, None),
        Cli::Command(cmd) => (env_no_bar, Some(cmd)),
    };

    let initial_intent = match live_sleep::init(no_bar, command.is_some()) {
        Ok(intent) => intent,
        Err(err) => {
            eprintln!("start-menu: live sleeper rejected: {err}");
            std::process::exit(2);
        }
    };

    let mut retry_cmd = None;
    match command {
        Some(cmd) => {
            match ipc::send_wait(cmd, Duration::from_secs(2)) {
                Ok(()) => return,
                Err(ipc::SendError::NotListening(err))
                    if matches!(err.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused)
                        && !ipc::daemon_lock_held() =>
                {
                    if matches!(cmd, Command::Toggle | Command::Show) {
                        retry_cmd = Some(cmd);
                    } else {
                        // Closing or reloading a daemon that isn't running is a no-op.
                        return;
                    }
                }
                Err(err) => {
                    eprintln!("start-menu: {err}");
                    std::process::exit(1);
                }
            }
        }
        // `daemon` replaces a running daemon (e.g. after an upgrade): ask it to quit and
        // wait until its lock is released, so the two never share the socket.
        None if ipc::daemon_lock_held() => {
            if let Err(err) = ipc::send_wait(Command::Quit, Duration::from_secs(2)) {
                eprintln!("start-menu: failed to ask the running daemon to quit: {err}");
                std::process::exit(1);
            }
            let mut released = false;
            for _ in 0..100 {
                if !ipc::daemon_lock_held() {
                    released = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            if !released {
                eprintln!("start-menu: timed out waiting for the running daemon to quit");
                std::process::exit(1);
            }
        }
        _ => {}
    }
    let show_now = matches!(command, Some(Command::Toggle | Command::Show))
        || initial_intent.is_some_and(live_sleep::InitialIntent::opens_launcher);

    let (tx, mut rx) = futures::channel::mpsc::unbounded();
    if let Err(err) = ipc::listen(tx) {
        if err.kind() == std::io::ErrorKind::WouldBlock
            && let Some(cmd) = retry_cmd
            && ipc::send_wait(cmd, Duration::from_secs(2)).is_ok()
        {
            return;
        }
        match ipc::socket_path() {
            Ok(path) => eprintln!("start-menu: cannot listen on {}: {err}", path.display()),
            Err(path_err) => eprintln!("start-menu: cannot listen on IPC socket: {path_err}"),
        }
        std::process::exit(1);
    }

    gpui_platform::application()
        .with_assets(assets::Assets)
        // A daemon: closing the menu's last window must not end the process.
        .with_quit_mode(gpui::QuitMode::Explicit)
        .run(move |cx| {
            let shell = cx.new(|_| ui::Shell::new());
            ui::reload_catalog(&shell, show_now, cx);
            if !no_bar {
                bar::start(&shell, initial_intent == Some(live_sleep::InitialIntent::Peek), cx);
            }
            if let Some(intent) = initial_intent {
                live_sleep::acknowledge_initial_intent(intent);
            }
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            shell.update(cx, |shell, cx| shell.reclaim_heap(Duration::from_secs(1), cx));
            cx.spawn(async move |cx| {
                while let Some(cmd) = rx.next().await {
                    let quit = cx.update(|cx| match cmd {
                        Command::Toggle => {
                            live_sleep::commit_preparation();
                            ui::toggle(&shell, cx);
                            false
                        }
                        Command::Show => {
                            live_sleep::commit_preparation();
                            ui::show(&shell, cx);
                            false
                        }
                        Command::Hide => {
                            ui::hide(&shell, cx);
                            false
                        }
                        Command::Peek => {
                            live_sleep::commit_preparation();
                            bar::peek(cx);
                            false
                        }
                        Command::Reload => {
                            bar::reload_config(cx);
                            false
                        }
                        Command::Quit => true,
                        Command::SleepIfIdle => bar::live_sleep_idle(cx),
                    });
                    if cmd == Command::SleepIfIdle && !quit {
                        live_sleep::refuse_sleep();
                        continue;
                    }
                    if quit {
                        let flushed = cx.background_spawn(async { state::State::flush(Duration::from_millis(1500)) }).await;
                        if !flushed {
                            eprintln!("start-menu: state save failed or timed out");
                            if cmd == Command::SleepIfIdle {
                                live_sleep::refuse_sleep();
                                continue;
                            }
                        }
                        if cmd == Command::SleepIfIdle {
                            // New pointer/menu activity can arrive while state is being flushed.
                            // Commit to exit in the same UI update that rechecks live state.
                            let asleep = cx.update(|cx| {
                                if !bar::live_sleep_idle(cx) {
                                    return false;
                                }
                                ipc::cleanup();
                                cx.quit();
                                true
                            });
                            if asleep {
                                return;
                            }
                            live_sleep::refuse_sleep();
                            continue;
                        }
                        break;
                    }
                }
                ipc::cleanup();
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
}

/// `start-menu tray-dump`: starts the tray backend, waits for the first snapshot, prints every
/// item, then asks for each item's menu and prints the trees. Read-only: it never activates an
/// item nor clicks a menu entry.
fn tray_dump() {
    let (events_tx, mut events_rx) = futures::channel::mpsc::unbounded();
    let commands = tray::spawn(events_tx);

    let items_deadline = Instant::now() + Duration::from_millis(1500);
    let items = futures::executor::block_on(async {
        let mut items = Vec::new();
        while Instant::now() < items_deadline {
            let remaining = items_deadline.saturating_duration_since(Instant::now());
            match recv_tray_event(&mut events_rx, remaining).await {
                Some(tray::TrayEvent::Items(snapshot)) => items = snapshot,
                Some(tray::TrayEvent::Menu { .. }) => {}
                None => break,
            }
        }
        items
    });

    println!("tray: {} item(s)", items.len());
    if items.is_empty() {
        eprintln!("start-menu: no items (is org.kde.StatusNotifierWatcher running?)");
    }
    for item in &items {
        println!("- key: {}", item.key);
        println!("  id: {:?}", item.id);
        println!("  title: {:?}", item.title);
        println!("  tooltip: {:?}", item.tooltip);
        println!("  status: {}", status_name(&item.status));
        println!("  icon: {}", describe_icon(&item.icon));
        println!("  has_menu: {}", item.has_menu);
        println!("  item_is_menu: {}", item.item_is_menu);
    }

    let menu_items: Vec<(u64, &tray::TrayItem)> = items
        .iter()
        .filter(|item| item.has_menu)
        .enumerate()
        .map(|(i, item)| ((i as u64) + 1, item))
        .collect();
    for (request_id, item) in &menu_items {
        let _ = commands.unbounded_send(tray::TrayCmd::OpenMenu {
            request_id: *request_id,
            key: item.key.clone(),
        });
    }

    let expected_menus = menu_items.len();
    let menus_deadline = Instant::now() + Duration::from_millis(2000);
    let menus = futures::executor::block_on(async {
        let mut menus: HashMap<u64, tray::MenuNode> = HashMap::new();
        while menus.len() < expected_menus && Instant::now() < menus_deadline {
            let remaining = menus_deadline.saturating_duration_since(Instant::now());
            match recv_tray_event(&mut events_rx, remaining).await {
                Some(tray::TrayEvent::Menu { request_id, key: _, root: Some(root) }) => {
                    menus.insert(request_id, root);
                }
                Some(tray::TrayEvent::Menu { root: None, .. } | tray::TrayEvent::Items(_)) => {}
                None => break,
            }
        }
        menus
    });

    for (request_id, item) in &menu_items {
        match menus.get(request_id) {
            Some(root) => {
                println!(
                    "menu {}: {} top-level entr{}",
                    item.key,
                    root.children.len(),
                    if root.children.len() == 1 { "y" } else { "ies" }
                );
                print_menu_nodes(&root.children, 1);
            }
            None => println!("menu {}: no reply", item.key),
        }
    }
}

async fn recv_tray_event(
    events: &mut futures::channel::mpsc::UnboundedReceiver<tray::TrayEvent>,
    timeout: Duration,
) -> Option<tray::TrayEvent> {
    let next = events.next();
    let timer = async_io::Timer::after(timeout);
    futures::pin_mut!(next, timer);
    match futures::future::select(next, timer).await {
        futures::future::Either::Left((event, _)) => event,
        futures::future::Either::Right(_) => None,
    }
}

fn status_name(status: &tray::Status) -> &'static str {
    match status {
        tray::Status::Passive => "Passive",
        tray::Status::Active => "Active",
        tray::Status::NeedsAttention => "NeedsAttention",
    }
}

fn describe_icon(icon: &tray::TrayIcon) -> String {
    match icon {
        tray::TrayIcon::None => "none".to_string(),
        tray::TrayIcon::Path(path) => format!("path {}", path.display()),
        tray::TrayIcon::Pixmap(pixels) => {
            let (width, height) = pixels.dimensions();
            format!("pixmap {width}x{height}")
        }
    }
}

fn print_menu_nodes(nodes: &[tray::MenuNode], depth: usize) {
    let indent = "  ".repeat(depth);
    for node in nodes {
        let toggle = match node.toggle {
            Some((kind, true)) => match kind {
                tray::ToggleKind::Checkmark => "checkmark:on",
                tray::ToggleKind::Radio => "radio:on",
            },
            Some((kind, false)) => match kind {
                tray::ToggleKind::Checkmark => "checkmark:off",
                tray::ToggleKind::Radio => "radio:off",
            },
            None => "-",
        };
        println!(
            "{indent}- id={} label={:?} enabled={} visible={} toggle={toggle} separator={}",
            node.id, node.label, node.enabled, node.visible, node.separator
        );
        print_menu_nodes(&node.children, depth + 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| (*arg).to_string()).collect()
    }

    #[test]
    fn parse_args_defaults_to_toggle() {
        assert_eq!(parse_args(&args(&[])), Ok(Cli::Command(Command::Toggle)));
    }

    #[test]
    fn parse_args_accepts_commands() {
        assert_eq!(parse_args(&args(&["show"])), Ok(Cli::Command(Command::Show)));
        assert_eq!(parse_args(&args(&["daemon", "--no-bar"])), Ok(Cli::Daemon { no_bar: true }));
        assert_eq!(parse_args(&args(&["--no-bar", "daemon"])), Ok(Cli::Daemon { no_bar: true }));
        assert_eq!(parse_args(&args(&["--help"])), Ok(Cli::Help));
        assert_eq!(parse_args(&args(&["-h"])), Ok(Cli::Help));
        assert_eq!(parse_args(&args(&["tray-dump"])), Ok(Cli::TrayDump));
    }

    #[test]
    fn parse_args_rejects_invalid_arguments() {
        assert!(parse_args(&args(&["daemon", "--no-bar", "--junk"])).is_err());
        assert!(parse_args(&args(&["show", "--bogus"])).is_err());
        assert!(parse_args(&args(&["unknown-command"])).is_err());
        assert!(parse_args(&args(&["show", "--help"])).is_err());
        assert!(parse_args(&args(&["toggle", "--no-bar"])).is_err());
        assert!(parse_args(&args(&["daemon", "--no-bar", "--no-bar"])).is_err());
        assert!(parse_args(&args(&["daemon", "extra"])).is_err());
    }
}
