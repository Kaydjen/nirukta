//! The Slint scene on the software renderer: content in, pixels and events out.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, ModelRc, PhysicalSize, SharedString, StyledText, VecModel};

use crate::content::View;
use crate::geometry::Rf;

slint::include_modules!();

/// A user action inside the scene.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneEvent {
    Close,
    Replace,
    Copy,
    Pin(bool),
    /// The language button was clicked (the host opens or closes the menu).
    Language,
    /// A language menu item was picked (index in the list the host gave).
    PickLanguage(usize),
    /// The ask button of a side column was clicked.
    AskToggle,
    /// Enter or the send button in the follow-up field.
    Followup,
    ErrorAction,
}

/// A key the follow-up field understands, beyond typed characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneKey {
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
    Return,
    Shift,
    Control,
}

/// One slide-out slot as the scene draws it (window coordinates, logical px).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SlotView {
    pub clip: Rf,
    pub rest: Rf,
    /// Displacement from the resting place while sliding.
    pub dx: f32,
    pub dy: f32,
    pub t: f32,
    pub col: bool,
}

impl SlotView {
    fn to_slot(self) -> Slot {
        Slot {
            cx: self.clip.x,
            cy: self.clip.y,
            cw: self.clip.w,
            ch: self.clip.h,
            x: self.rest.x,
            y: self.rest.y,
            w: self.rest.w,
            h: self.rest.h,
            dx: self.dx,
            dy: self.dy,
            t: self.t,
            col: self.col,
        }
    }
}

/// An entry of the language menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuEntry {
    pub code: String,
    pub name: String,
    pub selected: bool,
}

thread_local! {
    static WINDOWS: RefCell<Vec<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(Vec::new()) };
}

static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

struct Backend;

impl Platform for Backend {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        let w = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        WINDOWS.with(|v| v.borrow_mut().push(w.clone()));
        Ok(w)
    }

    fn duration_since_start(&self) -> Duration {
        START.get_or_init(Instant::now).elapsed()
    }
}

/// Installs the software backend (once per process).
pub(crate) fn init_platform() {
    let _ = START.get_or_init(Instant::now);
    let _ = slint::platform::set_platform(Box::new(Backend));
}

/// The window adapter created last.
pub(crate) fn last_window() -> Rc<MinimalSoftwareWindow> {
    WINDOWS.with(|v| v.borrow().last().cloned()).expect("no window adapter was created")
}

/// Drops the registry's reference to a window whose component is gone.
pub(crate) fn forget_window(w: &Rc<MinimalSoftwareWindow>) {
    WINDOWS.with(|v| v.borrow_mut().retain(|x| !Rc::ptr_eq(x, w)));
}

pub use slint::platform::software_renderer::PremultipliedRgbaColor as Px;

/// Content and geometry of the scene, in logical px.
pub struct Scene {
    ui: PopupScene,
    win: Rc<MinimalSoftwareWindow>,
    events: Rc<RefCell<Vec<SceneEvent>>>,
    scale: f32,
}

impl Scene {
    /// Creates the scene; call on the thread that will render and feed it events.
    pub fn new() -> Scene {
        init_platform();
        let ui = PopupScene::new().expect("cannot create the popup scene");
        let win = WINDOWS.with(|v| v.borrow().last().cloned()).expect("the popup window adapter was not created");
        let events: Rc<RefCell<Vec<SceneEvent>>> = Rc::default();
        let push = |ev: SceneEvent| {
            let events = events.clone();
            move || events.borrow_mut().push(ev)
        };
        ui.on_dismiss(push(SceneEvent::Close));
        ui.on_replace(push(SceneEvent::Replace));
        ui.on_copy(push(SceneEvent::Copy));
        ui.on_language(push(SceneEvent::Language));
        ui.on_ask_toggle(push(SceneEvent::AskToggle));
        ui.on_send(push(SceneEvent::Followup));
        ui.set_menu_pad(crate::geometry::MENU_PAD);
        ui.set_menu_head(crate::geometry::MENU_HEAD);
        ui.set_menu_item_h(crate::geometry::MENU_ITEM);
        ui.set_menu_w(crate::geometry::MENU_W);
        {
            let events = events.clone();
            ui.on_pick_language(move |i| events.borrow_mut().push(SceneEvent::PickLanguage(i.max(0) as usize)));
        }
        ui.on_error_action(push(SceneEvent::ErrorAction));
        {
            let events = events.clone();
            ui.on_pin(move |on| events.borrow_mut().push(SceneEvent::Pin(on)));
        }
        ui.show().expect("cannot show the popup scene");
        Scene { ui, win, events, scale: 1.0 }
    }

    /// Sets the window size in physical px and the scale factor.
    pub fn set_size(&mut self, scale: f32, w_px: u32, h_px: u32) {
        self.scale = scale;
        self.ui.window().dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: scale });
        self.win.set_size(PhysicalSize::new(w_px, h_px));
        self.win.request_redraw();
    }

    pub fn set_lang(&self, code: &str) {
        self.ui.set_lang_code(SharedString::from(code));
    }

    pub fn set_pinned(&self, on: bool) {
        self.ui.set_pinned(on);
    }

    /// Replaces the displayed content.
    pub fn set_view(&self, view: &View) {
        let blocks: Vec<Block> = view
            .blocks
            .iter()
            .map(|b| Block {
                kind: b.kind,
                text: StyledText::from_markdown(&b.markdown).unwrap_or_else(|_| StyledText::from_plain_text(&b.markdown)),
            })
            .collect();
        self.ui.set_blocks(ModelRc::new(VecModel::from(blocks)));
        self.ui.set_loading(view.loading);
        self.ui.set_has_replace(view.has_replace);
        match &view.error {
            Some(e) => {
                self.ui.set_err_title(e.title.into());
                self.ui.set_err_body(e.body.into());
                self.ui.set_err_button(e.button.into());
                self.ui.set_failed(true);
            }
            None => self.ui.set_failed(false),
        }
    }

    pub fn set_caret(&self, on: bool) {
        self.ui.set_caret_on(on);
    }

    /// Full height the content wants (padding included), logical px.
    pub fn content_height(&self) -> f32 {
        self.ui.get_content_h()
    }

    pub fn scroll_y(&self) -> f32 {
        self.ui.get_scroll_y()
    }

    pub fn set_card(&self, r: Rf) {
        self.ui.set_cx(r.x);
        self.ui.set_cy(r.y);
        self.ui.set_cw(r.w);
        self.ui.set_ch(r.h);
    }

    /// The four slots: language, actions, follow-up group, follow-up row of a side layout.
    pub fn set_slots(&self, slots: [SlotView; 4]) {
        self.ui.set_lang_slot(slots[0].to_slot());
        self.ui.set_act_slot(slots[1].to_slot());
        self.ui.set_ask_slot(slots[2].to_slot());
        self.ui.set_row_slot(slots[3].to_slot());
    }

    pub fn set_flags(&self, pinned: bool, copied: bool, ask_open: bool) {
        self.ui.set_pinned(pinned);
        self.ui.set_copied(copied);
        self.ui.set_ask_open(ask_open);
    }

    /// Shows or hides the language menu; `rect` is its box in the window.
    pub fn set_menu(&self, open: bool, rect: Rf, entries: &[MenuEntry]) {
        self.ui.set_menu_x(rect.x);
        self.ui.set_menu_y(rect.y);
        self.ui.set_menu_w(rect.w);
        self.ui.set_menu_h(rect.h);
        let items: Vec<MenuItem> = entries
            .iter()
            .map(|e| MenuItem { code: e.code.as_str().into(), name: e.name.as_str().into(), selected: e.selected })
            .collect();
        self.ui.set_menu_items(ModelRc::new(VecModel::from(items)));
        self.ui.set_menu_open(open);
    }

    /// Text typed into the follow-up field.
    pub fn ask_text(&self) -> String {
        self.ui.get_ask_text().to_string()
    }

    pub fn set_ask_text(&self, text: &str) {
        self.ui.set_ask_text(text.into());
    }

    /// Gives the follow-up field keyboard focus (the host activates the window).
    pub fn focus_field(&self) {
        self.ui.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
        self.ui.invoke_focus_field();
    }

    pub fn unfocus_field(&self) {
        self.ui.invoke_unfocus();
        self.ui.window().dispatch_event(WindowEvent::WindowActiveChanged(false));
    }

    /// A typed character (or a few) for the focused field.
    pub fn key_text(&self, text: &str) {
        let t = SharedString::from(text);
        self.ui.window().dispatch_event(WindowEvent::KeyPressed { text: t.clone() });
        self.ui.window().dispatch_event(WindowEvent::KeyReleased { text: t });
    }

    pub fn key(&self, key: SceneKey, down: bool) {
        let k = match key {
            SceneKey::Backspace => Key::Backspace,
            SceneKey::Delete => Key::Delete,
            SceneKey::Left => Key::LeftArrow,
            SceneKey::Right => Key::RightArrow,
            SceneKey::Home => Key::Home,
            SceneKey::End => Key::End,
            SceneKey::Return => Key::Return,
            SceneKey::Shift => Key::Shift,
            SceneKey::Control => Key::Control,
        };
        let text: SharedString = k.into();
        let ev = if down { WindowEvent::KeyPressed { text } } else { WindowEvent::KeyReleased { text } };
        self.ui.window().dispatch_event(ev);
    }

    /// Scrolls the card to the end of its content (`card_h` = visible height).
    pub fn scroll_to_end(&self, content_h: f32, card_h: f32) {
        self.ui.set_view_y(-(content_h - card_h).max(0.0));
    }

    /// Renders what changed into `buf` (`stride` pixels per row); returns the dirty box in px.
    pub fn render(&self, buf: &mut [PremultipliedRgbaColor], stride: usize) -> Option<(i32, i32, i32, i32)> {
        slint::platform::update_timers_and_animations();
        let mut bb = None;
        self.win.draw_if_needed(|r| {
            let reg = r.render(buf, stride);
            let (o, s) = (reg.bounding_box_origin(), reg.bounding_box_size());
            if s.width > 0 && s.height > 0 {
                bb = Some((o.x, o.y, o.x + s.width as i32, o.y + s.height as i32));
            }
        });
        bb
    }

    /// Forces the next render to repaint everything.
    pub fn invalidate(&self) {
        self.win.request_redraw();
    }

    fn logical(&self, x: i32, y: i32) -> LogicalPosition {
        LogicalPosition::new(x as f32 / self.scale, y as f32 / self.scale)
    }

    pub fn pointer_moved(&self, x: i32, y: i32) {
        self.ui.window().dispatch_event(WindowEvent::PointerMoved { position: self.logical(x, y) });
    }

    pub fn pointer_button(&self, x: i32, y: i32, down: bool) {
        let position = self.logical(x, y);
        let button = PointerEventButton::Left;
        let ev = if down { WindowEvent::PointerPressed { position, button } } else { WindowEvent::PointerReleased { position, button } };
        self.ui.window().dispatch_event(ev);
    }

    pub fn pointer_left(&self) {
        self.ui.window().dispatch_event(WindowEvent::PointerExited);
    }

    /// Wheel step in logical px (positive = content moves down).
    pub fn wheel(&self, x: i32, y: i32, delta_y: f32) {
        self.ui.window().dispatch_event(WindowEvent::PointerScrolled { position: self.logical(x, y), delta_x: 0.0, delta_y });
    }

    pub fn take_events(&self) -> Vec<SceneEvent> {
        std::mem::take(&mut *self.events.borrow_mut())
    }
}

impl Default for Scene {
    fn default() -> Self {
        Self::new()
    }
}
