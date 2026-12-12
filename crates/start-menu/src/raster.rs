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

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{App, Asset, ImageCacheError, ImageSource, RenderImage, Window};
use image::imageops::{self, FilterType};
use image::{Frame, ImageBuffer, Rgba, RgbaImage};
use resvg::{tiny_skia, usvg};

/// Where the pixels come from.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Origin {
    File(PathBuf),
    /// Straight-alpha BGRA, compared by identity: hashing a 1 MiB buffer every frame
    /// would cost more than the drawing.
    Pixmap(Pixels),
}

#[derive(Clone)]
struct Pixels {
    width: u32,
    height: u32,
    bgra: Arc<Vec<u8>>,
}

impl PartialEq for Pixels {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.bgra, &other.bgra)
    }
}
impl Eq for Pixels {}
impl Hash for Pixels {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (Arc::as_ptr(&self.bgra) as usize).hash(state);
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
    /// Keys handed to an asset loader or a synchronous source, so `forget` can find every
    /// size of a source.
    static LOADED: RefCell<HashSet<Key>> = RefCell::new(HashSet::new());
    /// Pixmaps already rasterized. They never touch the asset loader, so without this map
    /// every paint would resample them again.
    static READY: RefCell<HashMap<Key, Arc<RenderImage>>> = RefCell::new(HashMap::new());
}

fn rasterize(origin: &Origin, size: u32) -> Result<Arc<RenderImage>, ImageCacheError> {
    let bgra = match origin {
        Origin::File(path) => load_file(path, size)?,
        Origin::Pixmap(p) => fit(p.width, p.height, p.bgra.as_ref().clone(), size),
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
        LOADED.with(|l| {
            let mut l = l.borrow_mut();
            if !l.contains(&key) {
                l.insert(key.clone());
            }
        });
        Some(ready_image(&key))
    }))
}

/// An image file (PNG, SVG, …) drawn `logical` px square.
pub fn file(path: impl Into<PathBuf>, logical: f32) -> ImageSource {
    source(Origin::File(path.into()), logical)
}

/// Straight-alpha BGRA pixels drawn `logical` px square. The same `Arc` must come back
/// for the same picture: it is the cache key. Rasterized on the first paint, so a tray
/// icon that changes does not paint an empty frame while the asset loader catches up.
pub fn pixmap(width: u32, height: u32, bgra: Arc<Vec<u8>>, logical: f32) -> ImageSource {
    ready_source(Origin::Pixmap(Pixels { width, height, bgra }), logical)
}

/// Drops every size cached for a file or pixmap that is no longer shown, with its texture.
pub fn forget_file(path: &Path, cx: &mut App) {
    forget(|o| matches!(o, Origin::File(p) if p == path), cx);
}

pub fn forget_pixmap(bgra: &Arc<Vec<u8>>, cx: &mut App) {
    forget(|o| matches!(o, Origin::Pixmap(p) if Arc::ptr_eq(&p.bgra, bgra)), cx);
}

fn forget(matches: impl Fn(&Origin) -> bool, cx: &mut App) {
    let keys: Vec<Key> = LOADED.with(|l| {
        let mut l = l.borrow_mut();
        let gone: Vec<Key> = l.iter().filter(|k| matches(&k.origin)).cloned().collect();
        for k in &gone {
            l.remove(k);
        }
        gone
    });
    for key in keys {
        let ready = READY.with(|r| r.borrow_mut().remove(&key));
        if let Some(image) = ready {
            cx.drop_image(image, None);
        }
        if let Some(Ok(image)) = cx.fetch_asset::<IconLoader>(&key) {
            cx.drop_image(image, None);
        }
        cx.remove_asset::<IconLoader>(&key);
    }
}

fn load_file(path: &Path, size: u32) -> Result<RgbaImage, ImageCacheError> {
    let bytes = std::fs::read(path).map_err(|e| ImageCacheError::Io(Arc::new(e)))?;
    let is_svg = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("svg") || e.eq_ignore_ascii_case("svgz"));
    if is_svg {
        let options = usvg::Options { resources_dir: path.parent().map(Path::to_path_buf), ..Default::default() };
        let tree = usvg::Tree::from_data(&bytes, &options).map_err(|e| ImageCacheError::Usvg(Arc::new(e)))?;
        return render_svg(&tree, size).ok_or_else(|| ImageCacheError::Asset("empty svg".into()));
    }
    let mut rgba = image::load_from_memory(&bytes).map_err(|e| ImageCacheError::Image(Arc::new(e)))?.into_rgba8();
    swap_red_blue(&mut rgba);
    let (width, height) = rgba.dimensions();
    Ok(fit(width, height, rgba.into_raw(), size))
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

/// Resamples straight-alpha 4-channel pixels (alpha last; the colour order is kept) into a
/// `size` square, aspect kept and centred. Filtering runs on premultiplied floats: on
/// straight alpha the colour of transparent pixels (often black) bleeds into the edges.
pub fn fit(width: u32, height: u32, pixels: Vec<u8>, size: u32) -> RgbaImage {
    let Some(src) = RgbaImage::from_raw(width, height, pixels) else {
        return RgbaImage::new(size, size);
    };
    if width == size && height == size {
        return src;
    }
    let scale = size as f32 / width.max(height) as f32;
    let w = ((width as f32 * scale).round() as u32).clamp(1, size);
    let h = ((height as f32 * scale).round() as u32).clamp(1, size);

    let premultiplied: ImageBuffer<Rgba<f32>, Vec<f32>> = ImageBuffer::from_fn(width, height, |x, y| {
        let [r, g, b, a] = src.get_pixel(x, y).0.map(|c| c as f32 / 255.);
        Rgba([r * a, g * a, b * a, a])
    });
    // Lanczos keeps small icons crisp; for big reductions `resize` widens the kernel to
    // cover every source pixel.
    let resized = imageops::resize(&premultiplied, w, h, FilterType::Lanczos3);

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

/// BGRA pixels at their final device size as an image that is ready to draw.
///
/// Going through `ImageSource::Custom` would put the conversion on GPUI's asset loader:
/// the first frame would paint no image and the texture would only appear a frame or two
/// later. A `RenderImage` is uploaded synchronously by the first paint instead.
pub fn preview_image(width: u32, height: u32, bgra: Arc<Vec<u8>>) -> Option<Arc<RenderImage>> {
    let rgba: Vec<u8> = bgra
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[2], p[1], p[0], p[3]])
        .collect();
    let frame = ImageBuffer::<Rgba<u8>, _>::from_raw(width, height, rgba)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(frame)])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixmaps_are_ready_on_the_first_paint() {
        let key = Key {
            origin: Origin::Pixmap(Pixels {
                width: 4,
                height: 4,
                bgra: Arc::new(vec![255; 4 * 4 * 4]),
            }),
            size: 16,
        };
        let first = ready_image(&key).unwrap();
        let second = ready_image(&key).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(first.size(0).width.0, 16);
        assert_eq!(first.size(0).height.0, 16);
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
        let tree = usvg::Tree::from_data(svg, &usvg::Options::default()).unwrap();
        let out = render_svg(&tree, 16).unwrap();
        assert_eq!(out.dimensions(), (16, 16));
        // Left half red (stored as BGRA), right half clear.
        assert_eq!(out.get_pixel(3, 8).0, [0, 0, 255, 255]);
        assert_eq!(out.get_pixel(12, 8).0[3], 0);
    }
}
