//! The UI thread: a hidden window owning the global hotkeys and the tray icon,
//! and the no-focus popup window. Everything Win32 happens on this one thread;
//! other threads talk to it through [`Ui`].

use std::cell::{Cell, RefCell};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::path::PathBuf;
use std::time::Duration;

use nirukta_core::config::{ParsedHotkeys, PopupConfig};
use nirukta_core::platform::{PlatformError, PlatformResult, PopupHost, Rect, TrayAction};
use nirukta_core::{AnswerEvent, ErrorKind, Mode};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, MonitorFromWindow};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject, HGDIOBJ, ScreenToClient};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, SetFocus, TME_LEAVE, TRACKMOUSEEVENT,
    TrackMouseEvent, UnregisterHotKey,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GWLP_USERDATA, GetCursorPos, GetForegroundWindow, GetMessageW, GetWindowLongPtrW, GetWindowThreadProcessId, HICON, ICONINFO,
    IDC_ARROW, IsWindow, KillTimer, LoadCursorW, MA_NOACTIVATE, MF_STRING, MSG, PostMessageW, PostQuitMessage, RegisterClassExW,
    RegisterWindowMessageW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_CONTEXTMENU, WM_DESTROY, WM_ERASEBKGND, WM_HOTKEY,
    WM_ACTIVATE, WM_CHAR, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NULL, WM_RBUTTONUP,
    WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use nirukta_ui::SceneKey;

use crate::popup::{PopupEvent, PopupInfo, PopupWin, TICK_IDLE_MS};

const WM_WAKE: u32 = WM_APP + 1;
const WM_TRAY: u32 = WM_APP + 2;
const TICK_ID: usize = 1;
const WM_MOUSELEAVE: u32 = 0x02A3;
const ESC_ID: i32 = 100;
const MENU_OPEN: usize = 1;
const MENU_SETTINGS: usize = 4;
const MENU_RELOAD: usize = 2;
const MENU_QUIT: usize = 3;

/// Something the UI thread reports.
#[derive(Debug, Clone, PartialEq)]
pub enum UiEvent {
    /// A registered hotkey fired; `foreground` is the window in front at that moment.
    Hotkey { mode: Mode, foreground: isize },
    Tray(TrayAction),
    /// The popup's Replace button was clicked.
    Replace,
    /// The popup was closed with Esc or its close button.
    Dismissed,
    /// Copy button of the popup.
    Copy,
    /// Pin button; the new state.
    Pin(bool),
    /// A language of the popup's menu was picked (its code).
    Language(String),
    /// A follow-up question was sent from the popup.
    Followup(String),
    /// The error card's button; which error it was showing.
    ErrorAction(ErrorKind),
    /// The settings window changed these keys of the config file (debounced).
    SettingsEdits(Vec<nirukta_core::settings::Edit>),
}

/// Outcome of registering one hotkey.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeyStatus {
    pub mode: Mode,
    pub hotkey: String,
    /// `None` when registered, else the system's reason (e.g. already taken).
    pub error: Option<String>,
    /// The combination currently bound to `mode` (the previous one when `hotkey` was refused).
    pub active: Option<String>,
}

enum Cmd {
    Register(Box<ParsedHotkeys>, Sender<Vec<HotkeyStatus>>),
    Config(Box<PopupConfig>),
    Language(String),
    Languages(Vec<String>),
    Source(String),
    Pinned(bool),
    Copied,
    BeginFollowup(String),
    Restart(Mode, Option<String>),
    Show(Mode),
    Apply(AnswerEvent),
    Hide,
    Shot(PathBuf, Sender<Result<(), String>>),
    SettingsOpen(Box<nirukta_core::Config>),
    SettingsClose,
    SettingsRefresh(Box<nirukta_core::Config>),
    SettingsHotkeys(Vec<HotkeyStatus>),
    SettingsShot(PathBuf, Sender<Result<(), String>>),
    Quit,
}

/// Handle to the UI thread; cheap to share behind an `Arc`.
pub struct Ui {
    tx: Mutex<Sender<Cmd>>,
    hwnd: isize,
    info: Arc<Mutex<PopupInfo>>,
    settings: Arc<Mutex<crate::SettingsInfo>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Ui {
    /// Starts the UI thread (tray icon, hidden window, popup window).
    pub fn spawn(events: Sender<UiEvent>) -> PlatformResult<Ui> {
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let info = Arc::new(Mutex::new(PopupInfo::default()));
        let info_for_thread = info.clone();
        let settings = Arc::new(Mutex::new(crate::SettingsInfo::default()));
        let settings_for_thread = settings.clone();
        let thread = thread::Builder::new()
            .name("ui".into())
            .spawn(move || run(rx, events, info_for_thread, settings_for_thread, ready_tx))
            .map_err(|e| PlatformError(e.to_string()))?;
        let hwnd = ready_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| PlatformError("the UI thread did not start".into()))??;
        Ok(Ui { tx: Mutex::new(tx), hwnd, info, settings, thread: Mutex::new(Some(thread)) })
    }

    fn send(&self, cmd: Cmd) {
        if let Ok(tx) = self.tx.lock()
            && tx.send(cmd).is_ok()
        {
            // SAFETY: posts to a window of the UI thread; failure only means it is gone.
            unsafe {
                let _ = PostMessageW(Some(HWND(self.hwnd as *mut _)), WM_WAKE, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// (Re)registers the three hotkeys, dropping the previous ones first.
    pub fn register_hotkeys(&self, keys: &ParsedHotkeys) -> Vec<HotkeyStatus> {
        let (tx, rx) = mpsc::channel();
        self.send(Cmd::Register(Box::new(keys.clone()), tx));
        rx.recv_timeout(Duration::from_secs(3)).unwrap_or_default()
    }

    /// Popup look and placement used by the next `show` (and live updates).
    pub fn set_popup_config(&self, cfg: &PopupConfig) {
        self.send(Cmd::Config(Box::new(cfg.clone())));
    }

    /// Target language code shown on the language button.
    pub fn set_language(&self, code: &str) {
        self.send(Cmd::Language(code.to_string()));
    }

    /// Language codes the popup's menu offers.
    pub fn set_languages(&self, codes: &[String]) {
        self.send(Cmd::Languages(codes.to_vec()));
    }

    /// Sets the pin state of the shown popup (the pin button follows).
    pub fn set_pinned(&self, on: bool) {
        self.send(Cmd::Pinned(on));
    }

    /// Shows the check mark on the copy button.
    pub fn flash_copied(&self) {
        self.send(Cmd::Copied);
    }

    /// Appends a follow-up question to the shown card; the next events are its answer.
    pub fn begin_followup(&self, question: &str) {
        self.send(Cmd::BeginFollowup(question.to_string()));
    }

    /// Starts the shown popup's content over without re-showing it.
    pub fn restart(&self, mode: Mode, source: Option<&str>) {
        self.send(Cmd::Restart(mode, source.map(String::from)));
    }

    /// The text the next answer is about (proofread marks its changes against it).
    pub fn set_source(&self, text: &str) {
        self.send(Cmd::Source(text.to_string()));
    }

    pub fn show(&self, mode: Mode) {
        self.send(Cmd::Show(mode));
    }

    pub fn apply(&self, event: &AnswerEvent) {
        self.send(Cmd::Apply(event.clone()));
    }

    pub fn hide(&self) {
        self.send(Cmd::Hide);
    }

    /// Saves the composed popup as a PNG file.
    pub fn shot(&self, path: &std::path::Path) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        self.send(Cmd::Shot(path.to_path_buf(), tx));
        rx.recv_timeout(Duration::from_secs(5)).unwrap_or_else(|_| Err("the UI thread did not answer".into()))
    }

    /// Opens the settings window (or brings the open one to the front).
    pub fn open_settings(&self, cfg: &nirukta_core::Config) {
        self.send(Cmd::SettingsOpen(Box::new(cfg.clone())));
    }

    pub fn close_settings(&self) {
        self.send(Cmd::SettingsClose);
    }

    /// A reloaded config for the open settings window.
    pub fn refresh_settings(&self, cfg: &nirukta_core::Config) {
        self.send(Cmd::SettingsRefresh(Box::new(cfg.clone())));
    }

    /// Outcome of the latest hotkey registration, shown under the fields of the settings window.
    pub fn settings_hotkeys(&self, statuses: &[HotkeyStatus]) {
        self.send(Cmd::SettingsHotkeys(statuses.to_vec()));
    }

    /// Saves the settings window as a PNG file.
    pub fn settings_shot(&self, path: &std::path::Path) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        self.send(Cmd::SettingsShot(path.to_path_buf(), tx));
        rx.recv_timeout(Duration::from_secs(5)).unwrap_or_else(|_| Err("the UI thread did not answer".into()))
    }

    /// State of the settings window.
    pub fn settings_info(&self) -> crate::SettingsInfo {
        self.settings.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Popup rectangle in physical pixels while it is visible.
    pub fn rect(&self) -> Option<Rect> {
        self.info().window
    }

    /// Geometry and timings of the popup.
    pub fn info(&self) -> PopupInfo {
        self.info.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl PopupHost for Ui {
    fn show(&mut self, mode: Mode) -> PlatformResult<()> {
        Ui::show(self, mode);
        Ok(())
    }
    fn apply(&mut self, event: &AnswerEvent) {
        Ui::apply(self, event);
    }
    fn hide(&mut self) {
        Ui::hide(self);
    }
    fn rect(&self) -> Option<Rect> {
        Ui::rect(self)
    }
    fn set_source(&mut self, text: &str) {
        Ui::set_source(self, text);
    }
}

impl Ui {
    /// Removes the tray icon and hotkeys and stops the UI thread (idempotent).
    pub fn shutdown(&self) {
        self.send(Cmd::Quit);
        if let Some(t) = self.thread.lock().ok().and_then(|mut t| t.take()) {
            let _ = t.join();
        }
    }
}

impl Drop for Ui {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// A hotkey bound on the hidden window.
struct Bound {
    id: i32,
    mode: Mode,
    hotkey: String,
}

struct Inner {
    popup: PopupWin,
    pending_source: Option<String>,
    registered: Vec<Bound>,
    esc_registered: bool,
    timer_ms: u32,
    /// Error the popup is showing (for the error button).
    error: Option<ErrorKind>,
}

struct State {
    main: Cell<isize>,
    popup: Cell<isize>,
    taskbar_created: u32,
    rx: Receiver<Cmd>,
    events: Sender<UiEvent>,
    info: Arc<Mutex<PopupInfo>>,
    inner: RefCell<Option<Inner>>,
    /// Window that had the focus before the follow-up field took it (raw handle, 0 = none).
    prev_fg: Cell<isize>,
    /// First half of a surrogate pair typed into the field.
    high: Cell<u16>,
    /// Hotkeys released while a settings field listens for a combination.
    suspended: RefCell<Vec<Bound>>,
}

fn hwnd(raw: isize) -> HWND {
    HWND(raw as *mut _)
}

fn run(rx: Receiver<Cmd>, events: Sender<UiEvent>, info: Arc<Mutex<PopupInfo>>, settings: Arc<Mutex<crate::SettingsInfo>>, ready: Sender<PlatformResult<isize>>) {
    let state = Box::new(State {
        main: Cell::new(0),
        popup: Cell::new(0),
        // SAFETY: static string.
        taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
        rx,
        events: events.clone(),
        info,
        inner: RefCell::new(None),
        prev_fg: Cell::new(0),
        high: Cell::new(0),
        suspended: RefCell::default(),
    });
    let state: &'static State = Box::leak(state);
    // SAFETY: classic window setup on this thread; the leaked state outlives every window.
    unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let instance = module.into();
        let arrow = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let class = |name: PCWSTR, proc: windows::Win32::UI::WindowsAndMessaging::WNDPROC| WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: proc,
            hInstance: instance,
            hCursor: arrow,
            lpszClassName: name,
            ..Default::default()
        };
        RegisterClassExW(&class(w!("NirukaMain"), Some(main_proc)));
        RegisterClassExW(&class(w!("NirukaPopup"), Some(popup_proc)));
        let main = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("NirukaMain"),
            w!("nirukta"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        );
        let popup = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED,
            w!("NirukaPopup"),
            w!("nirukta popup"),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            Some(instance),
            None,
        );
        let (Ok(main), Ok(popup)) = (main, popup) else {
            let _ = ready.send(Err(PlatformError("cannot create the UI windows".into())));
            return;
        };
        state.main.set(main.0 as isize);
        state.popup.set(popup.0 as isize);
        SetWindowLongPtrW(main, GWLP_USERDATA, state as *const State as isize);
        SetWindowLongPtrW(popup, GWLP_USERDATA, state as *const State as isize);
        *state.inner.borrow_mut() = Some(Inner {
            popup: PopupWin::new(popup),
            pending_source: None,
            registered: vec![],
            esc_registered: false,
            timer_ms: 0,
            error: None,
        });
        crate::settings_win::init(events, settings, main);
        add_tray(main);
        let _ = ready.send(Ok(main.0 as isize));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        remove_tray(main);
        let _ = DestroyWindow(popup);
    }
}

fn inner(st: &State) -> std::cell::RefMut<'_, Inner> {
    std::cell::RefMut::map(st.inner.borrow_mut(), |o| o.as_mut().expect("the popup is created before any message"))
}

/// # Safety
/// `hwnd` must be a window of this thread whose user data is a leaked `State` (or zero).
unsafe fn state_of(hwnd: HWND) -> Option<&'static State> {
    // SAFETY: per the contract the value is either 0 or a pointer to a leaked State.
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State).as_ref() }
}

unsafe extern "system" fn main_proc(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: called by the system on the UI thread for our window.
    unsafe {
        let Some(st) = state_of(window) else { return DefWindowProcW(window, msg, wparam, lparam) };
        match msg {
            WM_WAKE => {
                drain(st);
                LRESULT(0)
            }
            WM_HOTKEY => {
                let id = wparam.0 as i32;
                if id == ESC_ID {
                    let (field, menu) = {
                        let inn = inner(st);
                        (inn.popup.field_active(), inn.popup.menu_open())
                    };
                    if field {
                        release_field(st, true);
                    } else if menu {
                        inner(st).popup.close_menu();
                        publish(st);
                    } else {
                        hide_popup(st);
                        let _ = st.events.send(UiEvent::Dismissed);
                    }
                } else if let Some(mode) = hotkey_mode(st, id) {
                    // A hotkey pressed while the follow-up field has the keyboard acts on the window behind it.
                    let mut foreground = GetForegroundWindow().0 as isize;
                    let field = inner(st).popup.field_active();
                    if field {
                        foreground = st.prev_fg.get();
                        release_field(st, true);
                    }
                    let _ = st.events.send(UiEvent::Hotkey { mode, foreground });
                }
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TICK_ID => {
                tick(st, window);
                LRESULT(0)
            }
            m if m == crate::settings_win::WM_CAPTURE => {
                if wparam.0 != 0 {
                    suspend_hotkeys(st);
                } else {
                    resume_hotkeys(st);
                }
                LRESULT(0)
            }
            WM_TRAY => {
                if matches!(lparam.0 as u32 & 0xFFFF, WM_RBUTTONUP | WM_CONTEXTMENU)
                    && let Some(action) = tray_menu(window)
                {
                    let _ = st.events.send(UiEvent::Tray(action));
                }
                LRESULT(0)
            }
            m if m == st.taskbar_created => {
                add_tray(window);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(window, msg, wparam, lparam),
        }
    }
}

/// The mode bound to hotkey `id`.
fn hotkey_mode(st: &State, id: i32) -> Option<Mode> {
    inner(st).registered.iter().find(|b| b.id == id).map(|b| b.mode)
}

fn client_xy(lparam: LPARAM) -> (i32, i32) {
    ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32)
}

/// Sends what the popup reported (clicks, keys) to the app.
fn forward(st: &State, events: Vec<PopupEvent>) {
    for e in events {
        let ev = match e {
            PopupEvent::Close => UiEvent::Dismissed,
            PopupEvent::Replace => UiEvent::Replace,
            PopupEvent::Copy => UiEvent::Copy,
            PopupEvent::Pin(on) => UiEvent::Pin(on),
            PopupEvent::Language(code) => UiEvent::Language(code),
            PopupEvent::Followup(text) => {
                // The question is sent: the keyboard goes back to the window the user was in.
                release_field(st, true);
                UiEvent::Followup(text)
            }
            PopupEvent::ErrorAction => match inner(st).error {
                Some(kind) => UiEvent::ErrorAction(kind),
                None => continue,
            },
        };
        let _ = st.events.send(ev);
    }
}

/// Brings `target` to the front: the input queues are attached to the current foreground
/// thread for the call, which lets the system accept the request.
fn force_foreground(target: HWND) {
    // SAFETY: plain Win32 calls on windows of this session.
    unsafe {
        let front = GetForegroundWindow();
        let front_thread = GetWindowThreadProcessId(front, None);
        let me = GetCurrentThreadId();
        let attached = front_thread != 0 && front_thread != me && AttachThreadInput(me, front_thread, true).as_bool();
        let _ = SetForegroundWindow(target);
        let _ = SetFocus(Some(target));
        if attached {
            let _ = AttachThreadInput(me, front_thread, false);
        }
    }
}

/// Brings a window of this thread to the front.
pub(crate) fn ui_focus(target: HWND) {
    force_foreground(target);
}

/// The follow-up field takes the keyboard: the popup window becomes the active one.
fn activate_field(st: &State) {
    let popup = hwnd(st.popup.get());
    // SAFETY: plain query.
    let front = unsafe { GetForegroundWindow() };
    if front != popup && !front.0.is_null() {
        st.prev_fg.set(front.0 as isize);
    }
    force_foreground(popup);
    inner(st).popup.set_field_active(true);
    publish(st);
}

/// The follow-up field lets go of the keyboard; `restore` returns it to the window that had it before.
fn release_field(st: &State, restore: bool) {
    let was = {
        let mut inn = inner(st);
        let was = inn.popup.field_active();
        inn.popup.set_field_active(false);
        was
    };
    let prev = st.prev_fg.replace(0);
    // SAFETY: IsWindow accepts any handle value.
    if restore && was && prev != 0 && unsafe { IsWindow(Some(hwnd(prev))) }.as_bool() {
        force_foreground(hwnd(prev));
    }
    publish(st);
}

fn scene_key(vk: u32) -> Option<SceneKey> {
    Some(match vk {
        0x08 => SceneKey::Backspace,
        0x2E => SceneKey::Delete,
        0x25 => SceneKey::Left,
        0x27 => SceneKey::Right,
        0x24 => SceneKey::Home,
        0x23 => SceneKey::End,
        0x0D => SceneKey::Return,
        0x10 => SceneKey::Shift,
        0x11 => SceneKey::Control,
        _ => return None,
    })
}

unsafe extern "system" fn popup_proc(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: called by the system on the UI thread for our window.
    unsafe {
        let Some(st) = state_of(window) else { return DefWindowProcW(window, msg, wparam, lparam) };
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_ERASEBKGND => LRESULT(1),
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSELEAVE | WM_MOUSEWHEEL => {
                // A message sent from inside one of our own calls must not re-enter the popup.
                let Ok(mut guard) = st.inner.try_borrow_mut() else { return LRESULT(0) };
                let Some(inner) = guard.as_mut() else { return LRESULT(0) };
                let (x, y) = client_xy(lparam);
                let events: Vec<PopupEvent> = match msg {
                    WM_MOUSEMOVE => {
                        let (ev, track) = inner.popup.mouse_move(x, y);
                        if track {
                            let mut t = TRACKMOUSEEVENT {
                                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                                dwFlags: TME_LEAVE,
                                hwndTrack: window,
                                dwHoverTime: 0,
                            };
                            let _ = TrackMouseEvent(&mut t);
                        }
                        ev
                    }
                    WM_LBUTTONDOWN => inner.popup.mouse_button(x, y, true),
                    WM_LBUTTONUP => inner.popup.mouse_button(x, y, false),
                    WM_MOUSEWHEEL => {
                        // lparam is in screen coordinates here
                        let mut p = POINT { x, y };
                        let _ = ScreenToClient(window, &mut p);
                        let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0;
                        inner.popup.wheel(p.x, p.y, delta);
                        vec![]
                    }
                    _ => {
                        inner.popup.mouse_leave();
                        vec![]
                    }
                };
                let focus = inner.popup.take_focus_request();
                drop(guard);
                forward(st, events);
                match focus {
                    Some(true) => activate_field(st),
                    Some(false) => release_field(st, true),
                    None => {}
                }
                LRESULT(0)
            }
            WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => {
                let Ok(mut guard) = st.inner.try_borrow_mut() else { return LRESULT(0) };
                let Some(inner) = guard.as_mut() else { return LRESULT(0) };
                let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
                let vk = wparam.0 as u32;
                let ctrl = GetKeyState(0x11) < 0;
                let events = match scene_key(vk) {
                    Some(key) => inner.popup.key(key, down),
                    // shortcuts of the field: Ctrl+A (select all), Ctrl+Z, ...
                    None if down && ctrl && (0x41..=0x5A).contains(&vk) => {
                        inner.popup.key_text(&char::from_u32(vk + 32).unwrap_or('a').to_string())
                    }
                    None => vec![],
                };
                drop(guard);
                forward(st, events);
                LRESULT(0)
            }
            WM_CHAR => {
                let unit = wparam.0 as u16;
                let text = match unit {
                    0xD800..=0xDBFF => {
                        st.high.set(unit);
                        return LRESULT(0);
                    }
                    0xDC00..=0xDFFF => {
                        let high = st.high.replace(0);
                        String::from_utf16_lossy(&[high, unit])
                    }
                    u if u < 0x20 || u == 0x7F => return LRESULT(0),
                    u => String::from_utf16_lossy(&[u]),
                };
                let Ok(mut guard) = st.inner.try_borrow_mut() else { return LRESULT(0) };
                let Some(inner) = guard.as_mut() else { return LRESULT(0) };
                let events = inner.popup.key_text(&text);
                drop(guard);
                forward(st, events);
                LRESULT(0)
            }
            WM_ACTIVATE => {
                // Deactivated because the user clicked elsewhere: the field gives up its focus,
                // the window that got the click keeps the keyboard.
                if wparam.0 & 0xFFFF == 0
                    && let Ok(mut guard) = st.inner.try_borrow_mut()
                    && let Some(inner) = guard.as_mut()
                    && inner.popup.field_active()
                {
                    inner.popup.set_field_active(false);
                    st.prev_fg.set(0);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(window, msg, wparam, lparam),
        }
    }
}

/// Timer tick: cursor reveal and slide animation; stops the timer once the popup is hidden.
fn tick(st: &State, main: HWND) {
    let mut inn = inner(st);
    match inn.popup.tick() {
        Some(ms) if ms != inn.timer_ms => {
            inn.timer_ms = ms;
            // SAFETY: our own window and timer id.
            unsafe {
                SetTimer(Some(main), TICK_ID, ms, None);
            }
        }
        Some(_) => {}
        None => stop_timer(&mut inn, main),
    }
    *st.info.lock().unwrap_or_else(|e| e.into_inner()) = inn.popup.info.clone();
}

fn stop_timer(inn: &mut Inner, main: HWND) {
    if inn.timer_ms != 0 {
        inn.timer_ms = 0;
        // SAFETY: our own window and timer id.
        unsafe {
            let _ = KillTimer(Some(main), TICK_ID);
        }
    }
}

fn publish(st: &State) {
    let info = inner(st).popup.info.clone();
    *st.info.lock().unwrap_or_else(|e| e.into_inner()) = info;
}

fn drain(st: &State) {
    let mut changed = false;
    while let Ok(cmd) = st.rx.try_recv() {
        match cmd {
            Cmd::Register(keys, reply) => {
                let _ = reply.send(register_all(st, &keys));
            }
            Cmd::Config(cfg) => inner(st).popup.set_config(&cfg),
            Cmd::Language(code) => inner(st).popup.set_language(&code),
            Cmd::Languages(codes) => inner(st).popup.set_languages(&codes),
            Cmd::Pinned(on) => inner(st).popup.set_pinned(on),
            Cmd::Copied => inner(st).popup.flash_copied(),
            Cmd::BeginFollowup(q) => inner(st).popup.begin_followup(&q),
            Cmd::Restart(mode, source) => {
                let mut inn = inner(st);
                inn.error = None;
                inn.popup.restart(mode, source);
            }
            Cmd::Source(text) => inner(st).pending_source = Some(text),
            Cmd::Show(mode) => {
                begin_show(st, mode);
                changed = false;
            }
            Cmd::Apply(event) => {
                let mut inn = inner(st);
                if let AnswerEvent::Error(kind) = &event {
                    inn.error = Some(*kind);
                }
                inn.popup.apply(&event);
                changed = true;
            }
            Cmd::Hide => hide_popup(st),
            Cmd::Shot(path, reply) => {
                let r = inner(st).popup.shot(&path).map_err(|e| e.to_string());
                let _ = reply.send(r);
            }
            Cmd::SettingsOpen(cfg) => crate::settings_win::open(&cfg),
            Cmd::SettingsClose => crate::settings_win::close(),
            Cmd::SettingsRefresh(cfg) => crate::settings_win::refresh(&cfg),
            Cmd::SettingsHotkeys(statuses) => crate::settings_win::hotkey_status(&statuses),
            Cmd::SettingsShot(path, reply) => {
                let _ = reply.send(crate::settings_win::shot(&path));
            }
            Cmd::Quit => {
                crate::settings_win::close();
                // SAFETY: destroys our own window; WM_DESTROY ends the loop.
                unsafe {
                    unregister_all(st);
                    stop_timer(&mut inner(st), hwnd(st.main.get()));
                    let _ = DestroyWindow(hwnd(st.main.get()));
                }
                return;
            }
        }
    }
    if changed {
        inner(st).popup.flush();
    }
    publish(st);
}

/// Releases the global hotkeys so that the combination being captured reaches the settings window.
fn suspend_hotkeys(st: &State) {
    let mut inn = inner(st);
    let mut held = st.suspended.borrow_mut();
    for b in inn.registered.drain(..) {
        // SAFETY: the id was registered on this window.
        unsafe {
            let _ = UnregisterHotKey(Some(hwnd(st.main.get())), b.id);
        }
        held.push(b);
    }
}

/// Binds again what `suspend_hotkeys` released (a mode a reload bound in the meantime keeps its new key).
fn resume_hotkeys(st: &State) {
    let held: Vec<Bound> = st.suspended.borrow_mut().drain(..).collect();
    let mut inn = inner(st);
    for b in held {
        if inn.registered.iter().any(|r| r.mode == b.mode) {
            continue;
        }
        if let Ok(hk) = b.hotkey.parse::<nirukta_core::Hotkey>() {
            // SAFETY: registers on our hidden window, from its own thread.
            let ok = unsafe { RegisterHotKey(Some(hwnd(st.main.get())), b.id, modifier_flags(&hk), u32::from(hk.key.vk())) };
            if ok.is_ok() {
                inn.registered.push(b);
            }
        }
    }
}

fn unregister_all(st: &State) {
    let mut inner = inner(st);
    for b in inner.registered.drain(..) {
        // SAFETY: ids were registered on this window.
        unsafe {
            let _ = UnregisterHotKey(Some(hwnd(st.main.get())), b.id);
        }
    }
}

fn modifier_flags(hk: &nirukta_core::Hotkey) -> windows::Win32::UI::Input::KeyboardAndMouse::HOT_KEY_MODIFIERS {
    let m = hk.modifiers;
    let mut mods = MOD_NOREPEAT;
    for (on, flag) in [(m.ctrl, MOD_CONTROL), (m.alt, MOD_ALT), (m.shift, MOD_SHIFT), (m.win, MOD_WIN)] {
        if on {
            mods |= flag;
        }
    }
    mods
}

/// Binds the three hotkeys. Only the ones that changed are touched; when a new
/// combination is refused (taken by another app) the previous one stays bound.
fn register_all(st: &State, keys: &ParsedHotkeys) -> Vec<HotkeyStatus> {
    let main = hwnd(st.main.get());
    let modes = [Mode::Translate, Mode::Region, Mode::Proofread];
    // Release the changed ones first so that two hotkeys can swap their combinations.
    let mut previous: Vec<Bound> = vec![];
    {
        let mut inn = inner(st);
        for mode in modes {
            let want = keys.get(mode).to_string();
            if let Some(pos) = inn.registered.iter().position(|b| b.mode == mode && b.hotkey != want) {
                let b = inn.registered.remove(pos);
                // SAFETY: the id was registered on this window.
                unsafe {
                    let _ = UnregisterHotKey(Some(main), b.id);
                }
                previous.push(b);
            }
        }
    }
    let mut out = vec![];
    for (i, mode) in modes.into_iter().enumerate() {
        let hk = keys.get(mode);
        let name = hk.to_string();
        let id = i as i32 + 1;
        if inner(st).registered.iter().any(|b| b.mode == mode) {
            out.push(HotkeyStatus { mode, hotkey: name.clone(), error: None, active: Some(name) });
            continue;
        }
        // SAFETY: registers on our hidden window, from its own thread.
        let res = unsafe { RegisterHotKey(Some(main), id, modifier_flags(hk), u32::from(hk.key.vk())) };
        match res {
            Ok(()) => {
                inner(st).registered.push(Bound { id, mode, hotkey: name.clone() });
                out.push(HotkeyStatus { mode, hotkey: name.clone(), error: None, active: Some(name) });
            }
            Err(e) => {
                let mut active = None;
                if let Some(old) = previous.iter().find(|b| b.mode == mode)
                    && let Ok(old_key) = old.hotkey.parse::<nirukta_core::Hotkey>()
                {
                    // SAFETY: as above; the old combination was ours a moment ago.
                    let back = unsafe { RegisterHotKey(Some(main), id, modifier_flags(&old_key), u32::from(old_key.key.vk())) };
                    if back.is_ok() {
                        inner(st).registered.push(Bound { id, mode, hotkey: old.hotkey.clone() });
                        active = Some(old.hotkey.clone());
                    }
                }
                tracing::warn!(?mode, hotkey = %name, kept = ?active, "cannot register the hotkey: {}", e.message());
                out.push(HotkeyStatus { mode, hotkey: name, error: Some(e.message()), active });
            }
        }
    }
    out
}

fn begin_show(st: &State, mode: Mode) {
    // The popup goes to the monitor of the app the user is working in.
    // SAFETY: plain queries and a fresh MONITORINFO with its size set.
    let (work, dpi) = unsafe {
        let fg = GetForegroundWindow();
        let monitor = if fg.0.is_null() {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST)
        } else {
            MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST)
        };
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let work = if GetMonitorInfoW(monitor, &mut info).as_bool() {
            let r = info.rcWork;
            Rect { x: r.left, y: r.top, w: (r.right - r.left).max(1) as u32, h: (r.bottom - r.top).max(1) as u32 }
        } else {
            Rect { x: 0, y: 0, w: 1920, h: 1080 }
        };
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        (work, dx.max(96))
    };
    let main = hwnd(st.main.get());
    let mut inn = inner(st);
    inn.error = None;
    let source = inn.pending_source.take();
    match inn.popup.show(mode, source, work, dpi) {
        Ok(()) => {
            if inn.timer_ms == 0 {
                inn.timer_ms = TICK_IDLE_MS;
                // SAFETY: our own window and timer id.
                unsafe {
                    SetTimer(Some(main), TICK_ID, TICK_IDLE_MS, None);
                }
            }
        }
        Err(e) => tracing::warn!("cannot show the popup: {e}"),
    }
    if !inn.esc_registered && inn.popup.is_shown() {
        // SAFETY: Esc is only ours while the popup is up.
        let ok = unsafe { RegisterHotKey(Some(main), ESC_ID, MOD_NOREPEAT, 0x1B) }.is_ok();
        inn.esc_registered = ok;
        if !ok {
            tracing::warn!("Esc is taken by another app; the popup cannot be closed with it");
        }
    }
    inn.popup.info.esc_grabbed = inn.esc_registered;
}

fn hide_popup(st: &State) {
    release_field(st, true);
    let main = hwnd(st.main.get());
    let mut inn = inner(st);
    inn.popup.hide();
    inn.pending_source = None;
    stop_timer(&mut inn, main);
    if inn.esc_registered {
        // SAFETY: registered earlier on this window.
        unsafe {
            let _ = UnregisterHotKey(Some(main), ESC_ID);
        }
        inn.esc_registered = false;
    }
    inn.popup.info.esc_grabbed = false;
    drop(inn);
    publish(st);
}

fn tray_data(window: HWND) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        ..Default::default()
    };
    for (slot, unit) in nid.szTip.iter_mut().zip("nirukta".encode_utf16()) {
        *slot = unit;
    }
    nid
}

unsafe fn add_tray(window: HWND) {
    let mut nid = tray_data(window);
    nid.hIcon = make_icon();
    // SAFETY: nid is fully initialized.
    if !unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool() {
        tracing::warn!("cannot add the tray icon");
    }
}

unsafe fn remove_tray(window: HWND) {
    let nid = tray_data(window);
    // SAFETY: nid identifies the icon added earlier.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

/// A 32x32 dark disc with a red dot, generated in memory.
fn make_icon() -> HICON {
    const N: i32 = 32;
    let mut pixels = Vec::with_capacity((N * N * 4) as usize);
    for y in 0..N {
        for x in 0..N {
            let d = ((x as f32 - 15.5).powi(2) + (y as f32 - 15.5).powi(2)).sqrt();
            let (b, g, r, a) = if d < 6.5 {
                (0x4d, 0x48, 0xe5, 255)
            } else if d < 15.5 {
                (0x14, 0x12, 0x12, 255)
            } else {
                (0, 0, 0, 0)
            };
            pixels.extend([b, g, r, a]);
        }
    }
    let mask = vec![0u8; (N * N / 8) as usize];
    // SAFETY: both bitmaps are created from buffers that outlive the calls; the icon copies them.
    unsafe {
        let color = CreateBitmap(N, N, 1, 32, Some(pixels.as_ptr().cast()));
        let mask = CreateBitmap(N, N, 1, 1, Some(mask.as_ptr().cast()));
        let info = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&info).unwrap_or_default();
        let _ = DeleteObject(HGDIOBJ(color.0));
        let _ = DeleteObject(HGDIOBJ(mask.0));
        icon
    }
}

fn tray_menu(window: HWND) -> Option<TrayAction> {
    // SAFETY: a popup menu on our own window; SetForegroundWindow is required for it to dismiss properly.
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        let _ = AppendMenuW(menu, MF_STRING, MENU_SETTINGS, w!("Settings"));
        let _ = AppendMenuW(menu, MF_STRING, MENU_OPEN, w!("Open config"));
        let _ = AppendMenuW(menu, MF_STRING, MENU_RELOAD, w!("Reload"));
        let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, w!("Quit"));
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let _ = SetForegroundWindow(window);
        let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, None, window, None).0 as usize;
        let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        match picked {
            MENU_SETTINGS => Some(TrayAction::Settings),
            MENU_OPEN => Some(TrayAction::OpenConfig),
            MENU_RELOAD => Some(TrayAction::Reload),
            MENU_QUIT => Some(TrayAction::Quit),
            _ => None,
        }
    }
}
