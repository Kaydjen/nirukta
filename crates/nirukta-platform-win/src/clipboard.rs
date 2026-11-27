//! Clipboard access: full-format snapshot and restore, tagged writes that
//! Windows clipboard history and cloud sync ignore.

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use nirukta_core::platform::{ClipboardGuard, PlatformError, PlatformResult};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, GetClipboardSequenceNumber, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DispatchMessageW, GetMessageW, HWND_MESSAGE, MSG, PostThreadMessageW, TranslateMessage,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_QUIT,
};
use windows::core::{HSTRING, w};

pub const CF_TEXT: u32 = 1;
pub const CF_OEMTEXT: u32 = 7;
pub const CF_UNICODETEXT: u32 = 13;
pub const CF_LOCALE: u32 = 16;

/// Formats telling clipboard history and cloud sync to leave a write alone.
pub const EXCLUDE_FORMATS: [&str; 3] =
    ["ExcludeClipboardContentFromMonitorProcessing", "CanIncludeInClipboardHistory", "CanUploadToCloudClipboard"];

/// Items above this size are not kept in a snapshot.
const MAX_ITEM_BYTES: usize = 64 * 1024 * 1024;

/// Whether `format` is held by a handle that is not plain global memory
/// (bitmaps, metafiles, palettes, owner-drawn and private ranges).
pub fn is_handle_format(format: u32) -> bool {
    matches!(format, 2 | 3 | 9 | 14 | 0x80..=0x8E | 0x200..=0x3FF)
}

/// Whether a snapshot keeps `format`: global-memory formats only, without the
/// text and locale variants Windows derives from CF_UNICODETEXT.
pub fn keep_format(format: u32, has_unicode: bool) -> bool {
    if is_handle_format(format) {
        return false;
    }
    !(has_unicode && matches!(format, CF_TEXT | CF_OEMTEXT | CF_LOCALE))
}

/// Everything restorable that was on the clipboard.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// (format, raw bytes) pairs in clipboard order.
    pub items: Vec<(u32, Vec<u8>)>,
    /// Formats that could not be saved (handle-based or unreadable).
    pub skipped: Vec<u32>,
}

impl Snapshot {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Raw CF_UNICODETEXT bytes, if present.
    pub fn unicode_bytes(&self) -> Option<&[u8]> {
        self.items.iter().find(|(f, _)| *f == CF_UNICODETEXT).map(|(_, b)| b.as_slice())
    }
}

struct Owner {
    hwnd: isize,
    thread_id: u32,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for Owner {
    fn drop(&mut self) {
        // SAFETY: posts WM_QUIT to the owner thread's queue.
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, Default::default(), Default::default());
        }
        if let Some(t) = self.thread.lock().ok().and_then(|mut t| t.take()) {
            let _ = t.join();
        }
    }
}

/// Handle to the clipboard. Owns a hidden message-only window that acts as the
/// clipboard owner (`EmptyClipboard` + `SetClipboardData` need a real owner).
#[derive(Clone)]
pub struct Clipboard {
    owner: Arc<Owner>,
}

impl Clipboard {
    pub fn new() -> PlatformResult<Clipboard> {
        let (tx, rx) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("clipboard-owner".into())
            .spawn(move || {
                // SAFETY: creates a message-only STATIC window and pumps its queue until WM_QUIT.
                unsafe {
                    let hwnd = CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("STATIC"),
                        w!("nirukta-clipboard"),
                        WINDOW_STYLE(0),
                        0,
                        0,
                        0,
                        0,
                        Some(HWND_MESSAGE),
                        None,
                        None,
                        None,
                    );
                    let hwnd = hwnd.map(|h| h.0 as isize).unwrap_or(0);
                    let _ = tx.send((hwnd, GetCurrentThreadId()));
                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            })
            .map_err(err)?;
        let (hwnd, thread_id) = rx.recv().map_err(err)?;
        if hwnd == 0 {
            return Err(PlatformError("cannot create the clipboard owner window".into()));
        }
        Ok(Clipboard { owner: Arc::new(Owner { hwnd, thread_id, thread: Mutex::new(Some(thread)) }) })
    }

    /// Clipboard change counter.
    pub fn sequence(&self) -> u32 {
        // SAFETY: no arguments.
        unsafe { GetClipboardSequenceNumber() }
    }

    fn open(&self) -> PlatformResult<Open> {
        let owner = HWND(self.owner.hwnd as *mut _);
        for _ in 0..50 {
            // SAFETY: owner is a live window of the clipboard thread.
            if unsafe { OpenClipboard(Some(owner)) }.is_ok() {
                return Ok(Open);
            }
            thread::sleep(Duration::from_millis(10));
        }
        Err(PlatformError("the clipboard is busy".into()))
    }

    /// Saves every restorable format.
    pub fn snapshot(&self) -> PlatformResult<Snapshot> {
        let _open = self.open()?;
        let mut formats = Vec::new();
        let mut fmt = 0;
        loop {
            // SAFETY: the clipboard is open.
            fmt = unsafe { EnumClipboardFormats(fmt) };
            if fmt == 0 {
                break;
            }
            formats.push(fmt);
        }
        let has_unicode = formats.contains(&CF_UNICODETEXT);
        let tags = tag_ids();
        let mut snap = Snapshot::default();
        for fmt in formats {
            if tags.contains(&fmt) {
                continue;
            }
            if !keep_format(fmt, has_unicode) {
                if is_handle_format(fmt) {
                    snap.skipped.push(fmt);
                }
                continue;
            }
            match read_format(fmt) {
                Some(bytes) => snap.items.push((fmt, bytes)),
                None => snap.skipped.push(fmt),
            }
        }
        if !snap.skipped.is_empty() {
            tracing::debug!(skipped = ?snap.skipped, "clipboard formats not saved");
        }
        Ok(snap)
    }

    /// Empties the clipboard.
    pub fn clear(&self) -> PlatformResult<()> {
        let _open = self.open()?;
        // SAFETY: the clipboard is open.
        unsafe { EmptyClipboard() }.map_err(err)
    }

    /// Replaces the clipboard with `snapshot`, tagged for history exclusion.
    pub fn restore(&self, snapshot: &Snapshot) -> PlatformResult<()> {
        let _open = self.open()?;
        // SAFETY: the clipboard is open and owned by our window.
        unsafe { EmptyClipboard() }.map_err(err)?;
        if snapshot.is_empty() {
            return Ok(());
        }
        for (fmt, bytes) in &snapshot.items {
            if let Err(e) = put(*fmt, bytes) {
                tracing::debug!(format = fmt, "cannot restore clipboard format: {e}");
            }
        }
        put_tags();
        Ok(())
    }

    /// Replaces the clipboard with `text`, tagged for history exclusion.
    pub fn set_text(&self, text: &str) -> PlatformResult<()> {
        let _open = self.open()?;
        // SAFETY: the clipboard is open and owned by our window.
        unsafe { EmptyClipboard() }.map_err(err)?;
        let mut bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        bytes.extend([0, 0]);
        put(CF_UNICODETEXT, &bytes)?;
        put_tags();
        Ok(())
    }

    /// Replaces the clipboard with `text` as an ordinary copy: no history-exclusion tags, so it
    /// shows up in the clipboard history like any copy the user makes.
    pub fn set_text_plain(&self, text: &str) -> PlatformResult<()> {
        let _open = self.open()?;
        // SAFETY: the clipboard is open and owned by our window.
        unsafe { EmptyClipboard() }.map_err(err)?;
        let mut bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        bytes.extend([0, 0]);
        put(CF_UNICODETEXT, &bytes)
    }

    /// Text on the clipboard, `None` when there is none.
    pub fn get_text(&self) -> PlatformResult<Option<String>> {
        let _open = self.open()?;
        Ok(read_format(CF_UNICODETEXT).map(|b| {
            let units: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
            String::from_utf16_lossy(&units[..end])
        }))
    }

    /// Saves the clipboard now and restores it when the guard drops.
    pub fn guard(&self) -> PlatformResult<Guard> {
        Ok(Guard { clipboard: self.clone(), saved: self.snapshot()? })
    }
}

/// Saves the clipboard on creation, restores it (tagged) on drop.
pub struct Guard {
    clipboard: Clipboard,
    saved: Snapshot,
}

impl ClipboardGuard for Guard {
    fn set_text(&mut self, text: &str) -> PlatformResult<()> {
        self.clipboard.set_text(text)
    }
    fn get_text(&mut self) -> PlatformResult<Option<String>> {
        self.clipboard.get_text()
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Err(e) = self.clipboard.restore(&self.saved) {
            tracing::warn!("cannot restore the clipboard: {e}");
        }
    }
}

struct Open;

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: closes the clipboard opened by this guard.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

fn err(e: impl std::fmt::Display) -> PlatformError {
    PlatformError(e.to_string())
}

fn tag_ids() -> Vec<u32> {
    EXCLUDE_FORMATS
        .iter()
        // SAFETY: the HSTRING is NUL-terminated.
        .map(|name| unsafe { RegisterClipboardFormatW(&HSTRING::from(*name)) })
        .collect()
}

fn put_tags() {
    for id in tag_ids() {
        if id != 0 {
            let _ = put(id, &[0, 0, 0, 0]);
        }
    }
}

/// Reads one format as bytes; the clipboard must be open.
fn read_format(fmt: u32) -> Option<Vec<u8>> {
    // SAFETY: the clipboard is open; the global memory is locked while copied.
    unsafe {
        let handle = GetClipboardData(fmt).ok()?;
        let hglobal = HGLOBAL(handle.0);
        let size = GlobalSize(hglobal);
        if size == 0 || size > MAX_ITEM_BYTES {
            return None;
        }
        let ptr = GlobalLock(hglobal) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
        let _ = GlobalUnlock(hglobal);
        Some(bytes)
    }
}

/// Stores `bytes` under `fmt`; the clipboard must be open and emptied by us.
fn put(fmt: u32, bytes: &[u8]) -> PlatformResult<()> {
    // SAFETY: allocates, fills and hands the block to the clipboard (which then owns it).
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)).map_err(err)?;
        let ptr = GlobalLock(mem) as *mut u8;
        if ptr.is_null() {
            let _ = GlobalFree(Some(mem));
            return Err(PlatformError("GlobalLock failed".into()));
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        let _ = GlobalUnlock(mem);
        if let Err(e) = SetClipboardData(fmt, Some(HANDLE(mem.0))) {
            let _ = GlobalFree(Some(mem));
            return Err(err(e));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handle_formats_are_not_kept() {
        for f in [2, 3, 9, 14, 0x82, 0x8E, 0x205, 0x3FF] {
            assert!(is_handle_format(f), "{f}");
            assert!(!keep_format(f, false));
        }
        for f in [CF_UNICODETEXT, 8, 15, 17, 0xC0A1] {
            assert!(!is_handle_format(f), "{f}");
            assert!(keep_format(f, true));
        }
    }

    #[test]
    fn derived_text_formats_are_dropped_only_with_unicode() {
        for f in [CF_TEXT, CF_OEMTEXT, CF_LOCALE] {
            assert!(!keep_format(f, true));
            assert!(keep_format(f, false));
        }
    }

    #[test]
    fn exclusion_tags_are_the_documented_names() {
        assert!(EXCLUDE_FORMATS.contains(&"CanIncludeInClipboardHistory"));
        assert_eq!(EXCLUDE_FORMATS.len(), 3);
    }
}
