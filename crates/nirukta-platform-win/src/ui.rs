//! The UI thread: a hidden window owning the global hotkeys and the tray icon,
//! and the no-focus popup window. Everything Win32 happens on this one thread;
//! other threads talk to it through [`Ui`].

use std::cell::{Cell, RefCell};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use nirukta_core::config::{ParsedHotkeys, PopupConfig};
use nirukta_core::platform::{PlatformError, PlatformResult, PopupHost, Rect, TrayAction};
use nirukta_core::{AnswerEvent, Mode};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateBitmap, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, EndPaint,
    GetDC, GetMonitorInfoW, HGDIOBJ, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    MonitorFromWindow, PAINTSTRUCT, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GWLP_USERDATA, GetClientRect, GetCursorPos, GetForegroundWindow, GetMessageW, GetWindowLongPtrW,
    GetWindowRect, HICON, HWND_TOPMOST, ICONINFO, IDC_ARROW, LoadCursorW, MA_NOACTIVATE, MF_STRING, MSG, PostMessageW,
    PostQuitMessage, RegisterClassExW, RegisterWindowMessageW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SetForegroundWindow, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WM_APP, WM_CONTEXTMENU, WM_DESTROY,
    WM_ERASEBKGND, WM_HOTKEY, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_NULL, WM_PAINT, WM_RBUTTONUP, WNDCLASSEXW,
    WINDOW_EX_STYLE, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    LWA_ALPHA,
};
use windows::core::{PCWSTR, w};

use crate::placement::{clamp_size, place};
use crate::popup::{self, Fonts, Layout, Model};

const WM_WAKE: u32 = WM_APP + 1;
const WM_TRAY: u32 = WM_APP + 2;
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
    /// The popup was closed with Esc.
    Dismissed,
}

/// Outcome of registering one hotkey.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeyStatus {
    pub mode: Mode,
    pub hotkey: String,
    /// `None` when registered, else the system's reason (e.g. already taken).
    pub error: Option<String>,
}

enum Cmd {
    Register(Box<ParsedHotkeys>, Sender<Vec<HotkeyStatus>>),
    Config(Box<PopupConfig>),
    Show(Mode),
    Apply(AnswerEvent),
    Hide,
    Quit,
}

/// Handle to the UI thread; cheap to share behind an `Arc`.
pub struct Ui {
    tx: Mutex<Sender<Cmd>>,
    hwnd: isize,
    rect: Arc<Mutex<Option<Rect>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Ui {
    /// Starts the UI thread (tray icon, hidden window, popup window).
    pub fn spawn(events: Sender<UiEvent>) -> PlatformResult<Ui> {
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let rect = Arc::new(Mutex::new(None));
        let rect_for_thread = rect.clone();
        let thread = thread::Builder::new()
            .name("ui".into())
            .spawn(move || run(rx, events, rect_for_thread, ready_tx))
            .map_err(|e| PlatformError(e.to_string()))?;
        let hwnd = ready_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| PlatformError("the UI thread did not start".into()))??;
        Ok(Ui { tx: Mutex::new(tx), hwnd, rect, thread: Mutex::new(Some(thread)) })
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

    pub fn show(&self, mode: Mode) {
        self.send(Cmd::Show(mode));
    }

    pub fn apply(&self, event: &AnswerEvent) {
        self.send(Cmd::Apply(event.clone()));
    }

    pub fn hide(&self) {
        self.send(Cmd::Hide);
    }

    /// Popup rectangle in physical pixels while it is visible.
    pub fn rect(&self) -> Option<Rect> {
        *self.rect.lock().unwrap_or_else(|e| e.into_inner())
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

struct Inner {
    cfg: PopupConfig,
    model: Model,
    visible: bool,
    work: Rect,
    fonts: Option<Fonts>,
    button: Option<RECT>,
    registered: Vec<(i32, Mode)>,
    esc_registered: bool,
}

struct State {
    main: Cell<isize>,
    popup: Cell<isize>,
    taskbar_created: u32,
    rx: Receiver<Cmd>,
    events: Sender<UiEvent>,
    rect: Arc<Mutex<Option<Rect>>>,
    inner: RefCell<Inner>,
}

fn hwnd(raw: isize) -> HWND {
    HWND(raw as *mut _)
}

fn run(rx: Receiver<Cmd>, events: Sender<UiEvent>, rect: Arc<Mutex<Option<Rect>>>, ready: Sender<PlatformResult<isize>>) {
    let state = Box::new(State {
        main: Cell::new(0),
        popup: Cell::new(0),
        // SAFETY: static string.
        taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
        rx,
        events,
        rect,
        inner: RefCell::new(Inner {
            cfg: PopupConfig::default(),
            model: Model::new(Mode::Translate),
            visible: false,
            work: Rect { x: 0, y: 0, w: 1920, h: 1080 },
            fonts: None,
            button: None,
            registered: vec![],
            esc_registered: false,
        }),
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
        let _ = SetLayeredWindowAttributes(popup, Default::default(), 255, LWA_ALPHA);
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
                } else if let Some(&(_, mode)) = st.inner.borrow().registered.iter().find(|(i, _)| *i == id) {
                    let foreground = GetForegroundWindow().0 as isize;
                    let _ = st.events.send(UiEvent::Hotkey { mode, foreground });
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

unsafe extern "system" fn popup_proc(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: called by the system on the UI thread for our window.
    unsafe {
        let Some(st) = state_of(window) else { return DefWindowProcW(window, msg, wparam, lparam) };
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                paint(st, window);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let hit = st.inner.borrow().button.is_some_and(|b| x >= b.left && x < b.right && y >= b.top && y < b.bottom);
                if hit {
                    let _ = st.events.send(UiEvent::Replace);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(window, msg, wparam, lparam),
        }
    }
}

fn drain(st: &State) {
    let mut dirty = false;
    while let Ok(cmd) = st.rx.try_recv() {
        match cmd {
            Cmd::Register(keys, reply) => {
                let _ = reply.send(register_all(st, &keys));
            }
            Cmd::Config(cfg) => {
                st.inner.borrow_mut().cfg = *cfg;
                dirty |= st.inner.borrow().visible;
            }
            Cmd::Show(mode) => {
                begin_show(st, mode);
                dirty = true;
            }
            Cmd::Apply(event) => {
                let mut inner = st.inner.borrow_mut();
                inner.model.apply(&event);
                dirty |= inner.visible;
            }
            Cmd::Hide => hide_popup(st),
            Cmd::Quit => {
                // SAFETY: destroys our own window; WM_DESTROY ends the loop.
                unsafe {
                    unregister_all(st);
                    let _ = DestroyWindow(hwnd(st.main.get()));
                }
                return;
            }
        }
    }
    if dirty {
        relayout(st);
    }
}

fn unregister_all(st: &State) {
    let mut inner = st.inner.borrow_mut();
    for (id, _) in inner.registered.drain(..) {
        // SAFETY: ids were registered on this window.
        unsafe {
            let _ = UnregisterHotKey(Some(hwnd(st.main.get())), id);
        }
    }
}

fn register_all(st: &State, keys: &ParsedHotkeys) -> Vec<HotkeyStatus> {
    unregister_all(st);
    let mut out = vec![];
    for (i, mode) in [Mode::Translate, Mode::Region, Mode::Proofread].into_iter().enumerate() {
        let hk = keys.get(mode);
        let m = hk.modifiers;
        let mut mods = MOD_NOREPEAT;
        for (on, flag) in [(m.ctrl, MOD_CONTROL), (m.alt, MOD_ALT), (m.shift, MOD_SHIFT), (m.win, MOD_WIN)] {
            if on {
                mods |= flag;
            }
        }
        let id = i as i32 + 1;
        // SAFETY: registers on our hidden window, from its own thread.
        let res = unsafe { RegisterHotKey(Some(hwnd(st.main.get())), id, mods, u32::from(hk.key.vk())) };
        let error = match res {
            Ok(()) => {
                st.inner.borrow_mut().registered.push((id, mode));
                None
            }
            Err(e) => {
                tracing::warn!(?mode, hotkey = %hk, "cannot register the hotkey: {e}");
                Some(e.message())
            }
        };
        out.push(HotkeyStatus { mode, hotkey: hk.to_string(), error });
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
    let mut inner = st.inner.borrow_mut();
    inner.model = Model::new(mode);
    inner.work = work;
    if inner.fonts.as_ref().is_none_or(|f| f.dpi != dpi) {
        inner.fonts = Some(Fonts::new(dpi));
    }
    inner.visible = true;
    if !inner.esc_registered {
        // SAFETY: Esc is only ours while the popup is up.
        let ok = unsafe { RegisterHotKey(Some(hwnd(st.main.get())), ESC_ID, MOD_NOREPEAT, 0x1B) }.is_ok();
        inner.esc_registered = ok;
        if !ok {
            tracing::warn!("Esc is taken by another app; the popup cannot be closed with it");
        }
    }
}

fn hide_popup(st: &State) {
    let mut inner = st.inner.borrow_mut();
    inner.visible = false;
    inner.button = None;
    if inner.esc_registered {
        // SAFETY: registered earlier on this window.
        unsafe {
            let _ = UnregisterHotKey(Some(hwnd(st.main.get())), ESC_ID);
        }
        inner.esc_registered = false;
    }
    drop(inner);
    // SAFETY: our own window.
    unsafe {
        let _ = ShowWindow(hwnd(st.popup.get()), SW_HIDE);
    }
    *st.rect.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Sizes and places the popup for the current content, shows it without
/// taking focus and re-asserts topmost.
fn relayout(st: &State) {
    let popup = hwnd(st.popup.get());
    let (x, y, w, h, alpha) = {
        let mut inner = st.inner.borrow_mut();
        let Some(fonts) = inner.fonts.as_ref() else { return };
        let scale = fonts.dpi as f32 / 96.0;
        let cfg = &inner.cfg;
        let margin = (cfg.margin_px as f32 * scale) as i32;
        let max = ((cfg.max_width as f32 * scale) as u32, (cfg.max_height as f32 * scale) as u32);
        let (w, _) = clamp_size((max.0, 1), max, inner.work, margin);
        // SAFETY: measuring on the popup's own DC.
        let layout: Layout = unsafe {
            let hdc = GetDC(Some(popup));
            let l = popup::layout(hdc, fonts, &inner.model, w as i32);
            ReleaseDC(Some(popup), hdc);
            l
        };
        let (_, h) = clamp_size((w, layout.height.max(1) as u32), max, inner.work, margin);
        let (x, y) = place(cfg.corner, inner.work, (w, h), margin);
        let alpha = (cfg.opacity.clamp(0.1, 1.0) * 255.0) as u8;
        inner.button = layout.button;
        (x, y, w as i32, h as i32, alpha)
    };
    // SAFETY: our own window; NOACTIVATE keeps the user's focus where it was.
    unsafe {
        let _ = SetLayeredWindowAttributes(popup, Default::default(), alpha, LWA_ALPHA);
        let _ = SetWindowPos(popup, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        let _ = ShowWindow(popup, SW_SHOWNOACTIVATE);
        let _ = InvalidateRect(Some(popup), None, false);
        let mut r = RECT::default();
        if GetWindowRect(popup, &mut r).is_ok() {
            *st.rect.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(Rect { x: r.left, y: r.top, w: (r.right - r.left) as u32, h: (r.bottom - r.top) as u32 });
        }
    }
}

fn paint(st: &State, window: HWND) {
    let inner = st.inner.borrow();
    let Some(fonts) = inner.fonts.as_ref() else { return };
    // SAFETY: standard double-buffered WM_PAINT.
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(window, &mut ps);
        let mut client = RECT::default();
        let _ = GetClientRect(window, &mut client);
        let (w, h) = (client.right, client.bottom);
        let mem = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        let old = SelectObject(mem, HGDIOBJ(bmp.0));
        let layout = popup::layout(mem, fonts, &inner.model, w);
        popup::paint(mem, fonts, &layout, w, h);
        let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem);
        let _ = EndPaint(window, &ps);
    }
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
