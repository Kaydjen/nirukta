//! The settings window's scene and its logic: values in, edits out. A host owns the
//! real window, feeds it input and renders it; the view turns user actions into
//! config edits (debounced) and shows the working copy of the config.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use nirukta_core::Config;
use nirukta_core::config::{Corner, LayoutPreset};
use nirukta_core::settings::{Edit, Page, SLIDERS, apply_to_config, model_problem, reset_edits, serde_name};
use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor};
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model, ModelRc, PhysicalSize, SharedString, VecModel};

use crate::content::language_name;
use crate::scene::{Lang, Rng, SettingsScene, Widget, forget_window, init_platform, last_window};

/// Logical size of the window's client area.
pub const WIN_W: f32 = 800.0;
pub const WIN_H: f32 = 600.0;
/// Quiet time after the last change before it is written.
pub const DEBOUNCE: Duration = Duration::from_millis(300);

const CORNERS: [Corner; 4] = [Corner::TopLeft, Corner::TopRight, Corner::BottomLeft, Corner::BottomRight];
const LAYOUTS: [LayoutPreset; 4] = [LayoutPreset::Def, LayoutPreset::Left, LayoutPreset::Right, LayoutPreset::Allright];
const GEMINI_LEVELS: [&str; 4] = ["minimal", "low", "medium", "high"];
const GROQ_LEVELS: [&str; 3] = ["low", "medium", "high"];
const PROVIDERS: [&str; 2] = ["groq", "gemini"];
const PAGE_IDS: [Page; 5] = Page::ALL;
const LABELS: [&str; 9] = [
    "Opacity",
    "Max width",
    "Max height",
    "Margin",
    "Bars appear after",
    "Bars hide after",
    "Bar animation",
    "Auto-hide after",
    "Timeout",
];

/// Keys that need the host (the window or the system).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// A hotkey field was clicked: listen for a combination for action `0..3`.
    Capture(usize),
    /// The Browse button: pick the keys file.
    Browse,
}

enum Ev {
    Page(usize),
    Capture(usize),
    Corner(usize),
    Layout(usize),
    Bars(bool),
    Range(usize, f32),
    Lang(usize),
    ModelMove(usize, i32),
    ModelRemove(usize),
    ModelAdd(String),
    Provider(usize),
    Thinking(usize),
    Keys(String),
    Browse,
    Reset(usize),
}

/// What the window shows and where its controls are (logical px, window coordinates).
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub page: &'static str,
    pub capturing: Option<usize>,
    pub corner: &'static str,
    pub layout: &'static str,
    pub bars: bool,
    pub hotkeys: [String; 3],
    pub problems: [String; 3],
    /// (slider id, value in display units)
    pub values: Vec<(&'static str, f32)>,
    pub target: String,
    pub models: Vec<String>,
    pub provider: String,
    /// Thinking level (Gemini) or reasoning effort (Groq).
    pub thinking: String,
    pub keys_path: String,
    pub model_error: String,
    /// Changes not yet written.
    pub unsaved: bool,
    /// (name, x, y, w, h) of the controls of the shown page.
    pub widgets: Vec<(String, [f32; 4])>,
}

pub struct SettingsView {
    ui: SettingsScene,
    win: Rc<MinimalSoftwareWindow>,
    events: Rc<RefCell<Vec<Ev>>>,
    scale: f32,
    size: (u32, u32),
    buf: Vec<PremultipliedRgbaColor>,
    cfg: Config,
    ranges: Rc<VecModel<Rng>>,
    langs: Rc<VecModel<Lang>>,
    models: Rc<VecModel<SharedString>>,
    pending: Vec<Edit>,
    changed_at: Option<Instant>,
    capturing: Option<usize>,
    problems: [String; 3],
    pointer_down: bool,
    page: usize,
}

impl SettingsView {
    /// Creates the scene on the calling thread, showing `cfg`.
    pub fn new(cfg: &Config) -> SettingsView {
        init_platform();
        let ui = SettingsScene::new().expect("cannot create the settings scene");
        let win = last_window();
        let events: Rc<RefCell<Vec<Ev>>> = Rc::default();
        macro_rules! on {
            ($setter:ident, |$($a:ident),*| $ev:expr) => {{
                let events = events.clone();
                ui.$setter(move |$($a),*| events.borrow_mut().push($ev));
            }};
        }
        on!(on_page_picked, |i| Ev::Page(i.max(0) as usize));
        on!(on_capture_begin, |i| Ev::Capture(i.max(0) as usize));
        on!(on_corner_picked, |i| Ev::Corner(i.max(0) as usize));
        on!(on_layout_picked, |i| Ev::Layout(i.max(0) as usize));
        on!(on_bars_toggled, |v| Ev::Bars(v));
        on!(on_range_edited, |i, v| Ev::Range(i.max(0) as usize, v));
        on!(on_lang_picked, |i| Ev::Lang(i.max(0) as usize));
        on!(on_model_up, |i| Ev::ModelMove(i.max(0) as usize, -1));
        on!(on_model_down, |i| Ev::ModelMove(i.max(0) as usize, 1));
        on!(on_model_remove, |i| Ev::ModelRemove(i.max(0) as usize));
        on!(on_model_add, |t| Ev::ModelAdd(t.to_string()));
        on!(on_provider_picked, |i| Ev::Provider(i.max(0) as usize));
        on!(on_thinking_picked, |i| Ev::Thinking(i.max(0) as usize));
        on!(on_keys_edited, |t| Ev::Keys(t.to_string()));
        on!(on_browse, | | Ev::Browse);
        on!(on_reset, |p| Ev::Reset(p.max(0) as usize));

        let ranges = Rc::new(VecModel::from(
            SLIDERS
                .iter()
                .zip(LABELS)
                .map(|(s, label)| Rng {
                    label: label.into(),
                    min: s.min,
                    lo: s.rec_lo,
                    hi: s.rec_hi,
                    max: s.max,
                    step: s.step,
                    unit: s.unit.into(),
                    value: s.display(cfg),
                })
                .collect::<Vec<_>>(),
        ));
        let langs = Rc::new(VecModel::<Lang>::default());
        let models = Rc::new(VecModel::<SharedString>::default());
        ui.set_ranges(ModelRc::from(ranges.clone()));
        ui.set_langs(ModelRc::from(langs.clone()));
        ui.set_models(ModelRc::from(models.clone()));
        ui.show().expect("cannot show the settings scene");
        let mut v = SettingsView {
            ui,
            win,
            events,
            scale: 1.0,
            size: (0, 0),
            buf: Vec::new(),
            cfg: cfg.clone(),
            ranges,
            langs,
            models,
            pending: vec![],
            changed_at: None,
            capturing: None,
            problems: Default::default(),
            pointer_down: false,
            page: 0,
        };
        v.sync();
        v
    }

    /// Sets the client size in physical px and the scale factor.
    pub fn set_size(&mut self, scale: f32, w_px: u32, h_px: u32) {
        self.scale = scale;
        self.size = (w_px, h_px);
        self.buf = vec![PremultipliedRgbaColor { red: 0, green: 0, blue: 0, alpha: 255 }; (w_px * h_px) as usize];
        self.ui.window().dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: scale });
        self.win.set_size(PhysicalSize::new(w_px, h_px));
        self.win.request_redraw();
    }

    pub fn activate(&self, on: bool) {
        self.ui.window().dispatch_event(WindowEvent::WindowActiveChanged(on));
    }

    /// Renders what changed; true when the pixels changed.
    pub fn render(&mut self) -> bool {
        slint::platform::update_timers_and_animations();
        let stride = self.size.0 as usize;
        let buf = &mut self.buf;
        self.win.draw_if_needed(|r| {
            r.render(buf, stride);
        })
    }

    /// The rendered pixels, `size().0` per row.
    pub fn pixels(&self) -> &[PremultipliedRgbaColor] {
        &self.buf
    }

    pub fn request_redraw(&self) {
        self.win.request_redraw();
    }

    /// Shows the working copy again (after a reload) unless the user is in the middle of a change.
    pub fn refresh(&mut self, cfg: &Config) {
        if self.pending.is_empty() && !self.pointer_down {
            self.cfg = cfg.clone();
            self.sync();
        }
    }

    pub fn busy(&self) -> bool {
        !self.pending.is_empty() || self.pointer_down
    }

    pub fn capturing(&self) -> Option<usize> {
        self.capturing
    }

    pub fn set_capturing(&mut self, i: Option<usize>) {
        self.capturing = i;
        self.ui.set_capture(i.map_or(-1, |i| i as i32));
    }

    /// A problem under hotkey field `i` (`None` clears it).
    pub fn set_problem(&mut self, i: usize, text: Option<String>) {
        self.problems[i] = text.unwrap_or_default();
        self.sync_hotkeys();
    }

    /// A combination was captured for action `i`; the problem text when it is refused.
    pub fn commit_combo(&mut self, i: usize, combo: &nirukta_core::Hotkey) -> Option<String> {
        let mode = [nirukta_core::Mode::Translate, nirukta_core::Mode::Region, nirukta_core::Mode::Proofread][i];
        let current: Vec<_> = self
            .cfg
            .hotkeys()
            .map(|k| vec![(nirukta_core::Mode::Translate, k.translate), (nirukta_core::Mode::Region, k.region), (nirukta_core::Mode::Proofread, k.proofread)])
            .unwrap_or_default();
        if let Some(p) = nirukta_core::settings::combo_problem(mode, combo, &current) {
            self.problems[i] = p.clone();
            self.sync_hotkeys();
            return Some(p);
        }
        self.problems[i].clear();
        let key = ["translate", "region", "proofread"][i];
        self.push(vec![Edit::str("hotkeys", key, combo.to_string())]);
        None
    }

    /// The keys file the user picked.
    pub fn set_keys_path(&mut self, path: &str) {
        let table = self.table();
        self.push(vec![Edit::str(table, "keys_file", path)]);
    }

    /// Takes the changes that have been quiet for the debounce time (all of them when `force`).
    pub fn take_due(&mut self, now: Instant, force: bool) -> Vec<Edit> {
        match self.changed_at {
            Some(t) if force || now.duration_since(t) >= DEBOUNCE => {
                self.changed_at = None;
                std::mem::take(&mut self.pending)
            }
            _ => vec![],
        }
    }

    fn gemini(&self) -> bool {
        self.cfg.engine.provider == "gemini"
    }

    /// The config table of the chosen provider.
    fn table(&self) -> &'static str {
        if self.gemini() { "gemini" } else { "groq" }
    }

    fn chain(&self) -> &Vec<String> {
        if self.gemini() { &self.cfg.gemini.models } else { &self.cfg.groq.models }
    }

    fn keys_file(&self) -> &str {
        if self.gemini() { &self.cfg.gemini.keys_file } else { &self.cfg.groq.keys_file }
    }

    /// The levels of the picker below the models, and the key they are stored in.
    fn levels(&self) -> (&'static [&'static str], &'static str) {
        if self.gemini() { (&GEMINI_LEVELS, "thinking_level") } else { (&GROQ_LEVELS, "reasoning_effort") }
    }

    fn level(&self) -> &str {
        if self.gemini() { &self.cfg.gemini.thinking_level } else { &self.cfg.groq.reasoning_effort }
    }

    fn push(&mut self, edits: Vec<Edit>) {
        let Some(new) = apply_to_config(&self.cfg, &edits) else { return };
        self.cfg = new;
        for e in edits {
            self.pending.retain(|p| !(p.table == e.table && p.key == e.key));
            self.pending.push(e);
        }
        self.changed_at = Some(Instant::now());
        self.sync();
    }

    /// Handles what the user did since the last call; returns what the host must do.
    pub fn pump(&mut self) -> Vec<Action> {
        let events = std::mem::take(&mut *self.events.borrow_mut());
        let mut actions = vec![];
        for ev in events {
            match ev {
                Ev::Page(p) => {
                    self.page = p.min(4);
                    self.ui.set_page(self.page as i32);
                    self.win.request_redraw();
                }
                Ev::Capture(i) => actions.push(Action::Capture(i)),
                Ev::Corner(i) => self.push(vec![Edit::str("popup", "corner", serde_name(&CORNERS[i.min(3)]))]),
                Ev::Layout(i) => self.push(vec![Edit::str("popup", "layout", serde_name(&LAYOUTS[i.min(3)]))]),
                Ev::Bars(on) => self.push(vec![Edit::bool("popup", "bars_always_visible", on)]),
                Ev::Range(i, v) => {
                    if let Some(s) = SLIDERS.get(i)
                        && s.display(&self.cfg) != s.clamp(v)
                    {
                        self.push(vec![s.edit(v)]);
                    }
                }
                Ev::Lang(i) => {
                    if let Some(l) = self.langs.row_data(i) {
                        self.push(vec![Edit::str("language", "target", l.code.to_string())]);
                    }
                }
                Ev::ModelMove(i, d) => {
                    let mut m = self.chain().clone();
                    let j = i as i32 + d;
                    if i < m.len() && j >= 0 && (j as usize) < m.len() {
                        m.swap(i, j as usize);
                        self.push(vec![Edit::list(self.table(), "models", m)]);
                    }
                }
                Ev::ModelRemove(i) => {
                    let mut m = self.chain().clone();
                    if i < m.len() && m.len() > 1 {
                        m.remove(i);
                        self.push(vec![Edit::list(self.table(), "models", m)]);
                    } else if m.len() <= 1 {
                        self.ui.set_model_err("At least one model is needed.".into());
                    }
                }
                Ev::ModelAdd(text) => {
                    let mut m = self.chain().clone();
                    match model_problem(&text, &m) {
                        Some(p) => self.ui.set_model_err(p.into()),
                        None => {
                            m.push(text.trim().to_string());
                            self.ui.set_model_err("".into());
                            self.ui.invoke_clear_text_focus();
                            self.push(vec![Edit::list(self.table(), "models", m)]);
                        }
                    }
                }
                Ev::Provider(i) => {
                    let name = PROVIDERS[i.min(1)];
                    if self.cfg.engine.provider != name {
                        self.ui.set_model_err("".into());
                        self.push(vec![Edit::str("engine", "provider", name)]);
                    }
                }
                Ev::Thinking(i) => {
                    let (levels, key) = self.levels();
                    self.push(vec![Edit::str(self.table(), key, levels[i.min(levels.len() - 1)])]);
                }
                Ev::Keys(t) => {
                    if t != self.keys_file() {
                        self.push(vec![Edit::str(self.table(), "keys_file", t)]);
                    }
                }
                Ev::Browse => actions.push(Action::Browse),
                Ev::Reset(p) => {
                    let page = PAGE_IDS[p.min(4)];
                    if page == Page::Hotkeys {
                        self.problems = Default::default();
                    }
                    self.push(reset_edits(page));
                }
            }
        }
        actions
    }

    fn sync_hotkeys(&self) {
        let h = &self.cfg.hotkeys;
        self.ui.set_hk0(h.translate.as_str().into());
        self.ui.set_hk1(h.region.as_str().into());
        self.ui.set_hk2(h.proofread.as_str().into());
        self.ui.set_hk_err0(self.problems[0].as_str().into());
        self.ui.set_hk_err1(self.problems[1].as_str().into());
        self.ui.set_hk_err2(self.problems[2].as_str().into());
    }

    /// Pushes the working config into the scene.
    fn sync(&mut self) {
        self.sync_hotkeys();
        let p = &self.cfg.popup;
        self.ui.set_corner(CORNERS.iter().position(|c| *c == p.corner).unwrap_or(3) as i32);
        self.ui.set_layout(LAYOUTS.iter().position(|l| *l == p.layout).unwrap_or(0) as i32);
        self.ui.set_bars(p.bars_always_visible);
        for (i, s) in SLIDERS.iter().enumerate() {
            let value = s.display(&self.cfg);
            if let Some(mut row) = self.ranges.row_data(i)
                && row.value != value
            {
                row.value = value;
                self.ranges.set_row_data(i, row);
            }
        }
        let l = &self.cfg.language;
        let mut codes: Vec<&String> = l.choices.iter().collect();
        if !codes.contains(&&l.target) {
            codes.insert(0, &l.target);
        }
        self.langs.set_vec(
            codes
                .into_iter()
                .map(|c| Lang { code: c.as_str().into(), name: language_name(c).into(), selected: *c == l.target })
                .collect::<Vec<_>>(),
        );
        self.ui.set_provider(i32::from(self.gemini()));
        self.models.set_vec(self.chain().iter().map(|m| SharedString::from(m.as_str())).collect::<Vec<_>>());
        self.ui.set_thinking(self.levels().0.iter().position(|t| *t == self.level()).unwrap_or(0) as i32);
        if self.ui.get_keys_path() != self.keys_file() {
            self.ui.set_keys_path(self.keys_file().into());
        }
        self.win.request_redraw();
    }

    pub fn page(&self) -> &'static str {
        PAGE_IDS[self.page].name()
    }

    /// Everything the `state` command reports.
    pub fn snapshot(&self) -> Snapshot {
        let w = |x: &Widget| [x.x, x.y, x.w, x.h];
        let u = &self.ui;
        let mut widgets: Vec<(String, [f32; 4])> = vec![];
        let mut add = |name: &str, r: [f32; 4]| widgets.push((name.to_string(), r));
        for (i, id) in ["hotkeys", "popup", "motion", "language", "engine"].iter().enumerate() {
            let r = &[u.get_w_nav0(), u.get_w_nav1(), u.get_w_nav2(), u.get_w_nav3(), u.get_w_nav4()][i];
            add(&format!("nav.{id}"), w(r));
        }
        add("reset", w(&u.get_w_reset()));
        match self.page {
            0 => {
                add("hotkeys.translate", w(&u.get_w_hk0()));
                add("hotkeys.region", w(&u.get_w_hk1()));
                add("hotkeys.proofread", w(&u.get_w_hk2()));
            }
            1 => {
                for (i, c) in ["tl", "tr", "bl", "br"].iter().enumerate() {
                    add(&format!("corner.{c}"), w(&[u.get_w_c0(), u.get_w_c1(), u.get_w_c2(), u.get_w_c3()][i]));
                }
                for (i, l) in ["def", "left", "right", "allright"].iter().enumerate() {
                    add(&format!("layout.{l}"), w(&[u.get_w_l0(), u.get_w_l1(), u.get_w_l2(), u.get_w_l3()][i]));
                }
                add("bars", w(&u.get_w_bars()));
                for (i, r) in [u.get_w_s0(), u.get_w_s1(), u.get_w_s2(), u.get_w_s3()].into_iter().enumerate() {
                    add(&format!("slider.{}", SLIDERS[i].id), w(&r));
                }
            }
            2 => {
                for (i, r) in [u.get_w_s4(), u.get_w_s5(), u.get_w_s6(), u.get_w_s7()].into_iter().enumerate() {
                    add(&format!("slider.{}", SLIDERS[i + 4].id), w(&r));
                }
            }
            3 => {
                let list = u.get_w_lang_list();
                for (i, l) in self.langs.iter().enumerate() {
                    add(&format!("lang.{}", l.code), [list.x, list.y + i as f32 * 34.0, list.w, 32.0]);
                }
            }
            _ => {
                let list = u.get_w_models_list();
                for i in 0..self.models.row_count() {
                    let y = list.y + i as f32 * 34.0;
                    add(&format!("model.{i}"), [list.x, y, list.w, 32.0]);
                    for (name, off) in [("up", 94.0), ("down", 64.0), ("remove", 34.0)] {
                        add(&format!("model.{i}.{name}"), [list.x + list.w - off, y + 3.0, 26.0, 26.0]);
                    }
                }
                add("models.input", w(&u.get_w_model_input()));
                add("models.add", w(&u.get_w_model_add()));
                add("provider.groq", w(&u.get_w_p0()));
                add("provider.gemini", w(&u.get_w_p1()));
                for (i, t) in self.levels().0.iter().enumerate() {
                    add(&format!("level.{t}"), w(&[u.get_w_t0(), u.get_w_t1(), u.get_w_t2(), u.get_w_t3()][i]));
                }
                add("keys.field", w(&u.get_w_keys_field()));
                add("keys.browse", w(&u.get_w_keys_browse()));
                add("slider.timeout", w(&u.get_w_s8()));
            }
        }
        Snapshot {
            page: self.page(),
            capturing: self.capturing,
            corner: ["top-left", "top-right", "bottom-left", "bottom-right"][u.get_corner().clamp(0, 3) as usize],
            layout: ["def", "left", "right", "allright"][u.get_layout().clamp(0, 3) as usize],
            bars: u.get_bars(),
            hotkeys: [self.cfg.hotkeys.translate.clone(), self.cfg.hotkeys.region.clone(), self.cfg.hotkeys.proofread.clone()],
            problems: self.problems.clone(),
            values: SLIDERS.iter().map(|s| (s.id, s.display(&self.cfg))).collect(),
            target: self.cfg.language.target.clone(),
            models: self.chain().clone(),
            provider: self.cfg.engine.provider.clone(),
            thinking: self.level().to_string(),
            keys_path: self.keys_file().to_string(),
            model_error: u.get_model_err().to_string(),
            unsaved: !self.pending.is_empty(),
            widgets,
        }
    }

    // ---- input

    fn logical(&self, x: i32, y: i32) -> LogicalPosition {
        LogicalPosition::new(x as f32 / self.scale, y as f32 / self.scale)
    }

    pub fn pointer_moved(&self, x: i32, y: i32) {
        self.ui.window().dispatch_event(WindowEvent::PointerMoved { position: self.logical(x, y) });
    }

    pub fn pointer_button(&mut self, x: i32, y: i32, down: bool) {
        self.pointer_down = down;
        let position = self.logical(x, y);
        let button = PointerEventButton::Left;
        let ev = if down { WindowEvent::PointerPressed { position, button } } else { WindowEvent::PointerReleased { position, button } };
        self.ui.window().dispatch_event(ev);
    }

    pub fn pointer_left(&self) {
        self.ui.window().dispatch_event(WindowEvent::PointerExited);
    }

    /// A typed character for the focused text field.
    pub fn key_text(&self, text: &str) {
        let t = SharedString::from(text);
        self.ui.window().dispatch_event(WindowEvent::KeyPressed { text: t.clone() });
        self.ui.window().dispatch_event(WindowEvent::KeyReleased { text: t });
    }

    /// An editing key by Windows virtual-key code; false when it is not one the fields use.
    pub fn key_vk(&self, vk: u32, down: bool) -> bool {
        let k = match vk {
            0x08 => Key::Backspace,
            0x2E => Key::Delete,
            0x25 => Key::LeftArrow,
            0x27 => Key::RightArrow,
            0x24 => Key::Home,
            0x23 => Key::End,
            0x0D => Key::Return,
            0x10 => Key::Shift,
            0x11 => Key::Control,
            _ => return false,
        };
        let text: SharedString = k.into();
        let ev = if down { WindowEvent::KeyPressed { text } } else { WindowEvent::KeyReleased { text } };
        self.ui.window().dispatch_event(ev);
        true
    }
}

impl Drop for SettingsView {
    fn drop(&mut self) {
        let _ = self.ui.hide();
        forget_window(&self.win);
    }
}
