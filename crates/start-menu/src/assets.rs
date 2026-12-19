//! Monochrome UI glyphs, embedded as SVG and tinted by `text_color` at draw time.

use gpui::{AssetSource, Result, SharedString};
use std::borrow::Cow;

#[path = "asset_glyphs.rs"]
mod glyphs;
pub use glyphs::*;

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(svg(path).map(|s| Cow::Borrowed(s.as_bytes())))
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}
