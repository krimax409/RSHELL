//! One-process probe for the actual shared transport, never production service code.
use std::{
    io::{self, Write},
    time::Duration,
};

use futures::{
    StreamExt,
    channel::mpsc::{UnboundedReceiver, unbounded},
    future::{Either, select},
    pin_mut,
};
use rshell_tray_core::tray::{self, Status, TrayCmd, TrayEvent, TrayIcon, TrayItem};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const KEY: &str = "org.kde.StatusNotifierWatcher/Item0";
const REQUEST: u64 = 1704;
const IDS: [&str; 8] = [
    "Sync", "Notes", "Music", "Chat", "Updates", "Mail", "Backup", "Keys",
];
const ORIGINAL: [u8; 4] = [181, 194, 117, 255];
const CHANGED: [u8; 4] = [250, 40, 238, 255];

fn phase(value: &str) -> Result<()> {
    println!("{value}");
    io::stdout().flush()?;
    Ok(())
}

fn wait_command(wanted: &str) -> Result<()> {
    let mut line = String::new();
    if io::stdin().read_line(&mut line)? == 0 || line.trim_end() != wanted {
        return Err(format!("expected {wanted} on private stdin, got {line:?}").into());
    }
    Ok(())
}

async fn event(events: &mut UnboundedReceiver<TrayEvent>) -> Result<TrayEvent> {
    let next = events.next();
    let timeout = async_io::Timer::after(Duration::from_secs(5));
    pin_mut!(next, timeout);
    match select(next, timeout).await {
        Either::Left((Some(item), _)) => Ok(item),
        _ => Err("SNI event timed out or channel closed".into()),
    }
}

fn first_pixel(items: &[TrayItem]) -> Result<[u8; 4]> {
    if items.iter().map(|item| item.id.as_str()).ne(IDS) {
        return Err("wrong tray snapshot order/IDs".into());
    }
    if items.iter().any(|item| {
        item.status != Status::Active
            || !matches!(&item.icon, TrayIcon::Pixmap(p) if p.dimensions() == (16,16))
    }) {
        return Err("snapshot must contain all eight active 16×16 real pixmaps".into());
    }
    let TrayIcon::Pixmap(icon) = &items[0].icon else {
        unreachable!()
    };
    Ok(icon.bgra()?[((8 * 16 + 8) * 4)..][..4].try_into()?)
}

fn require_private_bus() -> Result<()> {
    let fixture_addr = std::env::var("RSHELL_SNI_PROOF_BUS")?;
    let actual = std::env::var("DBUS_SESSION_BUS_ADDRESS")?;
    if actual != fixture_addr
        || !actual.starts_with("unix:path=")
        || !actual.contains("/rshell-sni-proof-")
        || !actual.ends_with("/bus")
    {
        return Err("expected harness-owned private session bus".into());
    }
    Ok(())
}

async fn proof() -> Result<()> {
    let (tx, mut rx) = unbounded();
    let commands = tray::spawn(tx);
    let initial = loop {
        if let TrayEvent::Items(items) = event(&mut rx).await?
            && items.len() == IDS.len()
        {
            break items;
        }
    };
    assert_eq!(first_pixel(&initial)?, ORIGINAL);
    let payload: usize = initial
        .iter()
        .filter_map(|item| match &item.icon {
            TrayIcon::Pixmap(p) => Some(p.stored_bytes()),
            _ => None,
        })
        .sum();
    phase(&format!(
        "snapshot count=8 payload_bytes={payload} bgra={ORIGINAL:?}"
    ))?;

    wait_command("activate")?;
    commands.unbounded_send(TrayCmd::Activate {
        request_id: REQUEST,
        key: KEY.into(),
        x: 19,
        y: 23,
    })?;
    loop {
        match event(&mut rx).await? {
            TrayEvent::Menu {
                request_id,
                key,
                root,
            } => {
                if request_id != REQUEST || key != KEY || root.is_some() {
                    return Err(
                        "expected Activate terminal Menu reply with exact request id, key and None"
                            .into(),
                    );
                }
                break;
            }
            TrayEvent::Items(_) => {}
        }
    }
    phase(&format!("activation request_id={REQUEST} root=None"))?;

    wait_command("verify-icon")?;
    loop {
        match event(&mut rx).await? {
            TrayEvent::Items(items) if items.len() == IDS.len() => {
                if first_pixel(&items)? == CHANGED {
                    for (i, (before, after)) in initial.iter().zip(&items).enumerate() {
                        let (TrayIcon::Pixmap(before), TrayIcon::Pixmap(after)) =
                            (&before.icon, &after.icon)
                        else {
                            unreachable!()
                        };
                        let equal = before.bgra()? == after.bgra()?;
                        if equal == (i == 0) {
                            return Err("NewIcon must update only Item0's pixels".into());
                        }
                    }
                    // Release the consumer's first snapshot; measure one live
                    // latest snapshot, not an artificial before/after backlog.
                    drop(initial);
                    phase(&format!("new-icon count=8 bgra={CHANGED:?}"))?;
                    wait_command("quit")?;
                    std::hint::black_box(&items);
                    return Ok(());
                }
            }
            TrayEvent::Menu { .. } => return Err("duplicate activation terminal reply".into()),
            _ => {}
        }
    }
}

fn main() -> Result<()> {
    require_private_bus()?;
    match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => futures::executor::block_on(proof()),
        [mode] if mode == "--control" => {
            phase("control transport_started=false")?;
            wait_command("quit")
        }
        _ => Err("expected no arguments or --control".into()),
    }
}
