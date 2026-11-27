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
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
    UnregisterHotKey,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GWLP_USERDATA, GetCursorPos, GetForegroundWindow, GetMessageW, GetWindowLongPtrW, HICON, ICONINFO,
    IDC_ARROW, KillTimer, LoadCursorW, MA_NOACTIVATE, MF_STRING, MSG, PostMessageW, PostQuitMessage, RegisterClassExW,
    RegisterWindowMessageW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_CONTEXTMENU, WM_DESTROY, WM_ERASEBKGND, WM_HOTKEY,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NULL, WM_RBUTTONUP,
    WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use nirukta_ui::SceneEvent;

use crate::popup::{PopupInfo, PopupWin, TICK_IDLE_MS};

const WM_WAKE: u32 = WM_APP + 1;
const WM_TRAY: u32 = WM_APP + 2;
const TICK_ID: usize = 1;
const WM_MOUSELEAVE: u32 = 0x02A3;
const ESC_ID: i32 = 100;
const MENU_OPEN: usize = 1;
const MENU_RELOAD: usize = 2;
const MENU_QUIT: usize = 3;

/// Something the UI thread reports.
#[derive(Debug, Clone, PartialEq, Eq)]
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
    /// Language button of the popup.
    LanguageMenu,
    /// Send button of the follow-up row.
    Followup,
    /// The error card's button; which error it was showing.
    ErrorAction(ErrorKind),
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
    Source(String),
    Show(Mode),
    Apply(AnswerEvent),
    Hide,
    Shot(PathBuf, Sender<Result<(), String>>),
    Quit,
}

/// Handle to the UI thread; cheap to share behind an `Arc`.
pub struct Ui {
    tx: Mutex<Sender<Cmd>>,
    hwnd: isize,
    info: Arc<Mutex<PopupInfo>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Ui {
    /// Starts the UI thread (tray icon, hidden window, popup window).
    pub fn spawn(events: Sender<UiEvent>) -> PlatformResult<Ui> {
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let info = Arc::new(Mutex::new(PopupInfo::default()));
        let info_for_thread = info.clone();
        let thread = thread::Builder::new()
            .name("ui".into())
            .spawn(move || run(rx, events, info_for_thread, ready_tx))
            .map_err(|e| PlatformError(e.to_string()))?;
        let hwnd = ready_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| PlatformError("the UI thread did not start".into()))??;
        Ok(Ui { tx: Mutex::new(tx), hwnd, info, thread: Mutex::new(Some(thread)) })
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
}

fn hwnd(raw: isize) -> HWND {
    HWND(raw as *mut _)
}

fn run(rx: Receiver<Cmd>, events: Sender<UiEvent>, info: Arc<Mutex<PopupInfo>>, ready: Sender<PlatformResult<isize>>) {
    let state = Box::new(State {
        main: Cell::new(0),
        popup: Cell::new(0),
        // SAFETY: static string.
        taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
        rx,
        events,
        info,
        inner: RefCell::new(None),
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
                    hide_popup(st);
                    let _ = st.events.send(UiEvent::Dismissed);
                } else if let Some(mode) = inner(st).registered.iter().find(|b| b.id == id).map(|b| b.mode) {
                    let foreground = GetForegroundWindow().0 as isize;
                    let _ = st.events.send(UiEvent::Hotkey { mode, foreground });
                }
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == TICK_ID => {
                tick(st, window);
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

fn client_xy(lparam: LPARAM) -> (i32, i32) {
    ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32)
}

/// Sends what the scene reported (clicks) to the app.
fn forward(st: &State, events: Vec<SceneEvent>) {
    for e in events {
        let ev = match e {
            SceneEvent::Close => UiEvent::Dismissed,
            SceneEvent::Replace => UiEvent::Replace,
            SceneEvent::Copy => UiEvent::Copy,
            SceneEvent::Pin(on) => UiEvent::Pin(on),
            SceneEvent::Language => UiEvent::LanguageMenu,
            SceneEvent::Followup => UiEvent::Followup,
            SceneEvent::ErrorAction => match inner(st).error {
                Some(kind) => UiEvent::ErrorAction(kind),
                None => continue,
            },
        };
        let _ = st.events.send(ev);
    }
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
                let events = match msg {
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
                drop(guard);
                forward(st, events);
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
            Cmd::Quit => {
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
            MENU_OPEN => Some(TrayAction::OpenConfig),
            MENU_RELOAD => Some(TrayAction::Reload),
            MENU_QUIT => Some(TrayAction::Quit),
            _ => None,
        }
    }
}
