//! Shared RSHELL tray model/transport, with no Wayland or GPU dependencies.

pub mod icons;
mod pixels;
mod media_state;
pub mod spotify;
pub mod tray;
pub mod xdg;

pub use pixels::TrayPixels;
