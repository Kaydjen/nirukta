//! Screen capture: a frozen BGRA picture of one monitor in physical pixels.
//! The same buffer feeds the selection overlay, the PNG sent to the engine and
//! (later) the blurred popup background.

use nirukta_core::platform::{PlatformError, PlatformResult, Rect, ScreenSnapshot};
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GetDC, GetMonitorInfoW, HGDIOBJ, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

pub(crate) fn err(e: impl std::fmt::Display) -> PlatformError {
    PlatformError(e.to_string())
}

/// A picture of the screen area `screen_rect()` (physical pixels, virtual-screen
/// coordinates), stored as top-down BGRA with opaque alpha. Crop rectangles are
/// relative to the picture's top-left corner.
#[derive(Clone)]
pub struct WinSnapshot {
    rect: Rect,
    bgra: Vec<u8>,
}

impl WinSnapshot {
    /// Wraps an existing buffer (`w * h * 4` bytes, top-down BGRA) whose top-left
    /// corner sits at screen position `origin`.
    pub fn from_bgra(origin: (i32, i32), w: u32, h: u32, bgra: Vec<u8>) -> PlatformResult<WinSnapshot> {
        if bgra.len() != w as usize * h as usize * 4 {
            return Err(err("snapshot buffer does not match its size"));
        }
        Ok(WinSnapshot { rect: Rect { x: origin.0, y: origin.1, w, h }, bgra })
    }

    /// The whole monitor under the mouse cursor.
    pub fn capture_cursor_monitor() -> PlatformResult<WinSnapshot> {
        let mut p = POINT::default();
        // SAFETY: plain query into a local.
        unsafe { GetCursorPos(&mut p) }.map_err(err)?;
        Self::capture_monitor_at(p.x, p.y)
    }

    /// The whole monitor containing the screen point `(x, y)` (nearest one when outside).
    pub fn capture_monitor_at(x: i32, y: i32) -> PlatformResult<WinSnapshot> {
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        // SAFETY: `info` is initialized with its size.
        let ok = unsafe { GetMonitorInfoW(MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST), &mut info) };
        if !ok.as_bool() {
            return Err(err("cannot query the monitor"));
        }
        let r = info.rcMonitor;
        Self::capture_rect(Rect { x: r.left, y: r.top, w: (r.right - r.left) as u32, h: (r.bottom - r.top) as u32 })
    }

    /// Any screen rectangle (physical pixels).
    pub fn capture_rect(rect: Rect) -> PlatformResult<WinSnapshot> {
        let (w, h) = (rect.w as i32, rect.h as i32);
        if w <= 0 || h <= 0 {
            return Err(err("empty capture area"));
        }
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
        // SAFETY: every GDI object created here is released before returning; the DIB
        // section memory is read only while its bitmap is alive and has exactly w*h*4 bytes.
        unsafe {
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0);
            let result = match bmp {
                Ok(bmp) if !bits.is_null() => {
                    let old = SelectObject(mem, HGDIOBJ(bmp.0));
                    let blit = BitBlt(mem, 0, 0, w, h, Some(screen), rect.x, rect.y, SRCCOPY | CAPTUREBLT);
                    let out = blit.map_err(err).map(|()| {
                        let mut buf = std::slice::from_raw_parts(bits as *const u8, w as usize * h as usize * 4).to_vec();
                        for px in buf.as_chunks_mut::<4>().0 {
                            px[3] = 255;
                        }
                        buf
                    });
                    SelectObject(mem, old);
                    let _ = DeleteObject(HGDIOBJ(bmp.0));
                    out
                }
                Ok(bmp) => {
                    let _ = DeleteObject(HGDIOBJ(bmp.0));
                    Err(err("the capture bitmap has no memory"))
                }
                Err(e) => Err(err(e)),
            };
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            result.map(|bgra| WinSnapshot { rect, bgra })
        }
    }

    /// Where the picture sits on the virtual screen.
    pub fn screen_rect(&self) -> Rect {
        self.rect
    }

    /// Top-down BGRA pixels, `size().0 * 4` bytes per row, alpha 255.
    pub fn bgra(&self) -> &[u8] {
        &self.bgra
    }

    fn check(&self, r: Rect) -> PlatformResult<()> {
        let fits = r.x >= 0
            && r.y >= 0
            && r.w > 0
            && r.h > 0
            && i64::from(r.x) + i64::from(r.w) <= i64::from(self.rect.w)
            && i64::from(r.y) + i64::from(r.h) <= i64::from(self.rect.h);
        if fits { Ok(()) } else { Err(err(format!("crop {r:?} is outside the {}x{} snapshot", self.rect.w, self.rect.h))) }
    }

    /// Crops `rect` (relative to the snapshot) as top-down BGRA, alpha 255.
    pub fn crop_bgra(&self, rect: Rect) -> PlatformResult<Vec<u8>> {
        self.check(rect)?;
        let stride = self.rect.w as usize * 4;
        let row = rect.w as usize * 4;
        let mut out = Vec::with_capacity(row * rect.h as usize);
        for y in rect.y as usize..(rect.y as usize + rect.h as usize) {
            let start = y * stride + rect.x as usize * 4;
            out.extend_from_slice(&self.bgra[start..start + row]);
        }
        Ok(out)
    }
}

impl ScreenSnapshot for WinSnapshot {
    fn size(&self) -> (u32, u32) {
        (self.rect.w, self.rect.h)
    }

    /// `rect` is relative to the snapshot. RGB; a region whose longest side is over
    /// `MAX_SIDE` is shrunk to fit, and shrunk again while the PNG stays over `MAX_PNG_BYTES`
    /// (the services refuse big images and charge for their size). The encoder is
    /// deterministic, so equal pixels give equal bytes.
    fn crop_png(&self, rect: Rect) -> PlatformResult<Vec<u8>> {
        let bgra = self.crop_bgra(rect)?;
        let mut rgb = Vec::with_capacity(bgra.len() / 4 * 3);
        for p in bgra.as_chunks::<4>().0 {
            rgb.extend([p[2], p[1], p[0]]);
        }
        let (mut w, mut h) = (rect.w, rect.h);
        let longest = w.max(h);
        if longest > MAX_SIDE {
            let (nw, nh) = (scaled(w, MAX_SIDE, longest), scaled(h, MAX_SIDE, longest));
            rgb = box_downscale(&rgb, (w, h), (nw, nh));
            (w, h) = (nw, nh);
        }
        loop {
            let png = encode_rgb(&rgb, w, h)?;
            if png.len() <= MAX_PNG_BYTES || w.max(h) <= MIN_SIDE {
                return Ok(png);
            }
            let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
            rgb = box_downscale(&rgb, (w, h), (nw, nh));
            (w, h) = (nw, nh);
        }
    }
}

/// Longest side of a region image sent to the engine, px.
const MAX_SIDE: u32 = 2000;
/// An encoded region image is halved until it is not bigger than this.
const MAX_PNG_BYTES: usize = 3_000_000;
/// Halving stops here, whatever the size.
const MIN_SIDE: u32 = 64;

fn scaled(side: u32, to: u32, from: u32) -> u32 {
    ((u64::from(side) * u64::from(to) / u64::from(from)) as u32).max(1)
}

fn encode_rgb(rgb: &[u8], w: u32, h: u32) -> PlatformResult<Vec<u8>> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut writer = enc.write_header().map_err(err)?;
    writer.write_image_data(rgb).map_err(err)?;
    writer.finish().map_err(err)?;
    Ok(out)
}

/// Area average of RGB pixels: every new pixel is the mean of the source block it covers.
fn box_downscale(rgb: &[u8], (w, h): (u32, u32), (nw, nh): (u32, u32)) -> Vec<u8> {
    let (w, h, nw, nh) = (w as usize, h as usize, nw as usize, nh as usize);
    let mut out = Vec::with_capacity(nw * nh * 3);
    for y in 0..nh {
        let (y0, y1) = (y * h / nh, ((y + 1) * h / nh).max(y * h / nh + 1));
        for x in 0..nw {
            let (x0, x1) = (x * w / nw, ((x + 1) * w / nw).max(x * w / nw + 1));
            let mut sum = [0u32; 3];
            for sy in y0..y1 {
                for px in rgb[(sy * w + x0) * 3..(sy * w + x1) * 3].as_chunks::<3>().0 {
                    for c in 0..3 {
                        sum[c] += u32::from(px[c]);
                    }
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u32;
            out.extend(sum.map(|v| ((v + n / 2) / n) as u8));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> WinSnapshot {
        let (w, h) = (6u32, 4u32);
        let mut bgra = Vec::new();
        for y in 0..h {
            for x in 0..w {
                bgra.extend([x as u8, y as u8, 200, 255]);
            }
        }
        WinSnapshot::from_bgra((100, -50), w, h, bgra).unwrap()
    }

    #[test]
    fn crops_pixels() {
        let s = sample();
        let c = s.crop_bgra(Rect { x: 2, y: 1, w: 2, h: 2 }).unwrap();
        assert_eq!(c, vec![2, 1, 200, 255, 3, 1, 200, 255, 2, 2, 200, 255, 3, 2, 200, 255]);
        assert!(s.crop_bgra(Rect { x: 5, y: 0, w: 2, h: 1 }).is_err());
        assert!(s.crop_bgra(Rect { x: 0, y: 0, w: 0, h: 1 }).is_err());
        assert_eq!(s.screen_rect().x, 100);
    }

    #[test]
    fn png_round_trips() {
        let s = sample();
        let data = s.crop_png(Rect { x: 1, y: 1, w: 3, h: 2 }).unwrap();
        let mut reader = png::Decoder::new(std::io::Cursor::new(data)).read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (3, 2));
        assert_eq!(&buf[..3], &[200, 1, 1]);
    }

    fn noisy(w: u32, h: u32) -> WinSnapshot {
        let mut state = 0x9E37_79B9u32;
        let bgra = (0..w as usize * h as usize * 4)
            .map(|i| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                if i % 4 == 3 { 255 } else { (state >> 24) as u8 }
            })
            .collect();
        WinSnapshot::from_bgra((0, 0), w, h, bgra).unwrap()
    }

    fn png_size(data: &[u8]) -> (u32, u32) {
        let info = png::Decoder::new(std::io::Cursor::new(data)).read_info().unwrap();
        let i = info.info();
        (i.width, i.height)
    }

    #[test]
    fn a_big_noisy_region_is_shrunk_under_the_limits() {
        let s = noisy(3840, 2160);
        let data = s.crop_png(Rect { x: 0, y: 0, w: 3840, h: 2160 }).unwrap();
        let (w, h) = png_size(&data);
        assert!(w.max(h) <= 2000 && w >= 1000 && h >= 500, "{w}x{h}");
        assert!(data.len() < 3_000_000, "{} bytes", data.len());
    }

    #[test]
    fn a_small_region_keeps_its_size() {
        let s = noisy(600, 400);
        let data = s.crop_png(Rect { x: 100, y: 100, w: 400, h: 200 }).unwrap();
        assert_eq!(png_size(&data), (400, 200));
    }

    #[test]
    fn box_filter_averages_blocks() {
        let rgb = [0, 0, 0, 100, 100, 100, 200, 200, 200, 100, 100, 100];
        assert_eq!(box_downscale(&rgb, (2, 2), (1, 1)), vec![100, 100, 100]);
    }
}
