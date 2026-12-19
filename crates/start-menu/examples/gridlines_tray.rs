//! Static StatusNotifier fixture for gridlines-capture.sh, on a private session bus.

use std::{error::Error, process::Command};
use zbus::{connection::Builder, object_server::SignalEmitter};

const BUS: &str = "org.kde.StatusNotifierWatcher";
const NAMES: [&str; 8] = ["Sync", "Notes", "Music", "Chat", "Updates", "Mail", "Backup", "Keys"];

struct Watcher(Vec<String>);

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    fn register_status_notifier_host(&self, _service: &str) {}

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.0.clone()
    }
}

struct Item {
    index: usize,
    changed: bool,
    activations: u32,
}

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    #[zbus(property)]
    fn id(&self) -> &str {
        NAMES[self.index]
    }

    #[zbus(property)]
    fn title(&self) -> &str {
        self.id()
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        let colors = [[117, 194, 181], [146, 171, 239], [242, 190, 109], [202, 153, 214]];
        let [r, g, b] = if self.changed { [238, 40, 250] } else { colors[self.index % colors.len()] };
        let pixels = (0_i32..256)
            .flat_map(|i| {
                let (x, y) = ((2 * (i % 16) - 15).abs(), (2 * (i / 16) - 15).abs());
                let shape = match self.index % 4 {
                    0 => x * x + y * y <= 210,
                    1 => x <= 11 && y <= 11,
                    2 => x + y <= 14,
                    _ => (x <= 3 && y <= 13) || (y <= 3 && x <= 13),
                };
                [if shape { 255 } else { 0 }, r, g, b]
            })
            .collect();
        vec![(16, 16, pixels)]
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.activations += 1;
    }

    fn bench_activations(&self) -> u32 {
        self.activations
    }

    // The benchmark uses the fixture's private bus to exercise the tray's real refresh path.
    async fn bench_set_icon(
        &mut self,
        changed: bool,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        self.changed = changed;
        Self::new_icon(&emitter).await.map_err(zbus::fdo::Error::ZBus)
    }

    #[zbus(signal)]
    async fn new_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

fn main() -> Result<(), Box<dyn Error>> {
    futures::executor::block_on(serve())
}

async fn serve() -> Result<(), Box<dyn Error>> {
    // The capture script sets this only inside dbus-run-session.
    if std::env::var_os("GRIDLINES_PRIVATE_BUS").is_none() {
        return Err("gridlines_tray requires a private D-Bus session".into());
    }
    let mut args = std::env::args().skip(1);
    let count = args.next().ok_or("missing item count")?.parse::<usize>()?;
    if count > NAMES.len() {
        return Err("item count exceeds fixture size".into());
    }
    let program = args.next().ok_or("missing daemon command or --serve")?;
    let remaining: Vec<_> = args.collect();
    let stand_alone = program == "--serve";
    if stand_alone && !remaining.is_empty() {
        return Err("--serve takes no additional arguments".into());
    }
    let mut builder = Builder::session()?.name(BUS)?;
    let mut keys = Vec::new();
    // Keep the trailing item when going from one to eight icons: it should not move.
    for i in NAMES.len() - count..NAMES.len() {
        let path = format!("/Item{i}");
        builder = builder.serve_at(path.clone(), Item { index: i, changed: false, activations: 0 })?;
        keys.push(format!("{BUS}{path}"));
    }
    let _service = builder.serve_at("/StatusNotifierWatcher", Watcher(keys))?.build().await?;
    if stand_alone {
        // The lab starts and checks the daemon separately, so no child is needed.
        std::future::pending::<()>().await;
        return Ok(());
    }
    if !Command::new(program).args(remaining).status()?.success() {
        return Err("test daemon exited unsuccessfully".into());
    }
    Ok(())
}
