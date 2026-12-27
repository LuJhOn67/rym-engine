//! RyM Engine: liquid glass with rain on it, a wgpu user interface (buttons, sliders, text
//! fields, menus, Arabic text), the Windows pieces it needs, and the picture of the screen behind
//! the window. `examples/glass.rs` is a small app using it.

#[cfg(windows)]
pub mod capture;
pub mod drops;
pub mod glass;
pub mod gpu;
#[cfg(target_os = "linux")]
mod linux;
pub mod ui;
pub mod win;

// Apps use the same versions as the engine.
pub use {cosmic_text, wgpu};
