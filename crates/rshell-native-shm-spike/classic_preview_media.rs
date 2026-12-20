//! Optional Spotify controls for an actually shown native window preview.
//! The regular bar, menu and non-Spotify thumbnails have no media lifecycle.
use crate::{
    asset_glyphs as glyphs,
    classic_geometry::{ACCENT, Canvas, Color, HOVER, INK, INK2, INK3, Pixels, RULE, Rect},
    classic_painter::{Align, Painter},
    classic_text::Weight,
    live_native::peer_credentials,
};
use rshell_tray_core::spotify::{self, Command, MediaPage, PlayerKey, Snapshot, Status};
use std::{
    fs, io,
    os::{
        fd::RawFd,
        unix::{
            fs::{FileTypeExt, MetadataExt},
            net::UnixStream,
        },
    },
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

pub(super) const HEIGHT: f32 = 64.;
pub(super) const MIN_BODY: f32 = 230.;
const CONTROL: f32 = 28.;
const CONTROL_STEP: f32 = 34.;
const RIGHT: f32 = 12.;
const CACHE_LIMIT: usize = 512 * 1024;
const PANEL: Color = [0x18, 0x17, 0x16, 255];
const BUTTONS: [Command; 3] = [Command::Previous, Command::PlayPause, Command::Next];

/// Reconnect to the already attested bus on a different file description.
/// Neither an environment-supplied bus address nor a live tray fd is reused.
#[derive(Clone)]
pub(crate) struct CheckedBus {
    path: PathBuf,
    dev: u64,
    ino: u64,
    uid: u32,
    pid: i32,
}
impl CheckedBus {
    pub(crate) fn for_preview(runtime: &Path, initial: &UnixStream) -> Option<Self> {
        if std::env::var_os("RSHELL_CLASSIC_SPOTIFY_PREVIEW").as_deref()
            != Some(std::ffi::OsStr::new("1"))
        {
            return None;
        }
        let path = runtime.join("bus");
        let meta = fs::symlink_metadata(&path).ok()?;
        let peer = peer_credentials(initial).ok()?;
        if !meta.file_type().is_socket() || meta.uid() != peer.uid {
            return None;
        }
        Some(Self {
            path,
            dev: meta.dev(),
            ino: meta.ino(),
            uid: peer.uid,
            pid: peer.pid,
        })
    }

    fn same_socket(&self) -> io::Result<()> {
        let meta = fs::symlink_metadata(&self.path)?;
        if meta.file_type().is_socket()
            && meta.uid() == self.uid
            && meta.dev() == self.dev
            && meta.ino() == self.ino
        {
            Ok(())
        } else {
            Err(io::Error::other(
                "Classic Spotify session bus identity changed",
            ))
        }
    }

    async fn connect(self) -> io::Result<UnixStream> {
        self.same_socket()?;
        let socket = spotify::connect_unix(&self.path).await?;
        let peer = peer_credentials(&socket)?;
        if peer.uid != self.uid || peer.pid != self.pid {
            return Err(io::Error::other(
                "Classic Spotify requires the attested bus peer",
            ));
        }
        self.same_socket()?;
        Ok(socket)
    }
}

pub(super) fn spotify_class(current: &str, initial: &str) -> bool {
    (if current.is_empty() { initial } else { current }).eq_ignore_ascii_case("spotify")
}

pub(super) fn footer(bounds: Rect) -> Option<Rect> {
    (bounds.w >= 300. && bounds.h >= MIN_BODY + HEIGHT)
        .then(|| Rect::new(bounds.x, bounds.bottom() - HEIGHT, bounds.w, HEIGHT))
}

fn control(footer: Rect, at: usize) -> Rect {
    let edge = footer.right() - RIGHT - (2 - at) as f32 * CONTROL_STEP;
    Rect::new(
        edge - CONTROL,
        footer.mid_y() - CONTROL / 2.,
        CONTROL,
        CONTROL,
    )
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Hit {
    generation: u64,
    key: Arc<PlayerKey>,
    command: Command,
    toggle_when_playing: Option<bool>,
}

#[derive(Default)]
pub(super) struct Strip {
    attempted: bool,
    active: Option<(MediaPage, Snapshot)>,
    key: Option<Arc<PlayerKey>>,
    raster: Vec<u8>,
    valid: Option<(usize, usize, u32, Option<usize>)>,
}

impl Strip {
    pub(super) fn start(&mut self, bus: &CheckedBus) -> bool {
        if self.attempted {
            return false;
        }
        self.attempted = true;
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        match MediaPage::open_spotify_async(id, bus.clone().connect()) {
            Ok(page) => {
                let snapshot = page.snapshot();
                let changed = snapshot.status != Status::Loading;
                self.replace_key(&snapshot);
                self.active = Some((page, snapshot));
                // Connecting is already on the submitted frame. Only paint
                // immediately if the asynchronous state actually changed.
                if changed {
                    self.invalidate();
                }
                changed
            }
            Err(_) => {
                self.invalidate();
                true
            }
        }
    }

    pub(super) fn set_unmapped(&mut self) {
        if self.attempted {
            *self = Self::default();
        }
    }

    pub(super) fn fd(&self) -> RawFd {
        self.active.as_ref().map_or(-1, |(page, _)| page.wake_fd())
    }

    fn invalidate(&mut self) {
        self.valid = None;
    }

    fn replace_key(&mut self, snapshot: &Snapshot) {
        let current = snapshot.selected_player().map(|p| &p.key);
        if self.key.as_deref() != current {
            self.key = current.cloned().map(Arc::new);
        }
    }

    pub(super) fn receive(&mut self) -> bool {
        let Some((page, old)) = &mut self.active else {
            return false;
        };
        let Some(snapshot) = page.drain_changed() else {
            return false;
        };
        if *old == snapshot {
            return false;
        }
        *old = snapshot;
        let key = old.selected_player().map(|p| &p.key);
        if self.key.as_deref() != key {
            self.key = key.cloned().map(Arc::new);
        }
        self.invalidate();
        true
    }

    pub(super) fn command(&mut self, action: &Hit) -> bool {
        self.active.as_mut().is_some_and(|(page, snap)| {
            if action.generation != snap.generation
                || self.key.as_deref() != Some(&*action.key)
                || action.toggle_when_playing.is_some_and(|before| {
                    snap.selected_player()
                        .is_none_or(|player| player.state.playing != before)
                })
            {
                return false;
            }
            page.command(action.generation, (*action.key).clone(), action.command)
        })
    }

    fn player(&self) -> Option<&spotify::Player> {
        self.active
            .as_ref()
            .and_then(|(_, snapshot)| snapshot.selected_player())
    }

    fn enabled(&self, command: Command) -> bool {
        self.player()
            .is_some_and(|player| player.available(command))
    }

    pub(super) fn timing_state(&self) -> &'static str {
        match self.active.as_ref().map(|(_, snapshot)| snapshot.status) {
            Some(Status::Ready) => "ready",
            Some(Status::Unavailable) => "unavailable",
            Some(Status::Loading) => "loading",
            None if self.attempted => "unavailable",
            None => "loading",
        }
    }

    pub(super) fn painted_controls(&self) -> [u8; 3] {
        BUTTONS.map(|command| u8::from(self.enabled(command)))
    }

    pub(super) fn hits(&self, area: Rect) -> [(Rect, Option<Hit>); 3] {
        std::array::from_fn(|i| {
            let rect = control(area, i);
            let hit = self.key.as_ref().and_then(|key| {
                let (_, snapshot) = self.active.as_ref()?;
                self.enabled(BUTTONS[i]).then(|| Hit {
                    generation: snapshot.generation,
                    key: key.clone(),
                    command: BUTTONS[i],
                    toggle_when_playing: (BUTTONS[i] == Command::PlayPause)
                        .then(|| self.player().is_some_and(|p| p.state.playing)),
                })
            });
            (rect, hit)
        })
    }

    pub(super) fn paint(
        &mut self,
        canvas: &mut Canvas<'_>,
        painter: &mut Painter,
        area: Rect,
        hover: Option<usize>,
    ) {
        // A live video frame does not reshape or rasterize unchanged track metadata.
        // Cache only this opaque 64 px footer, and only for this open preview.
        let Pixels { x, y, w, h } = canvas.pixels(area);
        let Some(bytes) = w
            .checked_mul(h)
            .and_then(|n| n.checked_mul(4))
            .filter(|&n| n != 0 && n <= CACHE_LIMIT)
        else {
            self.paint_scene(canvas, painter, area, hover);
            return;
        };
        let hover = hover.filter(|i| (2..=4).contains(i));
        let state = (w, h, area.w.to_bits(), hover);
        if self.valid != Some(state) {
            let mut raster = std::mem::take(&mut self.raster);
            raster.resize(bytes, 0);
            let mut sub = Canvas::new(&mut raster, w as u32, h as u32, area.w, area.h)
                .expect("validated footer geometry");
            self.paint_scene(&mut sub, painter, Rect::new(0., 0., area.w, area.h), hover);
            self.raster = raster;
            self.valid = Some(state);
        }
        let row = w * 4;
        for (i, source) in self.raster.chunks_exact(row).enumerate() {
            let offset = (y + i) * canvas.stride + x * 4;
            canvas.bytes[offset..offset + row].copy_from_slice(source);
        }
    }

    fn paint_scene(&self, c: &mut Canvas<'_>, p: &mut Painter, area: Rect, hover: Option<usize>) {
        c.fill(area, PANEL);
        c.fill(Rect::new(area.x, area.y, area.w, 1.), RULE);
        let mark = Rect::new(area.x + 12., area.mid_y() - 11., 22., 22.);
        c.fill(mark, [0x2a, 0x29, 0x26, 255]);
        p.label(c, mark, Align::Center, "SP", 9., Weight::Semibold, INK, 0.);
        let player = self.player();
        let info = player.map(|p| &p.state);
        let title = info.map(|s| s.title.as_str()).filter(|s| !s.is_empty());
        let artist = match (title, info) {
            (Some(_), Some(s)) => s.artist.as_str(),
            (None, Some(_)) => "NOTHING PLAYING",
            _ if self.timing_state() == "loading" => "CONNECTING",
            _ => "NO MPRIS",
        };
        let left = mark.right() + 10.;
        let text_width = (control(area, 0).x - left - 12.).max(0.);
        for (line, offset, size, weight, tint) in [
            (title.unwrap_or("Spotify"), -16., 12., Weight::Medium, INK),
            (artist, 0., 10., Weight::Regular, INK2),
        ] {
            let r = Rect::new(left, area.mid_y() + offset, text_width, 16.);
            let text = p.ellipsis(c, line, r.w, size, weight, 0.);
            p.label(c, r, Align::Left, &text, size, weight, tint, 0.);
        }
        let playing = info.is_some_and(|s| s.playing);
        for (i, (command, glyph)) in BUTTONS
            .into_iter()
            .zip([
                glyphs::BAR_PREV,
                if playing {
                    glyphs::BAR_PAUSE
                } else {
                    glyphs::BAR_PLAY
                },
                glyphs::BAR_NEXT,
            ])
            .enumerate()
        {
            let button = control(area, i);
            let enabled = self.enabled(command);
            let hovered = enabled && hover == Some(i + 2);
            if hovered {
                c.fill(button, HOVER);
            }
            let tint = if hovered {
                ACCENT
            } else if enabled {
                INK
            } else {
                INK3
            };
            p.glyph(
                c,
                Rect::new(button.mid_x() - 8., button.mid_y() - 8., 16., 16.),
                glyph,
                tint,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strip_requires_an_actual_footer_and_does_not_cover_thumbnail_area() {
        assert!(footer(Rect::new(0., 0., 360., 230.)).is_none());
        assert!(footer(Rect::new(0., 0., 299., 294.)).is_none());
        let f = footer(Rect::new(0., 0., 360., 294.)).unwrap();
        assert_eq!((f.y, f.h), (230., 64.));
        let hits = Strip::default().hits(f);
        for (i, (bounds, action)) in hits.iter().enumerate() {
            assert_eq!(bounds.mid_x(), [266., 300., 334.][i]);
            assert_eq!(bounds.mid_y(), 262.);
            assert!(action.is_none());
            assert!(!bounds.contains(f64::from(f.x + 1.), f64::from(f.mid_y())));
        }
        assert!(spotify_class("sPoTiFy", ""));
        assert!(spotify_class("", "Spotify"));
        assert!(!spotify_class("Other", "Spotify"));
        assert!(!spotify_class("notspotify", ""));
    }
}
