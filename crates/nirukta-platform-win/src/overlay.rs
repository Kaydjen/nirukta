//! The region selection overlay: a borderless topmost window over one monitor
//! that shows the frozen snapshot dimmed, with the dragged rectangle undimmed.
//! It runs its own message loop on the calling thread and returns when the
//! user releases the mouse (region), or presses Esc / right-clicks (cancel).

use std::time::{Duration, Instant};

use nirukta_core::platform::{CancelToken, PlatformResult, Rect, RegionCapturer};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
    CreateDIBSection, CreateSolidBrush, DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint, FillRect, GetDC, HBITMAP,
    HBRUSH, HDC, HGDIOBJ, InvalidateRect, PAINTSTRUCT, ReleaseDC, SRCCOPY, SelectObject, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_NOREPEAT, RegisterHotKey, ReleaseCapture, SetCapture, UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetForegroundWindow, GetMessageW,
    GetWindowLongPtrW, GetWindowThreadProcessId, HWND_TOPMOST, IDC_CROSS, IsWindow, KillTimer, LoadCursorW, MSG,
    PostQuitMessage, RegisterClassExW, SW_SHOWNORMAL, SWP_SHOWWINDOW, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, WM_ERASEBKGND, WM_HOTKEY, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN, WM_TIMER, WNDCLASSEXW, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::w;

use crate::capture::{WinSnapshot, err};

/// A drag shorter than this (both axes) is a click and cancels.
const MIN_DRAG: i32 = 6;
/// Safety net: an overlay nobody closes goes away by itself.
const MAX_OPEN: Duration = Duration::from_secs(120);
const TIMER_ID: usize = 1;
const ESC_HOTKEY: i32 = 1;
const VK_ESCAPE: usize = 0x1B;

/// Light hairline around the selection (#f4f4f4).
const BORDER: COLORREF = COLORREF(0x00f4_f4f4);

/// Captures the monitor under the cursor and lets the user drag a region on it.
#[derive(Debug, Default, Clone, Copy)]
pub struct WinRegionCapturer;

impl WinRegionCapturer {
    pub fn new() -> Self {
        WinRegionCapturer
    }

    /// Like [`RegionCapturer::pick_region`], with a cancellation token (checked
    /// every 40 ms) and a callback run once the overlay has been painted on screen.
    /// The rectangle is relative to the snapshot.
    pub fn pick_region_with(
        &mut self,
        snapshot: &WinSnapshot,
        cancel: &CancelToken,
        on_shown: &mut dyn FnMut(),
    ) -> PlatformResult<Option<Rect>> {
        run_overlay(snapshot, cancel, on_shown)
    }
}

impl RegionCapturer for WinRegionCapturer {
    type Snapshot = WinSnapshot;

    fn snapshot(&mut self) -> PlatformResult<WinSnapshot> {
        WinSnapshot::capture_cursor_monitor()
    }

    fn pick_region(&mut self, snapshot: &WinSnapshot) -> PlatformResult<Option<Rect>> {
        run_overlay(snapshot, &CancelToken::default(), &mut || {})
    }
}

struct Overlay {
    w: i32,
    h: i32,
    full_dc: HDC,
    dim_dc: HDC,
    back_dc: HDC,
    brush: HBRUSH,
    /// Drag start and current point, client coordinates.
    drag: Option<((i32, i32), (i32, i32))>,
    /// `Some` once finished: the region, or `None` for a cancel.
    outcome: Option<Option<Rect>>,
    cancel: CancelToken,
    opened: Instant,
}

impl Overlay {
    fn selection(&self) -> Option<RECT> {
        self.drag.map(|((x0, y0), (x1, y1))| RECT { left: x0.min(x1), top: y0.min(y1), right: x0.max(x1), bottom: y0.max(y1) })
    }

    fn finish(&mut self, outcome: Option<Rect>) {
        if self.outcome.is_none() {
            self.outcome = Some(outcome);
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
        }
    }
}

fn inflate(r: RECT, by: i32) -> RECT {
    RECT { left: r.left - by, top: r.top - by, right: r.right + by, bottom: r.bottom + by }
}

fn union(a: RECT, b: RECT) -> RECT {
    RECT { left: a.left.min(b.left), top: a.top.min(b.top), right: a.right.max(b.right), bottom: a.bottom.max(b.bottom) }
}

/// A top-down 32-bit DIB section of `w` x `h` pixels and its pixel memory.
///
/// # Safety
/// The caller deletes the bitmap and must not use the pointer after that.
unsafe fn dib(dc: HDC, w: i32, h: i32) -> Option<(HBITMAP, *mut u8)> {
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
    let mut bits = std::ptr::null_mut();
    // SAFETY: valid header, out pointer to a local.
    let bmp = unsafe { CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) }.ok()?;
    if bits.is_null() {
        // SAFETY: the bitmap was just created.
        unsafe {
            let _ = DeleteObject(HGDIOBJ(bmp.0));
        }
        return None;
    }
    Some((bmp, bits.cast()))
}

/// Halves every colour byte (the alpha byte is ignored by GDI).
fn dim_into(src: &[u8], dst: &mut [u8]) {
    let (src8, src_rest) = src.as_chunks::<8>();
    let (dst8, dst_rest) = dst.as_chunks_mut::<8>();
    for (s, d) in src8.iter().zip(dst8) {
        *d = ((u64::from_ne_bytes(*s) >> 1) & 0x7F7F_7F7F_7F7F_7F7F).to_ne_bytes();
    }
    for (s, d) in src_rest.iter().zip(dst_rest) {
        *d = *s >> 1;
    }
}

/// Brings `hwnd` to the front: the input queues are attached for the call, which
/// lets `SetForegroundWindow` through without any synthesized key.
fn force_foreground(hwnd: HWND) {
    // SAFETY: plain Win32 calls on windows of this session.
    unsafe {
        let front = GetForegroundWindow();
        if front == hwnd {
            return;
        }
        let front_thread = GetWindowThreadProcessId(front, None);
        let me = GetCurrentThreadId();
        let attached = front_thread != 0 && front_thread != me && AttachThreadInput(me, front_thread, true).as_bool();
        let _ = SetForegroundWindow(hwnd);
        if attached {
            let _ = AttachThreadInput(me, front_thread, false);
        }
    }
}

fn run_overlay(snapshot: &WinSnapshot, cancel: &CancelToken, on_shown: &mut dyn FnMut()) -> PlatformResult<Option<Rect>> {
    let area = snapshot.screen_rect();
    let (w, h) = (area.w as i32, area.h as i32);
    // SAFETY: a window, three memory DCs and two DIB sections created and released on this
    // thread; the Overlay lives on this stack frame and the window is destroyed before it ends.
    unsafe {
        let previous = GetForegroundWindow();
        let screen = GetDC(None);
        let full_dc = CreateCompatibleDC(Some(screen));
        let dim_dc = CreateCompatibleDC(Some(screen));
        let back_dc = CreateCompatibleDC(Some(screen));
        let back_bmp = CreateCompatibleBitmap(screen, w, h);
        let full = dib(screen, w, h);
        let dim = dib(screen, w, h);
        ReleaseDC(None, screen);
        let (Some((full_bmp, full_bits)), Some((dim_bmp, dim_bits))) = (full, dim) else {
            for b in [full.map(|f| f.0), dim.map(|d| d.0), Some(back_bmp)].into_iter().flatten() {
                let _ = DeleteObject(HGDIOBJ(b.0));
            }
            for dc in [full_dc, dim_dc, back_dc] {
                let _ = DeleteDC(dc);
            }
            return Err(err("cannot allocate the overlay bitmaps"));
        };
        let len = w as usize * h as usize * 4;
        std::slice::from_raw_parts_mut(full_bits, len).copy_from_slice(snapshot.bgra());
        dim_into(snapshot.bgra(), std::slice::from_raw_parts_mut(dim_bits, len));
        let old = [
            SelectObject(full_dc, HGDIOBJ(full_bmp.0)),
            SelectObject(dim_dc, HGDIOBJ(dim_bmp.0)),
            SelectObject(back_dc, HGDIOBJ(back_bmp.0)),
        ];

        let mut ov = Overlay {
            w,
            h,
            full_dc,
            dim_dc,
            back_dc,
            brush: CreateSolidBrush(BORDER),
            drag: None,
            outcome: None,
            cancel: cancel.clone(),
            opened: Instant::now(),
        };

        let instance = GetModuleHandleW(None).unwrap_or_default().into();
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(overlay_proc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            lpszClassName: w!("NirukaOverlay"),
            ..Default::default()
        };
        RegisterClassExW(&class); // fails harmlessly when already registered
        let window = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            w!("NirukaOverlay"),
            w!("nirukta overlay"),
            WS_POPUP,
            area.x,
            area.y,
            w,
            h,
            None,
            None,
            Some(instance),
            None,
        );
        let result = match window {
            Ok(window) => {
                SetWindowLongPtrW(window, GWLP_USERDATA, &mut ov as *mut Overlay as isize);
                let esc = RegisterHotKey(Some(window), ESC_HOTKEY, MOD_NOREPEAT, VK_ESCAPE as u32).is_ok();
                let _ = SetWindowPos(window, Some(HWND_TOPMOST), area.x, area.y, w, h, SWP_SHOWWINDOW);
                let _ = ShowWindow(window, SW_SHOWNORMAL);
                let _ = UpdateWindow(window); // paints synchronously
                on_shown();
                force_foreground(window);
                SetTimer(Some(window), TIMER_ID, 40, None);
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let _ = KillTimer(Some(window), TIMER_ID);
                if esc {
                    let _ = UnregisterHotKey(Some(window), ESC_HOTKEY);
                }
                SetWindowLongPtrW(window, GWLP_USERDATA, 0);
                let _ = DestroyWindow(window);
                Ok(ov.outcome.flatten())
            }
            Err(e) => Err(err(e)),
        };

        SelectObject(full_dc, old[0]);
        SelectObject(dim_dc, old[1]);
        SelectObject(back_dc, old[2]);
        for b in [full_bmp.0, dim_bmp.0, back_bmp.0] {
            let _ = DeleteObject(HGDIOBJ(b));
        }
        let _ = DeleteObject(HGDIOBJ(ov.brush.0));
        for dc in [full_dc, dim_dc, back_dc] {
            let _ = DeleteDC(dc);
        }
        if !previous.0.is_null() && IsWindow(Some(previous)).as_bool() && GetForegroundWindow() != previous {
            force_foreground(previous);
        }
        result
    }
}

fn point(lparam: LPARAM, ov: &Overlay) -> (i32, i32) {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    (x.clamp(0, ov.w), y.clamp(0, ov.h))
}

unsafe extern "system" fn overlay_proc(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: called on the overlay thread; the user data is the live Overlay or zero.
    unsafe {
        let Some(ov) = (GetWindowLongPtrW(window, GWLP_USERDATA) as *mut Overlay).as_mut() else {
            return DefWindowProcW(window, msg, wparam, lparam);
        };
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                paint(ov, window);
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let p = point(lparam, ov);
                ov.drag = Some((p, p));
                SetCapture(window);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                if let Some((start, _)) = ov.drag {
                    let old = ov.selection();
                    ov.drag = Some((start, point(lparam, ov)));
                    let area = match (old, ov.selection()) {
                        (Some(a), Some(b)) => union(a, b),
                        (_, Some(b)) => b,
                        _ => return LRESULT(0),
                    };
                    let _ = InvalidateRect(Some(window), Some(&inflate(area, 2)), false);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let _ = ReleaseCapture();
                if let Some((start, _)) = ov.drag {
                    let end = point(lparam, ov);
                    let (dx, dy) = ((end.0 - start.0).abs(), (end.1 - start.1).abs());
                    if dx < MIN_DRAG && dy < MIN_DRAG {
                        ov.finish(None);
                    } else {
                        ov.finish(Some(Rect { x: start.0.min(end.0), y: start.1.min(end.1), w: dx as u32, h: dy as u32 }));
                    }
                }
                LRESULT(0)
            }
            WM_RBUTTONDOWN => {
                ov.finish(None);
                LRESULT(0)
            }
            WM_KEYDOWN if wparam.0 == VK_ESCAPE => {
                ov.finish(None);
                LRESULT(0)
            }
            WM_HOTKEY => {
                ov.finish(None);
                LRESULT(0)
            }
            WM_TIMER => {
                if ov.cancel.is_cancelled() || ov.opened.elapsed() > MAX_OPEN {
                    ov.finish(None);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(window, msg, wparam, lparam),
        }
    }
}

fn paint(ov: &Overlay, window: HWND) {
    // SAFETY: standard WM_PAINT with an off-screen buffer; every DC belongs to this overlay.
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(window, &mut ps);
        let r = ps.rcPaint;
        let (rw, rh) = (r.right - r.left, r.bottom - r.top);
        if rw > 0 && rh > 0 {
            let _ = BitBlt(ov.back_dc, r.left, r.top, rw, rh, Some(ov.dim_dc), r.left, r.top, SRCCOPY);
            if let Some(sel) = ov.selection() {
                let (l, t) = (sel.left.max(r.left), sel.top.max(r.top));
                let (rt, b) = (sel.right.min(r.right), sel.bottom.min(r.bottom));
                if rt > l && b > t {
                    let _ = BitBlt(ov.back_dc, l, t, rt - l, b - t, Some(ov.full_dc), l, t, SRCCOPY);
                }
                // One-pixel hairline just outside the selected pixels.
                let o = inflate(sel, 1);
                for edge in [
                    RECT { left: o.left, top: o.top, right: o.right, bottom: sel.top },
                    RECT { left: o.left, top: sel.bottom, right: o.right, bottom: o.bottom },
                    RECT { left: o.left, top: sel.top, right: sel.left, bottom: sel.bottom },
                    RECT { left: sel.right, top: sel.top, right: o.right, bottom: sel.bottom },
                ] {
                    let _ = FillRect(ov.back_dc, &edge, ov.brush);
                }
            }
            let _ = BitBlt(hdc, r.left, r.top, rw, rh, Some(ov.back_dc), r.left, r.top, SRCCOPY);
        }
        let _ = EndPaint(window, &ps);
    }
}

#[cfg(test)]
mod tests {
    use super::dim_into;

    #[test]
    fn dims_every_byte() {
        let src: Vec<u8> = (0..21).map(|i| i * 12).collect();
        let mut dst = vec![0; 21];
        dim_into(&src, &mut dst);
        assert!(src.iter().zip(&dst).all(|(s, d)| *d == s / 2));
    }
}
