//! The interface's size, from 80% to 200% (Settings › Appearance, or ⌘+ and
//! ⌘−). The window's sizes are written as they are at 100%, and `px` here,
//! in place of GPUI's, makes them bigger or smaller. What GPUI measures (the
//! window, the mouse) comes back to those sizes with `points`. Terminals keep
//! a text size of their own, and a machine's desktop fills the room it has:
//! both use GPUI's `px`.

use std::sync::atomic::{AtomicU32, Ordering};

use gpui::{Pixels, Window};

pub const DEFAULT: u32 = 100;
pub const STEP: u32 = 10;
const MIN: u32 = 80;
const MAX: u32 = 200;

/// The size in use, in percent (theme.rs sets it from config.toml).
static PERCENT: AtomicU32 = AtomicU32::new(DEFAULT);

/// A size Muxin can show: a whole step, within the range.
pub fn allowed(percent: u32) -> u32 {
    (percent.clamp(MIN, MAX) + STEP / 2) / STEP * STEP
}

pub fn set(percent: u32) {
    PERCENT.store(allowed(percent), Ordering::Relaxed);
}

fn factor() -> f32 {
    PERCENT.load(Ordering::Relaxed) as f32 / 100.
}

/// A size written for 100%, at the interface's size.
pub fn px(size: f32) -> Pixels {
    gpui::px(scaled(size, factor()))
}

/// Something GPUI measured, as it would be at 100%.
pub fn points(measured: Pixels) -> f32 {
    f32::from(measured) / factor()
}

/// The room that something of the system's takes (macOS's window buttons),
/// which stays the same size: what to give `px` for it.
pub fn fixed(size: f32) -> f32 {
    size / factor()
}

/// GPUI's own sizes (text without one, ...) follow too. For each window, as it draws.
pub fn apply(window: &mut Window) {
    window.set_rem_size(px(16.));
}

/// Lines stay at least as thick as they were: thinner, some would vanish.
fn scaled(size: f32, factor: f32) -> f32 {
    if size.abs() <= 1. { size * factor.max(1.) } else { size * factor }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_whole_steps_within_the_range() {
        assert_eq!([0, 80, 84, 85, 100, 200, 5000].map(allowed), [80, 80, 80, 90, 100, 200, 200]);
    }

    #[test]
    fn lines_do_not_get_thinner() {
        assert_eq!(scaled(1., 0.8), 1.);
        assert_eq!(scaled(1., 1.5), 1.5);
        assert_eq!(scaled(20., 0.8), 16.);
        assert_eq!(scaled(-4., 1.5), -6.);
    }
}
