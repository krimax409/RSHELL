//! System tray backend: a StatusNotifierItem *host* and a DBusMenu *client*.
//!
//! The tray is owned by another process (`org.kde.StatusNotifierWatcher`, here noctalia):
//! we only register a host name, ask the watcher for its item list and subscribe to the
//! watcher's and items' signals. Every item is read through
//! `org.freedesktop.DBus.Properties.GetAll`, one short-lived future per item, so a slow or
//! hung application cannot delay the others.
//!
//! The module is UI-free. [`spawn`] starts the worker on its own thread and returns the
//! command channel; snapshots and menu trees come back as [`TrayEvent`]s.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures::future::LocalBoxFuture;
use futures::stream::FuturesUnordered;
use futures::{StreamExt as _, future::Either, future::select, pin_mut};
use serde::de::{self, Deserialize, Deserializer, MapAccess, Visitor};
use zbus::message::Type as MessageType;
use zbus::zvariant::{DeserializeValue, DynamicType, OwnedValue, Signature, Type, Value};
use zbus::{Connection, MatchRule, Message, MessageStream};

/// A registered tray item. `key` is the service string the watcher handed out and is unique.
#[derive(Clone, Debug)]
pub struct TrayItem {
    /// Service string as registered with the watcher, e.g. ":1.107/StatusNotifierItem" or
    /// "org.kde.StatusNotifierItem-1291390-1/StatusNotifierItem"; unique key.
    pub key: String,
    pub id: String,
    pub title: String,
    pub tooltip: String,
    pub status: Status,
    pub icon: TrayIcon,
    pub has_menu: bool,
    pub item_is_menu: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Passive,
    Active,
    NeedsAttention,
}

#[derive(Clone, Debug)]
pub enum TrayIcon {
    None,
    /// A resolved PNG/SVG file.
    Path(PathBuf),
    /// Best pixmap from IconPixmap: the smallest with width >= 32, else the largest.
    Pixmap(Arc<crate::TrayPixels>),
}

#[derive(Clone, Debug)]
pub struct MenuNode {
    pub id: i32,
    pub label: String,
    pub enabled: bool,
    pub visible: bool,
    pub separator: bool,
    pub toggle: Option<(ToggleKind, bool)>,
    pub icon: TrayIcon,
    pub children: Vec<MenuNode>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ToggleKind {
    Checkmark,
    Radio,
}

#[derive(Clone, Debug)]
pub enum TrayEvent {
    /// Full current list in registration order, Passive items included (the UI filters).
    /// Sent on every change.
    Items(Vec<TrayItem>),
    /// Terminal reply for a menu request or activation. `None` means there is no
    /// popup to open (e.g. Activate succeeded); a present but empty root still
    /// allows the bar to offer its own Show/Hide action.
    Menu { request_id: u64, key: String, root: Option<MenuNode> },
}

#[derive(Clone, Debug)]
pub enum TrayCmd {
    Activate { request_id: u64, key: String, x: i32, y: i32 },
    SecondaryActivate { request_id: u64, key: String, x: i32, y: i32 },
    Scroll { key: String, delta: i32, horizontal: bool },
    /// AboutToShow(0), then GetLayout(0, -1, []), then send [`TrayEvent::Menu`].
    OpenMenu { request_id: u64, key: String },
    /// Event(id, "clicked", Variant(i32 0), timestamp 0), only for the open menu instance.
    MenuClicked { request_id: u64, key: String, id: i32 },
    /// Event(0, "opened", Variant(i32 0), 0); sent once the root popup really opened.
    MenuOpened { request_id: u64, key: String },
    /// Event(0, "closed", Variant(i32 0), 0); only for the root popup that was opened.
    MenuClosed { request_id: u64, key: String },
}

/// The DBusMenu object a menu request belongs to. Captured when the request starts so
/// clicks, opened and closed events cannot drift to a re-registered item with the same key.
#[derive(Clone, Debug)]
struct MenuTarget {
    key: String,
    bus: String,
    menu: String,
}

/// Correlates menu requests and replies by a monotonic request id. Only the latest
/// request may produce a reply; opened/clicked/closed apply to the opened instance only.
struct MenuRequests {
    latest: Arc<AtomicU64>,
    pending: HashMap<u64, MenuTarget>,
    opened: HashMap<u64, MenuTarget>,
    active: Option<u64>,
}

impl MenuRequests {
    fn new() -> Self {
        Self {
            latest: Arc::new(AtomicU64::new(0)),
            pending: HashMap::new(),
            opened: HashMap::new(),
            active: None,
        }
    }

    fn latest_handle(&self) -> Arc<AtomicU64> {
        self.latest.clone()
    }

    fn is_current(latest: &Arc<AtomicU64>, request_id: u64) -> bool {
        latest.load(Ordering::SeqCst) == request_id
    }

    /// Accepts a new menu request (OpenMenu or an Activate that may fall back to the
    /// menu). Requests older than the newest are ignored. Returns false when superseded.
    fn begin(&mut self, request_id: u64, target: Option<MenuTarget>) -> bool {
        let current = self.latest.load(Ordering::SeqCst);
        if request_id < current {
            return false;
        }
        self.latest.store(request_id, Ordering::SeqCst);
        if let Some(target) = target {
            self.pending.insert(request_id, target);
        }
        let keep_from = request_id.saturating_sub(64);
        self.pending.retain(|id, _| *id >= keep_from);
        self.opened.retain(|id, _| *id >= keep_from);
        true
    }

    /// Marks a pending request as actually opened in the UI, returning its target so
    /// the backend can send the DBusMenu "opened" event.
    fn opened(&mut self, request_id: u64, key: &str) -> Option<MenuTarget> {
        if !Self::is_current(&self.latest, request_id) {
            return None;
        }
        if self.pending.get(&request_id).is_some_and(|target| target.key != key) {
            return None;
        }
        let target = self.pending.remove(&request_id)?;
        self.opened.insert(request_id, target.clone());
        self.active = Some(request_id);
        Some(target)
    }

    /// The currently open menu instance for `request_id`; stale clicks find nothing.
    fn clicked(&mut self, request_id: u64, key: &str) -> Option<MenuTarget> {
        if self.active != Some(request_id) {
            return None;
        }
        let target = self.opened.get(&request_id)?;
        (target.key == key).then(|| target.clone())
    }

    /// Closes an opened menu instance; duplicate/stale closes find nothing.
    fn closed(&mut self, request_id: u64, key: &str) -> Option<MenuTarget> {
        if self.opened.get(&request_id).is_none_or(|target| target.key != key) {
            return None;
        }
        let target = self.opened.remove(&request_id)?;
        self.pending.remove(&request_id);
        if self.active == Some(request_id) {
            self.active = None;
        }
        Some(target)
    }

    fn reset(&mut self) {
        self.pending.clear();
        self.opened.clear();
        self.active = None;
    }
}

/// Starts the backend on its own std::thread (e.g. futures::executor::block_on of an async loop).
/// Returns the command sender. Must never panic or kill the process if the session bus or the
/// watcher is missing: then send `Items(vec![])` and keep retrying the watcher every few seconds.
pub fn spawn(events: UnboundedSender<TrayEvent>) -> UnboundedSender<TrayCmd> {
    spawn_backend(events.into(), Bus::Session)
}

/// Start the same transport on an already authenticated private Unix connection.
/// The connected fd is never replaced by a session-bus lookup. After each queued
/// event the caller may notify its own event loop via a nonblocking wake fd.
pub fn spawn_private(
    events: UnboundedSender<TrayEvent>,
    socket: std::os::unix::net::UnixStream,
    wake: impl Fn() + Send + Sync + 'static,
) -> UnboundedSender<TrayCmd> {
    spawn_private_traced(events, socket, false, wake)
}

/// The authenticated private transport with explicit typed-pixmap observation.
/// The caller must restrict observation to its verified lab endpoint.
pub fn spawn_private_traced(
    events: UnboundedSender<TrayEvent>,
    socket: std::os::unix::net::UnixStream,
    observe_typed_pixmaps: bool,
    wake: impl Fn() + Send + Sync + 'static,
) -> UnboundedSender<TrayCmd> {
    spawn_backend(
        Events { tx: events, wake: Some(Arc::new(wake)) },
        Bus::Private(Some(socket), observe_typed_pixmaps),
    )
}

/// The live lightweight bar can paint raw pixmaps, but cannot load theme
/// images. Prefer actual supplied raster bytes, including when a name is also
/// present, instead of evicting them in favor of a renderer-only Path.
pub fn spawn_private_pixmaps(
    events: UnboundedSender<TrayEvent>,
    socket: std::os::unix::net::UnixStream,
    wake: impl Fn() + Send + Sync + 'static,
) -> UnboundedSender<TrayCmd> {
    spawn_backend(
        Events { tx: events, wake: Some(Arc::new(wake)) },
        Bus::PrivatePixmaps(Some(socket)),
    )
}

#[derive(Clone)]
struct Events {
    tx: UnboundedSender<TrayEvent>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl From<UnboundedSender<TrayEvent>> for Events {
    fn from(tx: UnboundedSender<TrayEvent>) -> Self {
        Self { tx, wake: None }
    }
}

impl Events {
    fn is_closed(&self) -> bool { self.tx.is_closed() }
    fn publish(&self, event: TrayEvent) {
        if self.tx.unbounded_send(event).is_ok()
            && let Some(wake) = &self.wake
        {
            wake();
        }
    }
}

enum Bus {
    Session,
    Private(Option<std::os::unix::net::UnixStream>, bool),
    PrivatePixmaps(Option<std::os::unix::net::UnixStream>),
}

fn spawn_backend(events: Events, bus: Bus) -> UnboundedSender<TrayCmd> {
    let (tx, rx) = unbounded();
    // Keeps a panic in the worker from taking the daemon down in unwind builds (debug, tests).
    // Release builds use `panic = "abort"` (workspace profile), where nothing can catch it.
    let _ = std::thread::Builder::new()
        .name("tray".into())
        .spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                futures::executor::block_on(run(events, rx, bus));
            }));
            if outcome.is_err() {
                eprintln!("start-menu: tray backend stopped after a panic");
            }
        });
    tx
}

// ---------------------------------------------------------------------------------------------
// D-Bus names and tunables
// ---------------------------------------------------------------------------------------------

const WATCHER_NAME: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const WATCHER_IFACE: &str = "org.kde.StatusNotifierWatcher";
/// Some watcher implementations publish `StatusNotifierItemRegistered` under the
/// freedesktop name; listening for both costs one match rule.
const WATCHER_IFACE_FALLBACK: &str = "org.freedesktop.StatusNotifierWatcher";

const SNI_IFACE: &str = "org.kde.StatusNotifierItem";
const SNI_IFACE_FALLBACK: &str = "org.freedesktop.StatusNotifierItem";
const MENU_IFACE: &str = "com.canonical.dbusmenu";

const DBUS_NAME: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";

/// How long an item read may take before it is abandoned (keeps the old snapshot).
const READ_TIMEOUT: Duration = Duration::from_secs(2);
/// Menu calls are bounded too: a hung application must not wedge the worker.
const MENU_TIMEOUT: Duration = Duration::from_secs(2);
/// Activate/SecondaryActivate/Scroll share this budget.
const ACTION_TIMEOUT: Duration = Duration::from_secs(2);
/// Watcher (re-)registration must fail fast while the watcher is absent.
const WATCHER_TIMEOUT: Duration = Duration::from_secs(2);
/// Retry cadence when the session bus or the watcher is missing.
const RETRY_DELAY: Duration = Duration::from_secs(3);
/// Re-read an item at most once per this window, to coalesce signal bursts.
const COALESCE: Duration = Duration::from_millis(50);
/// A failed or timed-out read is retried after this delay (and again after each failure).
/// Healthy items never set this, so the timer only exists while something is actually broken.
const READ_RETRY: Duration = Duration::from_secs(10);
/// Reject absurd IconPixmap dimensions before converting/copying them.
const MAX_PIXMAP_SIDE: u32 = 1024;
/// A malicious or buggy GetLayout(-1) reply must not overflow the stack.
const MAX_MENU_DEPTH: usize = 32;
/// Overall node budget for one GetLayout reply (hidden nodes included).
const MAX_MENU_NODES: usize = 512;
/// Maximum children of a single menu node.
const MAX_MENU_CHILDREN: usize = 128;
/// Maximum stored menu label length in bytes (truncated on a char boundary).
const MAX_MENU_LABEL_BYTES: usize = 512;
/// Bounds for the icon lookup cache: item-controlled icon names and theme paths must not
/// make it grow without limit.
const MAX_ICON_CACHE_ENTRIES: usize = 256;
const MAX_ICON_CACHE_NAME_BYTES: usize = 512;
const MAX_ICON_CACHE_THEME_PATH_BYTES: usize = 2048;

// ---------------------------------------------------------------------------------------------
// Public worker
// ---------------------------------------------------------------------------------------------

type ReadFuture = LocalBoxFuture<'static, ReadOutcome>;
type JobFuture = LocalBoxFuture<'static, ()>;
/// All narrow match-rule subscriptions, merged into one stream.
type SignalStream = futures::stream::SelectAll<MessageStream>;

struct Backend {
    events: Events,
    bus: Bus,
    conn: Option<Connection>,
    signals: Option<SignalStream>,
    /// Unique bus name that currently owns `WATCHER_NAME`. Watcher signals from any other
    /// sender (for example a peer spoofing the watcher interface) are ignored.
    watcher_owner: Option<String>,
    host_name: String,
    /// Bumped on every (re)connect; stale read results are ignored.
    generation: u64,
    /// Registered service strings in watcher order.
    order: Vec<String>,
    /// Successfully read items, keyed by service string. Entries whose key is not in `order`
    /// are ignored (they can only be left over from a race with an unregister signal).
    entries: HashMap<String, Entry>,
    /// Request/open bookkeeping for DBusMenu menus.
    menus: MenuRequests,
    reads: FuturesUnordered<ReadFuture>,
    jobs: FuturesUnordered<JobFuture>,
    in_flight: HashSet<String>,
    last_read: HashMap<String, Instant>,
    /// Earliest time each key may be re-read (set while a read is in flight).
    pending: HashMap<String, Instant>,
    /// Keys whose last read failed and are retried at the stored time.
    retry_reads: HashMap<String, Instant>,
    retry_at: Option<Instant>,
    host_registered: bool,
    empty_announced: bool,
}

/// Internal item state: the public snapshot plus what commands need.
struct Entry {
    item: TrayItem,
    bus: String,
    path: String,
    owner: String,
    /// DBusMenu object path, only when the `Menu` property is present and not "/".
    menu: Option<String>,
}

struct ReadOutcome {
    key: String,
    generation: u64,
    kind: ReadKind,
}

enum ReadKind {
    Found(Box<Entry>),
    /// The bus name has no owner any more (the watcher will usually unregister it too).
    Gone,
    /// Timeout or a transient error: keep the previous snapshot.
    Failed,
}

enum Incoming {
    Cmd(Option<TrayCmd>),
    Signal(Option<Message>),
    Read(Option<ReadOutcome>),
    Job,
    /// A lagged/closed subscription error that must not tear the connection down.
    Skipped,
    Timer,
}

impl Backend {
    fn new(events: impl Into<Events>) -> Self {
        Self {
            events: events.into(),
            bus: Bus::Session,
            conn: None,
            signals: None,
            watcher_owner: None,
            host_name: format!("org.kde.StatusNotifierHost-{}-1", std::process::id()),
            generation: 0,
            order: Vec::new(),
            entries: HashMap::new(),
            menus: MenuRequests::new(),
            reads: FuturesUnordered::new(),
            jobs: FuturesUnordered::new(),
            in_flight: HashSet::new(),
            last_read: HashMap::new(),
            pending: HashMap::new(),
            retry_reads: HashMap::new(),
            retry_at: Some(Instant::now()),
            host_registered: false,
            empty_announced: false,
        }
    }

    fn emit(&mut self) {
        let items: Vec<TrayItem> = self
            .order
            .iter()
            .filter_map(|key| self.entries.get(key))
            .map(|entry| entry.item.clone())
            .collect();
        self.empty_announced = items.is_empty();
        self.trace_private(format_args!("emit items={}", items.len()));
        self.events.publish(TrayEvent::Items(items));
    }

    /// Send an empty snapshot once, without spamming while the bus/watcher stays missing.
    fn announce_empty(&mut self) {
        if !self.empty_announced {
            self.empty_announced = true;
            self.events.publish(TrayEvent::Items(Vec::new()));
        }
    }

    fn clear_items(&mut self) {
        self.order.clear();
        self.entries.clear();
        self.pending.clear();
        self.last_read.clear();
        self.retry_reads.clear();
        self.emit();
    }

    fn disconnect(&mut self) {
        self.generation += 1;
        self.conn = None;
        self.signals = None;
        self.watcher_owner = None;
        self.host_registered = false;
        self.reads.clear();
        self.in_flight.clear();
        self.pending.clear();
        self.last_read.clear();
        self.retry_reads.clear();
        self.menus.reset();
        self.retry_at = matches!(self.bus, Bus::Session).then(Instant::now);
        if self.order.is_empty() {
            self.announce_empty();
        } else {
            self.clear_items();
        }
    }

    fn retry_due(&mut self, now: Instant) -> bool {
        match self.retry_at {
            Some(at) if at <= now => {
                self.retry_at = None;
                true
            }
            _ => false,
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        // A re-read marker for an in-flight key is consumed by `handle_read`; scheduling a
        // timer for it would spin while the read is still running.
        let pending = self
            .pending
            .iter()
            .filter(|(key, _)| !self.in_flight.contains(*key))
            .map(|(_, at)| *at)
            .min();
        let retry = self.retry_reads.values().copied().min();
        [self.retry_at, pending, retry]
            .into_iter()
            .flatten()
            .min()
    }

    fn private(&self) -> bool {
        !matches!(self.bus, Bus::Session)
    }

    fn trace_private(&self, message: std::fmt::Arguments<'_>) {
        if matches!(self.bus, Bus::Private(..)) {
            eprintln!("sni-private {message}");
        }
    }

    async fn connect(&mut self) {
        self.trace_private(format_args!("handshake-start"));
        let source = async {
            match &mut self.bus {
                Bus::Session => Connection::session().await,
                Bus::Private(socket, _) | Bus::PrivatePixmaps(socket) => {
                    let stream = socket.take().ok_or_else(|| zbus::Error::Failure("private bus already closed".into()))?;
                    zbus::connection::Builder::async_io_unix_stream(stream)
                        .auth_mechanism(zbus::AuthMechanism::External).build().await
                }
            }
        };
        let conn = match with_timeout(Duration::from_secs(5), source).await {
            Some(Ok(conn)) => conn,
            failure => {
                self.trace_private(format_args!("handshake-failed {}", transport_failure(failure)));
                self.retry_at = (!self.private()).then(|| Instant::now() + RETRY_DELAY);
                self.announce_empty();
                return;
            }
        };
        self.trace_private(format_args!("handshake-ok unique={}", conn.unique_name().is_some()));
        let stream = match with_timeout(WATCHER_TIMEOUT, signal_stream(&conn)).await {
            Some(Ok(stream)) => stream,
            failure => {
                self.trace_private(format_args!("subscribe-failed {}", transport_failure(failure)));
                self.retry_at = (!self.private()).then(|| Instant::now() + RETRY_DELAY);
                self.announce_empty();
                return;
            }
        };
        self.trace_private(format_args!("subscribe-ok"));
        self.generation += 1;
        self.watcher_owner = fetch_watcher_owner(&conn).await;
        self.trace_private(format_args!("watcher-owner-present={}", self.watcher_owner.is_some()));
        self.conn = Some(conn);
        self.signals = Some(stream);
        self.host_registered = false;
        if self.private() {
            // The test fixture is already verified and ready. Do not rely on a
            // second scheduler/timer turn to register the one-shot private bus.
            self.register().await;
        } else {
            self.retry_at = Some(Instant::now());
        }
    }

    /// Request the host name (once per connection) and (re-)register with the watcher.
    async fn register(&mut self) {
        let Some(conn) = self.conn.clone() else {
            return;
        };

        // Refresh who owns the watcher name before trusting any further watcher signals.
        self.watcher_owner = fetch_watcher_owner(&conn).await;

        if !self.host_registered {
            // The name is per process id, so a failure means something is wrong with the bus;
            // retry on the next reconnect rather than spamming every few seconds.
            let reply = with_timeout(
                WATCHER_TIMEOUT,
                conn.request_name(self.host_name.as_str()),
            ).await;
            self.host_registered = reply.as_ref().is_some_and(|result| result.is_ok());
            if !self.host_registered {
                self.trace_private(format_args!("host-name-failed {}", transport_failure(reply)));
            }
        }

        match with_timeout(WATCHER_TIMEOUT, register_host(&conn, &self.host_name, self.private())).await {
            Some(Ok(keys)) => {
                self.trace_private(format_args!("watcher-register-ok keys={}", keys.len()));
                self.retry_at = None;
                self.sync_keys(keys);
            }
            failure => {
                self.trace_private(format_args!("watcher-register-failed {}", transport_failure(failure)));
                self.retry_at = (!self.private()).then(|| Instant::now() + RETRY_DELAY);
                if self.order.is_empty() {
                    self.announce_empty();
                } else {
                    // The watcher owns the registry; without it every item is gone.
                    self.clear_items();
                }
            }
        }
    }

    fn sync_keys(&mut self, keys: Vec<String>) {
        let mut seen = HashSet::new();
        let mut order = Vec::with_capacity(keys.len());
        for key in keys {
            if !key.is_empty() && seen.insert(key.clone()) {
                order.push(key);
            }
        }

        let visible_order_changed = self
            .order
            .iter()
            .filter(|key| self.entries.contains_key(*key))
            .ne(order.iter().filter(|key| self.entries.contains_key(*key)));
        let removed: Vec<String> = self
            .order
            .iter()
            .filter(|key| !seen.contains(*key))
            .cloned()
            .collect();
        self.order = order;
        for key in &removed {
            self.forget(key);
        }
        if visible_order_changed {
            self.emit();
        }

        let missing: Vec<String> = self
            .order
            .iter()
            .filter(|key| !self.entries.contains_key(*key))
            .cloned()
            .collect();
        for key in missing {
            self.request_read(&key);
        }
    }

    fn forget(&mut self, key: &str) {
        self.entries.remove(key);
        self.pending.remove(key);
        self.last_read.remove(key);
        self.retry_reads.remove(key);
    }

    fn add_key(&mut self, key: String) {
        if key.is_empty() {
            return;
        }
        if !self.order.iter().any(|known| known == &key) {
            self.order.push(key.clone());
        }
        if !self.entries.contains_key(&key) {
            self.request_read(&key);
        }
    }

    fn remove_key(&mut self, key: &str) {
        let known = self.order.iter().any(|known| known == key)
            || self.entries.contains_key(key)
            || self.pending.contains_key(key);
        if !known {
            return;
        }
        self.order.retain(|known| known != key);
        self.forget(key);
        self.emit();
    }

    fn request_read(&mut self, key: &str) {
        let now = Instant::now();
        let due = self
            .last_read
            .get(key)
            .map(|last| *last + COALESCE)
            .unwrap_or(now)
            .max(now);
        if due <= now && !self.in_flight.contains(key) {
            self.spawn_read(key);
        } else {
            // While a read is in flight this is only a marker: `next_deadline` ignores it and
            // `handle_read` starts the fresh read when the current one finishes.
            self.pending.insert(key.to_string(), due);
        }
    }

    fn spawn_read(&mut self, key: &str) {
        let Some(conn) = self.conn.clone() else {
            return;
        };
        if self.in_flight.contains(key) {
            self.pending
                .entry(key.to_string())
                .or_insert_with(Instant::now);
            return;
        }
        self.in_flight.insert(key.to_string());
        self.last_read.insert(key.to_string(), Instant::now());
        self.pending.remove(key);
        self.retry_reads.remove(key);
        let accepted_owner = self.entries.get(key).map(|entry| entry.owner.clone());
        let key = key.to_string();
        let generation = self.generation;
        self.reads
            .push(Box::pin({
                let pixmaps_only = matches!(self.bus, Bus::PrivatePixmaps(_));
                let observe_typed_pixmaps = matches!(self.bus, Bus::Private(_, true));
                async move {
                    read_item(conn, key, generation, pixmaps_only, accepted_owner, observe_typed_pixmaps).await
                }
            }));
    }

    /// Spawn everything whose coalescing window has passed.
    fn flush_pending(&mut self, now: Instant) {
        let due: Vec<String> = self
            .pending
            .iter()
            .filter(|(key, at)| **at <= now && !self.in_flight.contains(*key))
            .map(|(key, _)| key.clone())
            .collect();
        for key in due {
            if self.order.iter().any(|known| known == &key) {
                self.spawn_read(&key);
            } else {
                self.pending.remove(&key);
            }
        }
    }

    /// Retry items whose last read failed instead of leaving them missing until a signal.
    fn flush_retries(&mut self, now: Instant) {
        let due: Vec<String> = self
            .retry_reads
            .iter()
            .filter(|(_, at)| **at <= now)
            .map(|(key, _)| key.clone())
            .collect();
        for key in due {
            self.retry_reads.remove(&key);
            if self.order.iter().any(|known| known == &key) {
                self.request_read(&key);
            }
        }
    }

    fn handle_read(&mut self, outcome: ReadOutcome) {
        if matches!(outcome.kind, ReadKind::Failed | ReadKind::Gone) {
            self.trace_private(format_args!("item-read-unavailable key={}", outcome.key));
        }
        if outcome.generation != self.generation {
            return;
        }
        self.in_flight.remove(&outcome.key);
        match outcome.kind {
            ReadKind::Found(mut entry) => {
                self.retry_reads.remove(&outcome.key);
                if self.order.iter().any(|key| key == &outcome.key) {
                    if let Some(old) = self.entries.get(&outcome.key)
                        && let (TrayIcon::Pixmap(old), TrayIcon::Pixmap(new)) =
                            (&old.item.icon, &mut entry.item.icon)
                        && old == new
                    {
                        // The GPUI bar keeps its existing cache on equal updates. Keep
                        // the same allocation here too, not a byte-equal duplicate.
                        *new = Arc::clone(old);
                    }
                    self.entries.insert(outcome.key.clone(), *entry);
                    self.emit();
                }
            }
            ReadKind::Gone => {
                self.retry_reads.remove(&outcome.key);
                if self.entries.remove(&outcome.key).is_some() {
                    self.emit();
                }
            }
            ReadKind::Failed => {
                if matches!(self.bus, Bus::Session) && self.order.iter().any(|key| key == &outcome.key) {
                    self.retry_reads
                        .insert(outcome.key.clone(), Instant::now() + READ_RETRY);
                }
            }
        }
        if self.pending.contains_key(&outcome.key) {
            self.request_read(&outcome.key);
        }
    }

    /// A lagged signal subscription may have missed updates: re-register with the watcher and
    /// re-read every known item.
    fn resync(&mut self) {
        self.retry_at = Some(Instant::now());
        for key in self.order.clone() {
            self.request_read(&key);
        }
    }

    fn handle_signal(&mut self, msg: Message) {
        let header = msg.header();
        let (Some(interface), Some(member)) = (header.interface(), header.member()) else {
            return;
        };
        match (interface.as_str(), member.as_str()) {
            (DBUS_NAME, "NameOwnerChanged") => {
                if let Ok((name, _old, new)) = msg.body().deserialize::<(String, String, String)>() {
                    self.on_name_owner_changed(name, new);
                }
            }
            (WATCHER_IFACE | WATCHER_IFACE_FALLBACK, "StatusNotifierItemRegistered") => {
                if !is_watcher_owner(
                    header.sender().as_ref().map(|sender| sender.as_str()),
                    self.watcher_owner.as_deref(),
                ) {
                    return;
                }
                if let Ok(key) = msg.body().deserialize::<String>() {
                    self.add_key(key);
                }
            }
            (WATCHER_IFACE | WATCHER_IFACE_FALLBACK, "StatusNotifierItemUnregistered") => {
                if !is_watcher_owner(
                    header.sender().as_ref().map(|sender| sender.as_str()),
                    self.watcher_owner.as_deref(),
                ) {
                    return;
                }
                if let Ok(key) = msg.body().deserialize::<String>() {
                    self.remove_key(&key);
                }
            }
            (SNI_IFACE | SNI_IFACE_FALLBACK, member) if is_item_signal(member) => {
                // A signal is only trustworthy from an item we already know. An unknown
                // sender must not touch the icon cache or trigger reads.
                let Some(sender) = header.sender() else {
                    return;
                };
                if !is_known_item_sender(sender.as_str(), &self.entries) {
                    return;
                }
                if is_icon_signal(member) {
                    forget_cached_icons();
                }
                let path = header.path();
                // NewIcon refers to the object emitting it, not to every item sharing
                // the same D-Bus service. Other signals keep their old owner-wide
                // semantics; malformed/legacy paths fall back to the same behavior.
                let changed_path = if member == "NewIcon" { path.as_ref().map(|p| p.as_str()) } else { None };
                self.request_owner_reads(sender.as_str(), changed_path);
            }
            _ => {}
        }
    }

    fn on_name_owner_changed(&mut self, name: String, new_owner: String) {
        if name == WATCHER_NAME {
            if new_owner.is_empty() {
                self.watcher_owner = None;
                // The watcher restarts from an empty registry.
                self.retry_at = matches!(self.bus, Bus::Session).then(|| Instant::now() + RETRY_DELAY);
                if self.order.is_empty() {
                    self.announce_empty();
                } else {
                    self.clear_items();
                }
            } else {
                self.watcher_owner = Some(new_owner);
                self.retry_at = Some(Instant::now());
            }
            return;
        }

        let affected: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.bus == name || entry.owner == name)
            .map(|(key, _)| key.clone())
            .collect();
        if new_owner.is_empty() {
            for key in affected {
                self.remove_key(&key);
            }
        } else {
            for key in affected {
                self.request_read(&key);
            }
        }
    }

    fn request_owner_reads(&mut self, owner: &str, path: Option<&str>) {
        let matches_owner = |entry: &Entry| entry.owner == owner || entry.bus == owner;
        let mut keys: Vec<String> = path.map_or_else(Vec::new, |path| {
            self.entries.iter()
                .filter(|(_, entry)| matches_owner(entry) && entry.path == path)
                .map(|(key, _)| key.clone())
                .collect()
        });
        if keys.is_empty() {
            keys.extend(self.entries.iter().filter(|(_, entry)| matches_owner(entry))
                .map(|(key, _)| key.clone()));
        }
        for key in keys {
            self.request_read(&key);
        }
    }

    fn menu_target(&self, key: &str) -> Option<MenuTarget> {
        self.entries.get(key).and_then(|entry| {
            entry.menu.as_ref().map(|menu| MenuTarget {
                key: key.to_string(),
                bus: entry.bus.clone(),
                menu: menu.clone(),
            })
        })
    }

    fn spawn_menu_event(&mut self, conn: Connection, target: MenuTarget, id: i32, event: &'static str) {
        self.jobs.push(Box::pin(async move {
            let data = Value::new(0i32);
            let _ = with_timeout(
                ACTION_TIMEOUT,
                call(
                    &conn,
                    &target.bus,
                    &target.menu,
                    MENU_IFACE,
                    "Event",
                    &(id, event, data, 0u32),
                ),
            )
            .await;
        }));
    }

    fn handle_cmd(&mut self, cmd: TrayCmd) {
        match cmd {
            TrayCmd::Activate { request_id, key, x, y } => {
                let target = self.menu_target(&key);
                if !self.menus.begin(request_id, target.clone()) {
                    return;
                }
                self.spawn_activation(key, x, y, false, request_id, target);
            }
            TrayCmd::SecondaryActivate { request_id, key, x, y } => {
                let target = self.menu_target(&key);
                if !self.menus.begin(request_id, target.clone()) {
                    return;
                }
                self.spawn_activation(key, x, y, true, request_id, target);
            }
            TrayCmd::Scroll {
                key,
                delta,
                horizontal,
            } => {
                let Some(entry) = self.entries.get(&key) else {
                    return;
                };
                let Some(conn) = self.conn.clone() else {
                    return;
                };
                let bus = entry.bus.clone();
                let path = entry.path.clone();
                self.jobs.push(Box::pin(async move {
                    let orientation = if horizontal { "horizontal" } else { "vertical" };
                    let _ = with_timeout(
                        ACTION_TIMEOUT,
                        call_item(&conn, &bus, &path, "Scroll", &(delta, orientation)),
                    )
                    .await;
                }));
            }
            TrayCmd::OpenMenu { request_id, key } => {
                let target = self.menu_target(&key);
                if !self.menus.begin(request_id, target.clone()) {
                    return;
                }
                let Some(target) = target else {
                    self.events.publish(TrayEvent::Menu {
                        request_id,
                        key,
                        root: Some(empty_menu_root()),
                    });
                    return;
                };
                let Some(conn) = self.conn.clone() else {
                    self.events.publish(TrayEvent::Menu { request_id, key, root: None });
                    return;
                };
                let latest = self.menus.latest_handle();
                let events = self.events.clone();
                self.jobs.push(Box::pin(async move {
                    let root = load_menu(&conn, &target, request_id, &latest).await;
                    events.publish(TrayEvent::Menu { request_id, key, root });
                }));
            }
            TrayCmd::MenuClicked { request_id, key, id } => {
                let Some(target) = self.menus.clicked(request_id, &key) else {
                    return;
                };
                let Some(conn) = self.conn.clone() else {
                    return;
                };
                self.spawn_menu_event(conn, target, id, "clicked");
            }
            TrayCmd::MenuOpened { request_id, key } => {
                let Some(conn) = self.conn.clone() else {
                    return;
                };
                let Some(target) = self.menus.opened(request_id, &key) else {
                    return;
                };
                self.spawn_menu_event(conn, target, 0, "opened");
            }
            TrayCmd::MenuClosed { request_id, key } => {
                let Some(target) = self.menus.closed(request_id, &key) else {
                    return;
                };
                let Some(conn) = self.conn.clone() else {
                    return;
                };
                self.spawn_menu_event(conn, target, 0, "closed");
            }
        }
    }

    fn spawn_activation(
        &mut self,
        key: String,
        x: i32,
        y: i32,
        secondary: bool,
        request_id: u64,
        fallback: Option<MenuTarget>,
    ) {
        let (Some(entry), Some(conn)) = (self.entries.get(&key), self.conn.clone()) else {
            // The service may have been removed since the icon was drawn. Do not
            // leave the UI waiting for a popup that can no longer be delivered.
            self.events.publish(TrayEvent::Menu { request_id, key, root: None });
            return;
        };
        let bus = entry.bus.clone();
        let path = entry.path.clone();
        let latest = self.menus.latest_handle();
        let events = self.events.clone();
        self.jobs.push(Box::pin(async move {
            let method = if secondary { "SecondaryActivate" } else { "Activate" };
            let result = with_timeout(
                ACTION_TIMEOUT,
                call_item(&conn, &bus, &path, method, &(x, y)),
            )
            .await;
            // Many items only implement ContextMenu. Preserve their popup fallback
            // when activation fails. Either way, retire this exact UI request.
            let root = if !matches!(result, Some(Ok(_))) && let Some(target) = fallback {
                load_menu(&conn, &target, request_id, &latest).await
            } else {
                None
            };
            events.publish(TrayEvent::Menu { request_id, key, root });
        }));
    }
}

async fn run(events: Events, mut cmds: UnboundedReceiver<TrayCmd>, bus: Bus) {
    let mut backend = Backend::new(events);
    backend.bus = bus;

    loop {
        // The UI dropped its snapshot channel: shut the worker (and its bus connection) down.
        if backend.events.is_closed() {
            break;
        }
        let now = Instant::now();
        if backend.conn.is_none() {
            if backend.retry_due(now) {
                backend.connect().await;
            }
        } else if backend.conn.as_ref().is_some_and(Connection::is_closed) {
            backend.disconnect();
        } else if backend.retry_due(now) {
            backend.register().await;
        }
        backend.flush_pending(Instant::now());
        backend.flush_retries(Instant::now());

        let deadline = backend.next_deadline();
        let incoming = next_incoming(
            &mut cmds,
            &mut backend.signals,
            &mut backend.reads,
            &mut backend.jobs,
            deadline,
        )
        .await;

        match incoming {
            // The UI dropped its command channel: nothing left to serve.
            Incoming::Cmd(None) => break,
            Incoming::Cmd(Some(cmd)) => backend.handle_cmd(cmd),
            Incoming::Signal(Some(msg)) => backend.handle_signal(msg),
            Incoming::Signal(None) => {
                // A match-rule stream only ends when the connection is gone.
                backend.disconnect();
            }
            Incoming::Read(Some(outcome)) => backend.handle_read(outcome),
            // A lagged subscription means we may have missed item updates.
            Incoming::Skipped => backend.resync(),
            Incoming::Read(None) | Incoming::Job | Incoming::Timer => {}
        }
    }
}

/// Poll the command channel, the signal streams, finished reads and jobs, and the next timer.
/// Implemented as a `FuturesUnordered` of boxed futures instead of `futures::select!` because
/// the crate builds without the `async-await` feature (the macro needs it).
async fn next_incoming(
    cmds: &mut UnboundedReceiver<TrayCmd>,
    signals: &mut Option<SignalStream>,
    reads: &mut FuturesUnordered<ReadFuture>,
    jobs: &mut FuturesUnordered<JobFuture>,
    deadline: Option<Instant>,
) -> Incoming {
    let mut set: FuturesUnordered<Pin<Box<dyn Future<Output = Incoming> + '_>>> =
        FuturesUnordered::new();

    set.push(Box::pin(async { Incoming::Cmd(cmds.next().await) }));
    set.push(Box::pin(async {
        match signals.as_mut() {
            Some(stream) => match stream.next().await {
                Some(Ok(message)) => Incoming::Signal(Some(message)),
                // A receive error (e.g. a lagged broadcast channel) is not a disconnect.
                Some(Err(_)) => Incoming::Skipped,
                None => Incoming::Signal(None),
            },
            None => futures::future::pending().await,
        }
    }));
    set.push(Box::pin(async {
        if reads.is_empty() {
            futures::future::pending().await
        } else {
            Incoming::Read(reads.next().await)
        }
    }));
    set.push(Box::pin(async {
        if jobs.is_empty() {
            futures::future::pending().await
        } else {
            jobs.next().await;
            Incoming::Job
        }
    }));
    set.push(Box::pin(async move {
        match deadline {
            Some(at) => {
                async_io::Timer::after(at.saturating_duration_since(Instant::now())).await;
                Incoming::Timer
            }
            None => futures::future::pending().await,
        }
    }));

    // Every source is `pending` at worst and the timer is always present when a deadline exists,
    // so `next` only returns `None` if the set were empty, which it is not.
    set.next().await.unwrap_or(Incoming::Timer)
}

// ---------------------------------------------------------------------------------------------
// D-Bus calls
// ---------------------------------------------------------------------------------------------

async fn call<B>(
    conn: &Connection,
    destination: &str,
    path: &str,
    interface: &str,
    method: &str,
    body: &B,
) -> zbus::Result<Message>
where
    B: serde::Serialize + DynamicType,
{
    conn.call_method(Some(destination), path, Some(interface), method, body)
        .await
}

/// Try the KDE interface first, then the legacy freedesktop one.
async fn call_item<B>(
    conn: &Connection,
    bus: &str,
    path: &str,
    method: &str,
    body: &B,
) -> zbus::Result<Message>
where
    B: serde::Serialize + DynamicType,
{
    match call(conn, bus, path, SNI_IFACE, method, body).await {
        Ok(reply) => Ok(reply),
        Err(_) => call(conn, bus, path, SNI_IFACE_FALLBACK, method, body).await,
    }
}

/// The exact signals the worker needs. Anything broader wakes the thread for every signal on
/// the session bus (MPRIS updates, notifications, …), which is unacceptable for a bar daemon.
fn signal_match_rules() -> zbus::Result<Vec<MatchRule<'static>>> {
    let mut rules = Vec::with_capacity(7);
    let signal = || MatchRule::builder().msg_type(MessageType::Signal);

    for interface in [SNI_IFACE, SNI_IFACE_FALLBACK] {
        rules.push(signal().interface(interface)?.build());
    }
    for interface in [WATCHER_IFACE, WATCHER_IFACE_FALLBACK] {
        for member in [
            "StatusNotifierItemRegistered",
            "StatusNotifierItemUnregistered",
        ] {
            rules.push(signal().interface(interface)?.member(member)?.build());
        }
    }
    // No arg0 filter: item bus names are arbitrary (unique names included), so the watcher
    // name alone would lose item owner tracking. This still only fires on name changes.
    rules.push(
        signal()
            .sender(DBUS_NAME)?
            .interface(DBUS_NAME)?
            .member("NameOwnerChanged")?
            .build(),
    );
    Ok(rules)
}

/// One stream per narrow rule, merged. `MessageStream` cannot carry several rules at once.
async fn signal_stream(conn: &Connection) -> zbus::Result<SignalStream> {
    let mut streams = Vec::new();
    for rule in signal_match_rules()? {
        streams.push(MessageStream::for_match_rule(rule, conn, Some(128)).await?);
    }
    Ok(futures::stream::select_all(streams))
}

fn is_item_signal(member: &str) -> bool {
    matches!(
        member,
        "NewIcon"
            | "NewAttentionIcon"
            | "NewOverlayIcon"
            | "NewStatus"
            | "NewTitle"
            | "NewToolTip"
            | "NewMenu"
            // Some ayatana/Electron apps only announce theme path changes.
            | "NewIconThemePath"
    )
}

/// Signals that can change what an icon name resolves to. A name may be announced before the
/// app writes its file, and `IconThemePath` may point elsewhere afterwards, so cached misses
/// (and stale paths) must not outlive these. `NewToolTip` and the other frequent re-read
/// signals deliberately keep the cache: they are the reason it exists.
fn is_icon_signal(member: &str) -> bool {
    matches!(member, "NewIcon" | "NewAttentionIcon" | "NewIconThemePath")
}

/// Watcher signals are trusted only from the connection that currently owns the watcher
/// name. While the owner is unknown, watcher signals are ignored; state is recovered through
/// registration and `GetAll`.
fn is_watcher_owner(sender: Option<&str>, watcher_owner: Option<&str>) -> bool {
    matches!((sender, watcher_owner), (Some(sender), Some(owner)) if sender == owner)
}

/// A tray item signal is trusted only when its sender is the owner (or bus name) of an
/// already known entry.
fn is_known_item_sender(sender: &str, entries: &HashMap<String, Entry>) -> bool {
    entries
        .values()
        .any(|entry| entry.owner == sender || entry.bus == sender)
}

async fn register_host(conn: &Connection, host: &str, private: bool) -> zbus::Result<Vec<String>> {
    call(
        conn,
        WATCHER_NAME,
        WATCHER_PATH,
        WATCHER_IFACE,
        "RegisterStatusNotifierHost",
        &(host,),
    )
    .await?;

    let reply = call(
        conn,
        WATCHER_NAME,
        WATCHER_PATH,
        PROPERTIES_IFACE,
        "GetAll",
        &(WATCHER_IFACE,),
    )
    .await?;
    let properties: HashMap<String, OwnedValue> = reply.body().deserialize()?;
    let keys = properties
        .get("RegisteredStatusNotifierItems")
        .and_then(|value| value.try_clone().ok())
        .and_then(|value| Vec::<String>::try_from(value).ok());
    if private && keys.is_none() {
        return Err(zbus::Error::Failure("watcher GetAll missing or malformed RegisteredStatusNotifierItems".into()));
    }
    Ok(keys.unwrap_or_default())
}

async fn name_owner(conn: &Connection, bus: &str) -> zbus::Result<String> {
    let reply = call(
        conn,
        DBUS_NAME,
        DBUS_PATH,
        DBUS_NAME,
        "GetNameOwner",
        &(bus,),
    )
    .await?;
    reply.body().deserialize::<String>()
}

/// Current unique owner of the watcher name, or `None` when it is absent/unreachable.
async fn fetch_watcher_owner(conn: &Connection) -> Option<String> {
    match with_timeout(WATCHER_TIMEOUT, name_owner(conn, WATCHER_NAME)).await {
        Some(Ok(owner)) => Some(owner),
        _ => None,
    }
}

fn same_sni_wire_owner(accepted: Option<&str>, resolved: &str, sender: Option<&str>) -> bool {
    resolved.starts_with(':') && accepted == Some(resolved) && sender == Some(resolved)
}

async fn read_item(
    conn: Connection, key: String, generation: u64, pixmaps_only: bool,
    accepted_owner: Option<String>, observe_typed_pixmaps: bool,
) -> ReadOutcome {
    let read = async {
        let Some((bus, path)) = split_service(&key) else {
            return ReadKind::Gone;
        };
        // A well-known name without an owner is a stale registry entry.
        let owner = match name_owner(&conn, &bus).await {
            Ok(owner) => owner,
            Err(_) => return ReadKind::Gone,
        };
        for interface in [SNI_IFACE, SNI_IFACE_FALLBACK] {
            let Ok(reply) = get_all(&conn, &bus, &path, interface).await else {
                continue;
            };
            let header = reply.header();
            let stable = same_sni_wire_owner(
                accepted_owner.as_deref(),
                &owner,
                header.sender().map(|name| name.as_str()),
            );
            drop(header);
            if stable {
                let body = reply.body();
                // Borrow only for an accepted item still served by the
                // same unique owner. Wrong property shapes use the old
                // owned decoder on this same reply, with no second call.
                let Ok(properties) = read_properties(&body) else { continue };
                if observe_typed_pixmaps && (properties.regular.is_some() || properties.attention.is_some()) {
                    eprintln!("sni-private typed-pixmaps-body");
                }
                return ReadKind::Found(Box::new(entry_from_properties(
                    key.clone(), bus, path, owner, properties, pixmaps_only,
                )));
            }
            // Initial and replaced owners use the old owned decoding and
            // construction: release the wire message before icon conversion.
            let properties = reply.body().deserialize::<HashMap<String, OwnedValue>>();
            drop(reply);
            let Ok(other) = properties else { continue };
            if observe_typed_pixmaps && (other.contains_key("IconPixmap") || other.contains_key("AttentionIconPixmap")) {
                eprintln!("sni-private legacy-pixmaps-body");
            }
            return ReadKind::Found(Box::new(entry_from_properties(
                key.clone(), bus, path, owner, Props { other, ..Default::default() }, pixmaps_only,
            )));
        }
        ReadKind::Failed
    };

    match with_timeout(READ_TIMEOUT, read).await {
        Some(kind) => ReadOutcome {
            key,
            generation,
            kind,
        },
        None => ReadOutcome {
            key,
            generation,
            kind: ReadKind::Failed,
        },
    }
}

async fn get_all(
    conn: &Connection,
    bus: &str,
    path: &str,
    interface: &str,
) -> zbus::Result<Message> {
    call(conn, bus, path, PROPERTIES_IFACE, "GetAll", &(interface,)).await
}

async fn load_menu(
    conn: &Connection,
    target: &MenuTarget,
    request_id: u64,
    latest: &Arc<AtomicU64>,
) -> Option<MenuNode> {
    if !MenuRequests::is_current(latest, request_id) {
        return None;
    }
    let request = async {
        // Failures here are not fatal: GetLayout often works anyway.
        let _ = call(conn, &target.bus, &target.menu, MENU_IFACE, "AboutToShow", &(0i32,)).await;
        if !MenuRequests::is_current(latest, request_id) {
            return None;
        }
        let properties: Vec<&str> = Vec::new();
        let reply = call(
            conn,
            &target.bus,
            &target.menu,
            MENU_IFACE,
            "GetLayout",
            &(0i32, -1i32, properties),
        )
        .await
        .ok()?;
        if !MenuRequests::is_current(latest, request_id) {
            return None;
        }
        let layout = reply.body().deserialize::<MenuLayoutWire>().ok()?;
        Some(parse_layout_wire(layout))
    };

    let root = with_timeout(MENU_TIMEOUT, request).await.flatten();
    MenuRequests::is_current(latest, request_id).then(|| root.unwrap_or_else(empty_menu_root))
}

fn transport_failure<T>(reply: Option<zbus::Result<T>>) -> String {
    match reply {
        Some(Ok(_)) => "none".into(),
        Some(Err(err)) => err.to_string(),
        None => "timeout".into(),
    }
}

async fn with_timeout<F>(duration: Duration, future: F) -> Option<F::Output>
where
    F: Future,
{
    let timer = async_io::Timer::after(duration);
    pin_mut!(future, timer);
    match select(future, timer).await {
        Either::Left((output, _)) => Some(output),
        Either::Right(_) => None,
    }
}

// ---------------------------------------------------------------------------------------------
// Service strings and icons
// ---------------------------------------------------------------------------------------------

/// Splits a watcher service string into `(bus name, object path)`.
///
/// `":1.107/StatusNotifierItem"` -> `(":1.107", "/StatusNotifierItem")`; a bare bus name means
/// the conventional `/StatusNotifierItem` path.
fn split_service(key: &str) -> Option<(String, String)> {
    let key = key.trim();
    if key.is_empty() {
        return None;
    }
    match key.split_once('/') {
        Some((bus, rest)) => {
            if bus.is_empty() {
                return None;
            }
            let path = if rest.is_empty() {
                "/".to_string()
            } else {
                format!("/{rest}")
            };
            Some((bus.to_string(), path))
        }
        None => Some((key.to_string(), "/StatusNotifierItem".to_string())),
    }
}

/// Removes GUI mnemonics: `_File` -> `File`, `a__b` -> `a_b`, a lone `_` disappears.
/// The result is bounded to `MAX_MENU_LABEL_BYTES`, cut on a char boundary, so a hostile
/// label cannot allocate or store an unbounded string.
fn strip_mnemonics(label: &str) -> String {
    let mut out = String::with_capacity(label.len().min(MAX_MENU_LABEL_BYTES));
    let mut chars = label.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '_' {
            if chars.peek() == Some(&'_') {
                chars.next();
                if out.len().saturating_add(1) <= MAX_MENU_LABEL_BYTES {
                    out.push('_');
                } else {
                    break;
                }
            }
        } else if out.len().saturating_add(ch.len_utf8()) <= MAX_MENU_LABEL_BYTES {
            out.push(ch);
        } else {
            break;
        }
    }
    out
}

/// Minimal HTML-to-text for tooltips: tags are dropped and the common entities decoded.
fn strip_html(text: &str) -> String {
    let mut unescaped = String::with_capacity(text.len());
    let mut in_tag = false;
    for ch in text.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => unescaped.push(ch),
            _ => {}
        }
    }
    unescaped
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .trim()
        .to_string()
}

fn tooltip_text(title: &str, description: &str) -> String {
    let title = strip_html(title);
    let description = strip_html(description);
    match (title.is_empty(), description.is_empty()) {
        (false, false) => format!("{title} — {description}"),
        (false, true) => title,
        (true, false) => description,
        (true, true) => String::new(),
    }
}

/// ARGB32 (network byte order) premultiplied -> straight BGRA, as expected by image loaders.
fn argb_to_bgra(mut bytes: Vec<u8>) -> Vec<u8> {
    for pixel in bytes.as_chunks_mut::<4>().0 {
        let [a, r, g, b] = *pixel;
        if a == 0 {
            *pixel = [0; 4];
        } else if a == 255 {
            *pixel = [b, g, r, a];
        } else {
            let alpha = u32::from(a);
            let straight = |channel: u8| -> u8 {
                ((u32::from(channel) * 255 + alpha / 2) / alpha).min(255) as u8
            };
            *pixel = [straight(b), straight(g), straight(r), a];
        }
    }
    bytes
}

type PixmapData = (i32, i32, Vec<u8>);
type ToolTipData = (String, Vec<PixmapData>, String, String);

fn valid_pixmap<T: AsRef<[u8]>>((width, height, data): &(i32, i32, T)) -> bool {
    let (Ok(width), Ok(height)) = (u32::try_from(*width), u32::try_from(*height)) else {
        return false;
    };
    if width == 0 || height == 0 || width > MAX_PIXMAP_SIDE || height > MAX_PIXMAP_SIDE {
        return false;
    }
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        == Some(data.as_ref().len())
}

/// The smallest pixmap at least 32 px wide, or the largest one if none is that big.
fn pixmap_index<T: AsRef<[u8]>>(pixmaps: &[(i32, i32, T)]) -> Option<usize> {
    let valid = || pixmaps.iter().enumerate().filter(|(_, pixmap)| valid_pixmap(pixmap));
    valid()
        .filter(|(_, pixmap)| pixmap.0 >= 32)
        .min_by_key(|(_, pixmap)| pixmap.0)
        .or_else(|| valid().max_by_key(|(_, pixmap)| pixmap.0))
        .map(|(index, _)| index)
}

fn choose_pixmap(mut pixmaps: Vec<PixmapData>) -> Option<ChosenPixmap> {
    let index = pixmap_index(&pixmaps)?;
    let (width, height, argb) = pixmaps.swap_remove(index);
    drop(pixmaps);
    Some((width as u32, height as u32, argb_to_bgra(argb)))
}

type ChosenPixmap = (u32, u32, Vec<u8>);

/// Searches an item's `IconThemePath` (usually a directory of PNGs shipped with the app).
fn find_in_theme_path(directory: &str, name: &str) -> Option<PathBuf> {
    let root = Path::new(directory);
    if !root.is_dir() {
        return None;
    }
    let wanted: Vec<String> = if name.ends_with(".png") || name.ends_with(".svg") {
        vec![name.to_string()]
    } else {
        vec![format!("{name}.png"), format!("{name}.svg")]
    };
    fn walk(directory: &Path, depth: u32, wanted: &[String]) -> Option<PathBuf> {
        if depth > 4 {
            return None;
        }
        let Ok(entries) = std::fs::read_dir(directory) else {
            return None;
        };
        let mut subdirs = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(file_name) = path.file_name().and_then(|name| name.to_str())
                && wanted.iter().any(|wanted| wanted == file_name)
                && path.is_file()
            {
                return Some(path);
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() || (kind.is_symlink() && path.is_dir()) {
                subdirs.push(path);
            }
        }
        subdirs
            .into_iter()
            .find_map(|subdir| walk(&subdir, depth + 1, wanted))
    }
    walk(root, 0, &wanted)
}

type IconKey = (String, Option<String>);

thread_local! {
    /// Item signals (a `NewToolTip` every few seconds here) re-read the whole item, and each
    /// read used to walk the icon theme and `IconThemePath` again. One entry per distinct
    /// `(icon name, IconThemePath)` for the lifetime of the tray worker thread, dropped on
    /// icon changes so a miss cannot outlive the file or theme it was looking for.
    static ICON_CACHE: RefCell<HashMap<IconKey, Option<PathBuf>>> = RefCell::new(HashMap::new());
}

fn forget_cached_icons() {
    ICON_CACHE.with(|cache| cache.borrow_mut().clear());
}

/// Pure memoization step, split out so the cache logic can be tested without the filesystem.
fn cached_icon(
    cache: &mut HashMap<IconKey, Option<PathBuf>>,
    name: &str,
    theme_path: Option<&str>,
    resolve: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    // Item-controlled strings outside these bounds are resolved every time instead of
    // being retained in the cache.
    let cacheable = name.len() <= MAX_ICON_CACHE_NAME_BYTES
        && theme_path.is_none_or(|path| path.len() <= MAX_ICON_CACHE_THEME_PATH_BYTES);
    if !cacheable {
        return resolve();
    }
    let key = (name.to_string(), theme_path.map(str::to_string));
    if let Some(path) = cache.get(&key) {
        return path.clone();
    }
    let path = resolve();
    if cache.len() >= MAX_ICON_CACHE_ENTRIES {
        cache.clear();
    }
    cache.insert(key, path.clone());
    path
}

fn resolve_icon_name(name: &str, theme_path: Option<&str>) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    ICON_CACHE.with(|cache| {
        cached_icon(&mut cache.borrow_mut(), name, theme_path, || {
            resolve_icon_name_uncached(name, theme_path)
        })
    })
}

fn resolve_icon_name_uncached(name: &str, theme_path: Option<&str>) -> Option<PathBuf> {
    let path = Path::new(name);
    if path.is_absolute() && path.is_file() {
        return Some(path.to_path_buf());
    }
    if let Some(directory) = theme_path.filter(|directory| !directory.is_empty())
        && let Some(found) = find_in_theme_path(directory, name)
    {
        return Some(found);
    }
    crate::icons::resolve(&[name]).remove(name)
}

fn build_icon(
    name: Option<&str>,
    theme_path: Option<&str>,
    pixmaps_only: bool,
    pixmap: impl FnOnce() -> Option<ChosenPixmap>,
) -> TrayIcon {
    if !pixmaps_only && let Some(path) = name.and_then(|name| resolve_icon_name(name, theme_path)) {
        return TrayIcon::Path(path);
    }
    if let Some((width, height, bgra)) = pixmap() {
        return TrayIcon::Pixmap(Arc::new(crate::TrayPixels::new(width, height, bgra)));
    }
    TrayIcon::None
}

fn parse_status(raw: Option<&str>) -> Status {
    match raw {
        Some("Active") => Status::Active,
        Some("NeedsAttention") => Status::NeedsAttention,
        _ => Status::Passive,
    }
}

fn entry_from_properties(
    key: String,
    bus: String,
    path: String,
    owner: String,
    mut properties: Props<'_>,
    pixmaps_only: bool,
) -> Entry {
    let id = properties.string("Id").unwrap_or_default();
    let title = properties.string("Title").unwrap_or_default();
    let tooltip = properties.tooltip();
    let status = parse_status(properties.string("Status").as_deref());
    let item_is_menu = properties.bool("ItemIsMenu").unwrap_or(false);
    let menu = properties
        .object_path("Menu")
        .filter(|path| !path.is_empty() && path != "/");
    let theme_path = properties.string("IconThemePath");

    let attention_name = properties.string("AttentionIconName");
    let icon = if status == Status::NeedsAttention {
        let icon = build_icon(
            attention_name.as_deref(),
            theme_path.as_deref(),
            pixmaps_only,
            || properties.chosen_pixmap("AttentionIconPixmap"),
        );
        if matches!(icon, TrayIcon::None) {
            regular_icon(&mut properties, theme_path.as_deref(), pixmaps_only)
        } else {
            icon
        }
    } else {
        regular_icon(&mut properties, theme_path.as_deref(), pixmaps_only)
    };

    Entry {
        item: TrayItem {
            key,
            id,
            title,
            tooltip,
            status,
            icon,
            has_menu: menu.is_some(),
            item_is_menu,
        },
        bus,
        path,
        owner,
        menu,
    }
}

fn regular_icon(properties: &mut Props<'_>, theme_path: Option<&str>, pixmaps_only: bool) -> TrayIcon {
    let name = properties.string("IconName");
    build_icon(name.as_deref(), theme_path, pixmaps_only, || properties.chosen_pixmap("IconPixmap"))
}

/// Byte arrays returned by the library's D-Bus ay decoder, not a wire parser.
struct PixmapBytes<'a>(&'a [u8]);

impl AsRef<[u8]> for PixmapBytes<'_> {
    fn as_ref(&self) -> &[u8] { self.0 }
}

impl Type for PixmapBytes<'_> {
    const SIGNATURE: &'static Signature = <Vec<u8> as Type>::SIGNATURE;
}

impl<'de> Deserialize<'de> for PixmapBytes<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Borrow;
        impl<'de> Visitor<'de> for Borrow {
            type Value = PixmapBytes<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("borrowed D-Bus ay")
            }
            fn visit_borrowed_bytes<E: de::Error>(self, bytes: &'de [u8]) -> Result<Self::Value, E> {
                Ok(PixmapBytes(bytes))
            }
        }
        d.deserialize_bytes(Borrow)
    }
}

type BorrowedPixmaps<'a> = Vec<(i32, i32, PixmapBytes<'a>)>;

#[derive(Default)]
struct Props<'a> {
    other: HashMap<String, OwnedValue>,
    regular: Option<BorrowedPixmaps<'a>>,
    attention: Option<BorrowedPixmaps<'a>>,
}

impl Type for Props<'_> {
    const SIGNATURE: &'static Signature = <HashMap<String, OwnedValue> as Type>::SIGNATURE;
}

impl<'de> Deserialize<'de> for Props<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Fields;
        impl<'de> Visitor<'de> for Fields {
            type Value = Props<'de>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("SNI property dictionary")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Self::Value, A::Error> {
                let mut out = Props::default();
                while let Some(key) = a.next_key::<String>()? {
                    let slot = match key.as_str() {
                        "IconPixmap" => &mut out.regular,
                        "AttentionIconPixmap" => &mut out.attention,
                        _ => {
                            out.other.insert(key, a.next_value()?);
                            continue;
                        }
                    };
                    *slot = Some(a.next_value::<DeserializeValue<'de, BorrowedPixmaps<'de>>>()?.0);
                }
                Ok(out)
            }
        }
        d.deserialize_map(Fields)
    }
}

fn read_properties(body: &zbus::message::Body) -> zbus::Result<Props<'_>> {
    body.deserialize::<Props<'_>>().or_else(|_| {
        body.deserialize::<HashMap<String, OwnedValue>>()
            .map(|other| Props { other, ..Default::default() })
    })
}

impl Props<'_> {
    fn take(&mut self, name: &str) -> Option<OwnedValue> {
        self.other.remove(name)
    }

    fn string(&mut self, name: &str) -> Option<String> {
        self.take(name)
            .and_then(|value| String::try_from(value).ok())
            .filter(|value| !value.is_empty())
    }

    fn bool(&mut self, name: &str) -> Option<bool> {
        self.take(name).and_then(|value| bool::try_from(value).ok())
    }

    fn object_path(&mut self, name: &str) -> Option<String> {
        match Value::from(self.take(name)?) {
            Value::ObjectPath(path) => Some(path.to_string()),
            Value::Str(text) => Some(text.to_string()),
            _ => None,
        }
    }

    fn chosen_pixmap(&mut self, name: &str) -> Option<ChosenPixmap> {
        let typed = match name {
            "IconPixmap" => self.regular.take(),
            "AttentionIconPixmap" => self.attention.take(),
            _ => None,
        };
        if let Some(typed) = typed {
            let (w, h, bytes) = &typed[pixmap_index(&typed)?];
            return Some((*w as u32, *h as u32, argb_to_bgra(bytes.as_ref().to_vec())));
        }
        choose_pixmap(Vec::<PixmapData>::try_from(self.take(name)?).ok()?)
    }

    fn tooltip(&mut self) -> String {
        let Some(value) = self.take("ToolTip") else {
            return String::new();
        };
        match ToolTipData::try_from(value) {
            Ok((_name, _pixmaps, title, description)) => tooltip_text(&title, &description),
            Err(_) => String::new(),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// DBusMenu layout
// ---------------------------------------------------------------------------------------------

fn empty_menu_root() -> MenuNode {
    MenuNode {
        id: 0,
        label: String::new(),
        enabled: true,
        visible: true,
        separator: false,
        toggle: None,
        icon: TrayIcon::None,
        children: Vec::new(),
    }
}

/// A `GetLayout` reply is `(u32 revision, (i32 id, a{sv} props, av children))`.
#[derive(serde::Deserialize, zbus::zvariant::Type)]
struct MenuLayoutWire(u32, MenuNodeWire);

/// One `(ia{sv}av)` entry. Every child in the `av` is a variant holding the same struct.
#[derive(serde::Deserialize, zbus::zvariant::Type)]
struct MenuNodeWire(i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

type MenuNodeTuple = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

fn as_string(value: &Value<'_>) -> Option<String> {
    match value {
        Value::Value(inner) => as_string(inner),
        Value::Str(text) => Some(text.to_string()),
        Value::ObjectPath(path) => Some(path.to_string()),
        _ => None,
    }
}

fn as_bool(value: &Value<'_>) -> Option<bool> {
    match value {
        Value::Value(inner) => as_bool(inner),
        Value::Bool(flag) => Some(*flag),
        // Some toolkits send integers where the spec says boolean.
        Value::I32(number) => Some(*number != 0),
        Value::U32(number) => Some(*number != 0),
        Value::I64(number) => Some(*number != 0),
        Value::U64(number) => Some(*number != 0),
        Value::U8(number) => Some(*number != 0),
        _ => None,
    }
}

fn as_i32(value: &Value<'_>) -> Option<i32> {
    match value {
        Value::Value(inner) => as_i32(inner),
        Value::I32(number) => Some(*number),
        Value::U32(number) => i32::try_from(*number).ok(),
        Value::I64(number) => i32::try_from(*number).ok(),
        Value::U64(number) => i32::try_from(*number).ok(),
        Value::I16(number) => Some(i32::from(*number)),
        Value::U16(number) => Some(i32::from(*number)),
        Value::U8(number) => Some(i32::from(*number)),
        _ => None,
    }
}

fn prop<'a>(props: &'a HashMap<String, OwnedValue>, name: &str) -> Option<&'a Value<'static>> {
    props.get(name).map(|value| &**value)
}

fn parse_layout_wire(MenuLayoutWire(_revision, node): MenuLayoutWire) -> MenuNode {
    let MenuNodeWire(id, props, children) = node;
    parse_layout_parts(id, &props, children, 0)
}

/// Each `av` entry is a variant, so it must be unwrapped before the tuple conversion.
fn parse_layout_child(child: OwnedValue) -> Option<MenuNodeTuple> {
    match Value::from(child) {
        Value::Value(inner) => MenuNodeTuple::try_from(*inner).ok(),
        Value::Structure(structure) => MenuNodeTuple::try_from(structure).ok(),
        _ => None,
    }
}

/// Node budget shared by the whole tree of one GetLayout reply.
struct MenuBudget {
    nodes: usize,
    exceeded: bool,
}

impl MenuBudget {
    fn new() -> Self {
        Self {
            nodes: 0,
            exceeded: false,
        }
    }

    /// Reserve one node; returns false once the overall node budget is used up.
    fn take_node(&mut self) -> bool {
        self.nodes += 1;
        if self.nodes > MAX_MENU_NODES {
            self.exceeded = true;
            false
        } else {
            true
        }
    }

    fn fail(&mut self) {
        self.exceeded = true;
    }
}

/// Parse one menu tree. If the reply exceeds the node/children budget, the whole tree is
/// rejected as an empty root instead of producing a partial oversized menu.
fn parse_layout_parts(
    id: i32,
    props: &HashMap<String, OwnedValue>,
    children: Vec<OwnedValue>,
    depth: usize,
) -> MenuNode {
    let mut budget = MenuBudget::new();
    let root = parse_layout_parts_inner(id, props, children, depth, &mut budget);
    if budget.exceeded {
        empty_menu_root()
    } else {
        root
    }
}

fn parse_layout_parts_inner(
    id: i32,
    props: &HashMap<String, OwnedValue>,
    children: Vec<OwnedValue>,
    depth: usize,
    budget: &mut MenuBudget,
) -> MenuNode {
    if !budget.take_node() {
        return empty_menu_root();
    }
    if children.len() > MAX_MENU_CHILDREN {
        budget.fail();
        return empty_menu_root();
    }

    let mut node = empty_menu_root();
    node.id = id;

    if let Some(label) = prop(props, "label").and_then(as_string) {
        node.label = strip_mnemonics(&label);
    }
    if let Some(enabled) = prop(props, "enabled").and_then(as_bool) {
        node.enabled = enabled;
    }
    if let Some(visible) = prop(props, "visible").and_then(as_bool) {
        node.visible = visible;
    }
    node.separator = prop(props, "type").and_then(as_string).as_deref() == Some("separator");

    let toggle = match prop(props, "toggle-type").and_then(as_string).as_deref() {
        Some("checkmark") => Some(ToggleKind::Checkmark),
        Some("radio") => Some(ToggleKind::Radio),
        _ => None,
    };
    if let Some(kind) = toggle {
        let checked = prop(props, "toggle-state").and_then(as_i32) == Some(1);
        node.toggle = Some((kind, checked));
    }

    // Only a resolvable icon-name is used; icon-data is deliberately ignored.
    if let Some(name) = prop(props, "icon-name").and_then(as_string) {
        node.icon = resolve_icon_name(&name, None)
            .map(TrayIcon::Path)
            .unwrap_or(TrayIcon::None);
    }

    if depth < MAX_MENU_DEPTH && !budget.exceeded {
        for child in children {
            if budget.exceeded {
                break;
            }
            if let Some((id, props, children)) = parse_layout_child(child) {
                node.children.push(parse_layout_parts_inner(
                    id,
                    &props,
                    children,
                    depth + 1,
                    budget,
                ));
            }
        }
    }

    node
}

// ---------------------------------------------------------------------------------------------
// Unit tests (pure helpers only; the live check is `cargo run -- tray-dump`)
// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_previously_accepted_matching_unique_sender_takes_the_borrowed_route() {
        assert!(same_sni_wire_owner(Some(":1.3"), ":1.3", Some(":1.3")));
        assert!(!same_sni_wire_owner(None, ":1.3", Some(":1.3")));
        assert!(!same_sni_wire_owner(Some(":1.3"), ":1.4", Some(":1.4")));
        assert!(!same_sni_wire_owner(Some(":1.3"), ":1.3", Some(":1.4")));
        assert!(!same_sni_wire_owner(Some(":1.3"), ":1.3", None));
        assert!(!same_sni_wire_owner(Some("test.Item"), "test.Item", Some("test.Item")));
    }

    #[test]
    fn uses_narrow_match_rules() {
        let rules: Vec<String> = signal_match_rules()
            .expect("static match rules")
            .iter()
            .map(ToString::to_string)
            .collect();
        for expected in [
            "type='signal',interface='org.kde.StatusNotifierItem'",
            "type='signal',interface='org.freedesktop.StatusNotifierItem'",
            "type='signal',interface='org.kde.StatusNotifierWatcher',member='StatusNotifierItemRegistered'",
            "type='signal',interface='org.kde.StatusNotifierWatcher',member='StatusNotifierItemUnregistered'",
            "type='signal',interface='org.freedesktop.StatusNotifierWatcher',member='StatusNotifierItemRegistered'",
            "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged'",
        ] {
            assert!(rules.iter().any(|rule| rule == expected), "missing rule {expected}");
        }
        // The old catch-all rule must not come back: it wakes the thread for every bus signal.
        assert!(!rules.iter().any(|rule| rule == "type='signal'"));
    }

    #[test]
    fn splits_service_strings() {
        assert_eq!(
            split_service(":1.107/StatusNotifierItem"),
            Some((":1.107".into(), "/StatusNotifierItem".into()))
        );
        assert_eq!(
            split_service("org.kde.StatusNotifierItem-1291390-1/StatusNotifierItem"),
            Some((
                "org.kde.StatusNotifierItem-1291390-1".into(),
                "/StatusNotifierItem".into()
            ))
        );
        assert_eq!(
            split_service(":1.42/org/ayatana/NotificationItem/menu"),
            Some((":1.42".into(), "/org/ayatana/NotificationItem/menu".into()))
        );
        assert_eq!(
            split_service("org.example.Tray"),
            Some(("org.example.Tray".into(), "/StatusNotifierItem".into()))
        );
        assert_eq!(split_service(""), None);
        assert_eq!(split_service("/StatusNotifierItem"), None);
    }

    #[test]
    fn strips_mnemonics() {
        assert_eq!(strip_mnemonics("_File"), "File");
        assert_eq!(strip_mnemonics("Save _as…"), "Save as…");
        assert_eq!(strip_mnemonics("a__b"), "a_b");
        assert_eq!(strip_mnemonics("__"), "_");
        assert_eq!(strip_mnemonics("plain"), "plain");
        assert_eq!(strip_mnemonics("_"), "");
    }

    #[test]
    fn strips_tooltip_html() {
        assert_eq!(strip_html("<b>Hello</b> &amp; <i>bye</i>"), "Hello & bye");
        assert_eq!(strip_html("Plain"), "Plain");
        assert_eq!(strip_html("a &lt;b&gt;"), "a <b>");
    }

    #[test]
    fn joins_tooltip_parts() {
        assert_eq!(tooltip_text("Title", "Desc"), "Title — Desc");
        assert_eq!(tooltip_text("Title", ""), "Title");
        assert_eq!(tooltip_text("", "Desc"), "Desc");
        assert_eq!(tooltip_text("", ""), "");
    }

    #[test]
    fn converts_argb_to_straight_bgra() {
        assert_eq!(argb_to_bgra(vec![255, 10, 20, 30]), vec![30, 20, 10, 255]);
        assert_eq!(argb_to_bgra(vec![0, 10, 20, 30]), vec![0, 0, 0, 0]);
        // Premultiplied half-transparent red/green/blue.
        assert_eq!(
            argb_to_bgra(vec![128, 64, 32, 16]),
            vec![32, 64, 128, 128]
        );
    }

    #[test]
    fn chooses_pixmap_by_size() {
        let pixmap = |width: i32, height: i32| {
            (
                width,
                height,
                vec![255u8; (width * height * 4) as usize],
            )
        };
        let (width, height, data) =
            choose_pixmap(vec![pixmap(16, 16), pixmap(24, 24), pixmap(22, 22)]).unwrap();
        assert_eq!((width, height, data.len()), (24, 24, 24 * 24 * 4));

        let (width, _, _) = choose_pixmap(vec![pixmap(16, 16), pixmap(64, 64)]).unwrap();
        assert_eq!(width, 64);

        // Invalid lengths are ignored rather than producing a corrupt pixmap.
        assert!(choose_pixmap(vec![(32, 32, vec![0; 10])]).is_none());
        assert!(choose_pixmap(vec![]).is_none());
    }

    #[test]
    fn rejects_oversized_pixmaps() {
        assert!(valid_pixmap(&(MAX_PIXMAP_SIDE as i32, 1, vec![0; 1024 * 4])));
        assert!(!valid_pixmap(&(
            MAX_PIXMAP_SIDE as i32 + 1,
            1,
            vec![0; 1025 * 4]
        )));
        assert!(!valid_pixmap(&(2048, 1, vec![0; 4])));
        assert!(!valid_pixmap(&(-1, 1, vec![0; 4])));
        assert!(!valid_pixmap(&(0, 1, vec![])));
        assert!(choose_pixmap(vec![(2048, 1, vec![0; 2048 * 4])]).is_none());
    }

    #[test]
    fn caches_icon_lookups() {
        let mut cache = HashMap::new();
        let lookups = std::cell::Cell::new(0);
        let mut lookup = |theme_path: Option<&str>| {
            cached_icon(&mut cache, "icon", theme_path, || {
                lookups.set(lookups.get() + 1);
                Some(PathBuf::from("/usr/share/icons/icon.png"))
            })
        };
        assert_eq!(
            lookup(None),
            Some(PathBuf::from("/usr/share/icons/icon.png"))
        );
        assert_eq!(
            lookup(None),
            Some(PathBuf::from("/usr/share/icons/icon.png"))
        );
        assert_eq!(lookups.get(), 1);

        // A different IconThemePath is a separate key, and caches its own miss/hit.
        assert_eq!(
            lookup(Some("/app/icons")),
            Some(PathBuf::from("/usr/share/icons/icon.png"))
        );
        assert_eq!(lookups.get(), 2);
        assert_eq!(
            lookup(Some("/app/icons")),
            Some(PathBuf::from("/usr/share/icons/icon.png"))
        );
        assert_eq!(lookups.get(), 2);
        drop(lookup);

        // A miss is cached too: absent icons are just as expensive to look up.
        let misses = std::cell::Cell::new(0);
        let miss = |cache: &mut HashMap<IconKey, Option<PathBuf>>| {
            cached_icon(cache, "missing", None, || {
                misses.set(misses.get() + 1);
                None
            })
        };
        assert_eq!(miss(&mut cache), None);
        assert_eq!(miss(&mut cache), None);
        assert_eq!(misses.get(), 1);
    }

    #[test]
    fn new_icon_refreshes_the_sender_object_or_falls_back_to_its_owner() {
        let (tx, _rx) = unbounded();
        let mut backend = Backend::new(tx);
        for (key, owner, path) in [("a", ":1.9", "/ItemA"), ("b", ":1.9", "/ItemB"),
            ("other", ":1.12", "/ItemA")] {
            let mut item = test_entry(key);
            item.owner = owner.into();
            item.bus = format!("org.test.Status.{key}");
            item.path = path.into();
            backend.entries.insert(key.into(), item);
            // Without a live connection immediate reads are intentionally skipped.
            // Mark reads in flight so the backend records the requested refreshes.
            backend.in_flight.insert(key.into());
        }
        let signal = |path, member| Message::signal(path, SNI_IFACE, member).unwrap()
            .sender(":1.9").unwrap().build(&()).unwrap();

        backend.handle_signal(signal("/ItemA", "NewIcon"));
        assert_eq!(backend.pending.keys().map(String::as_str).collect::<Vec<_>>(), ["a"]);
        backend.pending.clear();

        backend.handle_signal(signal("/Legacy", "NewIcon"));
        assert_eq!(backend.pending.len(), 2);
        assert!(backend.pending.contains_key("a"));
        assert!(backend.pending.contains_key("b"));
        assert!(!backend.pending.contains_key("other"));
        backend.pending.clear();

        for member in ["NewStatus", "NewAttentionIcon", "NewToolTip"] {
            backend.handle_signal(signal("/ItemA", member));
            assert_eq!(backend.pending.len(), 2, "{member}");
            assert!(!backend.pending.contains_key("other"), "{member}");
            backend.pending.clear();
        }
    }

    #[test]
    fn icon_signals_forget_cached_lookups() {
        assert!(is_icon_signal("NewIcon"));
        assert!(is_icon_signal("NewAttentionIcon"));
        assert!(is_icon_signal("NewIconThemePath"));
        // The signal that re-reads an item every few seconds must keep the negative cache.
        assert!(!is_icon_signal("NewToolTip"));

        let warm = || {
            ICON_CACHE.with(|cache| {
                cache
                    .borrow_mut()
                    .insert(("missing".to_string(), None), None);
            })
        };
        let (tx, _rx) = unbounded();
        let mut backend = Backend::new(tx);
        // The sender must be the owner of a known entry for its signal to be trusted.
        backend.entries.insert("k".into(), test_entry("k"));
        let signal = |member: &str| {
            Message::signal("/StatusNotifierItem", SNI_IFACE, member)
                .expect("static signal")
                .sender(":1.9")
                .expect("valid sender")
                .build(&(":1.9",))
                .expect("signal body")
        };

        warm();
        backend.handle_signal(signal("NewToolTip"));
        assert_eq!(ICON_CACHE.with(|cache| cache.borrow().len()), 1);

        for member in ["NewIcon", "NewAttentionIcon", "NewIconThemePath"] {
            warm();
            backend.handle_signal(signal(member));
            assert!(
                ICON_CACHE.with(|cache| cache.borrow().is_empty()),
                "{member} must forget cached lookups"
            );
        }
    }

    fn own(value: Value<'static>) -> OwnedValue {
        OwnedValue::try_from(value).expect("owned value")
    }

    fn props(entries: &[(&str, Value<'static>)]) -> HashMap<String, OwnedValue> {
        entries
            .iter()
            .map(|(key, value)| ((*key).to_string(), own(value.clone())))
            .collect()
    }

    /// A raw `(ia{sv}av)` structure; children are wrapped into variants by the array conversion.
    fn node_value(
        id: i32,
        properties: &HashMap<String, OwnedValue>,
        children: Vec<Value<'static>>,
    ) -> Value<'static> {
        Value::from((id, properties.clone(), children))
    }

    /// An `av` element: a variant holding the node structure.
    fn variant(value: Value<'static>) -> OwnedValue {
        own(Value::Value(Box::new(value)))
    }

    #[test]
    fn tracks_watcher_signals() {
        let (tx, _rx) = unbounded();
        let mut backend = Backend::new(tx);
        backend.watcher_owner = Some(":1.2".into());

        let watcher_signal = |interface: &str, member: &str, key: &str| {
            Message::signal(WATCHER_PATH, interface, member)
                .unwrap()
                .sender(":1.2")
                .unwrap()
                .build(&(key,))
                .unwrap()
        };

        // A peer other than the watcher owner cannot add or remove items.
        let spoofed = Message::signal(
            WATCHER_PATH,
            WATCHER_IFACE,
            "StatusNotifierItemRegistered",
        )
        .unwrap()
        .sender(":1.3")
        .unwrap()
        .build(&(":1.9/StatusNotifierItem",))
        .unwrap();
        backend.handle_signal(spoofed);
        assert!(backend.order.is_empty());

        // Without a known watcher owner nothing is accepted either.
        backend.watcher_owner = None;
        backend.handle_signal(watcher_signal(
            WATCHER_IFACE,
            "StatusNotifierItemRegistered",
            ":1.9/StatusNotifierItem",
        ));
        assert!(backend.order.is_empty());
        backend.watcher_owner = Some(":1.2".into());

        backend.handle_signal(watcher_signal(
            WATCHER_IFACE,
            "StatusNotifierItemRegistered",
            ":1.9/StatusNotifierItem",
        ));
        assert_eq!(backend.order, vec![":1.9/StatusNotifierItem"]);

        backend.handle_signal(watcher_signal(
            WATCHER_IFACE,
            "StatusNotifierItemUnregistered",
            ":1.9/StatusNotifierItem",
        ));
        assert!(backend.order.is_empty());

        // The freedesktop watcher interface name is accepted too.
        backend.handle_signal(watcher_signal(
            WATCHER_IFACE_FALLBACK,
            "StatusNotifierItemRegistered",
            ":1.10/StatusNotifierItem",
        ));
        assert_eq!(backend.order, vec![":1.10/StatusNotifierItem"]);

        // The watcher restarting drops the whole registry, forgets its owner and retries.
        let vanished = Message::signal(DBUS_PATH, DBUS_NAME, "NameOwnerChanged")
            .unwrap()
            .build(&(WATCHER_NAME, ":1.9", ""))
            .unwrap();
        backend.handle_signal(vanished);
        assert!(backend.order.is_empty());
        assert!(backend.watcher_owner.is_none());
        assert!(backend.retry_at.is_some());

        // A new watcher owner is picked up from NameOwnerChanged.
        let restarted = Message::signal(DBUS_PATH, DBUS_NAME, "NameOwnerChanged")
            .unwrap()
            .build(&(WATCHER_NAME, ":1.9", ":1.2"))
            .unwrap();
        backend.handle_signal(restarted);
        assert_eq!(backend.watcher_owner.as_deref(), Some(":1.2"));
    }

    fn test_entry(key: &str) -> Entry {
        Entry {
            item: TrayItem {
                key: key.to_string(),
                id: String::new(),
                title: String::new(),
                tooltip: String::new(),
                status: Status::Passive,
                icon: TrayIcon::None,
                has_menu: false,
                item_is_menu: false,
            },
            bus: ":1.9".into(),
            path: "/StatusNotifierItem".into(),
            owner: ":1.9".into(),
            menu: None,
        }
    }

    #[test]
    fn missing_activation_target_retires_the_exact_pending_request() {
        let (tx, mut rx) = unbounded();
        let mut backend = Backend::new(tx);
        backend.handle_cmd(TrayCmd::Activate { request_id: 7, key: "missing".into(), x: 0, y: 0 });
        assert!(matches!(rx.try_recv().unwrap(),
            TrayEvent::Menu { request_id: 7, key, root: None } if key == "missing"));
        backend.handle_cmd(TrayCmd::OpenMenu { request_id: 8, key: "missing".into() });
        assert!(matches!(rx.try_recv().unwrap(),
            TrayEvent::Menu { request_id: 8, key, root: Some(root) }
                if key == "missing" && root.children.is_empty()));
    }

    #[test]
    fn resync_publishes_reordered_cached_items() {
        let (tx, mut rx) = unbounded();
        let mut backend = Backend::new(tx);
        backend.order = vec!["a".into(), "b".into()];
        backend.entries.insert("a".into(), test_entry("a"));
        backend.entries.insert("b".into(), test_entry("b"));

        backend.sync_keys(vec!["b".into(), "a".into(), "b".into()]);
        let event = rx.try_recv().ok();
        let Some(TrayEvent::Items(items)) = event else { panic!("missing tray snapshot") };
        assert_eq!(
            items.iter().map(|item| item.key.as_str()).collect::<Vec<_>>(),
            ["b", "a"]
        );
    }

    #[test]
    fn reuses_equal_tray_pixel_sources_across_reads_but_not_reshapes() {
        let (tx, _rx) = unbounded();
        let mut backend = Backend::new(tx);
        backend.order = vec!["k".into()];
        let icon = |w, h| Arc::new(crate::TrayPixels::new(w, h, vec![255; 512 * 32 * 4]));
        let first = icon(512, 32);
        let same = icon(512, 32);
        let reshaped = icon(32, 512);
        assert!(!Arc::ptr_eq(&first, &same));
        for (incoming, expected) in [(first.clone(), &first), (same, &first), (reshaped.clone(), &reshaped)] {
            let mut entry = test_entry("k");
            entry.item.icon = TrayIcon::Pixmap(incoming);
            backend.handle_read(ReadOutcome {
                key: "k".into(), generation: 0, kind: ReadKind::Found(Box::new(entry)),
            });
            let TrayIcon::Pixmap(ref stored) = backend.entries["k"].item.icon else {
                panic!("expected tray pixmap")
            };
            assert!(Arc::ptr_eq(stored, expected));
        }
    }

    #[test]
    fn disconnected_private_bus_has_no_reconnect_timer() {
        let (tx, _rx) = unbounded();
        let mut backend = Backend::new(tx);
        backend.bus = Bus::Private(None, false);
        backend.disconnect();
        assert_eq!(backend.next_deadline(), None);
    }

    #[test]
    fn lightweight_icons_use_supplied_pixels_and_never_treat_a_name_as_pixels() {
        let named = Some("/proc/self/exe");
        assert!(matches!(build_icon(named, None, false, || None), TrayIcon::Path(_)));
        assert!(matches!(build_icon(named, None, true, || None), TrayIcon::None));
        let icon = build_icon(named, None, true, || choose_pixmap(vec![(1, 1, vec![255, 7, 8, 9])]));
        let TrayIcon::Pixmap(icon) = icon else { panic!("expected actual supplied pixmap"); };
        assert_eq!(icon.bgra().unwrap().as_ref(), [9, 8, 7, 255]);
    }

    #[test]
    fn private_reads_publish_known_items_without_scheduling_failed_retries() {
        let (tx, mut rx) = unbounded();
        let mut backend = Backend::new(tx);
        backend.bus = Bus::Private(None, false);
        backend.retry_at = None;
        backend.order = vec!["k".into()];

        backend.handle_read(ReadOutcome {
            key: "k".into(),
            generation: 0,
            kind: ReadKind::Found(Box::new(test_entry("k"))),
        });
        let Ok(TrayEvent::Items(items)) = rx.try_recv() else {
            panic!("successful private read must publish a snapshot");
        };
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].key, "k");

        backend.handle_read(ReadOutcome {
            key: "k".into(),
            generation: 0,
            kind: ReadKind::Failed,
        });
        assert!(backend.entries.contains_key("k"));
        assert!(!backend.retry_reads.contains_key("k"));
        assert_eq!(backend.next_deadline(), None);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn failed_reads_are_retried() {
        let (tx, _rx) = unbounded();
        let mut backend = Backend::new(tx);
        backend.retry_at = None;
        backend.order = vec!["k".into()];

        backend.handle_read(ReadOutcome {
            key: "k".into(),
            generation: 0,
            kind: ReadKind::Failed,
        });
        assert!(backend.retry_reads.contains_key("k"));
        assert!(backend.next_deadline().is_some());

        backend.handle_read(ReadOutcome {
            key: "k".into(),
            generation: 0,
            kind: ReadKind::Found(Box::new(test_entry("k"))),
        });
        assert!(!backend.retry_reads.contains_key("k"));
        assert!(backend.entries.contains_key("k"));
    }

    #[test]
    fn an_in_flight_read_does_not_schedule_timers() {
        let (tx, _rx) = unbounded();
        let mut backend = Backend::new(tx);
        backend.retry_at = None;
        backend.order = vec!["k".into()];
        backend.in_flight.insert("k".into());
        backend.last_read.insert("k".into(), Instant::now());
        // A signal arrived while the read is still running: only a marker is stored, and it
        // must not make the loop wake every iteration.
        backend.request_read("k");
        assert!(backend.pending.contains_key("k"));
        assert_eq!(backend.next_deadline(), None);

        // The marker is consumed when the read finishes; the re-read is scheduled in the
        // future instead of being due immediately.
        backend.handle_read(ReadOutcome {
            key: "k".into(),
            generation: 0,
            kind: ReadKind::Failed,
        });
        assert!(!backend.in_flight.contains("k"));
        assert!(backend.next_deadline().is_some_and(|at| at > Instant::now()));
    }

    #[test]
    fn caps_menu_depth() {
        let empty = HashMap::<String, OwnedValue>::new();
        let mut node = node_value(0, &empty, Vec::new());
        for _ in 0..MAX_MENU_DEPTH + 8 {
            node = node_value(0, &empty, vec![node]);
        }
        let root = parse_layout_parts(0, &empty, vec![own(Value::Value(Box::new(node)))], 0);

        let mut depth = 1;
        let mut current = &root;
        while let Some(child) = current.children.first() {
            depth += 1;
            current = child;
        }
        assert_eq!(depth, MAX_MENU_DEPTH + 1);
    }

    #[test]
    fn parses_menu_layout() {
        let separator = props(&[("type", Value::from("separator"))]);
        let checked = props(&[
            ("label", Value::from("_Checked")),
            ("toggle-type", Value::from("checkmark")),
            ("toggle-state", Value::from(1i32)),
        ]);
        let hidden = props(&[
            ("label", Value::from("Hidden")),
            ("enabled", Value::from(false)),
            ("visible", Value::from(false)),
        ]);
        let empty = HashMap::<String, OwnedValue>::new();

        // A nested submenu: id 2 -> id 3.
        let nested = node_value(3, &empty, Vec::new());
        let file_props = props(&[("label", Value::from("_File"))]);
        let submenu = node_value(2, &file_props, vec![nested]);

        let children = vec![
            variant(submenu),
            variant(node_value(4, &separator, Vec::new())),
            variant(node_value(5, &checked, Vec::new())),
            variant(node_value(6, &hidden, Vec::new())),
        ];
        let menu = parse_layout_parts(0, &props(&[]), children, 0);

        assert_eq!(menu.id, 0);
        assert_eq!(menu.children.len(), 4);

        assert_eq!(menu.children[0].id, 2);
        assert_eq!(menu.children[0].label, "File");
        assert_eq!(menu.children[0].children.len(), 1);
        assert_eq!(menu.children[0].children[0].id, 3);

        assert!(menu.children[1].separator);
        assert_eq!(menu.children[2].label, "Checked");
        assert_eq!(
            menu.children[2].toggle,
            Some((ToggleKind::Checkmark, true))
        );
        assert!(!menu.children[3].enabled);
        assert!(!menu.children[3].visible);
    }

    #[test]
    fn trusts_only_current_watcher_and_known_items() {
        assert!(is_watcher_owner(Some(":1.2"), Some(":1.2")));
        assert!(!is_watcher_owner(Some(":1.3"), Some(":1.2")));
        assert!(!is_watcher_owner(None, Some(":1.2")));
        assert!(!is_watcher_owner(Some(":1.2"), None));

        let mut entries = HashMap::new();
        let mut entry = test_entry("k");
        entry.bus = ":1.20".into();
        entry.owner = ":1.21".into();
        entries.insert("k".to_string(), entry);
        assert!(is_known_item_sender(":1.20", &entries));
        assert!(is_known_item_sender(":1.21", &entries));
        assert!(!is_known_item_sender(":1.22", &entries));
        assert!(!is_known_item_sender(WATCHER_NAME, &entries));
    }

    #[test]
    fn bounds_icon_cache_size_and_keys() {
        let mut cache = HashMap::new();
        for i in 0..MAX_ICON_CACHE_ENTRIES + 32 {
            let name = format!("icon-{i}");
            let path = cached_icon(&mut cache, &name, None, || {
                Some(PathBuf::from("/usr/share/icons/icon.png"))
            });
            assert!(path.is_some());
            assert!(cache.len() <= MAX_ICON_CACHE_ENTRIES);
        }

        let mut resolved = 0;
        let long_name = "n".repeat(MAX_ICON_CACHE_NAME_BYTES + 1);
        for _ in 0..2 {
            let path = cached_icon(&mut cache, &long_name, None, || {
                resolved += 1;
                Some(PathBuf::from("/tmp/long.png"))
            });
            assert_eq!(path, Some(PathBuf::from("/tmp/long.png")));
        }
        assert_eq!(resolved, 2, "oversized names must not be cached");

        let long_theme = "t".repeat(MAX_ICON_CACHE_THEME_PATH_BYTES + 1);
        let before = cache.len();
        for _ in 0..2 {
            let path = cached_icon(&mut cache, "icon", Some(&long_theme), || {
                resolved += 1;
                None
            });
            assert_eq!(path, None);
        }
        assert_eq!(resolved, 4, "oversized theme paths must not be cached");
        assert_eq!(cache.len(), before);
    }

    #[test]
    fn bounds_menu_layout_budget_and_labels() {
        let empty = HashMap::<String, OwnedValue>::new();

        // Long labels are truncated safely on a char boundary.
        let long = "é".repeat(MAX_MENU_LABEL_BYTES);
        let label_props = props(&[("label", Value::from(long))]);
        let node = parse_layout_parts(0, &label_props, Vec::new(), 0);
        assert!(node.label.len() <= MAX_MENU_LABEL_BYTES);
        assert!(!node.label.is_empty());
        assert!(node.label.chars().all(|ch| ch == 'é'));
        assert_eq!(node.label.len() % 'é'.len_utf8(), 0);

        // A tree over the overall node budget (hidden nodes included) is rejected as a
        // whole instead of returning a partial huge menu.
        let hidden = props(&[("visible", Value::from(false))]);
        let branch_children: Vec<Value<'static>> = (0..100)
            .map(|_| node_value(9, &hidden, Vec::new()))
            .collect();
        let branches: Vec<OwnedValue> = (0..6)
            .map(|_| variant(node_value(8, &empty, branch_children.clone())))
            .collect();
        let root_props = props(&[("label", Value::from("Root"))]);
        let root = parse_layout_wire(MenuLayoutWire(0, MenuNodeWire(0, root_props, branches)));
        assert!(root.children.is_empty());
        assert!(root.label.is_empty());
        assert_eq!(root.id, 0);

        // One node with too many children is rejected too.
        let many: Vec<OwnedValue> = (0..MAX_MENU_CHILDREN + 1)
            .map(|_| variant(node_value(9, &empty, Vec::new())))
            .collect();
        let root = parse_layout_parts(
            0,
            &props(&[("label", Value::from("Root"))]),
            many,
            0,
        );
        assert!(root.children.is_empty());
        assert!(root.label.is_empty());
    }

    #[test]
    fn accepts_only_latest_menu_reply_and_opened_instance() {
        let target = |key: &str, menu: &str| MenuTarget {
            key: key.to_string(),
            bus: ":1.9".into(),
            menu: menu.to_string(),
        };
        let mut menus = MenuRequests::new();

        // Request 1 starts; request 2 supersedes it before any reply is accepted.
        assert!(menus.begin(1, Some(target("k", "/menu/old"))));
        assert!(menus.begin(2, Some(target("k", "/menu/new"))));
        assert!(!menus.begin(1, Some(target("k", "/menu/stale"))));
        let latest = menus.latest_handle();
        assert!(!MenuRequests::is_current(&latest, 1));
        assert!(MenuRequests::is_current(&latest, 2));
        // A late reply from request 1 cannot open or consume request 2's instance.
        assert!(menus.opened(1, "k").is_none());
        let opened = menus.opened(2, "k").expect("latest request opens");
        assert_eq!(opened.menu, "/menu/new");
        assert_eq!(menus.clicked(2, "k").map(|t| t.menu).as_deref(), Some("/menu/new"));
        // A click tagged with the superseded request is ignored.
        assert!(menus.clicked(1, "k").is_none());
        // Closing the opened instance works once; duplicates are ignored.
        assert_eq!(menus.closed(2, "k").map(|t| t.menu).as_deref(), Some("/menu/new"));
        assert!(menus.closed(2, "k").is_none());
        assert!(menus.clicked(2, "k").is_none());
    }

    #[test]
    fn delayed_close_keeps_menu_instances_separate() {
        let target = |key: &str, menu: &str| MenuTarget {
            key: key.to_string(),
            bus: ":1.9".into(),
            menu: menu.to_string(),
        };
        let mut menus = MenuRequests::new();
        // Old menu instance opens, then a second opens before the old popup's close arrives.
        assert!(menus.begin(1, Some(target("k", "/menu/old"))));
        assert!(menus.opened(1, "k").is_some());
        assert!(menus.begin(2, Some(target("k", "/menu/new"))));
        assert!(menus.opened(2, "k").is_some());
        // Click applies to the active (new) instance only.
        assert_eq!(menus.clicked(2, "k").unwrap().menu, "/menu/new");
        assert!(menus.clicked(1, "k").is_none());
        // Delayed close of the old instance still goes to its own target and keeps #2 active.
        assert_eq!(menus.closed(1, "k").unwrap().menu, "/menu/old");
        assert_eq!(menus.clicked(2, "k").unwrap().menu, "/menu/new");
        assert!(menus.closed(2, "k").is_some());
    }
    fn typed_fixture(status: &str, attention: Value<'_>) -> Message {
        let map: HashMap<String, OwnedValue> = [
            ("IconPixmap", Value::from(vec![
                (48i32, 1i32, vec![255,41,90,150].repeat(48)),
                (32, 1, vec![128,40,25,11].repeat(32)),
                (1025, 1, vec![255,0,0,0].repeat(1025)),
                (1, 1, vec![255u8; 3]),
            ])),
            ("AttentionIconPixmap", attention),
            ("Status", Value::from(status)),
            ("Title", Value::from("new title")),
            ("Unknown", Value::from("preserve")),
        ].into_iter().map(|(k, v)| (k.into(), OwnedValue::try_from(v).unwrap())).collect();
        Message::signal("/Item", "org.kde.StatusNotifierItem", "Proof").unwrap()
            .build(&map).unwrap()
    }

    #[test]
    fn typed_pixmaps_copy_only_the_same_valid_preferred_image() {
        let msg = typed_fixture("Active", Value::from(vec![(48i32, 1i32, vec![255u8;192])]));
        let body = msg.body();
        let mut typed = read_properties(&body).unwrap();
        let wire = body.data().bytes().as_ptr_range();
        for entry in typed.regular.as_ref().unwrap().iter().chain(typed.attention.as_ref().unwrap()) {
            let range = entry.2.0.as_ptr_range();
            assert!(range.start >= wire.start && range.end <= wire.end);
        }
        let mut legacy = Props { other: body.deserialize().unwrap(), ..Default::default() };
        for key in ["IconPixmap", "AttentionIconPixmap"] {
            assert_eq!(typed.chosen_pixmap(key), legacy.chosen_pixmap(key));
        }
        assert_eq!(typed.string("Unknown").as_deref(), Some("preserve"));
        assert_eq!(typed.string("Title").as_deref(), Some("new title"));
    }

    #[test]
    fn attention_invalid_or_wrong_type_falls_back_to_regular_on_same_reply() {
        for (attention, expected, typed_success) in [
            (Value::from(vec![(32i32, 1i32, vec![255u8;128])]), 32, true),
            (Value::from(vec![(48i32, 1i32, vec![255u8;192])]), 48, true),
            (Value::from(vec![(16i32, 1i32, vec![255u8;63])]), 32, true),
            (Value::from("wrong type"), 32, false),
        ] {
            let msg = typed_fixture("NeedsAttention", attention);
            let body = msg.body();
            assert_eq!(body.deserialize::<Props<'_>>().is_ok(), typed_success);
            let props = read_properties(&body).unwrap();
            let entry = entry_from_properties("key".into(), "bus".into(), "/Item".into(),
                ":1.1".into(), props, true);
            assert_eq!(entry.item.title, "new title");
            assert_eq!(entry.item.status, Status::NeedsAttention);
            assert!(matches!(entry.item.icon, TrayIcon::Pixmap(icon) if icon.dimensions() == (expected, 1)));
        }
    }

}
