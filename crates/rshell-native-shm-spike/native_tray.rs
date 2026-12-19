//! Deliberately narrow fixture-backed slice: one actual SNI pixmap and left-click.
use crate::{HEIGHT, Result, verify_peer};
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use rshell_tray_core::{
    TrayPixels,
    tray::{self, TrayCmd, TrayEvent, TrayIcon},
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
