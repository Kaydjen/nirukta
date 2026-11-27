//! Pure geometry of the popup window (logical px, window coordinates) and the
//! reveal logic of the slide-out groups. The layout preset decides on which edge of the
//! card each group sits and in which form (row on top/bottom, column on the sides).

use nirukta_core::config::{Corner, LayoutPreset};

pub const GAP: f32 = 6.0;
pub const TOP_H: f32 = 38.0;
pub const ASK_H: f32 = 46.0;
pub const LANG_W: f32 = 64.0;
pub const ACT_W: f32 = 112.0;
pub const SLIDE: f32 = 40.0;
pub const CARD_RADIUS: f32 = 14.0;
pub const GROUP_RADIUS: f32 = 11.0;
pub const MIN_CARD_H: f32 = 56.0;
/// A card with side groups must hold the stacked column.
pub const SIDE_MIN_H: f32 = 190.0;
/// Thickness of a side column, edge button size and the gap between stacked groups.
pub const COL_W: f32 = TOP_H;
pub const BTN: f32 = 28.0;
pub const COL_GAP: f32 = 4.0;
/// Reveal band outside a group, how far the zone reaches into the card, side margin, exit margin.
pub const BAND: f32 = 16.0;
pub const ZONE_IN: f32 = 48.0;
pub const ZONE_SIDE: f32 = 24.0;
/// Margin of a column group's zone along the edge (groups stack closely).
pub const ZONE_SIDE_V: f32 = 8.0;
pub const ZONE_EXIT: f32 = 24.0;
/// Language menu: width, padding, header and item heights.
pub const MENU_W: f32 = 176.0;
pub const MENU_PAD: f32 = 5.0;
pub const MENU_HEAD: f32 = 26.0;
pub const MENU_ITEM: f32 = 28.0;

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

/// The three groups of the popup.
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

/// Edge of the card a group is attached to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Edge {
    Top,
    Bottom,
    Left,
    Right,
}

impl Edge {
    pub fn is_row(self) -> bool {
        matches!(self, Edge::Top | Edge::Bottom)
    }

    /// Unit vector from the group towards the card (the way it slides when it hides).
    pub fn toward_card(self) -> (f32, f32) {
        match self {
            Edge::Top => (0.0, 1.0),
            Edge::Bottom => (0.0, -1.0),
            Edge::Left => (1.0, 0.0),
            Edge::Right => (-1.0, 0.0),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Edge::Top => "top",
            Edge::Bottom => "bottom",
            Edge::Left => "left",
            Edge::Right => "right",
        }
    }
}

/// Place of a group along its edge.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Along {
    Start,
    End,
    /// Fraction of the free length (0 = start, 1 = end).
    Frac(f32),
}

/// A group's form: a row on top and bottom edges, a column on the sides.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Form {
    Row,
    Col,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Place {
    pub edge: Edge,
    pub along: Along,
}

/// Where each group (language, actions, follow-up) sits in a preset.
pub fn places(preset: LayoutPreset) -> [Place; 3] {
    let p = |edge, along| Place { edge, along };
    let ask = p(Edge::Bottom, Along::Start);
    match preset {
        LayoutPreset::Def => [p(Edge::Top, Along::Start), p(Edge::Top, Along::End), ask],
        LayoutPreset::Left => [p(Edge::Left, Along::Start), p(Edge::Left, Along::Frac(0.45)), ask],
        LayoutPreset::Right => [p(Edge::Right, Along::Start), p(Edge::Right, Along::Frac(0.45)), ask],
        LayoutPreset::Allright => {
            [p(Edge::Right, Along::Start), p(Edge::Right, Along::Frac(0.45)), p(Edge::Right, Along::End)]
        }
    }
}

/// A widget of a group with its resting rectangle (window coordinates).
pub type Widget = (&'static str, Rf);

/// Window frame: the box that holds the card at its maximum height and every group.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Frame {
    pub corner: Corner,
    pub preset: LayoutPreset,
    pub card_w: f32,
    pub card_max_h: f32,
    pub min_h: f32,
    left_w: f32,
    right_w: f32,
    top_res: f32,
}

impl Frame {
    /// `work` is the free area in logical px, `margin` the distance from the screen edge.
    pub fn new(corner: Corner, preset: LayoutPreset, max_w: f32, max_h: f32, work: (f32, f32), margin: f32) -> Frame {
        let pl = places(preset);
        let has = |e: Edge| pl.iter().any(|p| p.edge == e);
        let left_w = if has(Edge::Left) { GAP + COL_W } else { 0.0 };
        let right_w = if has(Edge::Right) { GAP + COL_W } else { 0.0 };
        let top_res = if has(Edge::Top) { GAP + TOP_H } else { 0.0 };
        let min_h = if left_w + right_w > 0.0 { SIDE_MIN_H } else { MIN_CARD_H };
        let card_w = max_w.min((work.0 - 2.0 * margin - left_w - right_w).max(120.0));
        let room = (work.1 - 2.0 * margin - top_res - (GAP + ASK_H)).max(min_h);
        Frame { corner, preset, card_w, card_max_h: max_h.min(room).max(min_h), min_h, left_w, right_w, top_res }
    }

    pub fn place(&self, g: Group) -> Place {
        places(self.preset)[g.index()]
    }

    pub fn form(&self, g: Group) -> Form {
        if self.place(g).edge.is_row() { Form::Row } else { Form::Col }
    }

    /// Whether the follow-up row is a group of its own below the card (else a button opens it).
    pub fn ask_is_row(&self) -> bool {
        self.form(Group::Ask) == Form::Row
    }

    pub fn win_w(&self) -> f32 {
        self.left_w + self.card_w + self.right_w
    }

    pub fn win_h(&self) -> f32 {
        self.top_res + self.card_max_h + (GAP + ASK_H)
    }

    /// Card rectangle for a card of height `h`: it grows away from the anchored corner.
    /// `ask_open`: the follow-up row of a side-button layout is open and takes the space below the card.
    pub fn card(&self, h: f32, ask_open: bool) -> Rf {
        let h = h.clamp(self.min_h, self.card_max_h);
        let y = match self.corner {
            Corner::TopLeft | Corner::TopRight => self.top_res,
            Corner::BottomLeft | Corner::BottomRight => {
                let used = if self.ask_is_row() || ask_open { GAP + ASK_H } else { 0.0 };
                self.win_h() - used - h
            }
        };
        Rf { x: self.left_w, y, w: self.card_w, h }
    }

    /// Length of a group along a side column.
    fn col_len(g: Group) -> f32 {
        match g {
            Group::Actions => 3.0 * BTN + 2.0 * COL_GAP + 10.0,
            _ => BTN + 10.0,
        }
    }

    /// Resting (fully revealed) rectangle of a group.
    pub fn group_rest(&self, g: Group, card: Rf) -> Rf {
        let pl = self.place(g);
        match pl.edge {
            Edge::Top | Edge::Bottom => {
                let (w, h) = match g {
                    Group::Lang => (LANG_W, TOP_H),
                    Group::Actions => (ACT_W, TOP_H),
                    Group::Ask => (card.w, ASK_H),
                };
                let x = match pl.along {
                    Along::End => card.r() - w,
                    _ => card.x,
                };
                let y = if pl.edge == Edge::Top { card.y - GAP - h } else { card.b() + GAP };
                Rf { x, y, w, h }
            }
            Edge::Left | Edge::Right => {
                let x = if pl.edge == Edge::Left { card.x - GAP - COL_W } else { card.r() + GAP };
                let mut prev_b = card.y - COL_GAP;
                let mut out = Rf::default();
                for other in GROUPS {
                    let op = self.place(other);
                    if op.edge != pl.edge {
                        continue;
                    }
                    let len = Self::col_len(other);
                    let want = match op.along {
                        Along::Start => card.y,
                        Along::End => card.b() - len,
                        Along::Frac(f) => card.y + f * (card.h - len),
                    };
                    let y = want.max(prev_b + COL_GAP);
                    prev_b = y + len;
                    if other == g {
                        out = Rf { x, y, w: COL_W, h: len };
                    }
                }
                out
            }
        }
    }

    /// The follow-up row: the group itself, or the row a side button opens (full window width).
    pub fn ask_row(&self, card: Rf) -> Rf {
        if self.ask_is_row() {
            self.group_rest(Group::Ask, card)
        } else {
            Rf { x: 0.0, y: card.b() + GAP, w: self.win_w(), h: ASK_H }
        }
    }

    /// Rectangle of a group at reveal progress `t` (0 = tucked under the card).
    pub fn group_at(&self, g: Group, card: Rf, t: f32) -> Rf {
        let mut r = self.group_rest(g, card);
        let off = (1.0 - t.clamp(0.0, 1.0)) * SLIDE;
        let (dx, dy) = self.place(g).edge.toward_card();
        r.x += dx * off;
        r.y += dy * off;
        r
    }

    /// The part of the window where a group may be drawn (never over the card).
    pub fn group_clip(&self, g: Group, card: Rf) -> Rf {
        match self.place(g).edge {
            Edge::Top => Rf { x: 0.0, y: 0.0, w: self.win_w(), h: card.y },
            Edge::Bottom => Rf { x: 0.0, y: card.b(), w: self.win_w(), h: self.win_h() - card.b() },
            Edge::Left => Rf { x: 0.0, y: 0.0, w: card.x, h: self.win_h() },
            Edge::Right => Rf { x: card.r(), y: 0.0, w: self.right_w, h: self.win_h() },
        }
    }

    /// Reveal zone of a group; `extra` widens it (the exit zone).
    pub fn zone(&self, g: Group, card: Rf, extra: f32) -> Rf {
        let r = self.group_rest(g, card);
        let side = ZONE_SIDE + extra;
        let band = BAND + extra;
        match self.place(g).edge {
            Edge::Top => Rf { x: r.x - side, y: r.y - band, w: r.w + 2.0 * side, h: card.y + ZONE_IN + extra - (r.y - band) },
            Edge::Bottom => Rf {
                x: r.x - side,
                y: card.b() - ZONE_IN - extra,
                w: r.w + 2.0 * side,
                h: r.b() + band - (card.b() - ZONE_IN - extra),
            },
            Edge::Left => {
                let (x0, x1) = (r.x - band, card.x + ZONE_IN + extra);
                Rf { x: x0, y: r.y - ZONE_SIDE_V - extra, w: x1 - x0, h: r.h + 2.0 * (ZONE_SIDE_V + extra) }
            }
            Edge::Right => {
                let (x0, x1) = (card.r() - ZONE_IN - extra, r.r() + band);
                Rf { x: x0, y: r.y - ZONE_SIDE_V - extra, w: x1 - x0, h: r.h + 2.0 * (ZONE_SIDE_V + extra) }
            }
        }
    }

    /// Language menu rectangle for `n` items: it opens beside its button, over the card when the
    /// button sits on a side (the window has no room outside the column), kept inside the window.
    pub fn menu(&self, card: Rf, n: usize) -> Rf {
        let r = self.group_rest(Group::Lang, card);
        let h = 2.0 * MENU_PAD + MENU_HEAD + n as f32 * MENU_ITEM;
        let (x, y) = match self.place(Group::Lang).edge {
            Edge::Top => (r.x, r.b() + 4.0),
            Edge::Bottom => (r.x, r.y - 4.0 - h),
            Edge::Left => (r.r() + 8.0, r.y),
            Edge::Right => (r.x - 8.0 - MENU_W, r.y),
        };
        Rf { x: x.clamp(0.0, (self.win_w() - MENU_W).max(0.0)), y: y.clamp(0.0, (self.win_h() - h).max(0.0)), w: MENU_W, h }
    }

    /// Rectangle of menu item `i` inside `menu`.
    pub fn menu_item(menu: Rf, i: usize) -> Rf {
        Rf { x: menu.x + MENU_PAD, y: menu.y + MENU_PAD + MENU_HEAD + i as f32 * MENU_ITEM, w: menu.w - 2.0 * MENU_PAD, h: MENU_ITEM }
    }

    /// The clickable widgets at their resting places (what a test clicks, once the group is out).
    pub fn widgets(&self, card: Rf) -> Vec<Widget> {
        let mut out = vec![];
        let lang = self.group_rest(Group::Lang, card);
        let lang_btn = match self.form(Group::Lang) {
            Form::Row => lang,
            Form::Col => Rf { x: lang.x + (lang.w - BTN) / 2.0, y: lang.y + (lang.h - BTN) / 2.0, w: BTN, h: BTN },
        };
        out.push(("lang", lang_btn));
        let act = self.group_rest(Group::Actions, card);
        for (i, name) in ["pin", "copy", "close"].into_iter().enumerate() {
            let i = i as f32;
            let r = match self.form(Group::Actions) {
                Form::Row => Rf { x: act.x + 7.0 + 34.0 * i, y: act.y + (act.h - BTN) / 2.0, w: BTN, h: BTN },
                Form::Col => Rf { x: act.x + (act.w - BTN) / 2.0, y: act.y + 5.0 + (BTN + COL_GAP) * i, w: BTN, h: BTN },
            };
            out.push((name, r));
        }
        if !self.ask_is_row() {
            let a = self.group_rest(Group::Ask, card);
            out.push(("ask", Rf { x: a.x + (a.w - BTN) / 2.0, y: a.y + (a.h - BTN) / 2.0, w: BTN, h: BTN }));
        }
        let row = self.ask_row(card);
        let inset = Rf { x: row.x + 8.0, y: row.y + 8.0, w: row.w - 16.0, h: row.h - 16.0 };
        out.push(("followup", Rf { x: inset.x + 12.0, y: inset.y, w: inset.w - 52.0, h: inset.h }));
        out.push(("send", Rf { x: inset.r() - BTN - 2.0, y: inset.y + (inset.h - BTN) / 2.0, w: BTN, h: BTN }));
        out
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
        Frame::new(corner, LayoutPreset::Def, 460.0, 520.0, (1706.0, 924.0), 16.0)
    }

    fn preset_frame(corner: Corner, preset: LayoutPreset) -> Frame {
        Frame::new(corner, preset, 460.0, 520.0, (1706.0, 924.0), 16.0)
    }

    #[test]
    fn card_grows_away_from_the_corner() {
        let f = frame(Corner::BottomRight);
        let (a, b) = (f.card(100.0, false), f.card(200.0, false));
        assert_eq!(a.b(), b.b());
        assert!(b.y < a.y);
        assert_eq!(a.b() + GAP + ASK_H, f.win_h());
        let t = frame(Corner::TopRight);
        assert_eq!(t.card(100.0, false).y, t.card(300.0, false).y);
        assert_eq!(t.card(100.0, false).y, GAP + TOP_H);
    }

    #[test]
    fn height_is_clamped_to_the_work_area() {
        let f = Frame::new(Corner::BottomLeft, LayoutPreset::Def, 460.0, 900.0, (800.0, 500.0), 16.0);
        assert!(f.win_h() <= 500.0 - 32.0 + 0.01);
        assert_eq!(f.card(10_000.0, false).h, f.card_max_h);
        assert_eq!(f.card(1.0, false).h, MIN_CARD_H);
    }

    #[test]
    fn hidden_groups_sit_under_the_card() {
        let f = frame(Corner::BottomRight);
        let c = f.card(200.0, false);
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
        let c = f.card(200.0, false);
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

    #[test]
    fn side_presets_put_the_groups_on_their_edge() {
        for (preset, edge) in [(LayoutPreset::Left, Edge::Left), (LayoutPreset::Right, Edge::Right), (LayoutPreset::Allright, Edge::Right)] {
            let f = preset_frame(Corner::BottomRight, preset);
            let c = f.card(300.0, false);
            let (lang, act) = (f.group_rest(Group::Lang, c), f.group_rest(Group::Actions, c));
            assert_eq!(f.form(Group::Lang), Form::Col);
            assert_eq!(f.place(Group::Lang).edge, edge);
            match edge {
                Edge::Left => assert_eq!(lang.r() + GAP, c.x),
                _ => assert_eq!(lang.x, c.r() + GAP),
            }
            assert!(act.y >= lang.b(), "stacked without overlap: {lang:?} {act:?}");
            assert!(act.b() <= c.b() && lang.y >= c.y, "inside the card's span");
            assert!(f.win_w() > f.card_w, "the window holds the column");
            let z = f.zone(Group::Lang, c, 0.0);
            assert!(z.contains(lang.x + 5.0, lang.y + 5.0) && !z.contains(c.x + c.w / 2.0, lang.y + 5.0));
        }
        let all = preset_frame(Corner::BottomRight, LayoutPreset::Allright);
        assert!(!all.ask_is_row());
        let c = all.card(300.0, false);
        let c_open = all.card(300.0, true);
        assert_eq!(c.b(), all.win_h(), "closed: the card takes the whole window");
        assert_eq!(c_open.b() + GAP + ASK_H, all.win_h(), "open: the row sits below the card");
        assert_eq!(all.ask_row(c_open).w, all.win_w());
        let ask = all.group_rest(Group::Ask, c);
        assert_eq!(ask.b(), c.b());
    }

    #[test]
    fn side_groups_slide_out_from_under_the_card() {
        let f = preset_frame(Corner::BottomRight, LayoutPreset::Left);
        let c = f.card(300.0, false);
        let g = f.group_at(Group::Lang, c, 0.0);
        assert!((g.x - (c.x - 4.0)).abs() < 0.01, "only 4 px stay out: {g:?}");
        assert!(f.group_clip(Group::Lang, c).r() <= c.x + 0.01);
        let r = preset_frame(Corner::BottomRight, LayoutPreset::Right);
        let c = r.card(300.0, false);
        let g = r.group_at(Group::Actions, c, 0.0);
        assert!((g.r() - (c.r() + 4.0)).abs() < 0.01, "only 4 px stay out: {g:?}");
    }

    #[test]
    fn menu_stays_inside_the_window() {
        for preset in [LayoutPreset::Def, LayoutPreset::Left, LayoutPreset::Right, LayoutPreset::Allright] {
            for corner in [Corner::TopLeft, Corner::BottomRight] {
                let f = preset_frame(corner, preset);
                let c = f.card(250.0, false);
                let m = f.menu(c, 5);
                assert!(m.x >= 0.0 && m.r() <= f.win_w() + 0.01 && m.y >= 0.0 && m.b() <= f.win_h() + 0.01, "{preset:?} {m:?}");
                let last = Frame::menu_item(m, 4);
                assert!(last.b() <= m.b());
            }
        }
    }

    #[test]
    fn widgets_sit_inside_their_groups() {
        for preset in [LayoutPreset::Def, LayoutPreset::Left, LayoutPreset::Right, LayoutPreset::Allright] {
            let f = preset_frame(Corner::BottomRight, preset);
            let c = f.card(300.0, true);
            let names: Vec<&str> = f.widgets(c).iter().map(|w| w.0).collect();
            for want in ["lang", "pin", "copy", "close", "followup", "send"] {
                assert!(names.contains(&want), "{preset:?} lacks {want}");
            }
            for (name, r) in f.widgets(c) {
                assert!(r.x >= 0.0 && r.r() <= f.win_w() + 0.01 && r.y >= 0.0 && r.b() <= f.win_h() + 0.01, "{preset:?} {name} {r:?}");
            }
        }
    }
}
