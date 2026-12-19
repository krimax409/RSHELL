//! Shared RSHELL tray model/transport, with no Wayland or GPU dependencies.

pub mod icons;
pub mod media;
pub mod media_state;
mod pixels;
pub mod tray;
pub mod xdg;

pub use pixels::TrayPixels;
