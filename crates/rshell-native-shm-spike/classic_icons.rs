//! Stock glyphs and bounded app/tray rasterization for little-endian ARGB8888 shm.
use crate::{apps::AppEntry, asset_glyphs};
use image::{GenericImageView, ImageBuffer, ImageFormat, ImageReader, Limits, Rgba, imageops};
use resvg::{tiny_skia, usvg};
use rshell_tray_core::TrayPixels;
use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::{Cursor, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

const MAX_SIDE: u32 = 128;
const MAX_INPUT_SIDE: u32 = 4096;
const MAX_INPUT_PIXELS: u64 = 4 * 1024 * 1024;
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_SVG_BYTES: usize = 1024 * 1024;
const MAX_PATH_BYTES: usize = 4096;
const MAX_CACHE_BYTES: usize = 512 * 1024;
const MAX_CACHE_ITEMS: usize = 160;

/// Resolve only the provided apps: stock XDG rules, primary Icon then desktop ID.
/// A theme walk can block; run this on a background worker, not during painting.
pub fn resolve_apps(apps: &mut [AppEntry]) {
    crate::apps::resolve_icons(apps);
}

pub struct Icon {
    side: u32,
    bgra: Box<[u8]>,
}
impl Icon {
    pub fn side(&self) -> u32 {
        self.side
    }
    pub fn bgra(&self) -> &[u8] {
        &self.bgra
    }
}

enum Source {
    File(PathBuf),
    Glyph(&'static str, [u8; 4]),
    // Weak keeps the allocation identity unique without retaining the source pixmap.
    Tray(Weak<TrayPixels>),
}
struct Entry {
    source: Source,
    side: u32,
    icon: Option<Icon>,
    bytes: usize,
}

#[derive(Default)]
pub struct IconCache {
    entries: VecDeque<Entry>,
    bytes: usize,
}

impl IconCache {
    fn lookup(&mut self, side: u32, matches: impl Fn(&Source) -> bool) -> bool {
        let Some(index) = self
            .entries
            .iter()
            .position(|e| e.side == side && matches(&e.source))
        else {
            return false;
        };
        let hit = self.entries.remove(index).expect("position from queue");
        self.entries.push_back(hit);
        true
    }

    fn insert(&mut self, source: Source, side: u32, icon: Option<Icon>) -> Option<&Icon> {
        let bytes = icon.as_ref().map_or(0, |i| i.bgra.len())
            + match &source {
                Source::File(p) => p.capacity(),
                _ => 0,
            };
        if bytes > MAX_CACHE_BYTES {
            return None;
        }
        while self.entries.len() >= MAX_CACHE_ITEMS || self.bytes + bytes > MAX_CACHE_BYTES {
            let removed = self.entries.pop_front().expect("bounded single icon");
            self.bytes -= removed.bytes;
        }
        self.entries.push_back(Entry {
            source,
            side,
            icon,
            bytes,
        });
        self.bytes += bytes;
        self.entries.back()?.icon.as_ref()
    }

    /// Cache-only current paint; no filesystem work. Uncached or bad icons return None.
    pub fn cached_file(&mut self, path: &Path, side: u32) -> Option<&Icon> {
        self.lookup(side, |s| matches!(s, Source::File(p) if p == path))
            .then(|| self.entries.back()?.icon.as_ref())
            .flatten()
    }

    /// Includes negative cache results, so an unavailable icon need not be requeued each paint.
    pub fn has_file_result(&self, path: &Path, side: u32) -> bool {
        self.entries
            .iter()
            .any(|e| e.side == side && matches!(&e.source, Source::File(p) if p == path))
    }

    /// Take ownership of a worker's decoded result without filesystem work on the UI thread.
    pub fn remember_file(&mut self, path: PathBuf, side: u32, icon: Option<Icon>) -> bool {
        if !valid_side(side)
            || path.as_os_str().len() > MAX_PATH_BYTES
            || icon.as_ref().is_some_and(|i| i.side != side)
        {
            return false;
        }
        self.entries.retain(|e| {
            if e.side == side && matches!(&e.source, Source::File(p) if p == &path) {
                self.bytes -= e.bytes;
                false
            } else {
                true
            }
        });
        // Compact ownership so a caller’s retained PathBuf capacity does not enter the cache.
        self.insert(
            Source::File(path.into_boxed_path().into_path_buf()),
            side,
            icon,
        );
        true
    }

    /// Resolve/decode outside the critical first frame; call only for visible or overscan tiles.
    /// Errors are cached until eviction or explicit invalidation.
    pub fn file(&mut self, path: &Path, side: u32) -> Option<&Icon> {
        if !valid_side(side) || path.as_os_str().len() > MAX_PATH_BYTES {
            return None;
        }
        if self.lookup(side, |s| matches!(s, Source::File(p) if p == path)) {
            return self.entries.back()?.icon.as_ref();
        }
        self.insert(
            Source::File(path.to_path_buf()),
            side,
            decode_file(path, side),
        )
    }

    /// Stock symbolic glyph (including asset_glyphs::APP fallback), using SVG alpha as a mask.
    pub fn glyph(&mut self, path: &'static str, side: u32, rgba: [u8; 4]) -> Option<&Icon> {
        if !valid_side(side) {
            return None;
        }
        if self.lookup(
            side,
            |s| matches!(s, Source::Glyph(p, c) if *p == path && *c == rgba),
        ) {
            return self.entries.back()?.icon.as_ref();
        }
        let icon = svg_icon(asset_glyphs::svg(path)?.as_bytes(), side, Some(rgba));
        self.insert(Source::Glyph(path, rgba), side, icon)
    }

    /// Use the shared SNI pixmap; decode only when painting and never retain its original here.
    pub fn tray(&mut self, source: &Arc<TrayPixels>, side: u32) -> Option<&Icon> {
        let (w, h) = source.dimensions();
        if !valid_side(side) || !valid_input(w, h) {
            return None;
        }
        let weak = Arc::downgrade(source);
        if self.lookup(side, |s| matches!(s, Source::Tray(p) if p.ptr_eq(&weak))) {
            return self.entries.back()?.icon.as_ref();
        }
        let data = source.bgra().ok()?;
        let icon = raster_icon(w, h, &data, side, true);
        self.insert(Source::Tray(weak), side, icon)
    }

    pub fn invalidate_file(&mut self, path: &Path) {
        self.entries.retain(|e| {
            if matches!(&e.source, Source::File(p) if p == path) {
                self.bytes -= e.bytes;
                false
            } else {
                true
            }
        });
    }

    /// Drop pixels and collection capacity after a prolonged idle if the caller needs it.
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

fn valid_side(side: u32) -> bool {
    (1..=MAX_SIDE).contains(&side)
}
fn valid_input(w: u32, h: u32) -> bool {
    w > 0
        && h > 0
        && w <= MAX_INPUT_SIDE
        && h <= MAX_INPUT_SIDE
        && u64::from(w) * u64::from(h) <= MAX_INPUT_PIXELS
}

/// CPU/filesystem work suitable for a bounded worker. The UI can use
/// `remember_file` to adopt a result without moving its own cache to that worker.
pub fn decode_file(path: &Path, side: u32) -> Option<Icon> {
    if !valid_side(side) || path.as_os_str().len() > MAX_PATH_BYTES {
        return None;
    }
    let is_svg = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"));
    let limit = if is_svg {
        MAX_SVG_BYTES as u64
    } else {
        MAX_FILE_BYTES
    };
    // O_NONBLOCK also guards against a path which becomes a FIFO before open.
    // Symlinks are intentional in XDG icon themes. Verify the opened object itself.
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let m = f.metadata().ok()?;
    if !m.is_file() || m.len() > limit {
        return None;
    }
    let mut bytes = Vec::with_capacity(m.len() as usize);
    f.take(limit + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > limit {
        return None;
    }
    if is_svg {
        return svg_icon(&bytes, side, None);
    }

    let mut reader = ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .ok()?;
    match reader.format()? {
        ImageFormat::Png if valid_png(&bytes) => (),
        ImageFormat::Jpeg => (),
        _ => return None,
    }
    let (w, h) = ImageReader::with_format(Cursor::new(&bytes), reader.format()?)
        .into_dimensions()
        .ok()?;
    if !valid_input(w, h) {
        return None;
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_INPUT_SIDE);
    limits.max_image_height = Some(MAX_INPUT_SIDE);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let rgba = reader.decode().ok()?.into_rgba8();
    let (w, h) = rgba.dimensions();
    raster_icon(w, h, rgba.as_raw(), side, false)
}

// Match stock decoder preflight, including the palette triplet invariant.
fn valid_png(bytes: &[u8]) -> bool {
    let Some(mut chunks) = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n") else {
        return false;
    };
    while chunks.len() >= 12 {
        let len = u32::from_be_bytes(chunks[..4].try_into().expect("12 bytes")) as usize;
        let kind = &chunks[4..8];
        let Some(rest) = len.checked_add(12).and_then(|offset| chunks.get(offset..)) else {
            return false;
        };
        if (kind == b"PLTE" && (len == 0 || len > 768 || !len.is_multiple_of(3)))
            || (kind == b"IHDR" && len != 13)
        {
            return false;
        }
        if kind == b"IEND" {
            return len == 0;
        }
        chunks = rest;
    }
    false
}

fn svg_icon(bytes: &[u8], side: u32, tint: Option<[u8; 4]>) -> Option<Icon> {
    if bytes.len() > MAX_SVG_BYTES || bytes.starts_with(&[0x1f, 0x8b]) {
        return None;
    }
    let options = usvg::Options {
        resources_dir: None,
        image_href_resolver: usvg::ImageHrefResolver {
            // The stock build does not enable raster-images. Ignore foreign images
            // outright, including external URLs/files and nested data SVG or SVGZ.
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    let tree = usvg::Tree::from_data(bytes, &options).ok()?;
    let (w, h) = (tree.size().width(), tree.size().height());
    let scale = side as f32 / w.max(h);
    let transform = tiny_skia::Transform::from_scale(scale, scale).post_translate(
        (side as f32 - w * scale) / 2.,
        (side as f32 - h * scale) / 2.,
    );
    let mut pixmap = tiny_skia::Pixmap::new(side, side)?;
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    let mut bgra = pixmap.take();
    for p in bgra.chunks_exact_mut(4) {
        if let Some([r, g, b, a]) = tint {
            let alpha = premul(a, p[3]);
            p.copy_from_slice(&[premul(b, alpha), premul(g, alpha), premul(r, alpha), alpha]);
        } else {
            p.swap(0, 2);
        }
    }
    Some(Icon {
        side,
        bgra: bgra.into_boxed_slice(),
    })
}

fn premul(v: u8, a: u8) -> u8 {
    ((u16::from(v) * u16::from(a) + 127) / 255) as u8
}

struct Samples<'a> {
    pixels: ImageBuffer<Rgba<u8>, &'a [u8]>,
    bgra: bool,
}
impl GenericImageView for Samples<'_> {
    type Pixel = Rgba<f32>;
    fn dimensions(&self) -> (u32, u32) {
        self.pixels.dimensions()
    }
    fn get_pixel(&self, x: u32, y: u32) -> Self::Pixel {
        let [a, g, b, alpha] = self.pixels.get_pixel(x, y).0.map(|v| f32::from(v) / 255.);
        let (blue, red) = if self.bgra { (a, b) } else { (b, a) };
        Rgba([blue * alpha, g * alpha, red * alpha, alpha])
    }
}

/// Same centered Lanczos fit as Classic; output stays premultiplied for Wayland.
fn raster_icon(w: u32, h: u32, pixels: &[u8], side: u32, bgra: bool) -> Option<Icon> {
    if !valid_input(w, h) || !valid_side(side) || pixels.len() != (w * h * 4) as usize {
        return None;
    }
    let mut out = vec![0; (side * side * 4) as usize];
    if w == side && h == side {
        for (src, dst) in pixels.chunks_exact(4).zip(out.chunks_exact_mut(4)) {
            let a = src[3];
            let (blue, red) = if bgra {
                (src[0], src[2])
            } else {
                (src[2], src[0])
            };
            dst.copy_from_slice(&[premul(blue, a), premul(src[1], a), premul(red, a), a]);
        }
    } else {
        let input = Samples {
            pixels: ImageBuffer::from_raw(w, h, pixels)?,
            bgra,
        };
        let scale = side as f32 / w.max(h) as f32;
        let rw = ((w as f32 * scale).round() as u32).clamp(1, side);
        let rh = ((h as f32 * scale).round() as u32).clamp(1, side);
        let image = imageops::resize(&input, rw, rh, imageops::FilterType::Lanczos3);
        let (ox, oy) = ((side - rw) / 2, (side - rh) / 2);
        for (x, y, p) in image.enumerate_pixels() {
            let index = (((y + oy) * side + (x + ox)) * 4) as usize;
            let alpha = p.0[3].clamp(0., 1.);
            let q = |v: f32| ((v.clamp(0., alpha) * 255.).round()) as u8;
            out[index..index + 4].copy_from_slice(&p.0.map(q));
        }
    }
    Some(Icon {
        side,
        bgra: out.into_boxed_slice(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ExtendedColorType, ImageEncoder};
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    #[test]
    fn raster_uses_premul_bgra_and_transparent_padding() {
        let icon = raster_icon(1, 1, &[224, 96, 32, 128], 1, false).unwrap();
        assert_eq!(icon.bgra(), &[16, 48, 112, 128]);
        let icon = raster_icon(2, 1, &[0, 0, 255, 255, 255, 0, 0, 0], 4, false).unwrap();
        assert_eq!(&icon.bgra()[..16], &[0; 16]);
        assert!(
            icon.bgra()
                .chunks_exact(4)
                .all(|p| p[2] == 0 && p[0] <= p[3])
        );
        assert!(raster_icon(3, 3, &[1; 4], 3, false).is_none());
        assert!(raster_icon(1, 1, &[1; 4], 129, false).is_none());
    }

    #[test]
    fn stock_svg_is_tinted_without_losing_coverage() {
        let mut cache = IconCache::default();
        for path in [
            asset_glyphs::APP,
            asset_glyphs::SEARCH,
            asset_glyphs::BAR_START,
            asset_glyphs::POWER,
            asset_glyphs::BAR_BELL,
            asset_glyphs::BAR_PANEL,
        ] {
            let icon = cache.glyph(path, 20, [248, 104, 72, 177]).unwrap();
            assert_eq!(icon.side(), 20);
            let visible = icon.bgra().chunks_exact(4).find(|p| p[3] > 160).unwrap();
            let a = visible[3];
            assert_eq!(visible, &[premul(72, a), premul(104, a), premul(248, a), a]);
            assert!(icon.bgra().chunks_exact(4).any(|p| p[3] == 0));
        }
    }

    #[test]
    fn embedded_and_external_image_references_are_not_resolved() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><image width="32" height="32" href="asset.svg"/><image width="32" height="32" href="data:image/svg+xml;base64,c2FtcGxl"/><rect width="8" height="8" fill="red"/></svg>"#;
        let icon = svg_icon(svg, 32, None).unwrap();
        assert_eq!(&icon.bgra()[..4], &[0, 0, 255, 255]);
        assert_eq!(&icon.bgra()[31 * 4..32 * 4], &[0; 4]);
        assert!(svg_icon(&[0x1f, 0x8b], 32, None).is_none());
    }

    #[test]
    fn file_decode_is_lazy_and_invalidation_removes_stale_result() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "rshell-classic-icon-{}-{unique}.png",
            std::process::id()
        ));
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(&[180, 80, 40, 128], 1, 1, ExtendedColorType::Rgba8)
            .unwrap();
        assert!(valid_png(&png));
        assert!(!valid_png(&png[..png.len() - 1]));
        fs::write(&path, &png).unwrap();
        let mut cache = IconCache::default();
        assert!(cache.cached_file(&path, 1).is_none());
        assert_eq!(cache.file(&path, 1).unwrap().bgra(), &[20, 40, 90, 128]);
        let worker_result = decode_file(&path, 1);
        assert!(cache.remember_file(path.clone(), 1, worker_result));
        assert!(cache.has_file_result(&path, 1));
        assert_eq!(cache.entries.len(), 1);
        fs::remove_file(&path).unwrap();
        assert_eq!(
            cache.cached_file(&path, 1).unwrap().bgra(),
            &[20, 40, 90, 128]
        );
        cache.invalidate_file(&path);
        assert!(cache.file(&path, 1).is_none());
    }

    #[test]
    fn cache_bounds_payload_and_does_not_keep_sni_original() {
        let mut cache = IconCache::default();
        for tint in 0..=50 {
            assert!(
                cache
                    .glyph(asset_glyphs::APP, 128, [tint, 0, 0, 255])
                    .is_some()
            );
        }
        assert_eq!(cache.entries.len(), 8);
        assert_eq!(cache.bytes, MAX_CACHE_BYTES);
        let source = Arc::new(TrayPixels::new(1, 1, vec![42, 91, 173, 128]));
        assert_eq!(cache.tray(&source, 1).unwrap().bgra(), &[21, 46, 87, 128]);
        assert_eq!(Arc::strong_count(&source), 1);
        assert!(cache.bytes <= MAX_CACHE_BYTES);
        cache.clear();
        assert!(cache.entries.is_empty() && cache.bytes == 0);
    }
}
