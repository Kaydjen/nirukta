//! The settings window: a normal, focusable, dark top-level window on the UI thread. It is
//! created when opened and destroyed when closed, so a closed window costs no memory.
//! Pixels come from the software renderer of `nirukta_ui::settings` and are blitted with GDI.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use nirukta_core::platform::Rect;
use nirukta_core::settings::Edit;
use nirukta_core::{Config, Hotkey, Key, Modifiers};
use nirukta_ui::settings::{Action, SettingsView, Snapshot, WIN_H, WIN_W};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, ClientToScreen, DIB_RGB_COLORS, GetDC, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST,
    MONITORINFO, MonitorFromWindow, ReleaseDC, SetDIBitsToDevice,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_PATHMUSTEXIST, OPENFILENAMEW};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClientRect, IDC_ARROW, KillTimer,
    LoadCursorW, RegisterClassExW, SC_KEYMENU, SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_ACTIVATE, WM_CHAR, WM_CLOSE, WM_DPICHANGED, WM_ERASEBKGND, WM_KEYDOWN,
    WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_SYSCOMMAND, WM_SYSKEYDOWN, WM_SYSKEYUP,
    WM_TIMER, WNDCLASSEXW, WS_CAPTION, WS_EX_APPWINDOW, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
};
use windows::core::{HSTRING, PCWSTR, w};

/// Message the UI thread's hidden window understands: `wparam` 1 = a hotkey field is listening
/// (the global hotkeys step aside), 0 = it stopped.
pub(crate) const WM_CAPTURE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 3;
const TIMER_ID: usize = 2;
const TICK_MS: u32 = 16;
const WM_MOUSELEAVE: u32 = 0x02A3;
const STYLE: windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE =
    windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0);

/// What the `state` command reports about the settings window.
#[derive(Debug, Clone, Default)]
pub struct SettingsInfo {
    pub open: bool,
    pub hwnd: isize,
    pub scale: f32,
    /// Client area, physical screen px.
    pub client: Option<Rect>,
    pub snapshot: Snapshot,
    /// Controls of the shown page, physical screen px.
    pub widgets: Vec<(String, Rect)>,
}

struct Host {
    events: Sender<crate::UiEvent>,
    info: Arc<Mutex<SettingsInfo>>,
    main: HWND,
}

struct Win {
    hwnd: HWND,
    view: SettingsView,
    scale: f32,
    /// BGRX copy of the rendered pixels.
    bgra: Vec<u32>,
    size: (u32, u32),
    tracking: bool,
    dirty: bool,
}

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
    static WIN: RefCell<Option<Win>> = const { RefCell::new(None) };
    static CLASS: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn init(events: Sender<crate::UiEvent>, info: Arc<Mutex<SettingsInfo>>, main: HWND) {
    HOST.with(|h| *h.borrow_mut() = Some(Host { events, info, main }));
}

fn client_size(hwnd: HWND) -> (u32, u32) {
    let mut r = RECT::default();
    // SAFETY: plain query into a local.
    unsafe {
        let _ = GetClientRect(hwnd, &mut r);
    }
    ((r.right - r.left).max(1) as u32, (r.bottom - r.top).max(1) as u32)
}

/// Opens the window, or brings the open one to the front.
pub(crate) fn open(cfg: &Config) {
    if let Some(hwnd) = WIN.with(|w| w.borrow().as_ref().map(|w| w.hwnd)) {
        crate::ui_focus(hwnd);
        return;
    }
    // SAFETY: classic window setup on the UI thread; the window belongs to this thread.
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default().into();
        if !CLASS.with(|c| c.replace(true)) {
            let class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(proc),
                hInstance: instance,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: w!("NirukaSettings"),
                ..Default::default()
            };
            RegisterClassExW(&class);
        }
        let hwnd = match CreateWindowExW(
            WS_EX_APPWINDOW,
            w!("NirukaSettings"),
            w!("Settings"),
            STYLE,
            100,
            100,
            WIN_W as i32,
            WIN_H as i32,
            None,
            None,
            Some(instance),
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                tracing::warn!("cannot create the settings window: {e}");
                return;
            }
        };
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, (&dark as *const i32).cast(), 4);
        // Size for the monitor's scale, centred on its work area.
        let dpi = GetDpiForWindow(hwnd).max(96);
        let scale = dpi as f32 / 96.0;
        let mut frame = RECT { left: 0, top: 0, right: (WIN_W * scale).round() as i32, bottom: (WIN_H * scale).round() as i32 };
        let _ = AdjustWindowRectExForDpi(&mut frame, STYLE, false, WS_EX_APPWINDOW, dpi);
        let (fw, fh) = (frame.right - frame.left, frame.bottom - frame.top);
        let monitor = MonitorFromWindow(crate::hwnd_of(crate::foreground_window()), MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let (x, y) = if GetMonitorInfoW(monitor, &mut mi).as_bool() {
            let r = mi.rcWork;
            (r.left + ((r.right - r.left) - fw) / 2, r.top + ((r.bottom - r.top) - fh) / 2)
        } else {
            (100, 100)
        };
        let _ = SetWindowPos(hwnd, None, x, y, fw, fh, SWP_NOZORDER | SWP_NOACTIVATE);
        let (cw, ch) = client_size(hwnd);

        let mut view = SettingsView::new(cfg);
        view.set_size(scale, cw, ch);
        let mut win = Win { hwnd, view, scale, bgra: vec![0; (cw * ch) as usize], size: (cw, ch), tracking: false, dirty: true };
        render(&mut win);
        WIN.with(|w| *w.borrow_mut() = Some(win));
        let _ = ShowWindow(hwnd, SW_SHOW);
        crate::ui_focus(hwnd);
        SetTimer(Some(hwnd), TIMER_ID, TICK_MS, None);
    }
    publish();
}

/// Closes the window and frees everything it held; unsaved changes are written first.
pub(crate) fn close() {
    let Some(mut win) = WIN.with(|w| w.borrow_mut().take()) else { return };
    let edits = win.view.take_due(Instant::now(), true);
    if win.view.capturing().is_some() {
        capture_state(false);
    }
    send_edits(edits);
    // SAFETY: our own window and timer.
    unsafe {
        let _ = KillTimer(Some(win.hwnd), TIMER_ID);
        SetWindowLongPtrW(win.hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(win.hwnd);
    }
    drop(win);
    HOST.with(|h| {
        if let Some(h) = h.borrow().as_ref() {
            *h.info.lock().unwrap_or_else(|e| e.into_inner()) = SettingsInfo::default();
        }
    });
}

/// A reloaded config: the window shows it unless the user is mid-change.
pub(crate) fn refresh(cfg: &Config) {
    WIN.with(|w| {
        if let Some(win) = w.borrow_mut().as_mut() {
            win.view.refresh(cfg);
            win.dirty = true;
        }
    });
}

/// Hotkeys the system refused: shown under their fields.
pub(crate) fn hotkey_status(statuses: &[crate::HotkeyStatus]) {
    WIN.with(|w| {
        if let Some(win) = w.borrow_mut().as_mut() {
            for (i, mode) in [nirukta_core::Mode::Translate, nirukta_core::Mode::Region, nirukta_core::Mode::Proofread].into_iter().enumerate() {
                let problem = statuses.iter().find(|s| s.mode == mode).and_then(|s| {
                    s.error.as_ref().map(|_| format!("Another app already uses {}. Still active: {}.", s.hotkey, s.active.as_deref().unwrap_or("none")))
                });
                win.view.set_problem(i, problem);
            }
            win.dirty = true;
        }
    });
    publish();
}

fn send_edits(edits: Vec<Edit>) {
    if edits.is_empty() {
        return;
    }
    HOST.with(|h| {
        if let Some(h) = h.borrow().as_ref() {
            let _ = h.events.send(crate::UiEvent::SettingsEdits(edits));
        }
    });
}

fn capture_state(on: bool) {
    if let Some(main) = HOST.with(|h| h.borrow().as_ref().map(|h| h.main)) {
        // SAFETY: a synchronous message to the hidden window of this thread.
        unsafe {
            SendMessageW(main, WM_CAPTURE, Some(WPARAM(usize::from(on))), None);
        }
    }
}

fn render(win: &mut Win) {
    if !win.view.render() {
        return;
    }
    for (dst, p) in win.bgra.iter_mut().zip(win.view.pixels()) {
        *dst = (u32::from(p.red) << 16) | (u32::from(p.green) << 8) | u32::from(p.blue);
    }
    blit(win);
}

fn blit(win: &Win) {
    let (w, h) = (win.size.0 as i32, win.size.1 as i32);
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
    // SAFETY: the pixel buffer holds w*h u32 and outlives the call; the DC is released.
    unsafe {
        let dc = GetDC(Some(win.hwnd));
        SetDIBitsToDevice(dc, 0, 0, w as u32, h as u32, 0, 0, 0, h as u32, win.bgra.as_ptr().cast(), &info, DIB_RGB_COLORS);
        ReleaseDC(Some(win.hwnd), dc);
    }
}

/// Saves what the window shows as a PNG.
pub(crate) fn shot(path: &Path) -> Result<(), String> {
    WIN.with(|w| {
        let mut guard = w.borrow_mut();
        let win = guard.as_mut().ok_or("the settings window is not open")?;
        win.view.request_redraw();
        render(win);
        let (pw, ph) = win.size;
        let mut rgb = Vec::with_capacity(win.bgra.len() * 3);
        for p in &win.bgra {
            rgb.extend([(p >> 16) as u8, (p >> 8) as u8, *p as u8]);
        }
        let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), pw, ph);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().map_err(|e| e.to_string())?;
        writer.write_image_data(&rgb).map_err(|e| e.to_string())?;
        writer.finish().map_err(|e| e.to_string())
    })
}

fn publish() {
    HOST.with(|h| {
        let h = h.borrow();
        let Some(h) = h.as_ref() else { return };
        WIN.with(|w| {
            let guard = w.borrow();
            let Some(win) = guard.as_ref() else { return };
            let mut origin = POINT::default();
            // SAFETY: plain query on our own window.
            unsafe {
                let _ = ClientToScreen(win.hwnd, &mut origin);
            }
            let snap = win.view.snapshot();
            let s = win.scale;
            let widgets = snap
                .widgets
                .iter()
                .map(|(n, [x, y, w, h])| {
                    (
                        n.clone(),
                        Rect {
                            x: origin.x + (x * s).round() as i32,
                            y: origin.y + (y * s).round() as i32,
                            w: (w * s).round() as u32,
                            h: (h * s).round() as u32,
                        },
                    )
                })
                .collect();
            *h.info.lock().unwrap_or_else(|e| e.into_inner()) = SettingsInfo {
                open: true,
                hwnd: win.hwnd.0 as isize,
                scale: s,
                client: Some(Rect { x: origin.x, y: origin.y, w: win.size.0, h: win.size.1 }),
                snapshot: snap,
                widgets,
            };
        });
    });
}

/// Browse button: asks for a keys file; the path goes into the field.
fn browse(owner: HWND, current: &str) -> Option<String> {
    let mut file = [0u16; 1024];
    for (slot, unit) in file.iter_mut().zip(current.encode_utf16().take(1000)) {
        *slot = unit;
    }
    let filter: Vec<u16> = "JSON files\0*.json\0All files\0*.*\0\0".encode_utf16().collect();
    let title = HSTRING::from("Keys file");
    let dir = Path::new(current).parent().map(|p| HSTRING::from(p.as_os_str()));
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: windows::core::PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        lpstrInitialDir: dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST,
        ..Default::default()
    };
    // SAFETY: every pointer in `ofn` refers to a local that outlives the call.
    if unsafe { GetOpenFileNameW(&mut ofn) }.as_bool() {
        let len = file.iter().position(|&u| u == 0).unwrap_or(file.len());
        Some(String::from_utf16_lossy(&file[..len]))
    } else {
        None
    }
}

/// Runs what the view asked for, after the window state is no longer borrowed.
fn run_actions(actions: Vec<Action>) {
    for action in actions {
        match action {
            Action::Capture(i) => {
                let started = WIN.with(|w| {
                    w.borrow_mut().as_mut().map(|win| {
                        win.view.set_capturing(Some(i));
                        win.dirty = true;
                    })
                });
                if started.is_some() {
                    capture_state(true);
                }
            }
            Action::Browse => {
                let ctx = WIN.with(|w| w.borrow().as_ref().map(|win| (win.hwnd, win.view.snapshot().keys_path)));
                if let Some((hwnd, current)) = ctx
                    && let Some(path) = browse(hwnd, &current)
                {
                    WIN.with(|w| {
                        if let Some(win) = w.borrow_mut().as_mut() {
                            win.view.set_keys_path(&path);
                            win.dirty = true;
                        }
                    });
                }
            }
        }
    }
}

fn end_capture() {
    let was = WIN.with(|w| {
        let mut g = w.borrow_mut();
        g.as_mut().is_some_and(|win| {
            let was = win.view.capturing().is_some();
            win.view.set_capturing(None);
            win.dirty = true;
            was
        })
    });
    if was {
        capture_state(false);
    }
}

fn mods_now() -> Modifiers {
    // SAFETY: plain key-state queries.
    unsafe {
        let down = |vk: i32| GetKeyState(vk) < 0;
        Modifiers { ctrl: down(0x11), alt: down(0x12), shift: down(0x10), win: down(0x5B) || down(0x5C) }
    }
}

/// A key pressed while a hotkey field listens. Returns true when the key was consumed.
fn capture_key(vk: u32) -> bool {
    let capturing = WIN.with(|w| w.borrow().as_ref().and_then(|win| win.view.capturing()));
    let Some(i) = capturing else { return false };
    if matches!(vk, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5) {
        return true; // a modifier alone: wait for the key
    }
    let mods = mods_now();
    if vk == 0x1B && mods.is_empty() {
        end_capture();
        return true;
    }
    if let Some(key) = Key::from_vk(vk as u16) {
        let combo = Hotkey { modifiers: mods, key };
        WIN.with(|w| {
            if let Some(win) = w.borrow_mut().as_mut() {
                win.view.commit_combo(i, &combo);
            }
        });
    }
    end_capture();
    true
}

fn after_input() {
    let actions = WIN.with(|w| {
        let mut g = w.borrow_mut();
        g.as_mut().map(|win| {
            win.dirty = true;
            win.view.pump()
        })
    });
    if let Some(actions) = actions {
        run_actions(actions);
    }
}

fn tick() {
    let edits = WIN.with(|w| {
        let mut g = w.borrow_mut();
        let win = g.as_mut()?;
        let actions = win.view.pump();
        render(win);
        let edits = win.view.take_due(Instant::now(), false);
        Some((actions, edits, std::mem::take(&mut win.dirty)))
    });
    if let Some((actions, edits, dirty)) = edits {
        run_actions(actions);
        let flushed = !edits.is_empty();
        send_edits(edits);
        if dirty || flushed {
            publish();
        }
    }
}

fn xy(lparam: LPARAM) -> (i32, i32) {
    ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32)
}

unsafe extern "system" fn proc(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: called by the system on the UI thread for our window.
    unsafe {
        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            WM_LBUTTONDOWN => end_capture(),
            WM_CLOSE => {
                // Not inside a borrow: closing drops the view and destroys this very window.
                close();
                return LRESULT(0);
            }
            WM_SYSCOMMAND if wparam.0 & 0xFFF0 == SC_KEYMENU as usize => return LRESULT(0),
            WM_TIMER if wparam.0 == TIMER_ID => {
                if WIN.with(|w| w.try_borrow().is_ok()) {
                    tick();
                }
                return LRESULT(0);
            }
            WM_PAINT => {
                let mut ps = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
                windows::Win32::Graphics::Gdi::BeginPaint(window, &mut ps);
                WIN.with(|w| {
                    if let Ok(g) = w.try_borrow()
                        && let Some(win) = g.as_ref()
                    {
                        blit(win);
                    }
                });
                let _ = windows::Win32::Graphics::Gdi::EndPaint(window, &ps);
                return LRESULT(0);
            }
            WM_KEYDOWN | WM_SYSKEYDOWN if capture_key(wparam.0 as u32) => return LRESULT(0),
            _ => {}
        }
        let handled = WIN.with(|w| {
            let Ok(mut guard) = w.try_borrow_mut() else { return false };
            let Some(win) = guard.as_mut() else { return false };
            match msg {
                WM_MOUSEMOVE => {
                    let (x, y) = xy(lparam);
                    win.view.pointer_moved(x, y);
                    if !win.tracking {
                        win.tracking = true;
                        let mut t = TRACKMOUSEEVENT {
                            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: window,
                            dwHoverTime: 0,
                        };
                        let _ = TrackMouseEvent(&mut t);
                    }
                }
                WM_MOUSELEAVE => {
                    win.tracking = false;
                    win.view.pointer_left();
                }
                WM_LBUTTONDOWN => {
                    let (x, y) = xy(lparam);
                    SetCapture(window);
                    win.view.pointer_button(x, y, true);
                }
                WM_LBUTTONUP => {
                    let (x, y) = xy(lparam);
                    let _ = ReleaseCapture();
                    win.view.pointer_button(x, y, false);
                }
                WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => {
                    let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
                    let vk = wparam.0 as u32;
                    let ctrl = GetKeyState(0x11) < 0;
                    if !win.view.key_vk(vk, down) && down && ctrl && (0x41..=0x5A).contains(&vk) {
                        win.view.key_text(&char::from_u32(vk + 32).unwrap_or('a').to_string());
                    }
                }
                WM_CHAR => {
                    let unit = wparam.0 as u16;
                    if unit >= 0x20 && unit != 0x7F && !(0xD800..=0xDFFF).contains(&unit) {
                        win.view.key_text(&String::from_utf16_lossy(&[unit]));
                    }
                }
                WM_ACTIVATE => {
                    let active = wparam.0 & 0xFFFF != 0;
                    win.view.activate(active);
                }
                WM_DPICHANGED => {
                    let dpi = (wparam.0 & 0xFFFF) as u32;
                    let r = *(lparam.0 as *const RECT);
                    let _ = SetWindowPos(window, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                    let (cw, ch) = client_size(window);
                    win.scale = dpi as f32 / 96.0;
                    win.size = (cw, ch);
                    win.bgra = vec![0; (cw * ch) as usize];
                    win.view.set_size(win.scale, cw, ch);
                }
                _ => return false,
            }
            true
        });
        if handled {
            if msg == WM_ACTIVATE && wparam.0 & 0xFFFF == 0 {
                end_capture();
            }
            if matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONUP | WM_KEYDOWN | WM_CHAR | WM_SYSKEYDOWN | WM_MOUSEMOVE) {
                after_input();
            }
            return LRESULT(0);
        }
        if msg == WM_KILLFOCUS {
            end_capture();
        }
        DefWindowProcW(window, msg, wparam, lparam)
    }
}
