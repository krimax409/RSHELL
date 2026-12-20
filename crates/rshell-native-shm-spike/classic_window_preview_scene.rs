//! Taskbar preview chrome mirrored from start-menu/src/preview.rs and theme.rs.
//! Only paint and geometry live here; the capture and popup lifetime stay native.
use crate::{
    asset_glyphs::BAR_CLOSE,
    capture::Thumbnail,
    classic_geometry::{Canvas, Color, Rect},
    classic_painter::{Align, Painter},
    classic_text::Weight,
};

const FRAME: f32 = 1.;
const HEADER: f32 = 26.;
const IMAGE: f32 = 202.;
const FOOTER: f32 = 32.;
const INSET: f32 = 12.;
const GAP: f32 = 10.;
const CLOSE: f32 = 24.;
pub(crate) const SIZE: (u32, u32) = (360, (FRAME * 2. + HEADER + IMAGE + FOOTER) as u32);

const GROUND: Color = [0x0c, 0x0c, 0x0c, 0xff];
const SHEET: Color = [0x0f, 0x0f, 0x0f, 0xf5];
const INK: Color = [0xec, 0xeb, 0xe6, 0xff];
const INK2: Color = [0x9c, 0x9b, 0x96, 0xff];
const INK3: Color = [0x5f, 0x5e, 0x5a, 0xff];
const RULE: Color = [0xff, 0xff, 0xff, 0x38];
const HOVER: Color = [0xff, 0xff, 0xff, 0x0d];

pub(crate) fn class_label(class: &str) -> String {
    const MAX: usize = 24;
    if class.chars().count() > MAX {
        class
            .chars()
            .take(MAX - 1)
            .chain(['…'])
            .collect::<String>()
            .to_uppercase()
    } else {
        class.to_uppercase()
    }
}

struct Layout {
    header: Rect,
    image: Rect,
    close: Rect,
    footer: Rect,
}

impl Layout {
    fn new(bounds: Rect) -> Self {
        let x = bounds.x + FRAME;
        let y = bounds.y + FRAME;
        let w = (bounds.w - 2. * FRAME).max(0.);
        let h = (bounds.h - 2. * FRAME).max(0.);
        let header_h = HEADER.min(h);
        let footer_h = FOOTER.min(h - header_h);
        let image = Rect::new(x, y + header_h, w, h - header_h - footer_h);
        let footer = Rect::new(x, image.bottom(), w, footer_h);
        let padding = INSET.min(w * 0.5);
        let close_w = CLOSE.min(w - 2. * padding);
        let close_h = CLOSE.min(footer_h);
        Self {
            header: Rect::new(x, y, w, header_h),
            image,
            footer,
            close: Rect::new(
                footer.right() - padding - close_w,
                footer.mid_y() - close_h * 0.5,
                close_w,
                close_h,
            ),
        }
    }

    fn image_fit(&self, width: u32, height: u32) -> Rect {
        let r = self.image;
        let (w, h) = (width.max(1) as f32, height.max(1) as f32);
        let fit = (r.w / w).min(r.h / h);
        Rect::new(
            r.mid_x() - w * fit * 0.5,
            r.mid_y() - h * fit * 0.5,
            w * fit,
            h * fit,
        )
    }
}

/// Returns the visible close button's hitbox; the caller owns the actions.
pub(crate) fn paint(
    c: &mut Canvas<'_>,
    p: &mut Painter,
    bounds: Rect,
    thumb: &Thumbnail,
    title: &str,
    class_label: &str,
    workspace_label: &str,
    close_hovered: bool,
) -> Rect {
    let l = Layout::new(bounds);
    // Square corners and exactly one monochrome rule. Paint the translucent
    // sheet only where not covered by the opaque paper and picture surfaces.
    c.frame(bounds, FRAME, SHEET);
    c.frame(bounds, FRAME, RULE);
    c.fill(l.header, INK);
    c.fill(l.image, GROUND);
    c.thumbnail(
        l.image_fit(thumb.width, thumb.height),
        thumb.width,
        thumb.height,
        &thumb.bgra,
    );
    c.fill(l.footer, SHEET);

    let header = Rect::new(
        l.header.x + INSET,
        l.header.y,
        (l.header.w - 2. * INSET).max(0.),
        l.header.h,
    );
    let tag_w = p.measure(c, "WINDOW", 9.5, Weight::Semibold, 1.4);
    p.label(
        c,
        header,
        Align::Left,
        "WINDOW",
        9.5,
        Weight::Semibold,
        GROUND,
        1.4,
    );
    let class_x = header.x + tag_w + GAP;
    let class = Rect::new(
        class_x,
        header.y,
        (header.right() - class_x).max(0.),
        header.h,
    );
    let class_label = p.ellipsis(c, class_label, class.w, 9.5, Weight::Medium, 1.);
    p.label(
        c,
        class,
        Align::Right,
        &class_label,
        9.5,
        Weight::Medium,
        GROUND,
        1.,
    );

    let workspace_w = p.measure(c, workspace_label, 9.5, Weight::Medium, 1.);
    let workspace = Rect::new(
        l.close.x - GAP - workspace_w,
        l.footer.y,
        workspace_w,
        l.footer.h,
    );
    p.label(
        c,
        workspace,
        Align::Left,
        workspace_label,
        9.5,
        Weight::Medium,
        INK3,
        1.,
    );
    let title_x = l.footer.x + INSET;
    let title_rect = Rect::new(
        title_x,
        l.footer.y,
        (workspace.x - GAP - title_x).max(0.),
        l.footer.h,
    );
    let title = p.ellipsis(c, title, title_rect.w, 12., Weight::Regular, 0.);
    p.label(
        c,
        title_rect,
        Align::Left,
        &title,
        12.,
        Weight::Regular,
        INK,
        0.,
    );
    if close_hovered {
        c.fill(l.close, HOVER);
    }
    let glyph_size = 12_f32.min(l.close.w).min(l.close.h);
    if glyph_size > 0. {
        p.glyph(
            c,
            Rect::new(
                l.close.mid_x() - glyph_size * 0.5,
                l.close.mid_y() - glyph_size * 0.5,
                glyph_size,
                glyph_size,
            ),
            BAR_CLOSE,
            INK2,
        );
    }
    l.close
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stock_preview_keeps_gpios_logical_insets_and_aspect_ratio() {
        let l = Layout::new(Rect::new(0., 0., SIZE.0 as f32, SIZE.1 as f32));
        assert_eq!(l.header, Rect::new(1., 1., 358., 26.));
        assert_eq!(l.image, Rect::new(1., 27., 358., 202.));
        assert_eq!(l.footer, Rect::new(1., 229., 358., 32.));
        assert_eq!(l.close, Rect::new(323., 233., 24., 24.));
        assert_eq!(l.image_fit(358, 202), l.image);
        assert_eq!(l.image_fit(100, 100), Rect::new(79., 27., 202., 202.));
    }

    #[test]
    fn class_label_is_uppercase_and_bounded_at_a_unicode_boundary() {
        assert_eq!(class_label("Firefox"), "FIREFOX");
        assert_eq!(class_label(&"é".repeat(25)), format!("{}…", "É".repeat(23)));
    }
}
