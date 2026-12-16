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
//!                         the taskbar out

mod apps;
mod assets;
mod bar;
mod capture;
mod hypr;
mod icons;
mod player;
mod popup;
mod power;
mod preview;
mod ipc;
mod raster;
mod search;
mod state;
mod theme;
mod tray;
mod ui;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use gpui::AppContext as _;
use ipc::Command;

/// The command word among the arguments. `--no-bar` is a modifier, but `--help` is a
/// command of its own and must not be filtered out with the modifiers.
fn command_arg(args: &[String]) -> String {
    args.iter()
        .find(|arg| *arg == "--help" || !arg.starts_with("--"))
        .cloned()
        .unwrap_or_else(|| "toggle".into())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let no_bar = args.iter().any(|a| a == "--no-bar") || std::env::var_os("START_MENU_NO_BAR").is_some();
    let arg = command_arg(&args);
    // Debug-only, read-only tray inspection; must run before any daemon/IPC logic.
    if arg == "tray-dump" {
        tray_dump();
        return;
    }
    let command = match arg.as_str() {
        "daemon" => None,
        "-h" | "--help" | "help" => {
            println!("usage: start-menu [toggle|show|hide|peek|quit|reload|daemon [--no-bar]]");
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
        Some(Command::Hide | Command::Peek | Command::Quit | Command::Reload) => return,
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
                bar::start(&shell, cx);
            }
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            shell.update(cx, |shell, cx| shell.reclaim_heap(Duration::from_secs(1), cx));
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
                        Command::Peek => {
                            bar::peek(cx);
                            false
                        }
                        Command::Reload => {
                            bar::reload_config(cx);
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

    for item in items.iter().filter(|item| item.has_menu) {
        let _ = commands.unbounded_send(tray::TrayCmd::OpenMenu {
            key: item.key.clone(),
        });
    }

    let expected_menus = items.iter().filter(|item| item.has_menu).count();
    let menus_deadline = Instant::now() + Duration::from_millis(2000);
    let menus = futures::executor::block_on(async {
        let mut menus = HashMap::new();
        while menus.len() < expected_menus && Instant::now() < menus_deadline {
            let remaining = menus_deadline.saturating_duration_since(Instant::now());
            match recv_tray_event(&mut events_rx, remaining).await {
                Some(tray::TrayEvent::Menu { key, root }) => {
                    menus.insert(key, root);
                }
                Some(tray::TrayEvent::Items(_)) => {}
                None => break,
            }
        }
        menus
    });

    for item in items.iter().filter(|item| item.has_menu) {
        match menus.get(&item.key) {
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
        tray::TrayIcon::Pixmap { width, height, .. } => format!("pixmap {width}x{height}"),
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
    use super::command_arg;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| (*arg).to_string()).collect()
    }

    #[test]
    fn help_is_not_swallowed_by_the_modifier_filter() {
        assert_eq!(command_arg(&args(&["--help"])), "--help");
        assert_eq!(command_arg(&args(&["-h"])), "-h");
        assert_eq!(command_arg(&args(&["daemon", "--no-bar"])), "daemon");
        assert_eq!(command_arg(&args(&["--no-bar", "show"])), "show");
        assert_eq!(command_arg(&args(&["--no-bar"])), "toggle");
    }
}
