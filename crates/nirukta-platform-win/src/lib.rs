//! Windows implementations of the platform traits: clipboard, synthesized
//! input, selection reading, paste-back, hotkeys, tray icon and the popup.

pub mod capture;
pub mod clipboard;
pub mod input;
mod overlay;
pub mod placement;
mod popup;
pub mod selection;
mod ui;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetForegroundWindow, SW_SHOWNORMAL};
use windows::core::{HSTRING, PCWSTR, w};

pub use capture::WinSnapshot;
pub use clipboard::{Clipboard, Snapshot};
pub use overlay::WinRegionCapturer;
pub use selection::{WinKeySender, WinSelectionReader, paste_back};
pub use ui::{HotkeyStatus, Ui, UiEvent};

/// Makes the process per-monitor DPI aware (v2). Call before creating any window.
pub fn init_dpi() {
    // SAFETY: plain Win32 call without pointers; failure (already set) is harmless.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub(crate) fn hwnd_of(raw: isize) -> HWND {
    HWND(raw as *mut _)
}

/// The foreground window as a raw handle value, 0 when there is none.
pub fn foreground_window() -> isize {
    // SAFETY: no arguments.
    unsafe { GetForegroundWindow() }.0 as isize
}

/// Window class name of `hwnd` (empty when the window is gone).
pub fn window_class(hwnd: isize) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: the buffer outlives the call.
    let n = unsafe { GetClassNameW(hwnd_of(hwnd), &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Opens a file with its default application.
pub fn open_path(path: &std::path::Path) {
    let file = HSTRING::from(path.as_os_str());
    // SAFETY: both strings are NUL-terminated and live through the call.
    unsafe {
        ShellExecuteW(None, w!("open"), &file, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}
