//! The bar's and Start menu's look, after the RhinE "audio archive" theme: Swiss
//! typography in Geist Mono, a monochrome palette with one orange accent, square corners,
//! hairline rules, tracked
//! uppercase labels, corner brackets around the selected thing and a small orange square
//! marking what is active.

use std::borrow::Cow;

use gpui::{App, Div, FontWeight, Hsla, IntoElement, ParentElement, Pixels, Styled, div, px, rgb, rgba};

/// Embedded so the bar looks the same whether or not the font is installed (SIL OFL 1.1,
/// see assets/fonts/OFL.txt).
pub const MONO: &str = "Geist Mono";

pub fn load_fonts(cx: &App) {
    let fonts: Vec<Cow<'static, [u8]>> = vec![
        Cow::Borrowed(include_bytes!("../assets/fonts/GeistMono-Regular.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/GeistMono-Medium.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/GeistMono-SemiBold.ttf")),
    ];
    if let Err(err) = cx.text_system().add_fonts(fonts) {
        eprintln!("start-menu: cannot load the embedded fonts: {err:#}");
    }
}

/// The shared ground of the bar and menu, near black; alpha comes from the config.
pub fn ground(alpha: f32) -> Hsla {
    gpui::Rgba { r: 0x0c as f32 / 255., g: 0x0c as f32 / 255., b: 0x0c as f32 / 255., a: alpha }.into()
}
/// Off-white ink, as in RhinE's dark scheme.
pub fn ink() -> Hsla {
    rgb(0xecebe6).into()
}
pub fn ink2() -> Hsla {
    rgb(0x9c9b96).into()
}
pub fn ink3() -> Hsla {
    rgb(0x5f5e5a).into()
}
/// The inverted fill of an active tab or tag.
pub fn paper() -> Hsla {
    rgb(0xecebe6).into()
}
pub fn paper_hover() -> Hsla {
    rgb(0xffffff).into()
}
pub fn on_paper() -> Hsla {
    rgb(0x0c0c0c).into()
}
pub fn accent() -> Hsla {
    rgb(0xff6b1a).into()
}
pub fn rule() -> Hsla {
    rgba(0xffffff1a).into()
}
pub fn rule_strong() -> Hsla {
    rgba(0xffffff38).into()
}
pub fn hover() -> Hsla {
    rgba(0xffffff0d).into()
}
pub fn press() -> Hsla {
    rgba(0xffffff17).into()
}
/// Popup surfaces: opaque enough to read over anything.
pub fn sheet() -> Hsla {
    rgba(0x0f0f0ff5).into()
}
/// A faint tint behind the tile a dragged app would land in.
pub fn mark_bg() -> Hsla {
    rgba(0x60cdff1f).into()
}

/// An uppercase label with letter spacing. GPUI has no tracking, so each character is
/// its own box; fine for the short labels this is used for. This version stays at the
/// given size for the bar, popups and preview; the menu uses `tracked_scaled`.
pub fn tracked(text: &str, size: f32, tracking: f32, weight: FontWeight, color: Hsla) -> Div {
    tracked_scaled(text, size, tracking, weight, color, 1.)
}

/// Like `tracked`, with every measure multiplied by `scale` so the label follows the
/// menu's UI zoom.
pub fn tracked_scaled(text: &str, size: f32, tracking: f32, weight: FontWeight, color: Hsla, scale: f32) -> Div {
    let mut row = div()
        .flex()
        .flex_none()
        .items_center()
        .text_size(px(size * scale))
        .font_weight(weight)
        .text_color(color)
        .line_height(px((size + 2.) * scale));
    let chars: Vec<char> = text.to_uppercase().chars().collect();
    let last = chars.len().saturating_sub(1);
    for (i, c) in chars.into_iter().enumerate() {
        let cell = div().child(c.to_string());
        row = row.child(if i < last { cell.mr(px(tracking * scale)) } else { cell });
    }
    row
}

/// Four L-shaped corner marks just inside a box: RhinE frames its selection this way
/// instead of drawing a full border. The parent must be `relative`.
pub fn brackets(color: Hsla, arm: f32, inset: f32) -> impl Iterator<Item = gpui::AnyElement> {
    let w = px(1.);
    let a = px(arm);
    let i = px(inset);
    let corner = move |top: bool, left: bool| {
        let mut h = div().absolute().w(a).h(w).bg(color);
        let mut v = div().absolute().w(w).h(a).bg(color);
        h = if top { h.top(i) } else { h.bottom(i) };
        v = if top { v.top(i) } else { v.bottom(i) };
        h = if left { h.left(i) } else { h.right(i) };
        v = if left { v.left(i) } else { v.right(i) };
        [h.into_any_element(), v.into_any_element()]
    };
    [(true, true), (true, false), (false, true), (false, false)]
        .into_iter()
        .flat_map(move |(t, l)| corner(t, l))
}

/// The small accent square on the top-right corner of whatever is active.
pub fn marker(size: f32) -> Div {
    div().absolute().top(px(-size / 2.)).right(px(-size / 2.)).size(px(size)).bg(accent())
}

/// A thin "+" crosshair, the registration mark RhinE puts in its corners.
pub fn crosshair(x: Pixels, y: Pixels, color: Hsla) -> Div {
    let arm = 7.;
    div()
        .absolute()
        .left(x - px(arm / 2.))
        .top(y - px(arm / 2.))
        .size(px(arm))
        .child(div().absolute().left(px((arm - 1.) / 2.)).top_0().w(px(1.)).h(px(arm)).bg(color))
        .child(div().absolute().top(px((arm - 1.) / 2.)).left_0().h(px(1.)).w(px(arm)).bg(color))
}
