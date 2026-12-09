//! A monitor's sizes and scales, worked out the same on every system (the
//! Windows ones are tested on any machine here).

/// A monitor's sizes, biggest first, each once. By area, then width, so
/// repeats sit together even when another size has the same area (1600×900
/// and 1200×1200 both have 1.44 million pixels).
pub fn biggest_first(sizes: &mut Vec<(u32, u32)>) {
    sizes.sort_by_key(|&(w, h)| std::cmp::Reverse((w as u64 * h as u64, w, h)));
    sizes.dedup();
}

/// Windows' scales, in percent, as its Display settings list them.
const WINDOWS_SCALES: [u32; 12] = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];

/// A Windows monitor's scale from what Windows says of it: the lowest, the
/// current and the highest, each in steps from the one it recommends (see
/// win_screen's `dpi_scale`). Returns (current, recommended, every one it
/// can be set to), in percent.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn windows_scales(min: i32, cur: i32, max: i32) -> Option<(u32, u32, Vec<u32>)> {
    // The lowest is 100%, so the one recommended is as many steps above it.
    let recommended = usize::try_from(-min).ok().filter(|&i| i < WINDOWS_SCALES.len())?;
    let at = |rel: i32| usize::try_from(recommended as i32 + rel).ok().filter(|&i| i < WINDOWS_SCALES.len());
    let now = at(cur)?;
    let top = at(max).unwrap_or(WINDOWS_SCALES.len() - 1).max(now);
    Some((WINDOWS_SCALES[now], WINDOWS_SCALES[recommended], WINDOWS_SCALES[..=top].to_vec()))
}

/// What to ask Windows for to put a monitor at `percent`: steps from the
/// scale it recommends, from the lowest step it gave (see `windows_scales`).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn windows_scale_step(min: i32, percent: u32) -> Option<i32> {
    let i = WINDOWS_SCALES.iter().position(|&p| p == percent)?;
    Some(i as i32 + min)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_windows_monitors_scales_come_from_steps_around_the_one_it_recommends() {
        // A 4K monitor at the 150% Windows recommends for it, up to 300%.
        assert_eq!(windows_scales(-2, 0, 5), Some((150, 150, vec![100, 125, 150, 175, 200, 225, 250, 300])));
        // Set to 100% since.
        assert_eq!(windows_scales(-2, -2, 5).map(|(now, rec, _)| (now, rec)), Some((100, 150)));
        // A 1080p one: 100% recommended, 125% at most.
        assert_eq!(windows_scales(0, 0, 1), Some((100, 100, vec![100, 125])));
        // Past the list's end: as far as it goes.
        assert_eq!(windows_scales(-1, 0, 20).map(|(_, _, all)| *all.last().unwrap()), Some(500));
        // Nothing that makes sense: no scales.
        assert_eq!(windows_scales(1, 0, 2), None);
        assert_eq!(windows_scales(-2, -3, 5), None);
        // Back again: steps from the one recommended.
        assert_eq!(windows_scale_step(-2, 100), Some(-2));
        assert_eq!(windows_scale_step(-2, 150), Some(0));
        assert_eq!(windows_scale_step(-2, 200), Some(2));
        assert_eq!(windows_scale_step(-2, 110), None);
    }
}
