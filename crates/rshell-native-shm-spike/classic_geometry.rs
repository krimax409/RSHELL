//! Logical Classic geometry and premultiplied wl_shm painting primitives.
//! Keep placement/input in logical coordinates, independent of the raster scale.

use std::ops::Range;

pub const BAR_HEIGHT: u32 = 40;
pub const HOT_EDGE: u32 = 2;
pub const PANEL_WIDTH: f32 = 640.;
pub const PANEL_HEIGHT: f32 = 720.;
pub const PANEL_GAP: f32 = 12.;
pub const TRAY_CELL: f32 = 28.;
pub const TASK_CELL: f32 = 44.;
pub const TILE_WIDTH: f32 = 96.;
pub const TILE_HEIGHT: f32 = 88.;
pub const MENU_PAD: f32 = 32.;
pub const MENU_BODY_TOP: f32 = 99.;
pub const MENU_FOOTER_HEIGHT: f32 = 56.;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}
impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    pub fn right(self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(self) -> f32 {
        self.y + self.h
    }
    pub fn mid_x(self) -> f32 {
        self.x + self.w * 0.5
    }
    pub fn mid_y(self) -> f32 {
        self.y + self.h * 0.5
    }
    pub fn union(self, other: Self) -> Self {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Self::new(
            x,
            y,
            self.right().max(other.right()) - x,
            self.bottom().max(other.bottom()) - y,
        )
    }
    pub fn contains(self, x: f64, y: f64) -> bool {
        (self.x as f64..self.right() as f64).contains(&x)
            && (self.y as f64..self.bottom() as f64).contains(&y)
    }
    pub fn intersection(self, other: Self) -> Self {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        Self::new(
            x,
            y,
            (self.right().min(other.right()) - x).max(0.),
            (self.bottom().min(other.bottom()) - y).max(0.),
        )
    }
    pub fn intersects(self, other: Self) -> bool {
        let rect = self.intersection(other);
        rect.w > 0. && rect.h > 0.
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MenuPlacement {
    pub rect: Rect,
    pub zoom: f32,
}
impl MenuPlacement {
    pub fn fit(width: u32, height: u32, requested: f32, obstructing_bar: bool) -> Option<Self> {
        let width = width as f32;
        let height = height as f32;
        let bar_margin = if obstructing_bar {
            BAR_HEIGHT as f32
        } else {
            0.
        };
        if width <= 0. || height <= bar_margin {
            return None;
        }
        let requested = if requested.is_finite() {
            requested.clamp(0.75, 1.25)
        } else {
            1.
        };
        let zoom = requested
            .min(width / (PANEL_WIDTH + 16.))
            .min((height - bar_margin) / (PANEL_HEIGHT + PANEL_GAP + 8.));
        let w = PANEL_WIDTH * zoom;
        let h = PANEL_HEIGHT * zoom;
        Some(Self {
            rect: Rect::new(
                (width - w) * 0.5,
                height - bar_margin - PANEL_GAP * zoom - h,
                w,
                h,
            ),
            zoom,
        })
    }

    /// Integer Wayland subsurface position; the logical box is rounded only once.
    pub fn surface_box(self) -> (i32, i32, u32, u32) {
        let x = self.rect.x.round();
        let y = self.rect.y.round();
        (
            x as i32,
            y as i32,
            (self.rect.right().round() - x).max(1.) as u32,
            (self.rect.bottom().round() - y).max(1.) as u32,
        )
    }

    pub fn local(self, x: f64, y: f64) -> (f64, f64) {
        let (left, top, w, h) = self.surface_box();
        (
            (x - f64::from(left)) * f64::from(PANEL_WIDTH) / f64::from(w),
            (y - f64::from(top)) * f64::from(PANEL_HEIGHT) / f64::from(h),
        )
    }
}

pub fn task_slots(width: f32) -> usize {
    if width < 750. {
        1
    } else if width < 930. {
        2
    } else if width < 1100. {
        3
    } else {
        (((width - 1300.) / TASK_CELL).floor().max(4.)) as usize
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BarPlacement {
    pub start: Rect,
    pub tasks_left: f32,
    pub direct_tasks: usize,
    pub overflow_tasks: usize,
    pub workspace_room: f32,
    pub tray_slots: usize,
    pub compact: bool,
    pub minimal: bool,
}
impl BarPlacement {
    pub fn fit(width: u32, task_count: usize, layout_count: usize) -> Self {
        let width = width as f32;
        let slots = task_slots(width);
        let visible = task_count.min(slots);
        let overflow = task_count > slots;
        let side = ((width - 46. - TASK_CELL * visible as f32) * 0.5).max(0.);
        let minimal = width < 500.;
        let compact = width < 960.;
        let controls = if minimal {
            124.
        } else {
            196. + 38. * (if compact { 1 } else { layout_count.max(1) }) as f32
        };
        Self {
            // The stock flanks have equal flex content widths but different
            // paddings (28 on the left, 18 on the right).
            start: Rect::new(side + 5., 6., 40., 28.),
            tasks_left: side + 51.,
            direct_tasks: visible - usize::from(overflow),
            overflow_tasks: if overflow {
                task_count - visible + 1
            } else {
                0
            },
            workspace_room: (side - 32.).max(0.),
            tray_slots: ((side - controls) / TRAY_CELL).floor().max(1.) as usize,
            compact,
            minimal,
        }
    }
}

pub fn workspace_width(id: i64) -> f32 {
    14. + format!("{id:02}").len() as f32 * 8.
}

#[derive(Clone, Debug)]
pub struct TabRange {
    pub visible: Range<usize>,
    pub overflow: bool,
    pub width: f32,
}

/// Same contiguous expansion around the active workspace as the GPUI bar.
pub fn fit_tabs(ids: &[i64], active: i64, room: f32) -> TabRange {
    if ids.is_empty() || room <= 0. {
        return TabRange {
            visible: 0..0,
            overflow: false,
            width: 0.,
        };
    }
    let pivot = ids.binary_search(&active).unwrap_or(0);
    let mut bounds = pivot..pivot + 1;
    let mut tabs = workspace_width(ids[pivot]).min(room);
    let more = |range: &Range<usize>| {
        18. * (usize::from(range.start > 0) + usize::from(range.end < ids.len())) as f32
    };
    let overflow = tabs + more(&bounds) <= room;
    let cost = |range: &Range<usize>, tabs: f32| tabs + if overflow { more(range) } else { 0. };
    loop {
        let left = bounds.start.checked_sub(1);
        let right = (bounds.end < ids.len()).then_some(bounds.end);
        let visit = if pivot - bounds.start < bounds.end - pivot {
            [left, right]
        } else {
            [right, left]
        };
        let Some((new, width)) = visit.into_iter().flatten().find_map(|i| {
            let extended = bounds.start.min(i)..bounds.end.max(i + 1);
            let width = tabs + 2. + workspace_width(ids[i]);
            (cost(&extended, width) <= room).then_some((extended, width))
        }) else {
            break;
        };
        bounds = new;
        tabs = width;
    }
    TabRange {
        width: cost(&bounds, tabs),
        visible: bounds,
        overflow,
    }
}

pub type Color = [u8; 4];
pub const INK: Color = [0xec, 0xeb, 0xe6, 255];
pub const INK2: Color = [0x9c, 0x9b, 0x96, 255];
pub const INK3: Color = [0x5f, 0x5e, 0x5a, 255];
pub const ON_PAPER: Color = [12, 12, 12, 255];
pub const ACCENT: Color = [0xff, 0x6b, 0x1a, 255];
pub const RULE: Color = [255, 255, 255, 0x1a];
pub const STRONG: Color = [255, 255, 255, 0x38];
pub const HOVER: Color = [255, 255, 255, 0x0d];
pub const PRESS: Color = [255, 255, 255, 0x17];

pub fn ground(opacity: f32) -> Color {
    let a = if opacity.is_finite() {
        opacity.clamp(0., 1.)
    } else {
        0.78
    };
    [12, 12, 12, (a * 255.).round() as u8]
}

fn mul8(x: u8, y: u8) -> u8 {
    ((u16::from(x) * u16::from(y) + 127) / 255) as u8
}

pub(crate) fn premultiplied_bgra([red, green, blue, alpha]: Color) -> Color {
    [mul8(blue, alpha), mul8(green, alpha), mul8(red, alpha), alpha]
}

fn over(dst: &mut [u8], bgra: Color) {
    let keep = 255 - bgra[3];
    for (out, src) in dst.iter_mut().zip(bgra) {
        *out = src.saturating_add(mul8(*out, keep));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pixels {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

/// One small SHM frame. No allocation, color conversion, or process-wide cache here.
pub struct Canvas<'a> {
    pub bytes: &'a mut [u8],
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    pub sx: f32,
    pub sy: f32,
    pub clip: Rect,
    damage: Pixels,
}
impl<'a> Canvas<'a> {
    pub fn new(
        bytes: &'a mut [u8],
        width: u32,
        height: u32,
        logical_width: f32,
        logical_height: f32,
    ) -> Option<Self> {
        let (width, height) = (width as usize, height as usize);
        let stride = width.checked_mul(4)?;
        if width == 0
            || height == 0
            || stride.checked_mul(height)? > bytes.len()
            || !logical_width.is_finite()
            || logical_width <= 0.
            || !logical_height.is_finite()
            || logical_height <= 0.
        {
            return None;
        }
        Some(Self {
            bytes,
            width,
            height,
            stride,
            sx: width as f32 / logical_width,
            sy: height as f32 / logical_height,
            clip: Rect::new(0., 0., logical_width, logical_height),
            damage: Pixels {
                x: 0,
                y: 0,
                w: width,
                h: height,
            },
        })
    }

    /// Clear and repaint an exact buffer-local damage box. Take floor/ceil
    /// first in physical space rather than using the layout's nearest rounding.
    pub fn restrict_damage(&mut self, r: Rect) -> Pixels {
        let x = (r.x * self.sx).floor().clamp(0., self.width as f32) as usize;
        let y = (r.y * self.sy).floor().clamp(0., self.height as f32) as usize;
        let right = (r.right() * self.sx).ceil().clamp(0., self.width as f32) as usize;
        let bottom = (r.bottom() * self.sy).ceil().clamp(0., self.height as f32) as usize;
        let damage = Pixels {
            x,
            y,
            w: right.saturating_sub(x),
            h: bottom.saturating_sub(y),
        };
        self.damage = damage;
        for row in y..y + damage.h {
            let start = row * self.stride + 4 * x;
            self.bytes[start..start + 4 * damage.w].fill(0);
        }
        damage
    }

    pub fn painting(&self, rect: Rect) -> bool {
        let p = self.pixels(rect);
        p.w > 0 && p.h > 0
    }

    pub fn pixels(&self, rect: Rect) -> Pixels {
        let rect = rect.intersection(self.clip);
        let x = (rect.x * self.sx).round().clamp(0., self.width as f32) as usize;
        let y = (rect.y * self.sy).round().clamp(0., self.height as f32) as usize;
        let right = (rect.right() * self.sx)
            .round()
            .clamp(0., self.width as f32) as usize;
        let bottom = (rect.bottom() * self.sy)
            .round()
            .clamp(0., self.height as f32) as usize;
        let d = self.damage;
        let (x, y) = (x.max(d.x), y.max(d.y));
        Pixels {
            x,
            y,
            w: right.min(d.x + d.w).saturating_sub(x),
            h: bottom.min(d.y + d.h).saturating_sub(y),
        }
    }

    pub fn fill(&mut self, r: Rect, color: Color) {
        let alpha = color[3];
        if alpha == 0 {
            return;
        }
        let bgra = premultiplied_bgra(color);
        let p = self.pixels(r);
        if p.w == 0 || p.h == 0 {
            return;
        }
        for y in p.y..p.y + p.h {
            let start = y * self.stride + p.x * 4;
            for pixel in self.bytes[start..start + p.w * 4].chunks_exact_mut(4) {
                if alpha == 255 {
                    pixel.copy_from_slice(&bgra);
                } else {
                    over(pixel, bgra);
                }
            }
        }
    }

    pub fn frame(&mut self, r: Rect, line: f32, color: Color) {
        let t = line.min(r.w * 0.5).min(r.h * 0.5);
        self.fill(Rect::new(r.x, r.y, r.w, t), color);
        self.fill(Rect::new(r.x, r.bottom() - t, r.w, t), color);
        self.fill(Rect::new(r.x, r.y + t, t, r.h - 2. * t), color);
        self.fill(Rect::new(r.right() - t, r.y + t, t, r.h - 2. * t), color);
    }

    pub fn crosshair(&mut self, x: f32, y: f32, color: Color) {
        self.fill(Rect::new(x - 3.5, y - 0.5, 7., 1.), color);
        self.fill(Rect::new(x - 0.5, y - 3.5, 1., 3.), color);
        self.fill(Rect::new(x - 0.5, y + 0.5, 1., 3.), color);
    }

    pub fn brackets(&mut self, r: Rect, arm: f32, inset: f32, color: Color) {
        let (l, t, right, bottom) = (
            r.x + inset,
            r.y + inset,
            r.right() - inset,
            r.bottom() - inset,
        );
        for x in [l, right - arm] {
            self.fill(Rect::new(x, t, arm, 1.), color);
            self.fill(Rect::new(x, bottom - 1., arm, 1.), color);
        }
        for x in [l, right - 1.] {
            self.fill(Rect::new(x, t + 1., 1., arm - 1.), color);
            self.fill(Rect::new(x, bottom - arm, 1., arm - 1.), color);
        }
    }

    /// Sample bounded straight-alpha BGRA from a window thumbnail.
    pub fn thumbnail(&mut self, r: Rect, width: u32, height: u32, source: &[u8]) {
        if width == 0
            || height == 0
            || width > 448
            || height > 250
            || r.w <= 0.
            || r.h <= 0.
            || source.len() != 4 * width as usize * height as usize
        {
            return;
        }
        let p = self.pixels(r);
        if p.w == 0 || p.h == 0 {
            return;
        }
        let source_stride = width as usize * 4;
        // The horizontal sampling map is the same for every row. Keep only a
        // small stripe on the stack, so preview paint needs no extra heap or
        // per-card cache even at larger fractional scales.
        let mut columns = [0_usize; 128];
        for left in (p.x..p.x + p.w).step_by(columns.len()) {
            let count = (p.x + p.w - left).min(columns.len());
            for (i, offset) in columns[..count].iter_mut().enumerate() {
                let x = left + i;
                let sx = (((x as f32 + 0.5) / self.sx - r.x) / r.w * width as f32)
                    .clamp(0., (width - 1) as f32) as usize;
                *offset = sx * 4;
            }
            for y in p.y..p.y + p.h {
                let sy = (((y as f32 + 0.5) / self.sy - r.y) / r.h * height as f32)
                    .clamp(0., (height - 1) as f32) as usize;
                let row = &source[sy * source_stride..(sy + 1) * source_stride];
                let pos = self.stride * y + 4 * left;
                let dst = &mut self.bytes[pos..pos + count * 4];
                for (out, &start) in dst.chunks_exact_mut(4).zip(&columns) {
                    let px = &row[start..start + 4];
                    match px[3] {
                        0 => {}
                        255 => out.copy_from_slice(px),
                        a => over(out, [mul8(px[0], a), mul8(px[1], a), mul8(px[2], a), a]),
                    }
                }
            }
        }
    }

    /// Sample premultiplied square art with clipping; geometry is logical, input bytes physical.
    pub fn icon(&mut self, rect: Rect, side: u32, source: &[u8]) {
        let side = side as usize;
        if side == 0
            || side > 1024
            || source.len() != 4 * side * side
            || rect.w <= 0.
            || rect.h <= 0.
        {
            return;
        }
        let p = self.pixels(rect);
        if p.w == 0 || p.h == 0 {
            return;
        }
        for y in p.y..p.y + p.h {
            let sy = (((y as f32 + 0.5) / self.sy - rect.y) / rect.h * side as f32)
                .floor()
                .clamp(0., (side - 1) as f32) as usize;
            for x in p.x..p.x + p.w {
                let sx = (((x as f32 + 0.5) / self.sx - rect.x) / rect.w * side as f32)
                    .floor()
                    .clamp(0., (side - 1) as f32) as usize;
                let start = 4 * (sy * side + sx);
                let dst = self.stride * y + 4 * x;
                over(
                    &mut self.bytes[dst..dst + 4],
                    source[start..start + 4].try_into().unwrap(),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn thumbnail_stripes_match_reference_at_fractional_clips_and_all_alphas() {
        fn reference(c: &mut Canvas<'_>, r: Rect, width: u32, height: u32, source: &[u8]) {
            let p = c.pixels(r);
            for y in p.y..p.y + p.h {
                let sy = (((y as f32 + 0.5) / c.sy - r.y) / r.h * height as f32)
                    .clamp(0., (height - 1) as f32) as usize;
                for x in p.x..p.x + p.w {
                    let sx = (((x as f32 + 0.5) / c.sx - r.x) / r.w * width as f32)
                        .clamp(0., (width - 1) as f32) as usize;
                    let start = 4 * (sy * width as usize + sx);
                    let px = &source[start..start + 4];
                    let dst = c.stride * y + 4 * x;
                    over(
                        &mut c.bytes[dst..dst + 4],
                        [
                            mul8(px[0], px[3]),
                            mul8(px[1], px[3]),
                            mul8(px[2], px[3]),
                            px[3],
                        ],
                    );
                }
            }
        }
        let mut prng = 43_u32;
        let mut random = || {
            prng ^= prng << 13;
            prng ^= prng >> 17;
            prng ^= prng << 5;
            prng as u8
        };
        for (physical_w, physical_h, logical_w, logical_h) in [
            (5, 6, 5., 6.),
            (256, 150, 256., 150.),
            (320, 188, 256., 150.),
            (512, 300, 256., 150.),
            (975, 460, 450., 230.),
        ] {
            for mode in 0..3 {
                let mut src = vec![0; 448 * 168 * 4];
                for rgba in src.chunks_exact_mut(4) {
                    rgba.copy_from_slice(&[
                        random(),
                        random(),
                        random(),
                        match mode {
                            0 => 0,
                            1 => 255,
                            _ => random(),
                        },
                    ]);
                }
                let rect = Rect::new(-8.1, 5.95, logical_w + 13.3, logical_h - 6.1);
                for clipped in [false, true] {
                    let mut a: Vec<_> =
                        (0..physical_w * physical_h * 4).map(|_| random()).collect();
                    let mut b = a.clone();
                    let canvas = |bytes| {
                        let mut c =
                            Canvas::new(bytes, physical_w, physical_h, logical_w, logical_h)
                                .unwrap();
                        if clipped {
                            c.clip = Rect::new(0.7, 1.15, logical_w - 3.2, logical_h - 3.6);
                            c.restrict_damage(Rect::new(
                                1.7,
                                1.95,
                                logical_w - 4.7,
                                logical_h - 4.8,
                            ));
                        }
                        c
                    };
                    reference(&mut canvas(&mut a), rect, 448, 168, &src);
                    canvas(&mut b).thumbnail(rect, 448, 168, &src);
                    assert!(
                        a == b,
                        "{physical_w}x{physical_h}, alpha mode {mode}, clipped={clipped}"
                    );
                }
            }
        }
    }

    #[test]
    fn rectangular_window_thumbnail_paints_pixels_and_rejects_bad_geometry() {
        let mut pixels = vec![0; 8];
        let mut canvas = Canvas::new(&mut pixels, 2, 1, 2., 1.).unwrap();
        let bounds = Rect::new(0., 0., 2., 1.);
        canvas.thumbnail(bounds, 2, 1, &[1, 2, 3]);
        assert_eq!(&*canvas.bytes, &[0; 8]);
        canvas.thumbnail(bounds, 2, 1, &[1, 2, 3, 255, 40, 20, 10, 128]);
        assert_eq!(&*canvas.bytes, &[1, 2, 3, 255, 20, 10, 5, 128]);
    }

    #[test]
    fn damaged_redraw_matches_full_frame_while_retaining_other_pixels_at_fractional_scale() {
        fn paint(c: &mut Canvas<'_>, changed: bool) {
            c.fill(Rect::new(0., 0., 8., 4.), ground(0.78));
            c.fill(
                Rect::new(1.3, 0.6, 2.3, 2.4),
                if changed { HOVER } else { PRESS },
            );
            c.fill(Rect::new(5., 0., 2., 4.), ACCENT);
        }
        let mut partial = [0; 10 * 5 * 4];
        let mut full = partial;
        paint(
            &mut Canvas::new(&mut partial, 10, 5, 8., 4.).unwrap(),
            false,
        );
        let mut c = Canvas::new(&mut partial, 10, 5, 8., 4.).unwrap();
        let p = c.restrict_damage(Rect::new(1., 0.5, 2.8, 2.6));
        assert_eq!((p.x, p.y, p.w, p.h), (1, 0, 4, 4));
        paint(&mut c, true);
        paint(&mut Canvas::new(&mut full, 10, 5, 8., 4.).unwrap(), true);
        assert_eq!(partial, full);
    }

    #[test]
    fn classic_menu_uses_full_overlay_coordinates_and_a_separate_bottom_gap() {
        let menu = MenuPlacement::fit(1152, 800, 1., true).unwrap();
        assert_eq!(menu.rect, Rect::new(256., 28., 640., 720.));
        let menu = MenuPlacement::fit(640, 480, 1.25, true).unwrap();
        assert!(menu.zoom < 0.75 && menu.rect.bottom() <= 440.);
        let (x, y, w, h) = menu.surface_box();
        assert_eq!(menu.local(f64::from(x), f64::from(y)), (0., 0.));
        assert_eq!(
            menu.local(f64::from(x) + f64::from(w), f64::from(y) + f64::from(h)),
            (640., 720.)
        );
        assert!(MenuPlacement::fit(100, 40, 1., true).is_none());
    }
    #[test]
    fn workspaces_stay_complete_and_actual_start_stays_at_the_middle_group() {
        let bar = BarPlacement::fit(1152, 28, 4);
        assert_eq!(bar.start, Rect::new(470., 6., 40., 28.));
        assert_eq!((bar.direct_tasks, bar.overflow_tasks), (3, 25));
        let tabs = fit_tabs(&(1..=99).collect::<Vec<_>>(), 99, bar.workspace_room);
        assert_eq!(tabs.visible.end, 99);
        assert!(tabs.width <= bar.workspace_room);
        let narrow = BarPlacement::fit(390, 40, 7);
        assert!(narrow.minimal && narrow.compact && narrow.tray_slots == 1);
        assert_eq!(narrow.direct_tasks, 0);
    }
    #[test]
    fn premultiplied_shm_preserves_alpha_and_non_integer_clip() {
        let mut words = [0; 5 * 5 * 4];
        let mut canvas = Canvas::new(&mut words, 5, 5, 4., 4.).unwrap();
        let whole = canvas.clip;
        canvas.fill(whole, [100, 50, 25, 128]);
        assert_eq!(&canvas.bytes[..4], &[13, 25, 50, 128]);
        canvas.clip = Rect::new(0., 0., 1., 1.);
        canvas.fill(whole, [255, 0, 0, 128]);
        assert_eq!(&canvas.bytes[..8], &[6, 12, 153, 192, 13, 25, 50, 128]);
        canvas.clip = whole;
        canvas.icon(Rect::new(-1., 0., 2., 2.), 1, &[10, 20, 30, 40]);
        assert_eq!(&canvas.bytes[4..8], &[13, 25, 50, 128]);
    }
}
