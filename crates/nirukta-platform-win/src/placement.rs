//! Pure popup geometry.

use nirukta_core::config::Corner;
use nirukta_core::platform::Rect;

/// Top-left position of a `size` box in `corner` of the work area, `margin` px from the edges.
pub fn place(corner: Corner, work: Rect, size: (u32, u32), margin: i32) -> (i32, i32) {
    let right = work.x + work.w as i32 - size.0 as i32 - margin;
    let bottom = work.y + work.h as i32 - size.1 as i32 - margin;
    let (left, top) = (work.x + margin, work.y + margin);
    match corner {
        Corner::TopLeft => (left, top),
        Corner::TopRight => (right.max(left), top),
        Corner::BottomLeft => (left, bottom.max(top)),
        Corner::BottomRight => (right.max(left), bottom.max(top)),
    }
}

/// Largest popup size that fits the work area with `margin` on both sides.
pub fn clamp_size(want: (u32, u32), max: (u32, u32), work: Rect, margin: i32) -> (u32, u32) {
    let room = |total: u32| total.saturating_sub(2 * margin.max(0) as u32).max(1);
    (want.0.min(max.0).min(room(work.w)), want.1.min(max.1).min(room(work.h)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: Rect = Rect { x: 0, y: 0, w: 3840, h: 2080 };

    #[test]
    fn corners_keep_the_margin() {
        let s = (460, 300);
        assert_eq!(place(Corner::TopLeft, WORK, s, 16), (16, 16));
        assert_eq!(place(Corner::TopRight, WORK, s, 16), (3840 - 460 - 16, 16));
        assert_eq!(place(Corner::BottomLeft, WORK, s, 16), (16, 2080 - 300 - 16));
        assert_eq!(place(Corner::BottomRight, WORK, s, 16), (3840 - 476, 2080 - 316));
    }

    #[test]
    fn second_monitor_offsets_and_tiny_areas() {
        let work = Rect { x: -1920, y: 100, w: 1920, h: 1000 };
        assert_eq!(place(Corner::BottomRight, work, (400, 200), 10), (-410, 890));
        let tiny = Rect { x: 50, y: 50, w: 100, h: 100 };
        assert_eq!(place(Corner::BottomRight, tiny, (400, 400), 10), (60, 60));
    }

    #[test]
    fn size_is_clamped() {
        assert_eq!(clamp_size((900, 3000), (460, 520), WORK, 16), (460, 520));
        assert_eq!(clamp_size((300, 100), (460, 520), WORK, 16), (300, 100));
        let small = Rect { x: 0, y: 0, w: 300, h: 200 };
        assert_eq!(clamp_size((460, 520), (460, 520), small, 16), (268, 168));
    }
}
