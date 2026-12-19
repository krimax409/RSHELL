//! Native tray: separate isolated fixture and verified live session sources.
use crate::{HEIGHT, Result, verify_peer};
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use rshell_tray_core::{
    TrayPixels,
    tray::{self, Status, TrayCmd, TrayEvent, TrayIcon, TrayItem},
};
use std::{
    env, fs, io,
    os::{
        fd::{AsRawFd, RawFd},
        unix::{
            fs::{FileTypeExt, MetadataExt},
            net::{UnixDatagram, UnixStream},
        },
    },
    path::Path,
    sync::Arc,
};

const ITEM: &str = "org.kde.StatusNotifierWatcher/Item0";
const SIZE: u32 = 16;
const TOP: u32 = 12;

pub(crate) struct NativeTray {
    wake: UnixDatagram,
    rx: UnboundedReceiver<TrayEvent>,
    tx: UnboundedSender<TrayCmd>,
    image: Option<Arc<TrayPixels>>,
    pending: Option<u64>,
    next_id: u64,
    pub revision: u64,
    live: Option<LiveTray>,
}

impl NativeTray {
    pub fn from_lab(runtime: &Path) -> Result<Self> {
        if runtime.canonicalize()? != runtime {
            return Err("combined mode requires a canonical private runtime".into());
        }
        let path = runtime.join("sni-bus");
        let expected = format!("unix:path={}", path.display());
        let pid: i32 = env::var("RSHELL_SHM_SPIKE_DBUS_PID")?.parse()?;
        // SAFETY: Linux geteuid has no input/side effects.
        let uid = unsafe { libc::geteuid() };
        if pid <= 1
            || env::var("DBUS_SESSION_BUS_ADDRESS")? != expected
            || !fs::symlink_metadata(&path)
                .is_ok_and(|m| m.file_type().is_socket() && m.uid() == uid)
        {
            return Err("combined mode requires the exact private SNI bus".into());
        }
        let socket = UnixStream::connect(path)?;
        verify_peer(&socket, pid)?;
        eprintln!("sni-native peer-verified");
        let (wake, send) = UnixDatagram::pair()?;
        wake.set_nonblocking(true)?;
        send.set_nonblocking(true)?;
        let (tx, rx) = unbounded();
        let tx = tray::spawn_private(tx, socket, move || {
            // A full socket already guarantees a wake; the events stay in rx.
            if let Err(err) = send.send(&[1])
                && err.kind() != io::ErrorKind::WouldBlock
            {
                eprintln!("sni-native wake-send-failed {err}");
            }
        });
        Ok(Self {
            wake,
            rx,
            tx,
            image: None,
            pending: None,
            next_id: 0,
            revision: 0,
            live: None,
        })
    }

    #[allow(dead_code)]
    pub fn from_session(runtime: &Path) -> Result<Self> {
        let socket = session_bus(runtime)?;
        let (wake, send) = UnixDatagram::pair()?;
        wake.set_nonblocking(true)?;
        send.set_nonblocking(true)?;
        let (tx, rx) = unbounded();
        let tx = tray::spawn_private_pixmaps(tx, socket, move || {
            // The queue retains the event if the fd already has a pending wake.
            let _ = send.send(&[1]);
        });
        Ok(Self {
            wake,
            rx,
            tx,
            image: None,
            pending: None,
            next_id: 0,
            revision: 0,
            live: Some(LiveTray::default()),
        })
    }

    pub fn wake_fd(&self) -> RawFd {
        self.wake.as_raw_fd()
    }

    pub fn drain(&mut self) -> Result<(bool, Option<u64>)> {
        let mut bytes = [0; 64];
        loop {
            match self.wake.recv(&mut bytes) {
                Ok(_) => {}
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err.into()),
            }
        }
        if let Some(live) = &mut self.live {
            let (changed, completion) = live.drain(&mut self.rx);
            if changed {
                self.revision += 1;
            }
            return Ok((changed, completion));
        }
        let before = self.image.clone();
        let mut completion = None;
        while let Ok(event) = self.rx.try_recv() {
            match event {
                TrayEvent::Items(items) => {
                    let candidate = items.iter().find(|it| it.key == ITEM);
                    let shape = candidate.and_then(|it| match &it.icon {
                        TrayIcon::Pixmap(pix) => Some(pix.dimensions()),
                        _ => None,
                    });
                    eprintln!(
                        "sni-native receive items={} item0={} pixmap={shape:?}",
                        items.len(),
                        candidate.is_some()
                    );
                    self.image = items.into_iter().find_map(|it| match it.icon {
                        TrayIcon::Pixmap(pix)
                            if it.key == ITEM && pix.dimensions() == (SIZE, SIZE) =>
                        {
                            Some(pix)
                        }
                        _ => None,
                    });
                }
                TrayEvent::Menu {
                    request_id,
                    key,
                    root: None,
                } if key == ITEM && self.pending == Some(request_id) => {
                    self.pending = None;
                    completion = Some(request_id);
                }
                _ => {}
            }
        }
        let changed = match (&before, &self.image) {
            (Some(old), Some(new)) => !Arc::ptr_eq(old, new),
            (None, None) => false,
            _ => true,
        };
        if changed {
            self.revision += 1;
        }
        Ok((changed, completion))
    }

    pub fn activate(&mut self, width: u32, x: f64, y: f64) -> Result<Option<u64>> {
        if let Some(live) = &mut self.live {
            let Some(key) = live.hit(width, x, y).map(str::to_owned) else {
                return Ok(None);
            };
            if live.pending.is_some() {
                return Ok(None);
            }
            self.next_id += 1;
            let request_id = self.next_id;
            // No compositor-global anchor is invented by this thin front end.
            self.tx.unbounded_send(TrayCmd::Activate {
                request_id,
                key: key.clone(),
                x: 0,
                y: 0,
            })?;
            live.pending = Some((request_id, key));
            return Ok(Some(request_id));
        }
        let Some(left) = left(width) else {
            return Ok(None);
        };
        if self.image.is_none()
            || self.pending.is_some()
            || !(left as f64..(left + SIZE) as f64).contains(&x)
            || !(TOP as f64..(TOP + SIZE) as f64).contains(&y)
        {
            return Ok(None);
        }
        self.next_id += 1;
        let request_id = self.next_id;
        self.tx.unbounded_send(TrayCmd::Activate {
            request_id,
            key: ITEM.into(),
            x: 0,
            y: 0,
        })?;
        self.pending = Some(request_id);
        Ok(Some(request_id))
    }

    pub fn paint(&self, width: u32, rect: &mut impl FnMut(u32, u32, u32, u32, u32)) {
        if let Some(live) = &self.live {
            live.paint(width, rect);
            return;
        }
        let Some(left) = left(width) else {
            return;
        };
        let Some(bgra) = self.image.as_ref().and_then(|pix| pix.bgra().ok()) else {
            return;
        };
        if bgra.len() != (SIZE * SIZE * 4) as usize || TOP + SIZE > HEIGHT {
            return;
        }
        for (i, [b, g, r, a]) in bgra.as_chunks::<4>().0.iter().copied().enumerate() {
            let blend = |src: u8, bg: u32| {
                (u32::from(src) * u32::from(a) + bg * (255 - u32::from(a)) + 127) / 255
            };
            let rgb = (blend(r, 0x17) << 16) | (blend(g, 0x1b) << 8) | blend(b, 0x23);
            rect(left + i as u32 % SIZE, TOP + i as u32 / SIZE, 1, 1, rgb);
        }
    }
}

fn left(width: u32) -> Option<u32> {
    (width >= 640).then(|| width - 24)
}

pub(crate) fn session_bus(runtime: &Path) -> Result<UnixStream> {
    if env::var_os("XDG_RUNTIME_DIR").as_deref() != Some(runtime.as_os_str()) {
        return Err("live SNI must use the exact XDG_RUNTIME_DIR".into());
    }
    let path = session_bus_path(runtime)?;
    let socket = UnixStream::connect(&path)?;
    // Verify the exact connected fd we hand to zbus, not a separately opened bus.
    // SAFETY: Linux fills the writable ucred; the length and UID are checked below.
    let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
    let mut size = std::mem::size_of_val(&peer) as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut peer as *mut libc::ucred).cast(),
            &mut size,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error().into());
    }
    if size as usize != std::mem::size_of_val(&peer)
        || peer.pid <= 1
        || peer.uid != unsafe { libc::geteuid() }
    {
        return Err("live SNI session bus peer does not belong to this UID".into());
    }
    Ok(socket)
}

fn session_bus_path(runtime: &Path) -> Result<std::path::PathBuf> {
    // SAFETY: Linux geteuid has no input/side effects.
    let uid = unsafe { libc::geteuid() };
    if !runtime.is_absolute()
        || runtime.canonicalize()? != runtime
        || !fs::symlink_metadata(runtime)
            .is_ok_and(|m| m.is_dir() && m.uid() == uid && m.mode() & 0o7777 == 0o700)
    {
        return Err("live SNI requires the canonical, owner-only XDG runtime".into());
    }
    let path = runtime.join("bus");
    // systemd's socket can be 0666 inside the private 0700 runtime directory.
    if !fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_socket() && m.uid() == uid)
        || path.canonicalize()? != path
    {
        return Err("live SNI requires the canonical, owned XDG runtime bus socket".into());
    }
    Ok(path)
}

const LIVE_MAX: usize = 6;
const LIVE_SIDE: u32 = 20;
const LIVE_TOP: u32 = (HEIGHT - LIVE_SIDE) / 2;
const LIVE_STEP: u32 = 24;
const LIVE_RIGHT: u32 = 8;
const LIVE_SEARCH_LIMIT: u32 = 320;

#[derive(Default)]
struct LiveTray {
    items: Vec<LiveItem>,
    pending: Option<(u64, String)>,
}

struct LiveItem {
    key: String,
    icon: Arc<TrayPixels>,
}

fn live_items(items: Vec<TrayItem>) -> Vec<LiveItem> {
    items
        .into_iter()
        .filter_map(|item| {
            let TrayIcon::Pixmap(icon) = item.icon else {
                return None;
            };
            let (w, h) = icon.dimensions();
            (item.status != Status::Passive
                && !item.item_is_menu
                && (1..=128).contains(&w)
                && (1..=128).contains(&h))
            .then_some(LiveItem {
                key: item.key,
                icon,
            })
        })
        .take(LIVE_MAX)
        .collect()
}

impl LiveTray {
    fn drain(&mut self, incoming: &mut UnboundedReceiver<TrayEvent>) -> (bool, Option<u64>) {
        let mut latest = None;
        let mut completion = None;
        while let Ok(event) = incoming.try_recv() {
            match event {
                TrayEvent::Items(items) => latest = Some(items),
                TrayEvent::Menu {
                    request_id,
                    key,
                    root,
                } if self
                    .pending
                    .as_ref()
                    .is_some_and(|(pending_id, pending_key)| {
                        *pending_id == request_id && pending_key == &key
                    }) =>
                {
                    self.pending = None;
                    if root.is_none() {
                        completion = Some(request_id);
                    }
                }
                _ => {}
            }
        }
        let Some(latest) = latest else {
            return (false, completion);
        };
        let items = live_items(latest);
        let changed = self.items.len() != items.len()
            || self
                .items
                .iter()
                .zip(&items)
                .any(|(old, new)| old.key != new.key || !Arc::ptr_eq(&old.icon, &new.icon));
        self.items = items;
        if self
            .pending
            .as_ref()
            .is_some_and(|(_, key)| !self.items.iter().any(|item| &item.key == key))
        {
            self.pending = None;
        }
        (changed, completion)
    }

    fn slots(&self, width: u32) -> (u32, usize) {
        let allowed = (width.saturating_sub(LIVE_SEARCH_LIMIT + LIVE_RIGHT) / LIVE_STEP) as usize;
        let count = self.items.len().min(allowed);
        (
            width.saturating_sub(LIVE_RIGHT + count as u32 * LIVE_STEP),
            count,
        )
    }

    fn hit(&self, width: u32, x: f64, y: f64) -> Option<&str> {
        let (left, count) = self.slots(width);
        if !(LIVE_TOP as f64..(LIVE_TOP + LIVE_SIDE) as f64).contains(&y) {
            return None;
        }
        self.items
            .iter()
            .take(count)
            .enumerate()
            .find_map(|(i, item)| {
                let start = left + i as u32 * LIVE_STEP;
                (start as f64..(start + LIVE_SIDE) as f64)
                    .contains(&x)
                    .then_some(item.key.as_str())
            })
    }

    fn paint(&self, width: u32, rect: &mut impl FnMut(u32, u32, u32, u32, u32)) {
        let (left, count) = self.slots(width);
        for (i, item) in self.items.iter().take(count).enumerate() {
            let (w, h) = item.icon.dimensions();
            let Ok(bytes) = item.icon.bgra() else {
                continue;
            };
            if bytes.len() != (w * h * 4) as usize {
                continue;
            }
            // Fit to a bounded slot without distorting non-square source icons.
            let largest = w.max(h);
            let dst_w = (w * LIVE_SIDE / largest).max(1);
            let dst_h = (h * LIVE_SIDE / largest).max(1);
            let x0 = left + i as u32 * LIVE_STEP + (LIVE_SIDE - dst_w) / 2;
            let y0 = LIVE_TOP + (LIVE_SIDE - dst_h) / 2;
            for y in 0..dst_h {
                for x in 0..dst_w {
                    let i = 4 * ((y * h / dst_h) * w + x * w / dst_w) as usize;
                    let [b, g, r, a] = bytes[i..i + 4].try_into().unwrap();
                    let blend = |src: u8, bg: u32| {
                        (u32::from(src) * u32::from(a) + bg * (255 - u32::from(a)) + 127) / 255
                    };
                    let rgb = (blend(r, 0x17) << 16) | (blend(g, 0x1b) << 8) | blend(b, 0x23);
                    rect(x0 + x, y0 + y, 1, 1, rgb);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn item(key: &str, status: Status, menu: bool, image: TrayIcon) -> TrayItem {
        TrayItem {
            key: key.into(),
            id: key.into(),
            title: String::new(),
            tooltip: String::new(),
            status,
            icon: image,
            has_menu: menu,
            item_is_menu: menu,
        }
    }

    #[test]
    fn live_slots_route_only_real_renderable_items() {
        let icon = || TrayIcon::Pixmap(Arc::new(TrayPixels::new(32, 16, vec![255; 32 * 16 * 4])));
        let sources = vec![
            item(
                "path",
                Status::Active,
                false,
                TrayIcon::Path("/not-read".into()),
            ),
            item("menu-only", Status::Active, true, icon()),
            item("passive", Status::Passive, false, icon()),
            item("first-real", Status::Active, false, icon()),
            item("attention", Status::NeedsAttention, false, icon()),
        ];
        let live = LiveTray {
            items: live_items(sources),
            ..LiveTray::default()
        };
        assert_eq!(live.slots(640), (584, 2));
        assert_eq!(live.hit(640, 590.0, 12.0), Some("first-real"));
        assert_eq!(live.hit(640, 610.0, 12.0), Some("attention"));
        assert_eq!(live.hit(640, 604.0, 12.0), None);
        assert_eq!(live.hit(300, 290.0, 12.0), None);
        let mut painted = Vec::new();
        live.paint(640, &mut |_, _, _, _, rgb| painted.push(rgb));
        assert_eq!(painted, vec![0xffffff; 400]);
    }

    #[test]
    fn live_bus_rejects_noncanonical_root_and_regular_file() -> Result<()> {
        use std::os::unix::fs::{DirBuilderExt, symlink};
        let root = env::temp_dir().join(format!("rshell-session-bus-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&root)?;
        let result = (|| {
            let path = root.join("bus");
            fs::write(&path, "not a Unix socket")?;
            assert!(session_bus_path(&root).is_err());
            let link = root.join("alias");
            symlink(&root, &link)?;
            assert!(session_bus_path(&link).is_err());
            Ok(())
        })();
        let _ = fs::remove_dir_all(&root);
        result
    }
}
