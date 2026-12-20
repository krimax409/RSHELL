//! An on-demand, bounded native subscriber to the shared capture transport.
use crate::{
    capture::{Latest, Thumbnail},
    live_native::Session,
};
use std::io;
use std::net::Shutdown;
use std::os::{
    fd::{AsRawFd, RawFd},
    unix::net::{UnixDatagram, UnixStream},
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};

#[derive(Default)]
struct Cancel {
    live: bool,
    stop: AtomicBool,
    done: AtomicBool,
    fd: Mutex<Option<UnixStream>>,
}

pub(crate) struct Preview {
    rx: UnixDatagram,
    tx: UnixDatagram,
    active: Option<(Arc<Cancel>, Arc<Latest>)>,
    worker: Option<(JoinHandle<()>, Arc<Cancel>)>,
    version: u64,
}

impl Preview {
    pub fn new() -> io::Result<Self> {
        let (rx, tx) = UnixDatagram::pair()?;
        rx.set_nonblocking(true)?;
        tx.set_nonblocking(true)?;
        Ok(Self {
            rx,
            tx,
            active: None,
            worker: None,
            version: 0,
        })
    }

    pub fn fd(&self) -> RawFd {
        self.rx.as_raw_fd()
    }

    pub fn begin(&mut self, stable_id: String, lab: bool, fps: u32) -> io::Result<bool> {
        if self
            .worker
            .as_ref()
            .is_some_and(|(_, c)| !c.done.load(Ordering::Acquire))
        {
            return Ok(false);
        }
        let cancel = Arc::new(Cancel {
            live: fps != 0,
            ..Default::default()
        });
        let latest = Arc::new(Latest::default());
        let (control, output, wake) = (cancel.clone(), latest.clone(), self.tx.try_clone()?);
        self.worker = Some((
            thread::Builder::new()
                .name("classic-preview".into())
                .spawn(move || {
                    // Connect only for this hover. This also rejects lab overrides and
                    // independently verifies the same user's installed Hyprland.
                    let run = || -> Result<(), String> {
                        if control.stop.load(Ordering::Acquire) {
                            return Ok(());
                        }
                        if lab {
                            println!("classic-preview-timing stage=connect-start t_ns={}", crate::monotonic_ns());
                        }
                        let socket = if lab {
                            crate::classic_endpoint::Endpoint::lab_connection()
                                .map_err(|e| e.to_string())?
                                .3
                        } else {
                            Session::open().map_err(|e| e.to_string())?.wayland
                        };
                        {
                            let mut fd = control.fd.lock().unwrap();
                            if control.stop.load(Ordering::Acquire) {
                                return Ok(());
                            }
                            *fd = Some(socket.try_clone().map_err(|e| e.to_string())?);
                        }
                        if lab {
                            println!("classic-preview-timing stage=verified-capture-start t_ns={}", crate::monotonic_ns());
                        }
                        let mut first = true;
                        crate::capture::stream_verified(
                            socket,
                            &stable_id,
                            (448, 250),
                            fps,
                            &output,
                            &control.stop,
                            || {
                                if lab && std::mem::take(&mut first) {
                                    println!("classic-preview-timing stage=first-worker-thumbnail t_ns={}", crate::monotonic_ns());
                                }
                                let _ = wake.send(&[1]);
                            },
                        )
                    };
                    if let Err(err) = run()
                        && lab
                        && !control.stop.load(Ordering::Acquire)
                    {
                        eprintln!("classic-preview-unavailable: {err}");
                    }
                    control.fd.lock().unwrap().take();
                    drop(output);
                    control.done.store(true, Ordering::Release);
                    let _ = wake.send(&[1]);
                })?,
            cancel.clone(),
        ));
        self.active = Some((cancel, latest));
        self.version = 0;
        Ok(true)
    }

    pub fn is_live(&self) -> bool {
        self.active.as_ref().is_some_and(|(cancel, _)| cancel.live)
    }

    /// A vanished live source must not leave the last frame on screen.
    /// A one-shot (e.g. on battery) is intentionally kept until pointer leave.
    pub fn live_ended(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|(cancel, _)| cancel.live && cancel.done.load(Ordering::Acquire))
    }

    pub fn next_frame(&mut self) -> Option<Thumbnail> {
        while self.rx.recv(&mut [0u8]).is_ok() {}
        let (_, latest) = self.active.as_ref()?;
        let version = latest.version();
        if self.version == version {
            return None;
        }
        self.version = version;
        latest.snapshot()
    }

    pub fn stop(&mut self) {
        if let Some((cancel, _)) = self.active.take() {
            cancel.stop.store(true, Ordering::Release);
            if let Some(fd) = cancel.fd.lock().unwrap().take() {
                let _ = fd.shutdown(Shutdown::Both);
            }
        }
        self.version = 0;
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.stop();
    }
}
