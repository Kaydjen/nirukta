//! Pure geometry of the popup window (logical px, window coordinates) and the
//! reveal logic of the slide-out groups.

use nirukta_core::config::Corner;

pub const GAP: f32 = 6.0;
pub const TOP_H: f32 = 38.0;
pub const ASK_H: f32 = 46.0;
pub const LANG_W: f32 = 64.0;
pub const ACT_W: f32 = 112.0;
pub const SLIDE: f32 = 40.0;
pub const CARD_RADIUS: f32 = 14.0;
pub const GROUP_RADIUS: f32 = 11.0;
pub const MIN_CARD_H: f32 = 56.0;
/// Reveal band outside a group, how far the zone reaches into the card, side margin, exit margin.
pub const BAND: f32 = 16.0;
pub const ZONE_IN: f32 = 48.0;
pub const ZONE_SIDE: f32 = 24.0;
pub const ZONE_EXIT: f32 = 24.0;

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Rf {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rf {
    pub fn r(&self) -> f32 {
        self.x + self.w
    }
    pub fn b(&self) -> f32 {
        self.y + self.h
    }
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.r() && py >= self.y && py < self.b()
    }
    pub fn grow(&self, l: f32, t: f32, r: f32, b: f32) -> Rf {
        Rf { x: self.x - l, y: self.y - t, w: self.w + l + r, h: self.h + t + b }
    }
}

/// The three groups of the "def" layout.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Group {
    Lang,
    Actions,
    Ask,
}

pub const GROUPS: [Group; 3] = [Group::Lang, Group::Actions, Group::Ask];

impl Group {
    pub fn index(self) -> usize {
        self as usize
    }
    pub fn name(self) -> &'static str {
        match self {
            Group::Lang => "lang",
            Group::Actions => "actions",
            Group::Ask => "ask",
        }
    }
}

/// Window frame: the box that holds the card at its maximum height and every group.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Frame {
    pub corner: Corner,
    pub card_w: f32,
    pub card_max_h: f32,
}

impl Frame {
    /// `work` is the free area in logical px, `margin` the distance from the screen edge.
    pub fn new(corner: Corner, max_w: f32, max_h: f32, work: (f32, f32), margin: f32) -> Frame {
        let card_w = max_w.min((work.0 - 2.0 * margin).max(120.0));
        let room = (work.1 - 2.0 * margin - (GAP + TOP_H) - (GAP + ASK_H)).max(MIN_CARD_H);
        Frame { corner, card_w, card_max_h: max_h.min(room).max(MIN_CARD_H) }
    }

    pub fn win_w(&self) -> f32 {
        self.card_w
    }

    pub fn win_h(&self) -> f32 {
        (GAP + TOP_H) + self.card_max_h + (GAP + ASK_H)
    }

    /// Card rectangle for a card of height `h`: it grows away from the anchored corner.
    pub fn card(&self, h: f32) -> Rf {
        let h = h.clamp(MIN_CARD_H, self.card_max_h);
        let y = match self.corner {
            Corner::TopLeft | Corner::TopRight => GAP + TOP_H,
            Corner::BottomLeft | Corner::BottomRight => self.win_h() - (GAP + ASK_H) - h,
        };
        Rf { x: 0.0, y, w: self.card_w, h }
    }

    /// Resting (fully revealed) rectangle of a group.
    pub fn group_rest(&self, g: Group, card: Rf) -> Rf {
        match g {
            Group::Lang => Rf { x: 0.0, y: card.y - GAP - TOP_H, w: LANG_W, h: TOP_H },
            Group::Actions => Rf { x: self.card_w - ACT_W, y: card.y - GAP - TOP_H, w: ACT_W, h: TOP_H },
            Group::Ask => Rf { x: 0.0, y: card.b() + GAP, w: self.card_w, h: ASK_H },
        }
    }

    /// Rectangle of a group at reveal progress `t` (0 = tucked under the card).
    pub fn group_at(&self, g: Group, card: Rf, t: f32) -> Rf {
        let mut r = self.group_rest(g, card);
        let off = (1.0 - t.clamp(0.0, 1.0)) * SLIDE;
        match g {
            Group::Lang | Group::Actions => r.y += off,
            Group::Ask => r.y -= off,
        }
        r
    }

    /// The part of the window where a group may be drawn (never over the card).
    pub fn group_clip(&self, g: Group, card: Rf) -> Rf {
        match g {
            Group::Lang | Group::Actions => Rf { x: 0.0, y: 0.0, w: self.card_w, h: card.y },
            Group::Ask => Rf { x: 0.0, y: card.b(), w: self.card_w, h: self.win_h() - card.b() },
        }
    }

    /// Reveal zone of a group; `extra` widens it (the exit zone).
    pub fn zone(&self, g: Group, card: Rf, extra: f32) -> Rf {
        let r = self.group_rest(g, card);
        let side = ZONE_SIDE + extra;
        let band = BAND + extra;
        match g {
            Group::Lang | Group::Actions => Rf { x: r.x - side, y: r.y - band, w: r.w + 2.0 * side, h: card.y + ZONE_IN + extra - (r.y - band) },
            Group::Ask => Rf { x: r.x - side, y: card.b() - ZONE_IN - extra, w: r.w + 2.0 * side, h: r.b() + band - (card.b() - ZONE_IN - extra) },
        }
    }
}

/// cubic-bezier(.2,.8,.2,1) eased progress for linear progress `p` in 0..1.
pub fn ease(p: f32) -> f32 {
    let p = p.clamp(0.0, 1.0);
    let (x1, y1, x2, y2) = (0.2f32, 0.8f32, 0.2f32, 1.0f32);
    let bez = |a: f32, b: f32, t: f32| 3.0 * a * (1.0 - t).powi(2) * t + 3.0 * b * (1.0 - t) * t * t + t.powi(3);
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        if bez(x1, x2, mid) < p {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    bez(y1, y2, (lo + hi) / 2.0)
}

/// Progress of one group between hidden (0) and revealed (1).
#[derive(Clone, Copy, Debug)]
pub struct Slide {
    from: f32,
    to: f32,
    start_ms: f64,
    dur_ms: f64,
}

impl Slide {
    pub fn new(v: f32) -> Slide {
        Slide { from: v, to: v, start_ms: 0.0, dur_ms: 1.0 }
    }

    pub fn value(&self, now_ms: f64) -> f32 {
        let p = ((now_ms - self.start_ms) / self.dur_ms).clamp(0.0, 1.0) as f32;
        self.from + (self.to - self.from) * ease(p)
    }

    pub fn running(&self, now_ms: f64) -> bool {
        self.from != self.to && now_ms - self.start_ms < self.dur_ms
    }

    pub fn target(&self) -> f32 {
        self.to
    }

    pub fn set(&mut self, now_ms: f64, to: f32, dur_ms: f64) {
        if to != self.to {
            self.from = self.value(now_ms);
            self.to = to;
            self.start_ms = now_ms;
            self.dur_ms = dur_ms.max(1.0);
        }
    }

    /// Jumps to `v` without animating.
    pub fn snap(&mut self, v: f32) {
        *self = Slide::new(v);
    }
}

/// Dwell logic of one group: show after `show_ms` in the zone, hide `hide_ms` after leaving the exit zone.
#[derive(Clone, Copy, Debug, Default)]
pub struct Dwell {
    pub open: bool,
    entered: Option<f64>,
    left: Option<f64>,
}

impl Dwell {
    pub fn update(&mut self, now_ms: f64, in_zone: bool, in_exit: bool, show_ms: f64, hide_ms: f64) {
        if !self.open {
            if in_zone {
                let s = *self.entered.get_or_insert(now_ms);
                if now_ms - s >= show_ms {
                    self.open = true;
                    self.entered = None;
                    self.left = None;
                }
            } else {
                self.entered = None;
            }
        } else if in_exit {
            self.left = None;
        } else {
            let s = *self.left.get_or_insert(now_ms);
            if now_ms - s >= hide_ms {
                self.open = false;
                self.left = None;
            }
        }
    }

    pub fn reset(&mut self) {
        *self = Dwell::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(corner: Corner) -> Frame {
        Frame::new(corner, 460.0, 520.0, (1706.0, 924.0), 16.0)
    }

    #[test]
    fn card_grows_away_from_the_corner() {
        let f = frame(Corner::BottomRight);
        let (a, b) = (f.card(100.0), f.card(200.0));
        assert_eq!(a.b(), b.b());
        assert!(b.y < a.y);
        assert_eq!(a.b() + GAP + ASK_H, f.win_h());
        let t = frame(Corner::TopRight);
        assert_eq!(t.card(100.0).y, t.card(300.0).y);
        assert_eq!(t.card(100.0).y, GAP + TOP_H);
    }

    #[test]
    fn height_is_clamped_to_the_work_area() {
        let f = Frame::new(Corner::BottomLeft, 460.0, 900.0, (800.0, 500.0), 16.0);
        assert!(f.win_h() <= 500.0 - 32.0 + 0.01);
        assert_eq!(f.card(10_000.0).h, f.card_max_h);
        assert_eq!(f.card(1.0).h, MIN_CARD_H);
    }

    #[test]
    fn hidden_groups_sit_under_the_card() {
        let f = frame(Corner::BottomRight);
        let c = f.card(200.0);
        let g = f.group_at(Group::Lang, c, 0.0);
        assert!(g.y > c.y - 10.0 && g.y < c.y + 1.0);
        let open = f.group_at(Group::Lang, c, 1.0);
        assert_eq!(open.b() + GAP, c.y);
        let ask = f.group_at(Group::Ask, c, 1.0);
        assert_eq!(ask.y, c.b() + GAP);
    }

    #[test]
    fn zone_covers_band_and_card_edge() {
        let f = frame(Corner::BottomRight);
        let c = f.card(200.0);
        let z = f.zone(Group::Lang, c, 0.0);
        assert!(z.contains(10.0, c.y - GAP - TOP_H - 5.0));
        assert!(z.contains(10.0, c.y + 10.0));
        assert!(!z.contains(10.0, c.y + 80.0));
        assert!(!z.contains(300.0, c.y + 10.0));
    }

    #[test]
    fn ease_is_monotonic_and_bounded() {
        assert!(ease(0.0).abs() < 1e-3 && (ease(1.0) - 1.0).abs() < 1e-3);
        let mut prev = 0.0;
        for i in 0..=20 {
            let v = ease(i as f32 / 20.0);
            assert!(v >= prev - 1e-4);
            prev = v;
        }
        assert!(ease(0.5) > 0.7, "fast start");
    }

    #[test]
    fn dwell_shows_after_delay_and_hides_after_leaving() {
        let mut d = Dwell::default();
        d.update(0.0, true, true, 150.0, 250.0);
        assert!(!d.open);
        d.update(100.0, true, true, 150.0, 250.0);
        assert!(!d.open);
        d.update(160.0, true, true, 150.0, 250.0);
        assert!(d.open);
        d.update(200.0, false, false, 150.0, 250.0);
        d.update(400.0, false, false, 150.0, 250.0);
        assert!(d.open);
        d.update(460.0, false, false, 150.0, 250.0);
        assert!(!d.open);
        // leaving before the delay cancels
        let mut d = Dwell::default();
        d.update(0.0, true, true, 150.0, 250.0);
        d.update(50.0, false, false, 150.0, 250.0);
        d.update(300.0, true, true, 150.0, 250.0);
        d.update(400.0, true, true, 150.0, 250.0);
        assert!(!d.open);
    }

    #[test]
    fn slide_reaches_its_target() {
        let mut s = Slide::new(0.0);
        s.set(0.0, 1.0, 220.0);
        assert!(s.running(100.0));
        assert!((s.value(220.0) - 1.0).abs() < 1e-4);
        assert!(!s.running(300.0));
    }
}
