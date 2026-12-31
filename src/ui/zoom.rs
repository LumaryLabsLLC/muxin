//! The interface's size, from 80% to 200% (Settings › Appearance, or ⌘+ and
//! ⌘−). The window's sizes are written as they are at 100%, and `px` here,
//! in place of GPUI's, makes them bigger or smaller. What GPUI measures (the
//! window, the mouse) comes back to those sizes with `points`. Terminals keep
//! a text size of their own, and a machine's desktop fills the room it has:
//! both use GPUI's `px`.

use std::sync::atomic::{AtomicU32, Ordering};

use gpui::{Pixels, Window};
use serde::{Deserialize, Deserializer};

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

/// `zoom` in config.toml. One that isn't a size (a word, a negative number)
/// is the usual size: an error here would lose the whole of `[ui]`, with the
/// theme and the user's shortcuts.
pub fn read<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    let value = toml::Value::deserialize(d)?;
    let percent = value.as_float().or_else(|| value.as_integer().map(|n| n as f64));
    Ok(percent.filter(|p| *p > 0.).map_or(DEFAULT, |p| allowed(p.round() as u32)))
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
    fn a_zoom_that_is_no_size_leaves_the_rest_of_the_settings() {
        for (written, zoom) in [("150", 150), ("125.0", 130), ("5000", 200), ("0", 100), ("-20", 100), ("nan", 100), ("\"big\"", 100), ("true", 100)] {
            let a: crate::ui::theme::Appearance = toml::from_str(&format!("light = \"gruvbox-light\"\nzoom = {written}")).unwrap();
            assert_eq!((a.zoom, a.light.as_str()), (zoom, "gruvbox-light"), "zoom = {written}");
        }
        assert_eq!(toml::from_str::<crate::ui::theme::Appearance>("").unwrap().zoom, DEFAULT);
    }

    /// A file that imports GPUI's `px` has sizes that don't follow the
    /// interface's, and nothing else says so.
    #[test]
    fn the_window_uses_this_px() {
        fn check(dir: &std::path::Path, wrong: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                // The window's own frame, and terminals, which have a text size of their own.
                if ["mod.rs", "frame.rs", "terminal"].contains(&name.as_str()) {
                    continue;
                }
                if path.is_dir() {
                    check(&path, wrong);
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                let text = text.split("#[cfg(test)]\nmod ").next().unwrap();
                let imports = text.split("use gpui::").skip(1).filter_map(|rest| rest.split(';').next());
                if imports.flat_map(|i| i.split([',', '{', '}'])).any(|item| item.trim() == "px") {
                    wrong.push(name);
                }
            }
        }
        let mut wrong = Vec::new();
        check(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ui"), &mut wrong);
        assert!(wrong.is_empty(), "use crate::ui::zoom::px, not GPUI's, in {wrong:?}");
    }

    #[test]
    fn lines_do_not_get_thinner() {
        assert_eq!(scaled(1., 0.8), 1.);
        assert_eq!(scaled(1., 1.5), 1.5);
        assert_eq!(scaled(20., 0.8), 16.);
        assert_eq!(scaled(-4., 1.5), -6.);
    }
}
