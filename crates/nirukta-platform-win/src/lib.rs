//! Windows implementations of the platform traits: clipboard, synthesized
//! input, selection reading, paste-back, hotkeys, tray icon and the popup.

pub mod capture;
pub mod clipboard;
pub mod input;
mod overlay;
pub mod placement;
mod popup;
mod settings_win;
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
pub use popup::{ErrorText, PopupEvent, PopupInfo};
pub use settings_win::SettingsInfo;
pub use ui::{HotkeyStatus, Ui, UiEvent};
pub(crate) use ui::ui_focus;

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

/// The app is built without a console window. When it runs as a command line tool
/// from a terminal and its output is not redirected, it borrows the terminal's
/// console so that replies and errors are printed there.
pub fn attach_parent_console() {
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
    // SAFETY: plain Win32 calls without pointers; a failure leaves output discarded as before.
    unsafe {
        let missing = |id| GetStdHandle(id).map_or(true, |h| h.is_invalid() || h.0.is_null());
        if missing(STD_OUTPUT_HANDLE) && missing(STD_ERROR_HANDLE) {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

/// CPU time used by this process so far (milliseconds, kernel + user) and its private memory (MB).
pub fn process_stats() -> (f64, f64) {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    // SAFETY: queries about the current process into locals of the right size.
    unsafe {
        let me = GetCurrentProcess();
        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        let cpu = if GetProcessTimes(me, &mut c, &mut e, &mut k, &mut u).is_ok() {
            let ms = |t: FILETIME| ((u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)) as f64 / 10_000.0;
            ms(k) + ms(u)
        } else {
            0.0
        };
        let mut counters = PROCESS_MEMORY_COUNTERS_EX { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
        let mem = if GetProcessMemoryInfo(me, (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX).cast(), counters.cb).is_ok() {
            counters.PrivateUsage as f64 / 1_048_576.0
        } else {
            0.0
        };
        (cpu, mem)
    }
}
