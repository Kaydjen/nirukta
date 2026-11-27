//! The popup window: one layered, no-focus, topmost window that covers the
//! popup frame (card at its maximum height plus every group). The scene content
//! comes from `nirukta-ui`; the glass under it is a blurred snapshot of the
//! screen taken just before the window appears. Everything runs on the UI thread.

use std::path::Path;
use std::time::Instant;

use nirukta_core::config::{LayoutPreset, PopupConfig};
use nirukta_core::platform::{PlatformError, PlatformResult, Rect};
use nirukta_core::{AnswerEvent, Mode};
use nirukta_ui::geometry::{CARD_RADIUS, GROUP_RADIUS, SLIDE, ZONE_EXIT};
use nirukta_ui::{
    Content, Dwell, Form, Frame, GROUPS, Group, MenuEntry, Px, Rf, Scene, SceneEvent, SceneKey, Shape, Slide, SlotView, View,
    build_glass, compose, language_name, union,
};
use windows::Win32::Foundation::{COLORREF, HWND, POINT, SIZE};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP, HDC, HGDIOBJ, ReleaseDC, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, HWND_TOPMOST, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowDisplayAffinity, SetWindowPos, ShowWindow,
    ULW_ALPHA, UPDATELAYEREDWINDOWINFO, UpdateLayeredWindowIndirect, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
};

use crate::capture::WinSnapshot;
use crate::placement::place;

/// Tint of the glass (the mock-up's rgb(8,8,8)).
const TINT: (u8, u8, u8) = (8, 8, 8);
/// Timer periods: while a slide runs and while only the cursor is watched.
pub const TICK_ANIM_MS: u32 = 16;
pub const TICK_IDLE_MS: u32 = 40;
const CARET_MS: f64 = 530.0;
/// How long the copy button shows its check mark.
const COPIED_MS: f64 = 1200.0;

/// What the state command reports about the popup.
#[derive(Debug, Clone, Default)]
pub struct PopupInfo {
    pub shown: bool,
    pub hwnd: isize,
    pub scale: f32,
    /// Window rectangle, physical screen px.
    pub window: Option<Rect>,
    /// Card rectangle, physical screen px.
    pub card: Option<Rect>,
    pub work: Option<Rect>,
    /// Height the content wants and the card height, physical px.
    pub content_h: u32,
    pub card_h: u32,
    pub scrolls: bool,
    pub groups: Vec<&'static str>,
    pub group_t: [f32; 3],
    pub capture_ms: f64,
    pub blur_ms: f64,
    pub frame_ms: f64,
    pub show_ms: f64,
    pub frames: u64,
    /// Whether Esc is grabbed globally (only while the popup is up).
    pub esc_grabbed: bool,
    /// Glass opacity the popup was built with.
    pub opacity: f32,
    /// What the popup says when it shows an error.
    pub error: Option<ErrorText>,
    /// Layout preset name.
    pub layout: &'static str,
    pub pinned: bool,
    pub menu_open: bool,
    /// The follow-up field has the keyboard focus (the popup window is active).
    pub field_active: bool,
    /// The follow-up row of a side layout is open.
    pub ask_open: bool,
    pub copied: bool,
    /// Clickable widgets at their resting places, physical screen px.
    pub widgets: Vec<(&'static str, Rect)>,
    /// Resting rectangle and edge of each group, physical screen px.
    pub group_rects: Vec<(&'static str, &'static str, Rect)>,
    /// Items of the open language menu: code and rectangle, physical screen px.
    pub menu_items: Vec<(String, Rect)>,
}

/// The visible words of an error card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorText {
    pub title: String,
    pub body: String,
    /// Label of the one button; empty = none.
    pub button: String,
}

/// What a click or key in the popup asks the application to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PopupEvent {
    Close,
    Replace,
    Copy,
    Pin(bool),
    /// A language of the menu was picked (its code).
    Language(String),
    /// A follow-up question was sent.
    Followup(String),
    ErrorAction,
}

struct Dib {
    dc: HDC,
    bmp: HBITMAP,
    bits: *mut u32,
    len: usize,
}

impl Dib {
    fn new(w: i32, h: i32) -> PlatformResult<Dib> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: GDI objects created here are owned by the Dib and released in Drop.
        unsafe {
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0);
            ReleaseDC(None, screen);
            let bmp = bmp.map_err(|e| PlatformError(e.to_string()))?;
            if bits.is_null() {
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(dc);
                return Err(PlatformError("the popup bitmap has no memory".into()));
            }
            SelectObject(dc, HGDIOBJ(bmp.0));
            Ok(Dib { dc, bmp, bits: bits.cast(), len: (w * h) as usize })
        }
    }

    fn pixels(&mut self) -> &mut [u32] {
        // SAFETY: the DIB section owns exactly `len` pixels for as long as `self` lives.
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.len) }
    }

    fn view(&self) -> &[u32] {
        // SAFETY: see `pixels`.
        unsafe { std::slice::from_raw_parts(self.bits, self.len) }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        // SAFETY: both objects belong to us.
        unsafe {
            let _ = DeleteDC(self.dc);
            let _ = DeleteObject(HGDIOBJ(self.bmp.0));
        }
    }
}

const NO_SHAPE: Shape = Shape { rect: (0, 0, 0, 0), radius: 0.0, clip: (0, 0, 0, 0) };

struct Active {
    content: Content,
    view: View,
    frame: Frame,
    scale: f32,
    work: Rect,
    win: Rect,
    dib: Dib,
    bg: Vec<u32>,
    raw: Vec<u32>,
    /// Glass shapes: the three groups, the card, the follow-up row of a side layout.
    shapes: [Shape; 5],
    slides: [Slide; 3],
    dwell: [Dwell; 3],
    card_h: f32,
    content_h: f32,
    caret: bool,
    caret_at: f64,
    start: Instant,
    pinned: bool,
    menu_open: bool,
    ask_open: bool,
    field_active: bool,
    /// Until when (ms since the popup appeared) the copy button shows its check mark.
    copied_until: Option<f64>,
    /// Keep the end of the thread in view while follow-up answers stream.
    follow_bottom: bool,
    /// What the scene's language menu shows now (avoids rebuilding its model every frame).
    menu_key: Option<(bool, Rf, Vec<MenuEntry>)>,
}

pub struct PopupWin {
    hwnd: HWND,
    scene: Scene,
    cfg: PopupConfig,
    lang: String,
    choices: Vec<String>,
    /// The scene's pixels. Kept between popups: the renderer only repaints what changed and
    /// assumes this buffer still holds its last frame (it is replaced only when the size changes).
    scene_buf: Vec<Px>,
    active: Option<Active>,
    pub info: PopupInfo,
    last_hidden: Option<Instant>,
    tracking: bool,
    /// Set when the follow-up field should take the keyboard (`true`, the host activates the window)
    /// or give it back (`false`).
    want_focus: Option<bool>,
}

fn px(v: f32, scale: f32) -> i32 {
    (v * scale).round() as i32
}

fn bounds(r: Rf, scale: f32) -> (i32, i32, i32, i32) {
    (px(r.x, scale), px(r.y, scale), px(r.r(), scale), px(r.b(), scale))
}

fn preset_name(p: LayoutPreset) -> &'static str {
    match p {
        LayoutPreset::Def => "def",
        LayoutPreset::Left => "left",
        LayoutPreset::Right => "right",
        LayoutPreset::Allright => "allright",
    }
}

/// The four scene slots for the current card and reveal progress.
fn slots(frame: &Frame, card: Rf, t: [f32; 3], ask_open: bool) -> [SlotView; 4] {
    let mut out = [SlotView::default(); 4];
    for g in GROUPS {
        let i = g.index();
        let (ux, uy) = frame.place(g).edge.toward_card();
        let off = (1.0 - t[i].clamp(0.0, 1.0)) * SLIDE;
        out[i] = SlotView {
            clip: frame.group_clip(g, card),
            rest: frame.group_rest(g, card),
            dx: ux * off,
            dy: uy * off,
            t: t[i],
            col: frame.form(g) == Form::Col,
        };
    }
    if !frame.ask_is_row() {
        out[3] = SlotView {
            clip: Rf { x: 0.0, y: card.b(), w: frame.win_w(), h: frame.win_h() - card.b() },
            rest: frame.ask_row(card),
            dx: 0.0,
            dy: 0.0,
            t: if ask_open { 1.0 } else { 0.0 },
            col: false,
        };
    }
    out
}

impl PopupWin {
    pub fn new(hwnd: HWND) -> PopupWin {
        PopupWin {
            hwnd,
            scene: Scene::new(),
            cfg: PopupConfig::default(),
            lang: "RU".into(),
            choices: vec![],
            scene_buf: vec![],
            active: None,
            info: PopupInfo { hwnd: hwnd.0 as isize, ..Default::default() },
            last_hidden: None,
            tracking: false,
            want_focus: None,
        }
    }

    pub fn set_config(&mut self, cfg: &PopupConfig) {
        self.cfg = cfg.clone();
    }

    pub fn set_language(&mut self, code: &str) {
        self.lang = code.to_uppercase();
        self.scene.set_lang(&self.lang);
        if self.active.is_some() {
            self.render(false);
        }
    }

    /// Codes offered by the language menu.
    pub fn set_languages(&mut self, codes: &[String]) {
        self.choices = codes.to_vec();
    }

    pub fn is_shown(&self) -> bool {
        self.active.is_some()
    }

    pub fn field_active(&self) -> bool {
        self.active.as_ref().is_some_and(|a| a.field_active)
    }

    pub fn menu_open(&self) -> bool {
        self.active.as_ref().is_some_and(|a| a.menu_open)
    }

    /// Takes the "activate the window" request a click on the follow-up field made.
    pub fn take_focus_request(&mut self) -> Option<bool> {
        self.want_focus.take()
    }

    /// Builds the glass and shows the popup on the monitor described by `work` / `dpi`.
    pub fn show(&mut self, mode: Mode, source: Option<String>, work: Rect, dpi: u32) -> PlatformResult<()> {
        let t0 = Instant::now();
        let scale = dpi.max(96) as f32 / 96.0;
        let margin = self.cfg.margin_px as f32;
        let frame = Frame::new(
            self.cfg.corner,
            self.cfg.layout,
            self.cfg.max_width as f32,
            self.cfg.max_height as f32,
            (work.w as f32 / scale, work.h as f32 / scale),
            margin,
        );
        let (w, h) = (px(frame.win_w(), scale).max(8), px(frame.win_h(), scale).max(8));
        let (x, y) = place(self.cfg.corner, work, (w as u32, h as u32), px(margin, scale));
        let win = Rect { x, y, w: w as u32, h: h as u32 };

        // The glass is a picture of what is behind: never of an old popup still on screen.
        let recent = self.active.is_some() || self.last_hidden.is_some_and(|t| t.elapsed().as_millis() < 300);
        // SAFETY: our own window.
        unsafe {
            if recent {
                let _ = SetWindowDisplayAffinity(self.hwnd, WDA_EXCLUDEFROMCAPTURE);
                let _ = DwmFlush();
            }
        }
        let cap_t = Instant::now();
        let snap = WinSnapshot::capture_rect(win);
        // SAFETY: our own window.
        unsafe {
            let _ = SetWindowDisplayAffinity(self.hwnd, WDA_NONE);
        }
        let snap = snap?;
        let capture_ms = cap_t.elapsed().as_secs_f64() * 1000.0;
        let n = (w * h) as usize;
        let raw: Vec<u32> = snap.bgra().as_chunks::<4>().0.iter().map(|p| u32::from_le_bytes(*p)).collect();
        let mut bg = vec![0u32; n];
        let blur_ms = build_glass(&raw, w as usize, h as usize, TINT, self.cfg.opacity, &mut bg);

        let always = self.cfg.bars_always_visible;
        let start_t = if always { 1.0 } else { 0.0 };
        let mut dwell = [Dwell::default(); 3];
        for d in &mut dwell {
            d.open = always;
        }
        let content = Content::new(mode, source);
        let view = content.view();
        self.scene.set_size(scale, w as u32, h as u32);
        self.scene.set_lang(&self.lang);
        self.scene.set_view(&view);
        self.scene.set_caret(true);
        self.scene.set_ask_text("");
        self.scene.set_pinned(false);
        self.scene.set_menu(false, Rf::default(), &[]);
        self.scene.scroll_to_end(0.0, 0.0);
        let content_h = self.scene.content_height();
        let card_h = content_h.clamp(frame.min_h, frame.card_max_h);
        if self.scene_buf.len() != n {
            self.scene_buf = vec![Px::default(); n];
        }
        self.active = Some(Active {
            content,
            view,
            frame,
            scale,
            work,
            win,
            dib: Dib::new(w, h)?,
            bg,
            raw,
            shapes: [NO_SHAPE; 5],
            slides: [Slide::new(start_t); 3],
            dwell,
            card_h,
            content_h,
            caret: true,
            caret_at: 0.0,
            start: Instant::now(),
            pinned: false,
            menu_open: false,
            ask_open: false,
            field_active: false,
            copied_until: None,
            follow_bottom: false,
            menu_key: None,
        });
        self.want_focus = None;
        self.info.opacity = self.cfg.opacity;
        self.info.capture_ms = capture_ms;
        self.info.blur_ms = blur_ms;
        self.scene.invalidate();
        self.render(true);
        // SAFETY: our own window; NOACTIVATE keeps the user's focus where it was.
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), win.x, win.y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
        self.info.show_ms = t0.elapsed().as_secs_f64() * 1000.0;
        self.publish();
        Ok(())
    }

    pub fn hide(&mut self) {
        if self.active.take().is_some() {
            // SAFETY: our own window.
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.last_hidden = Some(Instant::now());
            self.scene.unfocus_field();
        }
        self.tracking = false;
        self.want_focus = None;
        self.info.shown = false;
        self.info.window = None;
        self.info.card = None;
        self.info.groups.clear();
        self.info.group_t = [0.0; 3];
        self.info.error = None;
        self.info.pinned = false;
        self.info.menu_open = false;
        self.info.field_active = false;
        self.info.ask_open = false;
        self.info.copied = false;
        self.info.widgets.clear();
        self.info.group_rects.clear();
        self.info.menu_items.clear();
    }

    pub fn apply(&mut self, event: &AnswerEvent) {
        let Some(a) = self.active.as_mut() else { return };
        a.content.apply(event);
    }

    /// Appends a follow-up question to the card; the next events are its answer.
    pub fn begin_followup(&mut self, question: &str) {
        let Some(a) = self.active.as_mut() else { return };
        a.content.begin_followup(question);
        a.follow_bottom = true;
        self.refresh_content();
    }

    /// Starts the content over (same window and glass), e.g. after the target language changed.
    pub fn restart(&mut self, mode: Mode, source: Option<String>) {
        let Some(a) = self.active.as_mut() else { return };
        a.content = Content::new(mode, source);
        a.follow_bottom = false;
        self.scene.set_ask_text("");
        self.refresh_content();
        self.scene.scroll_to_end(0.0, 0.0);
        self.render(false);
    }

    pub fn set_pinned(&mut self, on: bool) {
        let Some(a) = self.active.as_mut() else { return };
        a.pinned = on;
        self.render(false);
        self.publish();
    }

    /// Shows the check mark on the copy button for a moment.
    pub fn flash_copied(&mut self) {
        let Some(a) = self.active.as_mut() else { return };
        a.copied_until = Some(a.start.elapsed().as_secs_f64() * 1000.0 + COPIED_MS);
        self.render(false);
        self.publish();
    }

    /// Marks the follow-up field as focused or not (the host activates or releases the window).
    pub fn set_field_active(&mut self, on: bool) {
        let Some(a) = self.active.as_mut() else { return };
        if a.field_active == on {
            return;
        }
        a.field_active = on;
        if on {
            self.scene.focus_field();
        } else {
            self.scene.unfocus_field();
        }
        self.render(false);
        self.publish();
    }

    pub fn close_menu(&mut self) {
        if let Some(a) = self.active.as_mut()
            && a.menu_open
        {
            a.menu_open = false;
            self.render(false);
            self.publish();
        }
    }

    /// Shows what `apply` collected: one re-fit and one frame for any number of events.
    pub fn flush(&mut self) {
        if self.active.is_some() {
            self.refresh_content();
        }
    }

    /// Re-reads the content model into the scene and re-fits the card.
    fn refresh_content(&mut self) {
        let Some(a) = self.active.as_mut() else { return };
        let view = a.content.view();
        if view != a.view {
            self.scene.set_view(&view);
            a.view = view;
        }
        self.render(false);
        if let Some(a) = self.active.as_ref()
            && a.follow_bottom
        {
            let card = a.frame.card(a.card_h, a.ask_open);
            if a.content_h > card.h + 0.5 {
                self.scene.scroll_to_end(a.content_h, card.h);
                self.render(false);
            }
        }
        self.publish();
    }

    /// Renders what changed and pushes it to the screen.
    fn render(&mut self, full: bool) {
        let Some(a) = self.active.as_mut() else { return };
        let t0 = Instant::now();
        let now = a.start.elapsed().as_secs_f64() * 1000.0;
        let t = [a.slides[0].value(now), a.slides[1].value(now), a.slides[2].value(now)];
        if a.copied_until.is_some_and(|u| now >= u) {
            a.copied_until = None;
        }
        let entries: Vec<MenuEntry> = self
            .choices
            .iter()
            .map(|c| MenuEntry { code: c.to_uppercase(), name: language_name(c), selected: c.eq_ignore_ascii_case(&self.lang) })
            .collect();
        self.scene.set_flags(a.pinned, a.copied_until.is_some(), a.ask_open);
        let (w, h) = (a.win.w as i32, a.win.h as i32);
        // Wrapped text only knows its height after a layout pass: render until the card height settles.
        let mut dirty = None;
        let mut card = a.frame.card(a.card_h, a.ask_open);
        for _ in 0..4 {
            card = a.frame.card(a.card_h, a.ask_open);
            self.scene.set_card(card);
            self.scene.set_slots(slots(&a.frame, card, t, a.ask_open));
            let menu = a.frame.menu(card, entries.len());
            let key = (a.menu_open, menu, entries.clone());
            if a.menu_key.as_ref() != Some(&key) {
                self.scene.set_menu(key.0, key.1, &entries);
                a.menu_key = Some(key);
            }
            dirty = union(dirty, self.scene.render(&mut self.scene_buf, w as usize));
            let want = self.scene.content_height();
            let fit = want.clamp(a.frame.min_h, a.frame.card_max_h);
            a.content_h = want;
            if (fit - a.card_h).abs() < 0.5 {
                break;
            }
            a.card_h = fit;
        }
        let mut shapes = [NO_SHAPE; 5];
        for g in GROUPS {
            let i = g.index();
            if t[i] > 0.001 {
                shapes[i] = Shape {
                    rect: bounds(a.frame.group_at(g, card, t[i]), a.scale),
                    radius: GROUP_RADIUS * a.scale,
                    clip: bounds(a.frame.group_clip(g, card), a.scale),
                };
            }
        }
        let cr = bounds(card, a.scale);
        shapes[3] = Shape { rect: cr, radius: CARD_RADIUS * a.scale, clip: cr };
        if !a.frame.ask_is_row() && a.ask_open {
            let clip = Rf { x: 0.0, y: card.b(), w: a.frame.win_w(), h: a.frame.win_h() - card.b() };
            shapes[4] = Shape { rect: bounds(a.frame.ask_row(card), a.scale), radius: GROUP_RADIUS * a.scale, clip: bounds(clip, a.scale) };
        }
        for (old, new) in a.shapes.iter().zip(&shapes) {
            if old != new {
                dirty = union(dirty, union(old.visible(), new.visible()));
            }
        }
        a.shapes = shapes;
        if full {
            dirty = Some((0, 0, w, h));
        }
        let Some(d) = dirty else { return };
        compose(a.dib.pixels(), &a.bg, &self.scene_buf, w, h, &shapes, d);
        push(self.hwnd, a.dib.dc, a.win, d);
        self.info.frame_ms = t0.elapsed().as_secs_f64() * 1000.0;
        self.info.frames += 1;
    }

    fn publish(&mut self) {
        let Some(a) = self.active.as_ref() else { return };
        let now = a.start.elapsed().as_secs_f64() * 1000.0;
        let card = a.frame.card(a.card_h, a.ask_open);
        let s = a.scale;
        let screen = |r: Rf| Rect { x: a.win.x + px(r.x, s), y: a.win.y + px(r.y, s), w: px(r.w, s) as u32, h: px(r.h, s) as u32 };
        self.info.shown = true;
        self.info.error = a
            .view
            .error
            .as_ref()
            .map(|e| ErrorText { title: e.title.into(), body: e.body.into(), button: e.button.into() });
        self.info.scale = s;
        self.info.window = Some(a.win);
        self.info.work = Some(a.work);
        self.info.card = Some(screen(card));
        self.info.content_h = px(a.content_h, s) as u32;
        self.info.card_h = px(card.h, s) as u32;
        self.info.scrolls = a.content_h > card.h + 0.5;
        self.info.group_t = [a.slides[0].value(now), a.slides[1].value(now), a.slides[2].value(now)];
        self.info.groups = GROUPS.iter().filter(|g| self.info.group_t[g.index()] > 0.5).map(|g| g.name()).collect();
        self.info.layout = preset_name(a.frame.preset);
        self.info.pinned = a.pinned;
        self.info.menu_open = a.menu_open;
        self.info.field_active = a.field_active;
        self.info.ask_open = a.ask_open;
        self.info.copied = a.copied_until.is_some();
        self.info.widgets = a.frame.widgets(card).into_iter().map(|(n, r)| (n, screen(r))).collect();
        self.info.group_rects =
            GROUPS.iter().map(|&g| (g.name(), a.frame.place(g).edge.name(), screen(a.frame.group_rest(g, card)))).collect();
        self.info.menu_items = if a.menu_open {
            let menu = a.frame.menu(card, self.choices.len());
            self.choices.iter().enumerate().map(|(i, c)| (c.to_uppercase(), screen(Frame::menu_item(menu, i)))).collect()
        } else {
            vec![]
        };
    }

    /// Timer tick: cursor reveal, slides, caret. Returns the next timer period, `None` when hidden.
    pub fn tick(&mut self) -> Option<u32> {
        let a = self.active.as_mut()?;
        let now = a.start.elapsed().as_secs_f64() * 1000.0;
        let mut p = POINT::default();
        // SAFETY: plain query into a local.
        let have = unsafe { GetCursorPos(&mut p) }.is_ok();
        let (cx, cy) = ((p.x - a.win.x) as f32 / a.scale, (p.y - a.win.y) as f32 / a.scale);
        let card = a.frame.card(a.card_h, a.ask_open);
        let always = self.cfg.bars_always_visible;
        for g in GROUPS {
            let i = g.index();
            if always {
                a.dwell[i].open = true;
            } else {
                let inz = have && a.frame.zone(g, card, 0.0).contains(cx, cy);
                let ine = have && a.frame.zone(g, card, ZONE_EXIT).contains(cx, cy);
                a.dwell[i].update(now, inz, ine, f64::from(self.cfg.reveal_ms), f64::from(self.cfg.hide_delay_ms));
            }
            // What the user is working with stays out: the open menu, the focused field, the open row.
            let held = match g {
                Group::Lang => a.menu_open,
                Group::Ask => a.field_active || a.ask_open,
                Group::Actions => false,
            };
            if held {
                a.dwell[i].open = true;
            }
            a.slides[i].set(now, if a.dwell[i].open { 1.0 } else { 0.0 }, f64::from(self.cfg.anim_ms));
        }
        if a.view.loading && now - a.caret_at >= CARET_MS {
            a.caret = !a.caret;
            a.caret_at = now;
            self.scene.set_caret(a.caret);
        } else if !a.view.loading && !a.caret {
            a.caret = true;
            self.scene.set_caret(true);
        }
        let animating = a.slides.iter().any(|s| s.running(now));
        self.render(false);
        self.publish();
        Some(if animating { TICK_ANIM_MS } else { TICK_IDLE_MS })
    }

    /// Handles what the scene reported; returns what the application should hear.
    fn drain_events(&mut self) -> Vec<PopupEvent> {
        let mut out = vec![];
        let Some(a) = self.active.as_mut() else {
            self.scene.take_events();
            return out;
        };
        for e in self.scene.take_events() {
            match e {
                SceneEvent::Close => out.push(PopupEvent::Close),
                SceneEvent::Replace => out.push(PopupEvent::Replace),
                SceneEvent::Copy => {
                    a.copied_until = Some(a.start.elapsed().as_secs_f64() * 1000.0 + COPIED_MS);
                    out.push(PopupEvent::Copy);
                }
                SceneEvent::Pin(on) => {
                    a.pinned = on;
                    out.push(PopupEvent::Pin(on));
                }
                SceneEvent::Language => a.menu_open = !a.menu_open,
                SceneEvent::PickLanguage(i) => {
                    a.menu_open = false;
                    if let Some(code) = self.choices.get(i) {
                        out.push(PopupEvent::Language(code.clone()));
                    }
                }
                SceneEvent::AskToggle => {
                    a.ask_open = !a.ask_open;
                    // opening the row is the first step of asking: the field takes the keyboard
                    self.want_focus = Some(a.ask_open);
                }
                SceneEvent::Followup => {
                    let text = self.scene.ask_text().trim().to_string();
                    if !text.is_empty() {
                        self.scene.set_ask_text("");
                        out.push(PopupEvent::Followup(text));
                    }
                }
                SceneEvent::ErrorAction => out.push(PopupEvent::ErrorAction),
            }
        }
        self.render(false);
        self.publish();
        out
    }

    /// Mouse input in window client px; returns what it caused.
    pub fn mouse_move(&mut self, x: i32, y: i32) -> (Vec<PopupEvent>, bool) {
        if self.active.is_none() {
            return (vec![], false);
        }
        let need_track = !self.tracking;
        self.tracking = true;
        self.scene.pointer_moved(x, y);
        self.render(false);
        (self.drain_events(), need_track)
    }

    pub fn mouse_button(&mut self, x: i32, y: i32, down: bool) -> Vec<PopupEvent> {
        let Some(a) = self.active.as_mut() else { return vec![] };
        if down {
            let (lx, ly) = (x as f32 / a.scale, y as f32 / a.scale);
            let card = a.frame.card(a.card_h, a.ask_open);
            let widgets = a.frame.widgets(card);
            let rect_of = |name: &str| widgets.iter().find(|w| w.0 == name).map(|w| w.1);
            if a.menu_open {
                let menu = a.frame.menu(card, self.choices.len());
                let on_button = rect_of("lang").is_some_and(|r| r.contains(lx, ly));
                if !menu.contains(lx, ly) && !on_button {
                    a.menu_open = false;
                }
            }
            let now = a.start.elapsed().as_secs_f64() * 1000.0;
            let visible = if a.frame.ask_is_row() { a.slides[2].value(now) > 0.5 } else { a.ask_open };
            if visible && rect_of("followup").is_some_and(|r| r.grow(0.0, 0.0, 40.0, 0.0).contains(lx, ly)) {
                self.want_focus = Some(true);
            }
        }
        self.scene.pointer_button(x, y, down);
        self.render(false);
        self.drain_events()
    }

    pub fn mouse_leave(&mut self) {
        self.tracking = false;
        if self.active.is_some() {
            self.scene.pointer_left();
            self.render(false);
        }
    }

    pub fn wheel(&mut self, x: i32, y: i32, steps: f32) {
        if let Some(a) = self.active.as_mut() {
            a.follow_bottom = false;
            self.scene.wheel(x, y, steps * 48.0);
            self.render(false);
            self.publish();
        }
    }

    /// A typed character for the focused follow-up field.
    pub fn key_text(&mut self, text: &str) -> Vec<PopupEvent> {
        if !self.field_active() {
            return vec![];
        }
        self.scene.key_text(text);
        self.render(false);
        self.drain_events()
    }

    pub fn key(&mut self, key: SceneKey, down: bool) -> Vec<PopupEvent> {
        if !self.field_active() {
            return vec![];
        }
        self.scene.key(key, down);
        self.render(false);
        self.drain_events()
    }

    /// Saves the composed popup (over the screen it was taken from) as a PNG.
    pub fn shot(&self, path: &Path) -> PlatformResult<()> {
        let a = self.active.as_ref().ok_or_else(|| PlatformError("the popup is not shown".into()))?;
        let (w, h) = (a.win.w, a.win.h);
        let mut rgb = Vec::with_capacity(a.raw.len() * 3);
        for (&p, &b) in a.dib.view().iter().zip(&a.raw) {
            let ia = 255 - (p >> 24);
            for sh in [16, 8, 0] {
                rgb.push((((p >> sh) & 255) + (((b >> sh) & 255) * ia + 127) / 255).min(255) as u8);
            }
        }
        let file = std::fs::File::create(path).map_err(|e| PlatformError(e.to_string()))?;
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().map_err(|e| PlatformError(e.to_string()))?;
        writer.write_image_data(&rgb).map_err(|e| PlatformError(e.to_string()))?;
        writer.finish().map_err(|e| PlatformError(e.to_string()))
    }
}

fn push(hwnd: HWND, src_dc: HDC, win: Rect, dirty: (i32, i32, i32, i32)) {
    let pt = POINT { x: win.x, y: win.y };
    let size = SIZE { cx: win.w as i32, cy: win.h as i32 };
    let src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
    let rc = windows::Win32::Foundation::RECT {
        left: dirty.0.max(0),
        top: dirty.1.max(0),
        right: dirty.2.min(size.cx),
        bottom: dirty.3.min(size.cy),
    };
    // SAFETY: every pointer refers to a local that outlives the call; the DCs are valid.
    unsafe {
        let screen = GetDC(None);
        let info = UPDATELAYEREDWINDOWINFO {
            cbSize: std::mem::size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
            hdcDst: screen,
            pptDst: &pt,
            psize: &size,
            hdcSrc: src_dc,
            pptSrc: &src,
            crKey: COLORREF(0),
            pblend: &blend,
            dwFlags: ULW_ALPHA,
            prcDirty: &rc,
        };
        let _ = UpdateLayeredWindowIndirect(hwnd, &info);
        ReleaseDC(None, screen);
    }
}
