//! CPU text for Classic; all public coordinates and sizes are device pixels.
use crate::classic_alpha::Palette;
use cosmic_text::{
    Attrs, AttrsList, CacheKey, Ellipsize, Family, FontSystem, Hinting, LayoutLine, ShapeBuffer,
    ShapeLine, Shaping, SwashCache, SwashContent, SwashImage, Wrap, fontdb,
};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const FONTS: [&[u8]; 3] = [
    include_bytes!("../start-menu/assets/fonts/GeistMono-Regular.ttf"),
    include_bytes!("../start-menu/assets/fonts/GeistMono-Medium.ttf"),
    include_bytes!("../start-menu/assets/fonts/GeistMono-SemiBold.ttf"),
];
const FAMILY: &str = "Geist Mono";
const LIMIT_BYTES: usize = 256 * 1024;
const LIMIT_ENTRIES: usize = 512;
const LIMIT_FALLBACK_FILES: usize = 4;
const LIMIT_FALLBACK_FACES: usize = 16;
const LIMIT_FONT_FILE: u64 = 64 * 1024 * 1024;
const LIMIT_LINE: usize = 4096;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Weight {
    #[default]
    Regular,
    Medium,
    Semibold,
}

impl Weight {
    fn fontdb(self) -> fontdb::Weight {
        match self {
            Self::Regular => fontdb::Weight::NORMAL,
            Self::Medium => fontdb::Weight::MEDIUM,
            Self::Semibold => fontdb::Weight::SEMIBOLD,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct TextStyle {
    pub px: f32,
    pub weight: Weight,
    /// Straight RGBA. Converted into premultiplied BGRA when compositing.
    pub rgba: [u8; 4],
    /// For uppercase ASCII labels only; other text is shaped without tracking.
    pub tracking_px: f32,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            px: 12.0,
            weight: Weight::Regular,
            rgba: [236, 235, 230, 255],
            tracking_px: 0.0,
        }
    }
}

pub struct Canvas<'a> {
    pub bytes: &'a mut [u8],
    pub width: u32,
    pub height: u32,
    /// Row stride in bytes (may exceed width × 4).
    pub stride: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct Clip {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LineMetrics {
    pub advance_px: f32,
    pub ascent_px: f32,
    pub descent_px: f32,
    pub glyphs: usize,
    pub missing_glyphs: usize,
    pub rtl: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub image_bytes: usize,
    pub entries: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub fallback_faces: usize,
}

pub struct ClassicText {
    fonts: FontSystem,
    shape: ShapeBuffer,
    #[cfg(test)]
    pub(crate) shape_calls: usize,
    scaler: SwashCache,
    images: HashMap<CacheKey, Option<SwashImage>>,
    fifo: VecDeque<CacheKey>,
    fallback_paths: Vec<PathBuf>,
    configured_paths: Vec<PathBuf>,
    next_fallback: usize,
    unusable_fallbacks: u8,
    configured_fallback_loaded: bool,
    stats: CacheStats,
    opacity: Palette,
}

pub(crate) struct PreparedLine {
    pub(crate) metrics: LineMetrics,
    layout: Option<LayoutLine>,
    color: [u8; 4],
}

impl Default for ClassicText {
    fn default() -> Self {
        Self::new()
    }
}

fn embedded_fonts() -> FontSystem {
    let mut db = fontdb::Database::new();
    for bytes in FONTS {
        db.load_font_source(fontdb::Source::Binary(Arc::new(bytes)));
    }
    FontSystem::new_with_locale_and_db("en-US".into(), db)
}

fn valid_font_path(path: &Path) -> bool {
    path.is_absolute()
        && path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ["ttf", "ttc", "otf", "otc"]
                    .iter()
                    .any(|typ| ext.eq_ignore_ascii_case(typ))
            })
}

impl ClassicText {
    pub fn new() -> Self {
        Self::with_fallback_paths(std::iter::empty())
    }

    pub(crate) fn with_fallback_paths(paths: impl IntoIterator<Item = PathBuf>) -> Self {
        Self {
            fonts: embedded_fonts(),
            shape: ShapeBuffer::default(),
            #[cfg(test)]
            shape_calls: 0,
            scaler: SwashCache::new(),
            images: HashMap::new(),
            fifo: VecDeque::new(),
            fallback_paths: Vec::new(),
            configured_paths: paths
                .into_iter()
                .filter(|path| valid_font_path(path))
                .take(LIMIT_FALLBACK_FILES)
                .collect(),
            next_fallback: 0,
            unusable_fallbacks: 0,
            configured_fallback_loaded: false,
            stats: CacheStats::default(),
            opacity: Palette::default(),
        }
    }

    /// Explicit second-stage opt-in; callers choose trusted installed font files.
    /// No default fontconfig scan, home traversal, or subprocess is performed.
    pub fn add_fallback(&mut self, path: &Path) -> io::Result<usize> {
        let path = path.canonicalize()?;
        if self.fallback_paths.contains(&path) {
            return Ok(0);
        }
        if self.fallback_paths.len() >= LIMIT_FALLBACK_FILES
            || self.stats.fallback_faces >= LIMIT_FALLBACK_FACES
        {
            return Err(io::Error::other("Classic fallback font budget reached"));
        }
        let meta = path.metadata()?;
        if !meta.is_file() || meta.len() == 0 || meta.len() > LIMIT_FONT_FILE {
            return Err(io::Error::other(
                "Classic fallback font must be a bounded regular file",
            ));
        }
        let db = self.fonts.db_mut();
        let before: Vec<_> = db.faces().map(|face| face.id).collect();
        db.load_font_file(&path)?;
        let added: Vec<_> = db
            .faces()
            .map(|face| face.id)
            .filter(|id| !before.contains(id))
            .collect();
        let kept = added
            .len()
            .min(LIMIT_FALLBACK_FACES - self.stats.fallback_faces);
        for id in &added[kept..] {
            db.remove_face(*id);
        }
        if kept == 0 {
            return Err(io::Error::other("no supported faces in fallback font"));
        }
        self.stats.fallback_faces += kept;
        self.fallback_paths.push(path);
        // Existing cached face/glyph IDs remain valid: new IDs are additive.
        Ok(kept)
    }

    /// The one painter is owned by the UI loop. Drop font mappings only
    /// after all its surfaces are hidden and no prepared glyphs can be live.
    pub(crate) fn release_configured_faces(&mut self) -> bool {
        if !self.configured_fallback_loaded {
            return false;
        }
        self.fonts = embedded_fonts();
        self.scaler = SwashCache::new();
        self.images.clear();
        self.fifo.clear();
        self.shape = ShapeBuffer::default();
        self.fallback_paths.clear();
        self.stats.image_bytes = 0;
        self.stats.entries = 0;
        self.stats.fallback_faces = 0;
        self.next_fallback = 0;
        self.configured_fallback_loaded = false;
        true
    }

    pub(crate) fn loaded_configured_faces(&self) -> usize {
        if self.configured_fallback_loaded {
            self.stats.fallback_faces
        } else {
            0
        }
    }

    pub fn stats(&self) -> CacheStats {
        self.stats
    }

    pub fn measure_line(&mut self, text: &str, style: TextStyle) -> LineMetrics {
        self.layout(text, style).0
    }

    #[cfg(test)]
    pub fn draw_line(
        &mut self,
        canvas: Canvas<'_>,
        clip: Clip,
        x_px: f32,
        baseline_px: f32,
        text: &str,
        style: TextStyle,
    ) -> LineMetrics {
        let prepared = self.prepare_line(text, style);
        self.draw_prepared(canvas, clip, x_px, baseline_px, prepared)
    }

    pub(crate) fn prepare_line(&mut self, text: &str, style: TextStyle) -> PreparedLine {
        let (metrics, layout) = self.layout(text, style);
        PreparedLine {
            metrics,
            layout,
            color: style.rgba,
        }
    }

    pub(crate) fn draw_prepared(
        &mut self,
        mut canvas: Canvas<'_>,
        clip: Clip,
        x_px: f32,
        baseline_px: f32,
        prepared: PreparedLine,
    ) -> LineMetrics {
        let PreparedLine {
            metrics,
            layout,
            color,
        } = prepared;
        if !canvas.valid() || !x_px.is_finite() || !baseline_px.is_finite() || color[3] == 0 {
            return metrics;
        }
        if let Some(line) = layout {
            let [r, g, b, _] = color;
            let opacity = self.opacity.for_rgb([r, g, b]);
            for glyph in line.glyphs {
                let physical = glyph.physical((x_px, baseline_px), 1.0);
                let key = physical.cache_key;
                if self.images.contains_key(&key) {
                    self.stats.hits += 1;
                } else {
                    self.stats.misses += 1;
                    let image = self.scaler.get_image_uncached(&mut self.fonts, key);
                    let bytes = image.as_ref().map_or(0, |img| img.data.capacity());
                    if bytes > LIMIT_BYTES {
                        if let Some(image) = image.as_ref() {
                            canvas.paint(clip, physical.x, physical.y, color, opacity, image);
                        }
                        continue;
                    }
                    while self.stats.image_bytes + bytes > LIMIT_BYTES
                        || self.images.len() >= LIMIT_ENTRIES
                    {
                        let older = self.fifo.pop_front().expect("nonempty bounded glyph cache");
                        let old = self.images.remove(&older).expect("cache key retained");
                        self.stats.image_bytes -= old.as_ref().map_or(0, |img| img.data.capacity());
                        self.stats.evictions += 1;
                    }
                    self.stats.image_bytes += bytes;
                    self.fifo.push_back(key);
                    self.images.insert(key, image);
                    self.stats.entries = self.images.len();
                }
                if let Some(Some(image)) = self.images.get(&key) {
                    canvas.paint(clip, physical.x, physical.y, color, opacity, image);
                }
            }
        }
        metrics
    }

    fn layout(&mut self, text: &str, style: TextStyle) -> (LineMetrics, Option<LayoutLine>) {
        let mut shaped = self.layout_once(text, style);
        while shaped.0.missing_glyphs > 0 && self.next_fallback < self.configured_paths.len() {
            let index = self.next_fallback;
            self.next_fallback += 1;
            let flag = 1 << index;
            if self.unusable_fallbacks & flag != 0 {
                continue;
            }
            let path = self.configured_paths[index].clone();
            match self.add_fallback(&path) {
                Ok(0) => {}
                Ok(_) => {
                    self.configured_fallback_loaded = true;
                    shaped = self.layout_once(text, style);
                }
                Err(_) => self.unusable_fallbacks |= flag,
            }
        }
        shaped
    }

    fn layout_once(&mut self, text: &str, style: TextStyle) -> (LineMetrics, Option<LayoutLine>) {
        if !(4.0..=96.0).contains(&style.px) {
            return (LineMetrics::default(), None);
        }
        let text = text.split(['\n', '\r']).next().unwrap_or_default();
        let mut end = text.len().min(LIMIT_LINE);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let text = &text[..end];
        if text.is_empty() {
            return (LineMetrics::default(), None);
        }
        let attrs = Attrs::new()
            .family(Family::Name(FAMILY))
            .weight(style.weight.fontdb());
        let mut list = AttrsList::new(&attrs);
        if let Some((last, _)) = text.char_indices().last()
            && last != 0
            && text.chars().all(|c| {
                c.is_ascii_uppercase() || c.is_ascii_digit() || matches!(c, ' ' | '·' | '+')
            })
            && style.tracking_px.is_finite()
            && style.tracking_px != 0.0
        {
            // No trailing extra space, matching stock tracked labels. The
            // clock's U+00B7 is a real cell, never a reason to drop all tracking.
            list.add_span(0..last, &attrs.letter_spacing(style.tracking_px / style.px));
        }
        #[cfg(test)]
        {
            self.shape_calls += 1;
        }
        let shaped = ShapeLine::new(&mut self.fonts, text, &list, Shaping::Advanced, 4);
        let mut lines = Vec::with_capacity(1);
        shaped.layout_to_buffer(
            &mut self.shape,
            style.px,
            None,
            Wrap::None,
            Ellipsize::None,
            None,
            &mut lines,
            None,
            Hinting::Disabled,
        );
        let line = lines.into_iter().next();
        let metrics = line
            .as_ref()
            .map_or(LineMetrics::default(), |line| LineMetrics {
                advance_px: line.w,
                ascent_px: line.max_ascent,
                descent_px: line.max_descent,
                glyphs: line.glyphs.len(),
                missing_glyphs: line.glyphs.iter().filter(|g| g.glyph_id == 0).count(),
                rtl: shaped.rtl,
            });
        (metrics, line)
    }
}

impl Canvas<'_> {
    fn valid(&self) -> bool {
        (self.width as usize)
            .checked_mul(4)
            .is_some_and(|row| self.stride >= row)
            && self
                .stride
                .checked_mul(self.height as usize)
                .is_some_and(|n| n <= self.bytes.len())
    }

    fn paint(
        &mut self,
        clip: Clip,
        x: i32,
        baseline: i32,
        rgba: [u8; 4],
        opacity: &[u8; 256],
        image: &SwashImage,
    ) {
        let w = image.placement.width as usize;
        let h = image.placement.height as usize;
        let left = i64::from(x) + i64::from(image.placement.left);
        let top = i64::from(baseline) - i64::from(image.placement.top);
        let xmin = left.max(i64::from(clip.x)).max(0);
        let ymin = top.max(i64::from(clip.y)).max(0);
        let xmax = (left + w as i64)
            .min(i64::from(clip.x) + i64::from(clip.width))
            .min(i64::from(self.width));
        let ymax = (top + h as i64)
            .min(i64::from(clip.y) + i64::from(clip.height))
            .min(i64::from(self.height));
        let mul = |a: u8, b: u8| ((u32::from(a) * u32::from(b) + 127) / 255) as u8;
        for py in ymin..ymax {
            let row = (py - top) as usize;
            for px in xmin..xmax {
                let col = (px - left) as usize;
                let index = row * w + col;
                let [r, g, b, a] = match image.content {
                    SwashContent::Mask => {
                        let Some(coverage) = image.data.get(index) else {
                            continue;
                        };
                        [
                            rgba[0],
                            rgba[1],
                            rgba[2],
                            mul(opacity[usize::from(*coverage)], rgba[3]),
                        ]
                    }
                    SwashContent::Color => {
                        let Some(color) = image.data.get(index * 4..index * 4 + 4) else {
                            continue;
                        };
                        // This proof keeps the glyph's coverage, not its color.
                        // ColorOutline and ColorBitmap don't share an alpha
                        // convention; do not silently double-premultiply it.
                        [rgba[0], rgba[1], rgba[2], mul(color[3], rgba[3])]
                    }
                    // Component-alpha RGB masks are inappropriate for a transparent
                    // surface with compositor-controlled backgrounds.
                    SwashContent::SubpixelMask => continue,
                };
                if a == 0 {
                    continue;
                }
                let offset = py as usize * self.stride + px as usize * 4;
                let dst = &mut self.bytes[offset..offset + 4];
                for (out, src) in dst.iter_mut().zip([mul(b, a), mul(g, a), mul(r, a), a]) {
                    *out = src.saturating_add(mul(*out, 255 - a));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_embedded_fonts_shape_cyrillic_and_measure_advance() {
        let mut engine = ClassicText::new();
        for weight in [Weight::Regular, Weight::Medium, Weight::Semibold] {
            let style = TextStyle {
                weight,
                ..TextStyle::default()
            };
            let text = engine.measure_line("Файл cafe\u{301}", style);
            assert!(text.advance_px > 55.0 && text.ascent_px > 0.0);
            assert_eq!(text.missing_glyphs, 0);
        }
        let a = engine.measure_line("START", TextStyle::default());
        let b = engine.measure_line(
            "START",
            TextStyle {
                tracking_px: 1.,
                ..TextStyle::default()
            },
        );
        assert!(
            (b.advance_px - a.advance_px - 4.0).abs() < 0.1,
            "{a:?} {b:?}"
        );
        assert_eq!(engine.stats().fallback_faces, 0);
    }

    #[test]
    fn anchored_blit_is_clipped_and_cache_reused_at_fractional_sizes() {
        let mut text = ClassicText::new();
        let mut bytes = vec![0; 84 * 35];
        let clip = Clip {
            x: 5,
            y: 2,
            width: 11,
            height: 18,
        };
        let style = TextStyle {
            px: 13.75,
            rgba: [255, 149, 25, 170],
            ..TextStyle::default()
        };
        let mut draw = |text: &mut ClassicText| {
            text.draw_line(
                Canvas {
                    bytes: &mut bytes,
                    width: 20,
                    height: 35,
                    stride: 84,
                },
                clip,
                5.25,
                17.,
                "Ф",
                style,
            )
        };
        let first = draw(&mut text);
        let next = draw(&mut text);
        assert_eq!(first, next);
        assert_eq!(first, text.measure_line("Ф", style));
        assert!(text.stats().hits > 0 && text.stats().image_bytes <= LIMIT_BYTES);
        let mut painted = false;
        for (off, pixel) in bytes.chunks_exact(4).enumerate() {
            let (x, y) = (off % 21, off / 21);
            if pixel[3] != 0 {
                assert!((5..16).contains(&x) && (2..20).contains(&y));
                assert!(pixel[..3].iter().all(|&component| component <= pixel[3]));
                painted = true;
            }
        }
        assert!(painted);
    }

    #[test]
    fn public_draw_stays_under_caps_across_sizes_and_offsets() {
        let mut engine = ClassicText::new();
        let mut bytes = vec![0; 180 * 72 * 4];
        for i in 0..55 {
            let style = TextStyle {
                px: 8. + (i as f32) * 0.89,
                ..TextStyle::default()
            };
            engine.draw_line(
                Canvas {
                    bytes: &mut bytes,
                    width: 180,
                    height: 72,
                    stride: 720,
                },
                Clip {
                    x: 0,
                    y: 0,
                    width: 180,
                    height: 72,
                },
                0.3,
                55.,
                "Файловый менеджер Linux 123456789",
                style,
            );
        }
        let stats = engine.stats();
        assert!(stats.image_bytes <= LIMIT_BYTES && stats.entries <= LIMIT_ENTRIES);
        assert!(stats.evictions > 0);
    }

    #[test]
    fn lazy_configured_paths_do_not_touch_files_for_embedded_text() {
        let mut engine = ClassicText::with_fallback_paths([
            PathBuf::from("relative.ttf"),
            PathBuf::from("/nonexistent/rshell-test.ttf"),
            PathBuf::from("/nonexistent/rshell-test.txt"),
        ]);
        assert_eq!(engine.configured_paths.len(), 1);
        assert_eq!(engine.next_fallback, 0);
        assert_eq!(
            engine
                .measure_line("Файл Telegram", TextStyle::default())
                .missing_glyphs,
            0
        );
        assert_eq!(engine.next_fallback, 0);
        assert!(!engine.release_configured_faces());
        assert!(
            engine
                .measure_line("سلام", TextStyle::default())
                .missing_glyphs
                > 0
        );
        assert_eq!(engine.next_fallback, 1);
        assert_eq!(engine.unusable_fallbacks, 1);
        assert!(!engine.release_configured_faces());
    }

    fn verify_contextual_arabic(engine: &mut ClassicText, style: TextStyle) {
        let (metrics, joined) = engine.layout("سلام", style);
        assert!(
            metrics.rtl && metrics.advance_px > 0.0 && metrics.missing_glyphs == 0,
            "{metrics:?}"
        );
        let mut isolated = Vec::new();
        for letter in ["س", "ل", "ا", "م"] {
            let (_, line) = engine.layout(letter, style);
            isolated.extend(line.unwrap().glyphs.iter().map(|g| (g.font_id, g.glyph_id)));
        }
        // Some real Arabic fonts use a single lam-alef ligature, others
        // change contextual glyph IDs without reducing the glyph count.
        assert!(
            joined
                .unwrap()
                .glyphs
                .iter()
                .any(|g| !isolated.contains(&(g.font_id, g.glyph_id)))
        );
    }

    #[test]
    #[ignore = "set RSHELL_TEXT_FALLBACK and RSHELL_TEXT_CJK_FALLBACK to trusted installed fonts"]
    fn configured_fallback_is_lazy_and_can_unload_both_scripts() {
        let arabic = PathBuf::from(std::env::var_os("RSHELL_TEXT_FALLBACK").unwrap());
        let cjk = PathBuf::from(std::env::var_os("RSHELL_TEXT_CJK_FALLBACK").unwrap());
        let mut engine = ClassicText::with_fallback_paths([arabic, cjk]);
        let s = TextStyle::default();
        let base = engine.measure_line("Файл Telegram", s);
        assert_eq!(engine.loaded_configured_faces(), 0);
        verify_contextual_arabic(&mut engine, s);
        assert_eq!(engine.next_fallback, 1);
        let han = engine.measure_line("日本語 中文 한글", s);
        assert_eq!(han.missing_glyphs, 0, "{han:?}");
        assert_eq!(engine.next_fallback, 2);
        assert_eq!(engine.measure_line("Файл Telegram", s), base);
        assert!(engine.release_configured_faces());
        assert_eq!(engine.loaded_configured_faces(), 0);
        assert_eq!(engine.next_fallback, 0);
        assert_eq!(engine.stats().image_bytes, 0);
        assert_eq!(engine.measure_line("Файл Telegram", s), base);
        assert_eq!(engine.measure_line("日本語 中文 한글", s).missing_glyphs, 0);
        assert!(engine.release_configured_faces());
        assert!(!engine.release_configured_faces());
    }

    #[test]
    #[ignore = "set RSHELL_TEXT_FALLBACK to a trusted installed Arabic font"]
    fn explicit_fallback_shapes_real_arabic_in_rtl_order() -> io::Result<()> {
        let path = std::env::var_os("RSHELL_TEXT_FALLBACK").expect("Arabic fallback font path");
        let mut engine = ClassicText::new();
        let style = TextStyle::default();
        let missing = engine.measure_line("سلام", style);
        assert!(missing.missing_glyphs > 0);
        assert!(engine.add_fallback(Path::new(&path))? > 0);
        assert_eq!(engine.add_fallback(Path::new(&path))?, 0);
        verify_contextual_arabic(&mut engine, style);
        Ok(())
    }
}
