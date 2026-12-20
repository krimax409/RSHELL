//! Text and icon paint shared by the independent native bar and launcher surfaces.
//! Filesystem icons are queued only for visible cells, after submitting their frame.
use crate::{
    asset_glyphs,
    classic_geometry::{Canvas, Color, INK2, Rect},
    classic_icons::{Icon, IconCache},
    classic_text::{self, ClassicText, TextStyle, Weight},
};
use rshell_tray_core::TrayPixels;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

const MAX_REQUESTS: usize = 48;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct IconRequest {
    pub path: PathBuf,
    pub side: u32,
}

pub(crate) struct Painter {
    text: ClassicText,
    icons: IconCache,
    needs: Vec<IconRequest>,
}

impl Painter {
    pub fn new() -> Self {
        Self {
            text: ClassicText::new(),
            icons: IconCache::default(),
            needs: Vec::new(),
        }
    }

    pub fn with_fallback_paths(paths: impl IntoIterator<Item = PathBuf>) -> Self {
        Self {
            text: ClassicText::with_fallback_paths(paths),
            icons: IconCache::default(),
            needs: Vec::new(),
        }
    }

    pub fn release_fallbacks(&mut self) -> bool {
        self.text.release_configured_faces()
    }

    pub fn fallback_face_count(&self) -> usize {
        self.text.loaded_configured_faces()
    }

    fn style(
        canvas: &Canvas<'_>,
        size: f32,
        weight: Weight,
        color: Color,
        track: f32,
    ) -> TextStyle {
        TextStyle {
            px: size * canvas.sy,
            weight,
            rgba: color,
            tracking_px: track * canvas.sx,
        }
    }

    pub fn measure(
        &mut self,
        canvas: &Canvas<'_>,
        text: &str,
        size: f32,
        weight: Weight,
        track: f32,
    ) -> f32 {
        let style = Self::style(canvas, size, weight, [255; 4], track);
        self.text.measure_line(text, style).advance_px / canvas.sx
    }

    pub fn label(
        &mut self,
        c: &mut Canvas<'_>,
        rect: Rect,
        align: Align,
        text: &str,
        size: f32,
        weight: Weight,
        color: Color,
        track: f32,
    ) -> f32 {
        let style = Self::style(c, size, weight, color, track);
        let prepared = self.text.prepare_line(text, style);
        let metrics = prepared.metrics;
        let width = metrics.advance_px / c.sx;
        if !c.painting(rect) || metrics.glyphs == 0 {
            return width;
        }
        let x = match align {
            Align::Left => rect.x,
            Align::Center => rect.mid_x() - width * 0.5,
            Align::Right => rect.right() - width,
        };
        let baseline = rect.mid_y() * c.sy + (metrics.ascent_px - metrics.descent_px) * 0.5;
        let clip = c.pixels(rect);
        let raw = classic_text::Canvas {
            bytes: &mut *c.bytes,
            width: c.width as u32,
            height: c.height as u32,
            stride: c.stride,
        };
        self.text.draw_prepared(
            raw,
            classic_text::Clip {
                x: clip.x as i32,
                y: clip.y as i32,
                width: clip.w as u32,
                height: clip.h as u32,
            },
            x * c.sx,
            baseline,
            prepared,
        );
        width
    }

    /// Keep a normal fallback within its own box rather than stretching text or touching
    /// adjacent cells when a title is long. Shape each candidate to keep combining text valid.
    pub fn ellipsis(
        &mut self,
        c: &Canvas<'_>,
        text: &str,
        max: f32,
        size: f32,
        weight: Weight,
        track: f32,
    ) -> String {
        if self.measure(c, text, size, weight, track) <= max {
            return text.into();
        }
        if self.measure(c, "…", size, weight, track) > max {
            return String::new();
        }
        let mut ends: Vec<usize> = text.char_indices().map(|(i, _)| i).take(512).collect();
        if ends.is_empty() {
            return String::new();
        }
        let max_end = *ends.last().unwrap();
        if max_end != text.len() && ends.len() < 512 {
            ends.push(text.len());
        }
        let candidate = |i| format!("{}…", text[..ends[i]].trim_end());
        let index = ends.partition_point(|&e| {
            let prefix = format!("{}…", text[..e].trim_end());
            self.measure(c, &prefix, size, weight, track) <= max
        });
        candidate(index.saturating_sub(1).min(ends.len() - 1))
    }

    fn side(c: &Canvas<'_>, rect: Rect) -> u32 {
        (rect.w.max(rect.h) * c.sx.max(c.sy)).ceil().clamp(1., 160.) as u32
    }

    pub fn glyph(&mut self, c: &mut Canvas<'_>, rect: Rect, path: &'static str, color: Color) {
        if !c.painting(rect) {
            return;
        }
        let side = Self::side(c, rect);
        if let Some(icon) = self.icons.glyph(path, side, color) {
            c.icon(rect, icon.side(), icon.bgra());
        }
    }

    pub fn app_icon(&mut self, c: &mut Canvas<'_>, rect: Rect, path: Option<&Path>) {
        if !c.painting(rect) {
            return;
        }
        let side = Self::side(c, rect);
        if let Some(path) = path {
            if let Some(icon) = self.icons.cached_file(path, side) {
                c.icon(rect, icon.side(), icon.bgra());
                return;
            }
            if self.needs.len() < MAX_REQUESTS
                && !self.icons.has_file_result(path, side)
                && !self.needs.iter().any(|r| r.path == path && r.side == side)
            {
                self.needs.push(IconRequest {
                    path: path.to_owned(),
                    side,
                });
            }
        }
        let size = (rect.w.min(rect.h) * 0.85).min(26.);
        self.glyph(
            c,
            Rect::new(
                rect.mid_x() - size * 0.5,
                rect.mid_y() - size * 0.5,
                size,
                size,
            ),
            asset_glyphs::APP,
            INK2,
        );
    }

    pub fn tray_icon(&mut self, c: &mut Canvas<'_>, rect: Rect, pixels: &Arc<TrayPixels>) {
        if !c.painting(rect) {
            return;
        }
        let side = Self::side(c, rect);
        if let Some(icon) = self.icons.tray(pixels, side) {
            c.icon(rect, icon.side(), icon.bgra());
        }
    }

    pub fn take_requests(&mut self) -> Vec<IconRequest> {
        std::mem::take(&mut self.needs)
    }
    pub fn remember(&mut self, request: IconRequest, icon: Option<Icon>) -> bool {
        self.icons.remember_file(request.path, request.side, icon)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn legacy_label(
        painter: &mut Painter,
        c: &mut Canvas<'_>,
        rect: Rect,
        align: Align,
        text: &str,
        size: f32,
        weight: Weight,
        color: Color,
        track: f32,
    ) -> f32 {
        let style = Painter::style(c, size, weight, color, track);
        let metrics = painter.text.measure_line(text, style);
        let width = metrics.advance_px / c.sx;
        if !c.painting(rect) || metrics.glyphs == 0 {
            return width;
        }
        let x = match align {
            Align::Left => rect.x,
            Align::Center => rect.mid_x() - width * 0.5,
            Align::Right => rect.right() - width,
        };
        let baseline = rect.mid_y() * c.sy + (metrics.ascent_px - metrics.descent_px) * 0.5;
        let clip = c.pixels(rect);
        let raw = classic_text::Canvas {
            bytes: &mut *c.bytes,
            width: c.width as u32,
            height: c.height as u32,
            stride: c.stride,
        };
        painter.text.draw_line(
            raw,
            classic_text::Clip {
                x: clip.x as i32,
                y: clip.y as i32,
                width: clip.w as u32,
                height: clip.h as u32,
            },
            x * c.sx,
            baseline,
            text,
            style,
        );
        width
    }

    #[test]
    fn label_shapes_once_and_matches_legacy_pixels_for_alignment_scaling_and_damage() {
        for (w, h) in [(240u32, 90u32), (300, 113)] {
            for align in [Align::Left, Align::Center, Align::Right] {
                for clip in [
                    None,
                    Some(Rect::new(37., 14., 75., 16.)),
                    Some(Rect::new(0., 0., 1., 1.)),
                ] {
                    let rect = Rect::new(17.25, 10.5, 151., 28.);
                    let draw = |once: bool| {
                        let mut p = Painter::new();
                        let mut pixels = vec![47; (w * h * 4) as usize];
                        let mut c = Canvas::new(&mut pixels, w, h, 240., 90.).unwrap();
                        if let Some(clip) = clip {
                            c.restrict_damage(clip);
                        }
                        let visible = c.painting(rect);
                        let text = "Сверхдлинная строка — ёж и ё / fallback".repeat(4);
                        let color = [211, 199, 183, 255];
                        let width = if once {
                            p.label(&mut c, rect, align, &text, 13., Weight::Regular, color, 0.)
                        } else {
                            legacy_label(
                                &mut p,
                                &mut c,
                                rect,
                                align,
                                &text,
                                13.,
                                Weight::Regular,
                                color,
                                0.,
                            )
                        };
                        assert_eq!(p.text.shape_calls, if once || !visible { 1 } else { 2 });
                        (width.to_bits(), pixels)
                    };
                    assert_eq!(draw(true), draw(false));
                }
            }
        }
    }
}
