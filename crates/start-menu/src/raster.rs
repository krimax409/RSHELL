//! Icons rasterized once, on the CPU, at exactly the device size they are drawn at.
//!
//! GPUI scales an image texture on the GPU with plain bilinear sampling and no mipmaps.
//! Tray items hand over 512–1024 px pixmaps and PNGs, and GPUI renders an SVG at twice
//! its intrinsic size (KeePassXC's 128 px viewBox becomes 256 px). Squeezed into 16 px
//! that way, only a few source pixels per output pixel survive and the icon comes out
//! jagged. Here an SVG is rendered straight at the target size and a bitmap is resampled
//! with a real filter (in premultiplied alpha, so edges get no dark fringe); the GPU then
//! draws the result 1:1.
//!
//! A bitmap pixmap is ready synchronously on the first paint: tray items swap their
//! icon on state changes, and going through the asset loader made the old icon vanish
//! for a frame before the new one arrived. Files still decode in the background, keyed by
//! path and device size; the image appears on the next frame, as with a plain `img(path)`.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{App, Asset, ImageCacheError, ImageSource, RenderImage, Window};
use image::imageops::{self, FilterType};
use image::{Frame, GenericImageView, ImageBuffer, ImageFormat, ImageReader, Limits, Rgba, RgbaImage};
use resvg::{tiny_skia, usvg};

/// Largest icon file read from disk. Icons are small; anything bigger is refused rather
/// than read into memory.
const MAX_ICON_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// Largest accepted side and pixel count of a raster icon. The pixel cap also bounds
/// the memory used by image decoding and resampling.
const MAX_IMAGE_DIMENSION: u32 = 4096;
const MAX_IMAGE_PIXELS: u64 = 4 * 1024 * 1024;
/// Decoder allocation budget, including the output image buffer.
const MAX_DECODE_ALLOC: u64 = 64 * 1024 * 1024;

/// Where the pixels come from.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Origin {
    File(PathBuf),
    /// Straight-alpha BGRA, compared by identity: hashing a 1 MiB buffer every frame
    /// would cost more than the drawing.
    Pixmap(Pixels),
}

/// Lossless storage for the original tray raster. Device sizes are not known to the
/// SNI thread, and scaling an already resized image would change its pixels.
#[derive(Debug, PartialEq, Eq)]
pub struct TrayPixels {
    width: u32,
    height: u32,
    storage: TrayPixelStorage,
}

#[derive(Debug, PartialEq, Eq)]
enum TrayPixelStorage {
    Raw(Vec<u8>),
    Qoi(Box<[u8]>),
}

impl TrayPixels {
    pub fn new(width: u32, height: u32, bgra: Vec<u8>) -> Self {
        // Leave small icons free of codec overhead. Only retain compressed bytes when
        // there is a substantial saving, and discard the encoder's spare capacity.
        let compressed = (bgra.len() >= 64 * 1024)
            .then(|| qoi::encode_to_vec(&bgra, width, height).ok())
            .flatten()
            .filter(|data| data.len() <= bgra.len() / 2);
        let storage = match compressed {
            Some(data) => TrayPixelStorage::Qoi(data.into_boxed_slice()),
            None => TrayPixelStorage::Raw(bgra),
        };
        Self { width, height, storage }
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn rasterize(&self, size: u32) -> Result<RgbaImage, ImageCacheError> {
        let pixels = match &self.storage {
            TrayPixelStorage::Raw(bytes) => Cow::Borrowed(bytes.as_slice()),
            // Only our encoder produces this payload, and we encode the same four BGRA
            // bytes per pixel without colour space conversion.
            TrayPixelStorage::Qoi(bytes) => Cow::Owned(qoi::decode_to_vec(bytes)
                .map_err(|err| ImageCacheError::Asset(format!("tray pixmap: {err}").into()))?.1),
        };
        Ok(fit_pixels(self.width, self.height, pixels, size))
    }
}

#[derive(Clone)]
struct Pixels(Arc<TrayPixels>);

impl PartialEq for Pixels {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for Pixels {}
impl Hash for Pixels {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (Arc::as_ptr(&self.0) as usize).hash(state);
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    origin: Origin,
    /// Side of the square, in device pixels.
    size: u32,
}

struct IconLoader;

impl Asset for IconLoader {
    type Source = Key;
    type Output = Result<Arc<RenderImage>, ImageCacheError>;

    // An `async fn` would borrow `App` into the future, which must be 'static.
    #[allow(clippy::manual_async_fn)]
    fn load(key: Key, _: &mut App) -> impl Future<Output = Self::Output> + Send + 'static {
        // `App` runs the future on the background executor.
        async move { rasterize(&key.origin, key.size) }
    }
}

thread_local! {
    /// Only file keys handed to the asynchronous GPUI asset loader.
    static LOADED: RefCell<HashSet<Key>> = RefCell::new(HashSet::new());
    /// Pixmaps already rasterized. They never touch the asset loader, so without this map
    /// every paint would resample them again.
    static READY: RefCell<HashMap<Key, Arc<RenderImage>>> = RefCell::new(HashMap::new());
}

fn rasterize(origin: &Origin, size: u32) -> Result<Arc<RenderImage>, ImageCacheError> {
    let bgra = match origin {
        Origin::File(path) => load_file(path, size)?,
        Origin::Pixmap(p) => p.0.rasterize(size)?,
    };
    Ok(Arc::new(RenderImage::new(vec![Frame::new(bgra)])))
}

fn source(origin: Origin, logical: f32) -> ImageSource {
    ImageSource::Custom(Arc::new(move |window: &mut Window, cx: &mut App| {
        let size = (logical * window.scale_factor()).round().max(1.) as u32;
        let key = Key { origin: origin.clone(), size };
        LOADED.with(|l| {
            let mut l = l.borrow_mut();
            if !l.contains(&key) {
                l.insert(key.clone());
            }
        });
        window.use_asset::<IconLoader>(&key, cx)
    }))
}

/// Rasterizes a pixmap on first use, then reuses the texture. Only for in-memory pixmaps:
/// a file can be large enough that decoding it on the UI thread would be worse than a late
/// frame.
fn ready_image(key: &Key) -> Result<Arc<RenderImage>, ImageCacheError> {
    if let Some(image) = READY.with(|r| r.borrow().get(key).cloned()) {
        return Ok(image);
    }
    let image = rasterize(&key.origin, key.size)?;
    READY.with(|r| r.borrow_mut().insert(key.clone(), image.clone()));
    Ok(image)
}

fn ready_source(origin: Origin, logical: f32) -> ImageSource {
    ImageSource::Custom(Arc::new(move |window: &mut Window, _: &mut App| {
        let size = (logical * window.scale_factor()).round().max(1.) as u32;
        let key = Key { origin: origin.clone(), size };
        Some(ready_image(&key))
    }))
}

/// An image file (PNG, JPEG or SVG) drawn `logical` px square.
pub fn file(path: impl Into<PathBuf>, logical: f32) -> ImageSource {
    source(Origin::File(path.into()), logical)
}

/// Straight-alpha BGRA pixels drawn `logical` px square. The same `Arc` must come back
/// for the same picture: it is the cache key. Rasterized on the first paint, so a tray
/// icon that changes does not paint an empty frame while the asset loader catches up.
pub fn pixmap(pixels: Arc<TrayPixels>, logical: f32) -> ImageSource {
    ready_source(Origin::Pixmap(Pixels(pixels)), logical)
}

/// Drops every size cached for a file no longer shown, with its GPU image.
pub fn forget_file(path: &Path, cx: &mut App) {
    let keys: Vec<Key> = LOADED.with(|l| {
        let mut l = l.borrow_mut();
        let gone: Vec<Key> = l.iter().filter(|k| matches!(&k.origin, Origin::File(p) if p == path))
            .cloned().collect();
        for k in &gone {
            l.remove(k);
        }
        gone
    });
    for key in keys {
        if let Some(Ok(image)) = cx.fetch_asset::<IconLoader>(&key) {
            cx.drop_image(image, None);
        }
        cx.remove_asset::<IconLoader>(&key);
    }
}

/// A synchronous tray pixmap lives only in READY. Probing GPUI's async loader for
/// this key would start another rasterization just to remove the unused asset.
pub fn forget_pixmap(pixels: &Arc<TrayPixels>, cx: &mut App) {
    for image in take_ready_pixmap(pixels) {
        cx.drop_image(image, None);
    }
}

fn take_ready_pixmap(pixels: &Arc<TrayPixels>) -> Vec<Arc<RenderImage>> {
    let mut images = Vec::new();
    READY.with(|r| r.borrow_mut().retain(|key, image| {
        let remove = matches!(&key.origin, Origin::Pixmap(p) if Arc::ptr_eq(&p.0, pixels));
        if remove {
            images.push(Arc::clone(image));
        }
        !remove
    }));
    images
}

fn io_error(kind: std::io::ErrorKind, message: &'static str) -> ImageCacheError {
    ImageCacheError::Io(Arc::new(std::io::Error::new(kind, message)))
}

fn read_file_bounded(path: &Path) -> Result<Vec<u8>, ImageCacheError> {
    let metadata = std::fs::metadata(path).map_err(|e| ImageCacheError::Io(Arc::new(e)))?;
    if !metadata.is_file() {
        return Err(io_error(
            std::io::ErrorKind::InvalidInput,
            "icon path is not a regular file",
        ));
    }
    if metadata.len() > MAX_ICON_FILE_BYTES {
        return Err(io_error(
            std::io::ErrorKind::InvalidData,
            "icon file exceeds the size limit",
        ));
    }
    let file = File::open(path).map_err(|e| ImageCacheError::Io(Arc::new(e)))?;
    let opened = file.metadata().map_err(|e| ImageCacheError::Io(Arc::new(e)))?;
    if !opened.is_file() {
        return Err(io_error(
            std::io::ErrorKind::InvalidInput,
            "icon path is not a regular file",
        ));
    }
    let mut bytes = Vec::with_capacity(opened.len().min(MAX_ICON_FILE_BYTES) as usize);
    let mut limited = file.take(MAX_ICON_FILE_BYTES + 1);
    limited
        .read_to_end(&mut bytes)
        .map_err(|e| ImageCacheError::Io(Arc::new(e)))?;
    if bytes.len() as u64 > MAX_ICON_FILE_BYTES {
        return Err(io_error(
            std::io::ErrorKind::InvalidData,
            "icon file exceeds the size limit",
        ));
    }
    Ok(bytes)
}

/// SVGZ is gzip-compressed SVG. Its decompression is unbounded, so it is refused before
/// usvg; ordinary UTF-8 SVG is unaffected.
fn is_svgz(path: &Path, bytes: &[u8]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("svgz"))
        || bytes.starts_with(&[0x1f, 0x8b])
}

fn svg_options() -> usvg::Options<'static> {
    // No base directory, and arbitrary `xlink:href` strings are ignored: only embedded
    // raster data URLs are resolved. External files/URLs and nested SVG/SVGZ data are
    // never parsed (nested gzip SVG would bypass the top-level SVGZ decompression guard).
    usvg::Options {
        resources_dir: None,
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(
                |mime: &str, data: Arc<Vec<u8>>, _: &usvg::Options| match mime {
                    "image/png" => Some(usvg::ImageKind::PNG(data)),
                    "image/jpg" | "image/jpeg" => Some(usvg::ImageKind::JPEG(data)),
                    "image/gif" => Some(usvg::ImageKind::GIF(data)),
                    "image/webp" => Some(usvg::ImageKind::WEBP(data)),
                    _ => None,
                },
            ),
            resolve_string: Box::new(|_: &str, _: &usvg::Options| None),
        },
        ..Default::default()
    }
}

fn load_file(path: &Path, size: u32) -> Result<RgbaImage, ImageCacheError> {
    let bytes = read_file_bounded(path)?;
    let is_svg = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("svg") || e.eq_ignore_ascii_case("svgz"));
    if is_svg {
        if is_svgz(path, &bytes) {
            return Err(ImageCacheError::Asset("SVGZ/gzip icons are not supported".into()));
        }
        let options = svg_options();
        let tree = usvg::Tree::from_data(&bytes, &options).map_err(|e| ImageCacheError::Usvg(Arc::new(e)))?;
        return render_svg(&tree, size).ok_or_else(|| ImageCacheError::Asset("empty svg".into()));
    }
    let mut reader = ImageReader::new(Cursor::new(bytes.as_slice()))
        .with_guessed_format()
        .map_err(|e| ImageCacheError::Io(Arc::new(e)))?;
    let format = reader.format();
    if !supported_raster_format(format) {
        return Err(ImageCacheError::Asset("unsupported image format".into()));
    }
    if format == Some(ImageFormat::Png) {
        validate_png_chunks(bytes.as_slice()).map_err(|e| ImageCacheError::Asset(e.into()))?;
    }
    reader.limits(icon_limits());
    let mut rgba = reader.decode().map_err(|e| ImageCacheError::Image(Arc::new(e)))?.into_rgba8();
    let (width, height) = rgba.dimensions();
    if !decoded_dimensions_within_limits(width, height) {
        return Err(ImageCacheError::Asset("image exceeds the dimension limits".into()));
    }
    swap_red_blue(&mut rgba);
    Ok(fit(width, height, rgba.into_raw(), size))
}

fn checked_pixel_count(width: u32, height: u32) -> Option<u64> {
    (width as u64)
        .checked_mul(height as u64)
        .filter(|&pixels| pixels > 0 && pixels <= MAX_IMAGE_PIXELS)
}

fn decoded_dimensions_within_limits(width: u32, height: u32) -> bool {
    width <= MAX_IMAGE_DIMENSION
        && height <= MAX_IMAGE_DIMENSION
        && checked_pixel_count(width, height).is_some()
}

fn icon_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    limits
}

fn supported_raster_format(format: Option<ImageFormat>) -> bool {
    matches!(format, Some(ImageFormat::Png | ImageFormat::Jpeg))
}

/// Minimal pre-flight PNG chunk walk: every declared chunk must fit inside the buffer and
/// PLTE must have a whole number of RGB triplets. png 0.18.1 panics on a PLTE length that
/// is not a multiple of 3, so reject it before handing the bytes to the decoder.
fn validate_png_chunks(bytes: &[u8]) -> Result<(), &'static str> {
    const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    if !bytes.starts_with(&PNG_SIGNATURE) {
        return Err("invalid PNG signature");
    }
    let mut pos = PNG_SIGNATURE.len();
    loop {
        if bytes.len() - pos < 12 {
            if pos == bytes.len() {
                return Err("PNG has no IEND chunk");
            }
            return Err("truncated PNG chunk header");
        }
        let length = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let Some(end) = pos.checked_add(12).and_then(|end| end.checked_add(length)) else {
            return Err("PNG chunk length overflows");
        };
        if end > bytes.len() {
            return Err("PNG chunk extends past the end of the file");
        }
        if kind == b"PLTE".as_slice() && (length == 0 || length > 768 || !length.is_multiple_of(3)) {
            return Err("invalid PNG PLTE length");
        }
        pos = end;
        if kind == b"IEND".as_slice() {
            return Ok(());
        }
    }
}

/// Renders the SVG straight into a `size` square, aspect kept and centred, as BGRA.
fn render_svg(tree: &usvg::Tree, size: u32) -> Option<RgbaImage> {
    let (w, h) = (tree.size().width(), tree.size().height());
    if w <= 0. || h <= 0. {
        return None;
    }
    let side = size as f32;
    let scale = side / w.max(h);
    let transform = tiny_skia::Transform::from_scale(scale, scale)
        .post_translate((side - w * scale) / 2., (side - h * scale) / 2.);
    let mut canvas = tiny_skia::Pixmap::new(size, size)?;
    resvg::render(tree, transform, &mut canvas.as_mut());
    // tiny-skia is premultiplied RGBA; GPUI wants straight BGRA.
    let mut out = RgbaImage::new(size, size);
    for (dst, src) in out.pixels_mut().zip(canvas.pixels()) {
        let c = src.demultiply();
        *dst = Rgba([c.blue(), c.green(), c.red(), c.alpha()]);
    }
    Some(out)
}

fn swap_red_blue(image: &mut RgbaImage) {
    for p in image.pixels_mut() {
        p.0.swap(0, 2);
    }
}

/// Present the same premultiplied samples to Lanczos without allocating a second
/// full-size image (16 bytes per source pixel).
struct Premultiplied<'a>(ImageBuffer<Rgba<u8>, &'a [u8]>);

impl GenericImageView for Premultiplied<'_> {
    type Pixel = Rgba<f32>;

    fn dimensions(&self) -> (u32, u32) {
        self.0.dimensions()
    }

    fn get_pixel(&self, x: u32, y: u32) -> Self::Pixel {
        let [r, g, b, a] = self.0.get_pixel(x, y).0.map(|c| c as f32 / 255.);
        Rgba([r * a, g * a, b * a, a])
    }
}

/// Resample straight-alpha pixels to a centred square, preserving aspect ratio.
/// Premultiplying avoids colour bleed from transparent pixels during filtering.
/// Oversized or malformed inputs produce a transparent square.
pub fn fit(width: u32, height: u32, pixels: Vec<u8>, size: u32) -> RgbaImage {
    fit_pixels(width, height, Cow::Owned(pixels), size)
}

fn fit_pixels(width: u32, height: u32, pixels: Cow<'_, [u8]>, size: u32) -> RgbaImage {
    if checked_pixel_count(width, height).is_none() || size == 0 {
        return RgbaImage::new(size, size);
    }
    if width == size && height == size {
        return RgbaImage::from_raw(width, height, pixels.into_owned())
            .unwrap_or_else(|| RgbaImage::new(size, size));
    }
    let Some(src) = ImageBuffer::from_raw(width, height, pixels.as_ref()) else {
        return RgbaImage::new(size, size);
    };
    let scale = size as f32 / width.max(height) as f32;
    let w = ((width as f32 * scale).round() as u32).clamp(1, size);
    let h = ((height as f32 * scale).round() as u32).clamp(1, size);

    // Lanczos keeps small icons crisp; for big reductions `resize` widens the kernel to
    // cover every source pixel.
    let resized = imageops::resize(&Premultiplied(src), w, h, FilterType::Lanczos3);

    let mut out = RgbaImage::new(size, size);
    let (ox, oy) = ((size - w) / 2, (size - h) / 2);
    for (x, y, p) in resized.enumerate_pixels() {
        let [r, g, b, a] = p.0;
        let a = a.clamp(0., 1.);
        let px = if a <= 0. {
            [0, 0, 0, 0]
        } else {
            let c = |v: f32| ((v / a).clamp(0., 1.) * 255.).round() as u8;
            [c(r), c(g), c(b), (a * 255.).round() as u8]
        };
        out.put_pixel(x + ox, y + oy, Rgba(px));
    }
    out
}

// ---------- window previews ----------

/// Straight-alpha BGRA pixels at their final device size as an image that is ready to draw.
///
/// GPUI interprets the bytes of a `Frame` as BGRA regardless of the `Rgba<u8>` wrapper, so
/// the bytes are passed through unchanged. Going through `ImageSource::Custom` would put
/// the upload on GPUI's asset loader: the first frame would paint no image and the texture
/// would only appear a frame or two later. A `RenderImage` is uploaded synchronously by the
/// first paint instead.
pub fn preview_image(width: u32, height: u32, bgra: Arc<Vec<u8>>) -> Option<Arc<RenderImage>> {
    if width == 0 || height == 0 {
        return None;
    }
    let expected = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if bgra.len() != expected {
        return None;
    }
    // Reuse the capture buffer when this is its only owner; the cache keeps an Arc of
    // the same pixels, so only then is a copy needed.
    let pixels = Arc::try_unwrap(bgra).unwrap_or_else(|bgra| (*bgra).clone());
    let frame = ImageBuffer::<Rgba<u8>, _>::from_raw(width, height, pixels)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(frame)])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lazy_premultiplication_matches_materialized_lanczos() {
        for (width, height, w, h) in [
            (512, 768, 19, 28), (768, 512, 28, 19),
            (7, 5, 23, 16), (1, 21, 1, 9), (21, 1, 9, 1),
            (8, 8, 8, 8),
        ] {
            let rgba = RgbaImage::from_fn(width, height, |x, y| {
                Rgba([x as u8, y as u8, (x ^ y) as u8, (x * 11 + y * 17) as u8])
            });
            let expected = ImageBuffer::from_fn(width, height, |x, y| {
                let [r, g, b, a] = rgba.get_pixel(x, y).0.map(|c| c as f32 / 255.);
                Rgba([r * a, g * a, b * a, a])
            });
            let src = Premultiplied(ImageBuffer::from_raw(width, height, rgba.as_raw().as_slice()).unwrap());
            let lazy = imageops::resize(&src, w, h, FilterType::Lanczos3);
            let eager = imageops::resize(&expected, w, h, FilterType::Lanczos3);
            assert!(lazy.as_raw().iter().zip(eager.as_raw()).all(|(a, b)| a.to_bits() == b.to_bits()),
                "{width}×{height} -> {w}×{h}");
        }
    }

    #[test]
    fn compact_tray_source_preserves_straight_alpha_and_exact_device_pixels() {
        let (width, height) = (512, 289);
        let source: Vec<u8> = (0..height)
            .flat_map(|y| (0..width).flat_map(move |x| {
                let v = ((x / 32 + y / 16) % 4) as u8;
                [11 * v, 27 * v, 7 * v, 85 * v]
            }))
            .collect();
        let pixels = TrayPixels::new(width, height, source.clone());
        let TrayPixelStorage::Qoi(encoded) = &pixels.storage else {
            panic!("large graphical icon should be compact");
        };
        assert!(encoded.len() < source.len() / 4);
        for size in [16, 20, 24, 28, 32, 48, 71] {
            let original = fit_pixels(width, height, Cow::Borrowed(&source), size);
            assert_eq!(pixels.rasterize(size).unwrap(), original, "device size {size}");
        }
    }

    #[test]
    fn large_incompressible_tray_sources_stay_raw() {
        let mut state = 0x1234_abcd_u32;
        let source: Vec<u8> = (0..512 * 512 * 4).map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 24) as u8
        }).collect();
        let pixels = TrayPixels::new(512, 512, source.clone());
        assert_eq!(pixels.storage, TrayPixelStorage::Raw(source));
    }

    #[test]
    fn pixmaps_are_ready_on_the_first_paint() {
        let key = Key {
            origin: Origin::Pixmap(Pixels(Arc::new(TrayPixels::new(4, 4, vec![255; 4 * 4 * 4])))),
            size: 16,
        };
        let first = ready_image(&key).unwrap();
        let second = ready_image(&key).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(first.size(0).width.0, 16);
        assert_eq!(first.size(0).height.0, 16);
    }

    #[test]
    fn forgetting_a_tray_pixmap_releases_every_device_size_by_identity() {
        let pixels = Arc::new(TrayPixels::new(4, 4, vec![255; 64]));
        let same_bytes = Arc::new(TrayPixels::new(4, 4, vec![255; 64]));
        let key = |p: &Arc<TrayPixels>, size| Key {
            origin: Origin::Pixmap(Pixels(Arc::clone(p))), size,
        };
        let _ = ready_image(&key(&pixels, 16)).unwrap();
        let _ = ready_image(&key(&pixels, 20)).unwrap();
        let other = ready_image(&key(&same_bytes, 16)).unwrap();
        assert_eq!(take_ready_pixmap(&pixels).len(), 2);
        assert!(take_ready_pixmap(&pixels).is_empty());
        assert!(Arc::ptr_eq(&other, &ready_image(&key(&same_bytes, 16)).unwrap()));
        let _ = take_ready_pixmap(&same_bytes);
    }

    #[test]
    fn fits_into_square_keeping_aspect() {
        let out = fit(64, 32, vec![255; 64 * 32 * 4], 16);
        assert_eq!(out.dimensions(), (16, 16));
        // 16x8 in the middle, transparent bands above and below.
        assert_eq!(out.get_pixel(8, 1).0[3], 0);
        assert_eq!(out.get_pixel(8, 8).0, [255, 255, 255, 255]);
        assert_eq!(out.get_pixel(8, 14).0[3], 0);
    }

    #[test]
    fn averages_instead_of_skipping() {
        // A 1 px checkerboard of opaque white and transparent black shrunk 32x: every
        // output pixel covers half of each, so it is white at about half alpha. Point
        // sampling (what the GPU does) would give all-white or all-clear pixels.
        let n = 512;
        let mut pixels = vec![0u8; n * n * 4];
        for y in 0..n {
            for x in 0..n {
                if (x + y) % 2 == 0 {
                    pixels[(y * n + x) * 4..][..4].copy_from_slice(&[255, 255, 255, 255]);
                }
            }
        }
        let out = fit(n as u32, n as u32, pixels, 16);
        for p in out.pixels() {
            let [r, g, b, a] = p.0;
            assert!((110..=145).contains(&a), "alpha {a}");
            // Premultiplied filtering: no dark fringe from the transparent black.
            assert!(r > 240 && g > 240 && b > 240, "colour {:?}", p.0);
        }
    }

    #[test]
    fn keeps_exact_size() {
        let pixels: Vec<u8> = (0..16 * 16 * 4).map(|i| i as u8).collect();
        assert_eq!(fit(16, 16, pixels.clone(), 16).into_raw(), pixels);
    }

    #[test]
    fn renders_svg_at_target_size() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128"><rect x="0" y="0" width="64" height="128" fill="#ff0000"/></svg>"##;
        let tree = usvg::Tree::from_data(svg, &svg_options()).unwrap();
        let out = render_svg(&tree, 16).unwrap();
        assert_eq!(out.dimensions(), (16, 16));
        // Left half red (stored as BGRA), right half clear.
        assert_eq!(out.get_pixel(3, 8).0, [0, 0, 255, 255]);
        assert_eq!(out.get_pixel(12, 8).0[3], 0);
    }

    #[test]
    fn gzip_and_svgz_are_detected() {
        assert!(is_svgz(Path::new("icon.svgz"), b"<svg/>"));
        assert!(is_svgz(Path::new("icon.SVGZ"), b"<svg/>"));
        assert!(is_svgz(Path::new("icon.svg"), &[0x1f, 0x8b, 0x08]));
        assert!(!is_svgz(Path::new("icon.svg"), b"<svg/>"));
        assert!(!is_svgz(Path::new("icon.svg"), &[0x1f]));
    }

    #[test]
    fn svg_options_ignore_external_hrefs() {
        let options = svg_options();
        assert!(options.resources_dir.is_none());
        assert!((options.image_href_resolver.resolve_string)("/etc/passwd", &options).is_none());
        assert!(
            (options.image_href_resolver.resolve_string)("https://example.com/icon.png", &options)
                .is_none()
        );
        assert!(
            (options.image_href_resolver.resolve_data)("image/png", Arc::new(Vec::new()), &options)
                .is_some()
        );
        for mime in ["image/svg+xml", "text/plain"] {
            assert!(
                (options.image_href_resolver.resolve_data)(mime, Arc::new(Vec::new()), &options)
                    .is_none(),
                "nested SVG data must not recurse (mime {mime})"
            );
        }
    }

    fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&[0, 0, 0, 0]); // CRCs are not validated.
        out
    }

    fn png_with_chunks(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        for (kind, data) in chunks {
            out.extend_from_slice(&png_chunk(kind, data));
        }
        out
    }

    #[test]
    fn png_chunks_are_checked_before_decoding() {
        let ihdr = [0u8; 13];
        let plte_ok = [0u8; 3];
        let plte_bad = [0u8; 4];
        let empty: [u8; 0] = [];
        let valid = png_with_chunks(&[(b"IHDR", &ihdr), (b"PLTE", &plte_ok), (b"IEND", &empty)]);
        assert!(validate_png_chunks(&valid).is_ok());

        let bad_plte = png_with_chunks(&[(b"IHDR", &ihdr), (b"PLTE", &plte_bad), (b"IEND", &empty)]);
        assert!(validate_png_chunks(&bad_plte).is_err());

        let zero_plte = png_with_chunks(&[(b"PLTE", &empty), (b"IEND", &empty)]);
        assert!(validate_png_chunks(&zero_plte).is_err());

        let missing_iend = png_with_chunks(&[(b"IHDR", &ihdr)]);
        assert!(validate_png_chunks(&missing_iend).is_err());

        let mut truncated = valid.clone();
        truncated.truncate(valid.len() - 5);
        assert!(validate_png_chunks(&truncated).is_err());

        let mut truncated_header = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        truncated_header.extend_from_slice(&[0, 0, 0, 13, b'I', b'H']);
        assert!(validate_png_chunks(&truncated_header).is_err());

        let mut oversized_chunk = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        oversized_chunk.extend_from_slice(&u32::MAX.to_be_bytes());
        oversized_chunk.extend_from_slice(b"IDAT");
        oversized_chunk.extend_from_slice(&[0; 4]);
        assert!(validate_png_chunks(&oversized_chunk).is_err());

        assert!(validate_png_chunks(b"not a png").is_err());
    }

    #[test]
    fn raster_dimension_limits_are_enforced() {
        assert_eq!(checked_pixel_count(4096, 1024), Some(MAX_IMAGE_PIXELS));
        assert_eq!(checked_pixel_count(4096, 1025), None);
        assert_eq!(checked_pixel_count(u32::MAX, u32::MAX), None);
        assert_eq!(checked_pixel_count(0, 16), None);
        assert!(decoded_dimensions_within_limits(4096, 1024));
        assert!(!decoded_dimensions_within_limits(4096, 1025));
        assert!(!decoded_dimensions_within_limits(4097, 1));
        assert!(!decoded_dimensions_within_limits(0, 1));
    }

    #[test]
    fn only_png_and_jpeg_rasters_are_allowed() {
        assert!(supported_raster_format(Some(ImageFormat::Png)));
        assert!(supported_raster_format(Some(ImageFormat::Jpeg)));
        assert!(!supported_raster_format(Some(ImageFormat::Ico)));
        assert!(!supported_raster_format(Some(ImageFormat::Gif)));
        assert!(!supported_raster_format(None));
    }

    #[test]
    fn oversized_pixmap_fits_to_empty_image() {
        let out = fit(4096, 1025, Vec::new(), 16);
        assert_eq!(out.dimensions(), (16, 16));
        assert!(out.pixels().all(|p| p.0 == [0, 0, 0, 0]));
        let out = fit(u32::MAX, u32::MAX, Vec::new(), 8);
        assert_eq!(out.dimensions(), (8, 8));
        assert!(out.pixels().all(|p| p.0 == [0, 0, 0, 0]));
    }
    #[test]
    fn preview_image_keeps_bgra_byte_order() {
        let bgra = vec![10u8, 20, 30, 255, 200, 100, 50, 128, 40, 60, 80, 255, 1, 2, 3, 4];
        let image = preview_image(2, 2, Arc::new(bgra.clone())).unwrap();
        assert_eq!(image.size(0).width.0, 2);
        assert_eq!(image.size(0).height.0, 2);
        assert_eq!(image.as_bytes(0), Some(bgra.as_slice()));
        assert_eq!(image.as_bytes(1), None);
    }

    #[test]
    fn preview_image_rejects_mismatched_bounds() {
        // Shorter and longer buffers than width * height * 4 are both rejected.
        assert!(preview_image(2, 2, Arc::new(vec![0; 15])).is_none());
        assert!(preview_image(2, 2, Arc::new(vec![0; 17])).is_none());
        // Zero sides and dimensions whose byte size overflows usize are rejected.
        assert!(preview_image(0, 2, Arc::new(Vec::new())).is_none());
        assert!(preview_image(2, 0, Arc::new(Vec::new())).is_none());
        assert!(preview_image(u32::MAX, u32::MAX, Arc::new(vec![0; 16])).is_none());
    }
}
