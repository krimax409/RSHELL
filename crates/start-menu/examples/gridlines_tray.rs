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

const RESEARCH_COLORS: [[u8; 3]; 8] = [
    [201, 63, 142], [227, 91, 55], [72, 199, 106], [54, 153, 239],
    [245, 200, 56], [133, 95, 222], [58, 211, 217], [220, 121, 179],
];
const RESEARCH_CHANGED: [u8; 3] = [238, 40, 250];

struct Item {
    research_side: Option<i32>,
    research_alpha: bool,
    icon_reads: std::sync::atomic::AtomicU64,
    index: usize,
    changed: bool,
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
        self.icon_reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some(side) = self.research_side {
            let [r, g, b] = if self.changed { RESEARCH_CHANGED } else { RESEARCH_COLORS[self.index] };
            let pixels = (0..side * side)
                .flat_map(|i| {
                    let (x, y) = (i % side, i / side);
                    if self.research_alpha && (7 * side / 16..9 * side / 16).contains(&x)
                        && (7 * side / 16..9 * side / 16).contains(&y)
                    {
                        let a = if ((x + y) / 8) % 2 == 0 { 96 } else { 160 };
                        let premul = |c: u8| (u16::from(c) * u16::from(a) / 255) as u8;
                        [a, premul(255 - r), premul(255 - g), premul(255 - b)]
                    } else {
                        [255, r, g, b]
                    }
                })
                .collect();
            return vec![(side, side, pixels)];
        }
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

    fn bench_icon_read_count(&self) -> u64 {
        self.icon_reads.load(std::sync::atomic::Ordering::Relaxed)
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
    let research_side = match std::env::var("RSHELL_RESEARCH_SNI_SIZE") {
        Err(std::env::VarError::NotPresent) => None,
        Ok(side) if stand_alone && matches!(side.as_str(), "32" | "512") => Some(side.parse()?),
        _ => return Err("RSHELL_RESEARCH_SNI_SIZE accepts 32 or 512 in private --serve mode".into()),
    };
    let research_alpha = std::env::var("RSHELL_RESEARCH_SNI_PATTERN").as_deref() == Ok("alpha");
    let mut builder = Builder::session()?.name(BUS)?;
    let mut keys = Vec::new();
    // Keep the trailing item when going from one to eight icons: it should not move.
    for i in NAMES.len() - count..NAMES.len() {
        let path = format!("/Item{i}");
        builder = builder.serve_at(path.clone(), Item { index: i, changed: false, research_side, research_alpha, icon_reads: Default::default() })?;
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
