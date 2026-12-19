// Static StatusNotifier fixture for gridlines-capture.sh, on a private session bus.

use std::{
    collections::HashMap,
    error::Error,
    fs,
    os::{
        fd::AsRawFd,
        unix::{
            fs::{FileTypeExt, MetadataExt},
            net::UnixStream,
        },
    },
    path::PathBuf,
    process::Command,
};
use zbus::{
    connection::Builder,
    object_server::SignalEmitter,
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};

const BUS: &str = "org.kde.StatusNotifierWatcher";
const MENU: &str = "/Menu0";
const NAMES: [&str; 8] = [
    "Sync", "Notes", "Music", "Chat", "Updates", "Mail", "Backup", "Keys",
];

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
    menu_enabled: bool,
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
    fn menu(&self) -> OwnedObjectPath {
        OwnedObjectPath::try_from(if self.menu_enabled { MENU } else { "/" }).unwrap()
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        let colors = [
            [117, 194, 181],
            [146, 171, 239],
            [242, 190, 109],
            [202, 153, 214],
        ];
        let [r, g, b] = if self.changed {
            [238, 40, 250]
        } else {
            colors[self.index % colors.len()]
        };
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
        Self::new_icon(&emitter)
            .await
            .map_err(zbus::fdo::Error::ZBus)
    }

    #[zbus(signal)]
    async fn new_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

type Node = (i32, HashMap<String, OwnedValue>, Vec<Value<'static>>);

fn node(id: i32, props: &[(&str, Value<'static>)], children: Vec<Node>) -> Node {
    let owned = props
        .iter()
        .map(|(key, value)| {
            (
                (*key).to_owned(),
                OwnedValue::try_from(value.clone()).expect("owned static fixture value"),
            )
        })
        .collect();
    (id, owned, children.into_iter().map(Value::from).collect())
}

fn fixture_menu() -> Node {
    node(
        0,
        &[("children-display", Value::from("submenu"))],
        vec![
            node(1, &[("label", Value::from("Open fixture"))], vec![]),
            node(
                2,
                &[
                    ("label", Value::from("Disabled fixture")),
                    ("enabled", Value::from(false)),
                ],
                vec![],
            ),
            node(
                3,
                &[
                    ("label", Value::from("Fixture checked")),
                    ("toggle-type", Value::from("checkmark")),
                    ("toggle-state", Value::from(1i32)),
                ],
                vec![],
            ),
            node(
                4,
                &[
                    ("label", Value::from("Fixture submenu")),
                    ("children-display", Value::from("submenu")),
                ],
                vec![node(5, &[("label", Value::from("Nested fixture"))], vec![])],
            ),
            node(
                6,
                &[
                    ("label", Value::from("Invisible fixture")),
                    ("visible", Value::from(false)),
                ],
                vec![],
            ),
        ],
    )
}

#[derive(Default)]
struct FixtureMenu {
    requests: u32,
    opened: u32,
    closed: u32,
    clicked: u32,
    last_id: i32,
}

#[zbus::interface(name = "com.canonical.dbusmenu")]
impl FixtureMenu {
    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    #[zbus(out_args("revision", "layout"))]
    fn get_layout(
        &mut self,
        parent: i32,
        _depth: i32,
        _properties: Vec<String>,
    ) -> zbus::fdo::Result<(u32, Node)> {
        if parent != 0 {
            return Err(zbus::fdo::Error::InvalidArgs(
                "fixture only supports root layout".into(),
            ));
        }
        self.requests = self.requests.saturating_add(1);
        Ok((1, fixture_menu()))
    }

    fn event(&mut self, id: i32, event: &str, _data: Value<'_>, _timestamp: u32) {
        match (id, event) {
            (0, "opened") => self.opened = self.opened.saturating_add(1),
            (0, "closed") => self.closed = self.closed.saturating_add(1),
            (_, "clicked") => {
                self.clicked = self.clicked.saturating_add(1);
                self.last_id = id;
            }
            _ => {}
        }
    }

    #[zbus(out_args("requests", "opened", "closed", "clicked", "last_id"))]
    fn bench_menu_events(&self) -> (u32, u32, u32, u32, i32) {
        (
            self.requests,
            self.opened,
            self.closed,
            self.clicked,
            self.last_id,
        )
    }
}

fn approved_menu_bus(expected: &str) -> Result<UnixStream, Box<dyn Error>> {
    if std::env::var("GITHUB_ACTIONS").as_deref() != Ok("true")
        || std::env::var("RUNNER_ENVIRONMENT").as_deref() != Ok("github-hosted")
    {
        return Err("DBusMenu fixture is restricted to the private hosted lab".into());
    }
    let pid: libc::pid_t = expected.parse()?;
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").ok_or("missing lab runtime")?);
    let lab = runtime.parent().ok_or("missing lab root")?;
    let owner = unsafe { libc::geteuid() };
    let private = |p: &std::path::Path| {
        fs::symlink_metadata(p)
            .is_ok_and(|m| m.is_dir() && m.uid() == owner && m.mode() & 0o7777 == 0o700)
    };
    let path = runtime.join("bus");
    if pid <= 1
        || owner == 0
        || !private(&runtime)
        || !private(lab)
        || runtime.canonicalize()? != runtime
        || runtime.file_name().and_then(|v| v.to_str()) != Some("r")
        || lab.parent() != Some(std::path::Path::new("/tmp"))
        || !lab
            .file_name()
            .is_some_and(|v| v.as_encoded_bytes().starts_with(b"rs-ui-"))
        || std::env::var("DBUS_SESSION_BUS_ADDRESS")? != format!("unix:path={}", path.display())
        || !fs::symlink_metadata(&path).is_ok_and(|m| m.uid() == owner && m.file_type().is_socket())
    {
        return Err("DBusMenu fixture refuses non-lab session bus".into());
    }
    let stream = UnixStream::connect(path)?;
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: Linux fills this sized ucred for our connected descriptor.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credentials as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if rc != 0
        || len as usize != std::mem::size_of::<libc::ucred>()
        || (credentials.pid, credentials.uid) != (pid, owner)
    {
        return Err("DBusMenu fixture bus peer mismatch".into());
    }
    Ok(stream)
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
    let opt_in = std::env::var("GRIDLINES_DBUS_MENU_PID").ok();
    let mut builder = if let Some(pid) = opt_in.as_deref() {
        if count != NAMES.len() || !stand_alone {
            return Err("DBusMenu fixture requires all items and standalone private lab".into());
        }
        Builder::async_io_unix_stream(approved_menu_bus(pid)?)
            .auth_mechanism(zbus::AuthMechanism::External)
            .serve_at(MENU, FixtureMenu::default())?
    } else {
        Builder::session()?
    }
    .name(BUS)?;
    let mut keys = Vec::new();
    // Keep the trailing item when going from one to eight icons: it should not move.
    for i in NAMES.len() - count..NAMES.len() {
        let path = format!("/Item{i}");
        builder = builder.serve_at(
            path.clone(),
            Item {
                index: i,
                changed: false,
                activations: 0,
                menu_enabled: opt_in.is_some() && i == 0,
            },
        )?;
        keys.push(format!("{BUS}{path}"));
    }
    let _service = builder
        .serve_at("/StatusNotifierWatcher", Watcher(keys))?
        .build()
        .await?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::Type;

    #[test]
    fn layout_wire_matches_live_parser_and_records_safe_events() {
        assert_eq!(<(u32, Node)>::SIGNATURE.to_string(), "(u(ia{sv}av))");
        let mut menu = FixtureMenu::default();
        let (rev, (root, _, children)) = menu.get_layout(0, -1, vec![]).unwrap();
        assert_eq!((rev, root, children.len()), (1, 0, 5));
        assert!(menu.get_layout(2, -1, vec![]).is_err());
        menu.event(0, "opened", Value::from(0i32), 0);
        menu.event(1, "clicked", Value::from(0i32), 0);
        menu.event(0, "closed", Value::from(0i32), 0);
        assert_eq!(menu.bench_menu_events(), (1, 1, 1, 1, 1));
    }
}
