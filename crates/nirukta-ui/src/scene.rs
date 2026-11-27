//! The Slint scene on the software renderer: content in, pixels and events out.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, ModelRc, PhysicalSize, SharedString, StyledText, VecModel};

use crate::content::View;

slint::include_modules!();

/// A user action inside the scene.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneEvent {
    Close,
    Replace,
    Copy,
    Pin(bool),
    Language,
    Followup,
    ErrorAction,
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
        let _ = START.get_or_init(Instant::now);
        let _ = slint::platform::set_platform(Box::new(Backend));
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
        ui.on_followup(push(SceneEvent::Followup));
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

    pub fn set_card(&self, y: f32, h: f32) {
        self.ui.set_cy(y);
        self.ui.set_ch(h);
    }

    pub fn set_reveal(&self, t: [f32; 3]) {
        self.ui.set_t_lang(t[0]);
        self.ui.set_t_act(t[1]);
        self.ui.set_t_ask(t[2]);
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
