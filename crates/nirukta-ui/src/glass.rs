//! Smoked glass: a blurred, tinted copy of the screen under the popup, cut into
//! rounded shapes and composed under the scene content. Pixels are 0xAARRGGBB,
//! premultiplied, top-down rows.

use std::time::Instant;

use slint::platform::software_renderer::PremultipliedRgbaColor;

/// Box-blur radius at the reduced resolution, and the reduction factor.
const BLUR_RADIUS: usize = 4;
const FACTOR: usize = 4;
const BLUR_PASSES: usize = 3;

/// A glass shape in window pixels: a rounded rectangle limited to `clip`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Shape {
    /// x0, y0, x1, y1
    pub rect: (i32, i32, i32, i32),
    pub radius: f32,
    pub clip: (i32, i32, i32, i32),
}

impl Shape {
    /// The visible part of the shape.
    pub fn visible(&self) -> Option<(i32, i32, i32, i32)> {
        let r = (self.rect.0.max(self.clip.0), self.rect.1.max(self.clip.1), self.rect.2.min(self.clip.2), self.rect.3.min(self.clip.3));
        (r.2 > r.0 && r.3 > r.1).then_some(r)
    }
}

/// Union of two optional boxes.
pub fn union(a: Option<(i32, i32, i32, i32)>, b: Option<(i32, i32, i32, i32)>) -> Option<(i32, i32, i32, i32)> {
    match (a, b) {
        (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3))),
        (a, b) => a.or(b),
    }
}

/// Blurs `cap` (w x h), mixes `tint` over it with `alpha` and stores the opaque result in `out`.
/// Returns the milliseconds spent.
pub fn build_glass(cap: &[u32], w: usize, h: usize, tint: (u8, u8, u8), alpha: f32, out: &mut [u32]) -> f64 {
    let t0 = Instant::now();
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 8);
    let (dw, dh) = (w / FACTOR, h / FACTOR);
    if dw < 2 || dh < 2 {
        out.fill(0xff00_0000 | (tint.0 as u32) << 16 | (tint.1 as u32) << 8 | tint.2 as u32);
        return t0.elapsed().as_secs_f64() * 1000.0;
    }
    let mut a: Vec<[f32; 3]> = vec![[0.0; 3]; dw * dh];
    let rows_per = dh.div_ceil(threads);
    std::thread::scope(|sc| {
        for (ci, chunk) in a.chunks_mut(rows_per * dw).enumerate() {
            sc.spawn(move || {
                for (ry, row) in chunk.chunks_mut(dw).enumerate() {
                    let y = ci * rows_per + ry;
                    for (x, o) in row.iter_mut().enumerate() {
                        let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
                        for yy in 0..FACTOR {
                            let s = (y * FACTOR + yy) * w + x * FACTOR;
                            for &p in &cap[s..s + FACTOR] {
                                r += (p >> 16) & 255;
                                g += (p >> 8) & 255;
                                b += p & 255;
                            }
                        }
                        let n = (FACTOR * FACTOR) as f32;
                        *o = [r as f32 / n, g as f32 / n, b as f32 / n];
                    }
                }
            });
        }
    });
    let mut tmp = a.clone();
    for _ in 0..BLUR_PASSES {
        box_pass(&a, &mut tmp, dw, dh, BLUR_RADIUS, true);
        box_pass(&tmp, &mut a, dw, dh, BLUR_RADIUS, false);
    }
    let alpha = alpha.clamp(0.0, 1.0);
    let (tr, tg, tb) = (tint.0 as f32 * alpha, tint.1 as f32 * alpha, tint.2 as f32 * alpha);
    let k = 1.0 - alpha;
    let xs: Vec<(usize, usize, f32)> = (0..w)
        .map(|x| {
            let f = ((x as f32 + 0.5) / FACTOR as f32 - 0.5).clamp(0.0, (dw - 1) as f32);
            let i = f.floor() as usize;
            (i, (i + 1).min(dw - 1), f - i as f32)
        })
        .collect();
    let orows = h.div_ceil(threads);
    let (a, xs) = (&a, &xs);
    std::thread::scope(|sc| {
        for (ci, chunk) in out.chunks_mut(orows * w).enumerate() {
            sc.spawn(move || {
                let mut rowv: Vec<[f32; 3]> = vec![[0.0; 3]; dw];
                for (ry, orow) in chunk.chunks_mut(w).enumerate() {
                    let y = ci * orows + ry;
                    let f = ((y as f32 + 0.5) / FACTOR as f32 - 0.5).clamp(0.0, (dh - 1) as f32);
                    let i = f.floor() as usize;
                    let j = (i + 1).min(dh - 1);
                    let wy = f - i as f32;
                    for x in 0..dw {
                        let (p, q) = (a[i * dw + x], a[j * dw + x]);
                        rowv[x] = [p[0] + (q[0] - p[0]) * wy, p[1] + (q[1] - p[1]) * wy, p[2] + (q[2] - p[2]) * wy];
                    }
                    for (x, o) in orow.iter_mut().enumerate() {
                        let (i0, i1, wx) = xs[x];
                        let (p, q) = (rowv[i0], rowv[i1]);
                        let r = (p[0] + (q[0] - p[0]) * wx) * k + tr;
                        let g = (p[1] + (q[1] - p[1]) * wx) * k + tg;
                        let b = (p[2] + (q[2] - p[2]) * wx) * k + tb;
                        *o = 0xff00_0000 | (r as u32) << 16 | (g as u32) << 8 | b as u32;
                    }
                }
            });
        }
    });
    t0.elapsed().as_secs_f64() * 1000.0
}

/// One box blur pass (radius r, edges clamped) along x or y.
fn box_pass(src: &[[f32; 3]], dst: &mut [[f32; 3]], w: usize, h: usize, r: usize, horizontal: bool) {
    let (n, lines) = if horizontal { (w, h) } else { (h, w) };
    let idx = |line: usize, i: usize| if horizontal { line * w + i } else { i * w + line };
    let inv = 1.0 / (2 * r + 1) as f32;
    for line in 0..lines {
        let mut s = [0.0f32; 3];
        for k in 0..=2 * r {
            let i = k.saturating_sub(r).min(n - 1);
            let p = src[idx(line, i)];
            for c in 0..3 {
                s[c] += p[c];
            }
        }
        for i in 0..n {
            dst[idx(line, i)] = [s[0] * inv, s[1] * inv, s[2] * inv];
            let add = (i + r + 1).min(n - 1);
            let rem = i.saturating_sub(r);
            let (pa, pr) = (src[idx(line, add)], src[idx(line, rem)]);
            for c in 0..3 {
                s[c] += pa[c] - pr[c];
            }
        }
    }
}

#[inline]
fn lerp_px(d: u32, s: u32, c: u32) -> u32 {
    let ic = 255 - c;
    let mix = |sh: u32| -> u32 { ((((d >> sh) & 255) * ic + ((s >> sh) & 255) * c + 127) / 255).min(255) };
    mix(24) << 24 | mix(16) << 16 | mix(8) << 8 | mix(0)
}

/// Composes the dirty box `r` of `dib` (w x h): transparent, then every shape cut from the glass
/// cache `bg` (anti-aliased rounded corners, z order = slice order), then the scene content over it.
pub fn compose(dib: &mut [u32], bg: &[u32], scene: &[PremultipliedRgbaColor], w: i32, h: i32, shapes: &[Shape], r: (i32, i32, i32, i32)) {
    let (x0, x1) = (r.0.clamp(0, w), r.2.clamp(0, w));
    let (y0, y1) = (r.1.clamp(0, h), r.3.clamp(0, h));
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    for y in y0..y1 {
        let ro = (y * w) as usize;
        let row = &mut dib[ro..ro + w as usize];
        row[x0 as usize..x1 as usize].fill(0);
        let bgrow = &bg[ro..ro + w as usize];
        for s in shapes {
            let (sx, sy, ex, ey) = s.rect;
            let Some((vx0, vy0, vx1, vy1)) = s.visible() else { continue };
            if y < vy0 || y >= vy1 {
                continue;
            }
            let a = vx0.max(x0);
            let b = vx1.min(x1);
            if b <= a {
                continue;
            }
            let rad = s.radius;
            let fy = y as f32 + 0.5;
            let dy = if fy < sy as f32 + rad {
                sy as f32 + rad - fy
            } else if fy > ey as f32 - rad {
                fy - (ey as f32 - rad)
            } else {
                0.0
            };
            if dy <= 0.0 {
                row[a as usize..b as usize].copy_from_slice(&bgrow[a as usize..b as usize]);
                continue;
            }
            let xl = (sx as f32 + rad).ceil() as i32;
            let xr = (ex as f32 - rad).floor() as i32;
            let (ma, mb) = (a.max(xl), b.min(xr));
            if mb > ma {
                row[ma as usize..mb as usize].copy_from_slice(&bgrow[ma as usize..mb as usize]);
            }
            for x in (a..b).filter(|&x| x < xl || x >= xr) {
                let fx = x as f32 + 0.5;
                let dx = if fx < sx as f32 + rad {
                    sx as f32 + rad - fx
                } else if fx > ex as f32 - rad {
                    fx - (ex as f32 - rad)
                } else {
                    0.0
                };
                let c = (rad + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
                if c >= 1.0 {
                    row[x as usize] = bgrow[x as usize];
                } else if c > 0.0 {
                    row[x as usize] = lerp_px(row[x as usize], bgrow[x as usize], (c * 255.0) as u32);
                }
            }
        }
        let src = &scene[ro..ro + w as usize];
        for x in x0 as usize..x1 as usize {
            let s = src[x];
            if s.alpha == 0 {
                continue;
            }
            let d = row[x];
            let ia = 255 - s.alpha as u32;
            let ch = |sv: u8, dv: u32| -> u32 { (sv as u32 + (dv * ia + 127) / 255).min(255) };
            row[x] = ch(s.alpha, d >> 24) << 24 | ch(s.red, (d >> 16) & 255) << 16 | ch(s.green, (d >> 8) & 255) << 8 | ch(s.blue, d & 255);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uniform_screen_gives_the_tint_mix() {
        let (w, h) = (64, 48);
        let cap = vec![0xff00_c800u32; w * h];
        let mut out = vec![0u32; w * h];
        build_glass(&cap, w, h, (8, 8, 8), 0.5, &mut out);
        let p = out[20 * w + 20];
        assert_eq!(p >> 24, 255);
        let g = (p >> 8) & 255;
        assert!((g as i32 - 104).abs() <= 1, "green {g}");
        assert!(((p >> 16) & 255) <= 5);
    }

    #[test]
    fn blur_removes_edges() {
        let (w, h) = (96, 64);
        let cap: Vec<u32> = (0..w * h).map(|i| if (i % w) % 2 == 0 { 0xffff_ffff } else { 0xff00_0000 }).collect();
        let mut out = vec![0u32; w * h];
        build_glass(&cap, w, h, (0, 0, 0), 0.0, &mut out);
        let lum = |x: usize| (out[30 * w + x] & 255) as i32;
        assert!((lum(40) - lum(41)).abs() < 12);
    }

    #[test]
    fn compose_cuts_rounded_shapes_and_clips() {
        let (w, h) = (40, 40);
        let bg = vec![0xff10_2030u32; (w * h) as usize];
        let scene = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
        let mut dib = vec![0xdead_beefu32; (w * h) as usize];
        let shapes = [Shape { rect: (4, 4, 36, 36), radius: 8.0, clip: (0, 0, 40, 20) }];
        compose(&mut dib, &bg, &scene, w, h, &shapes, (0, 0, w, h));
        assert_eq!(dib[10 * 40 + 20], 0xff10_2030, "inside");
        assert_eq!(dib[2 * 40 + 20], 0, "outside is transparent");
        assert_eq!(dib[30 * 40 + 20], 0, "clipped away");
        assert_eq!(dib[4 * 40 + 4], 0, "square corner is cut");
        // a fractional radius leaves one column between the arc and the straight part: it must be filled
        let shapes = [Shape { rect: (0, 0, 40, 40), radius: 5.5, clip: (0, 0, 40, 40) }];
        compose(&mut dib, &bg, &scene, w, h, &shapes, (0, 0, w, h));
        for y in 0..6 {
            assert_eq!(dib[y * 40 + 5], 0xff10_2030, "column 5 row {y}");
        }
    }

    #[test]
    fn scene_content_goes_over_the_glass() {
        let (w, h) = (8, 8);
        let bg = vec![0xff00_0000u32; 64];
        let mut scene = vec![PremultipliedRgbaColor::default(); 64];
        scene[9] = PremultipliedRgbaColor { red: 100, green: 100, blue: 100, alpha: 255 };
        let mut dib = vec![0u32; 64];
        compose(&mut dib, &bg, &scene, w, h, &[Shape { rect: (0, 0, 8, 8), radius: 0.0, clip: (0, 0, 8, 8) }], (0, 0, 8, 8));
        assert_eq!(dib[9], 0xff64_6464);
        assert_eq!(dib[10], 0xff00_0000);
    }
}
