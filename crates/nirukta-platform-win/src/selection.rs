//! Reading the selection through Ctrl+C and pasting text back with Ctrl+V,
//! always saving and restoring the user's clipboard around it.

use std::thread::sleep;
use std::time::{Duration, Instant};

use nirukta_core::platform::{ClipboardGuard, KeySender, PlatformError, PlatformResult, SelectionReader};

use crate::clipboard::Clipboard;
use crate::input::{self, VK_CONTROL, VK_INSERT, VK_SHIFT};
use crate::{foreground_window, window_class};

/// How long the clipboard may take to change after the copy keys.
const COPY_WAIT: Duration = Duration::from_millis(300);
/// The user gets this long to let go of the hotkey before we force the release.
const MODIFIER_WAIT: Duration = Duration::from_millis(400);
/// The old clipboard returns this long after the paste keys.
const RESTORE_DELAY: Duration = Duration::from_millis(200);

/// Window classes of consoles: they take Ctrl+Insert / Shift+Insert, Ctrl+C would interrupt.
pub fn is_console_class(class: &str) -> bool {
    matches!(class, "ConsoleWindowClass" | "CASCADIA_HOSTING_WINDOW_CLASS")
}

fn console_foreground() -> bool {
    is_console_class(&window_class(foreground_window()))
}

fn err(e: impl std::fmt::Display) -> PlatformError {
    PlatformError(e.to_string())
}

/// Sends the copy shortcut of the foreground app.
#[derive(Debug, Default, Clone, Copy)]
pub struct WinKeySender;

impl KeySender for WinKeySender {
    fn send_copy(&mut self) -> PlatformResult<()> {
        if console_foreground() {
            input::chord(&[VK_CONTROL, VK_INSERT]);
        } else {
            input::chord(&[VK_CONTROL, 0x43]);
        }
        Ok(())
    }

    fn send_paste(&mut self) -> PlatformResult<()> {
        if console_foreground() {
            input::chord(&[VK_SHIFT, VK_INSERT]);
        } else {
            input::chord(&[VK_CONTROL, 0x56]);
        }
        Ok(())
    }
}

/// Reads the selection of the foreground window via the clipboard.
#[derive(Clone)]
pub struct WinSelectionReader {
    clipboard: Clipboard,
}

impl WinSelectionReader {
    pub fn new(clipboard: Clipboard) -> Self {
        Self { clipboard }
    }

    /// `Ok(None)` when the copy changed nothing (no selection).
    pub fn read(&self) -> PlatformResult<Option<String>> {
        let cb = &self.clipboard;
        input::release_modifiers(MODIFIER_WAIT);
        let saved = cb.snapshot()?;
        cb.clear()?;
        let before = cb.sequence();
        let started = Instant::now();
        WinKeySender.send_copy()?;
        let mut text = None;
        while started.elapsed() < COPY_WAIT {
            if cb.sequence() != before {
                // Apps may write the formats in several steps: give them a moment.
                for _ in 0..5 {
                    sleep(Duration::from_millis(5));
                    text = cb.get_text().ok().flatten();
                    if text.is_some() {
                        break;
                    }
                }
                break;
            }
            sleep(Duration::from_millis(3));
        }
        tracing::debug!(ms = started.elapsed().as_millis() as u64, got = text.is_some(), "copy finished");
        cb.restore(&saved)?;
        Ok(text.filter(|t| !t.is_empty()))
    }
}

impl SelectionReader for WinSelectionReader {
    fn read_selection(&mut self) -> PlatformResult<Option<String>> {
        self.read()
    }
}

/// Pastes `text` into the window `target` (the one that was in front when the
/// hotkey fired) and puts the old clipboard back afterwards.
pub fn paste_back(clipboard: &Clipboard, target: isize, text: &str) -> PlatformResult<()> {
    if target != 0 && foreground_window() != target {
        return Err(err("the original window is no longer in front"));
    }
    input::release_modifiers(MODIFIER_WAIT);
    let mut guard = clipboard.guard()?;
    guard.set_text(text)?;
    WinKeySender.send_paste()?;
    sleep(RESTORE_DELAY);
    drop(guard);
    Ok(())
}
