//! Monochrome UI glyphs, embedded as SVG and tinted by `text_color` at draw time.

use gpui::{AssetSource, Result, SharedString};
use std::borrow::Cow;

macro_rules! icon {
    ($body:literal) => {
        concat!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">"##,
            $body,
            "</svg>"
        )
    };
}

pub const SEARCH: &str = "icons/search.svg";
pub const POWER: &str = "icons/power.svg";
pub const CHEVRON_RIGHT: &str = "icons/chevron-right.svg";
pub const CHEVRON_LEFT: &str = "icons/chevron-left.svg";
pub const CHEVRON_UP: &str = "icons/chevron-up.svg";
pub const CHEVRON_DOWN: &str = "icons/chevron-down.svg";
pub const LOCK: &str = "icons/lock.svg";
pub const SLEEP: &str = "icons/sleep.svg";
pub const SIGN_OUT: &str = "icons/sign-out.svg";
pub const RESTART: &str = "icons/restart.svg";
pub const OPEN: &str = "icons/open.svg";
pub const PIN: &str = "icons/pin.svg";
pub const UNPIN: &str = "icons/unpin.svg";
pub const APP: &str = "icons/app.svg";

fn svg(path: &str) -> Option<&'static str> {
    Some(match path {
        SEARCH => icon!(r#"<circle cx="10.5" cy="10.5" r="6.25"/><path d="M15.2 15.2 20 20"/>"#),
        POWER => icon!(r#"<path d="M12 3.5v7.5"/><path d="M7.05 6.4a7.5 7.5 0 1 0 9.9 0"/>"#),
        CHEVRON_RIGHT => icon!(r#"<path d="m9.5 6 6 6-6 6"/>"#),
        CHEVRON_LEFT => icon!(r#"<path d="m14.5 6-6 6 6 6"/>"#),
        CHEVRON_UP => icon!(r#"<path d="m6 14.5 6-6 6 6"/>"#),
        CHEVRON_DOWN => icon!(r#"<path d="m6 9.5 6 6 6-6"/>"#),
        LOCK => icon!(r#"<rect x="5.5" y="10.5" width="13" height="9.5" rx="2"/><path d="M8.5 10.5V8a3.5 3.5 0 0 1 7 0v2.5"/>"#),
        SLEEP => icon!(r#"<path d="M19.5 14.2A7.8 7.8 0 1 1 9.8 4.5a6.2 6.2 0 0 0 9.7 9.7Z"/>"#),
        SIGN_OUT => icon!(r#"<path d="M10 4.5H6.5a2 2 0 0 0-2 2v11a2 2 0 0 0 2 2H10"/><path d="M14.5 8 19 12l-4.5 4"/><path d="M19 12H9.5"/>"#),
        RESTART => icon!(r#"<path d="M19.5 12a7.5 7.5 0 1 1-2.2-5.3"/><path d="M19.5 4.5v4.2h-4.2"/>"#),
        OPEN => icon!(r#"<path d="M13.5 4.5h6v6"/><path d="m19.5 4.5-8.5 8.5"/><path d="M17.5 13.5v4a2 2 0 0 1-2 2h-9a2 2 0 0 1-2-2v-9a2 2 0 0 1 2-2h4"/>"#),
        PIN => icon!(r#"<path d="M9 4h6l-1 5.5 3 3V14H7v-1.5l3-3Z"/><path d="M12 14v6"/>"#),
        UNPIN => icon!(r#"<path d="M9 4h6l-1 5.5 3 3V14H7v-1.5l3-3Z"/><path d="M12 14v6"/><path d="M4 4l16 16"/>"#),
        APP => icon!(r#"<rect x="4.5" y="4.5" width="15" height="15" rx="3"/><path d="M4.5 9h15"/>"#),
        _ => return None,
    })
}

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(svg(path).map(|s| Cow::Borrowed(s.as_bytes())))
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}
