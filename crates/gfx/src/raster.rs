//! The pixel loops. Everything takes a clip and works in whole pixels.

use crate::color::Color;
use crate::geom::PxRect;
use crate::hash::FxMap;
use crate::image::Bitmap;

const LOW: u32 = 0x00ff_00ff;

/// Both channels held in `x` (as `0x00XX00XX`), times `a` / 255.
#[inline(always)]
fn mul2(x: u32, a: u32) -> u32 {
    let t = x * a + 0x0080_0080;
    ((t + ((t >> 8) & LOW)) >> 8) & LOW
}

/// A premultiplied pixel times `a` / 255.
#[inline(always)]
pub fn scale(p: u32, a: u32) -> u32 {
    mul2(p & LOW, a) | mul2((p >> 8) & LOW, a) << 8
}

/// Premultiplied `src` on top of `dst`.
#[inline(always)]
pub fn over(dst: u32, src: u32) -> u32 {
    src + scale(dst, 255 - (src >> 24))
}

#[inline]
fn blend_row(row: &mut [u32], src: u32) {
    match src >> 24 {
        255 => row.fill(src),
        0 => {}
        a => {
            let ia = 255 - a;
            for p in row {
                *p = src + scale(*p, ia);
            }
        }
    }
}

/// How much of each pixel a quarter circle covers, per radius. The table is `n` by `n` with the
/// centre of the circle at its bottom right.
#[derive(Default)]
pub struct CornerTables(FxMap<u32, Box<[u8]>>);

impl CornerTables {
    fn key(radius: f32) -> (u32, usize) {
        let q = (radius.max(0.0) * 4.0).round() as u32;
        (q, (q as f32 / 4.0).ceil() as usize)
    }
    fn get(&mut self, radius: f32) -> (&[u8], usize) {
        let (q, n) = Self::key(radius);
        let t = self.0.entry(q).or_insert_with(|| {
            let r = q as f32 / 4.0;
            let mut v = vec![0u8; n * n];
            for y in 0..n {
                for x in 0..n {
                    let (dx, dy) = (r - (x as f32 + 0.5), r - (y as f32 + 0.5));
                    // Pixels past the centre line (when the radius isn't whole) are inside.
                    let d = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt();
                    v[y * n + x] = ((r - d + 0.5).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                }
            }
            v.into()
        });
        (t, n)
    }
}

/// Which corners a rounded shape actually rounds.
pub const TL: u8 = 1;
pub const TR: u8 = 2;
pub const BR: u8 = 4;
pub const BL: u8 = 8;
pub const ALL: u8 = 15;

/// Pixels being painted. `area` says which part of the window `px` holds.
pub struct Target<'a> {
    pub px: &'a mut [u32],
    pub stride: usize,
    pub area: PxRect,
}

impl Target<'_> {
    #[inline]
    fn row(&mut self, y: i32, l: i32, r: i32) -> &mut [u32] {
        let at = (y - self.area.t) as usize * self.stride + (l - self.area.l) as usize;
        &mut self.px[at..at + (r - l) as usize]
    }

    pub fn fill(&mut self, clip: PxRect, r: PxRect, c: Color) {
        let v = r.and(clip).and(self.area);
        if v.is_empty() {
            return;
        }
        let src = c.premul();
        for y in v.t..v.b {
            blend_row(self.row(y, v.l, v.r), src);
        }
    }

    /// A rounded rectangle, shaded from `top` to `bottom` when they differ.
    #[allow(clippy::too_many_arguments)]
    pub fn round(&mut self, clip: PxRect, r: PxRect, radius: f32, corners: u8, top: Color, bottom: Color, tabs: &mut CornerTables) {
        let v = r.and(clip).and(self.area);
        if v.is_empty() {
            return;
        }
        let radius = radius.min(r.w().min(r.h()) as f32 * 0.5);
        let (tab, n) = tabs.get(radius);
        let ni = n as i32;
        let flat = top.premul();
        for y in v.t..v.b {
            let src = if top == bottom { flat } else { top.mix(bottom, (y - r.t) as f32 / (r.h() - 1).max(1) as f32).premul() };
            let (ty, by) = (y - r.t, r.b - 1 - y);
            let (row, left, right) = if ty < ni {
                (ty, corners & TL != 0, corners & TR != 0)
            } else if by < ni {
                (by, corners & BL != 0, corners & BR != 0)
            } else {
                (0, false, false)
            };
            let (mut l, mut e) = (v.l, v.r);
            if left {
                let end = (r.l + ni).min(v.r);
                let line = &tab[row as usize * n..][..n];
                for x in l..end {
                    let cov = line[(x - r.l) as usize] as u32;
                    if cov != 0 {
                        let p = &mut self.row(y, x, x + 1)[0];
                        *p = over(*p, scale(src, cov));
                    }
                }
                l = l.max(end);
            }
            if right {
                let start = (r.r - ni).max(l);
                let line = &tab[row as usize * n..][..n];
                for x in start..e {
                    let cov = line[(r.r - 1 - x) as usize] as u32;
                    if cov != 0 {
                        let p = &mut self.row(y, x, x + 1)[0];
                        *p = over(*p, scale(src, cov));
                    }
                }
                e = e.min(start);
            }
            if e > l {
                blend_row(self.row(y, l, e), src);
            }
        }
    }

    /// The outline of a rounded rectangle, drawn just inside its edge.
    pub fn stroke(&mut self, clip: PxRect, r: PxRect, radius: f32, width: i32, corners: u8, c: Color, tabs: &mut CornerTables) {
        let v = r.and(clip).and(self.area);
        if v.is_empty() || width <= 0 {
            return;
        }
        // Opposite edges meet. Paint their overlap only once.
        if width.saturating_mul(2) >= r.w().min(r.h()) {
            return self.round(clip, r, radius, corners, c, c, tabs);
        }
        let radius = radius.min(r.w().min(r.h()) as f32 * 0.5);
        let n = CornerTables::key(radius).1 as i32;
        let src = c.premul();
        let w = width;
        // Straight parts first. Corners that aren't rounded keep their full square.
        let pad = |corner: u8| if corners & corner != 0 { n } else { 0 };
        let mut bar = |b: PxRect| {
            let b = b.and(v);
            for y in b.t..b.b.max(b.t) {
                if b.r > b.l {
                    blend_row(self.row(y, b.l, b.r), src);
                }
            }
        };
        bar(PxRect::new(r.l + pad(TL), r.t, r.r - pad(TR), r.t + w));
        bar(PxRect::new(r.l + pad(BL), r.b - w, r.r - pad(BR), r.b));
        bar(PxRect::new(r.l, r.t + pad(TL).max(w), r.l + w, r.b - pad(BL).max(w)));
        bar(PxRect::new(r.r - w, r.t + pad(TR).max(w), r.r, r.b - pad(BR).max(w)));
        if n == 0 {
            return;
        }
        // Each corner is the outer quarter circle less the inner one.
        let inner = tabs.get((radius - w as f32).max(0.0));
        let (inner, m) = (inner.0.to_vec(), inner.1 as i32);
        let (outer, _) = tabs.get(radius);
        for (corner, x0, y0, fx, fy) in [(TL, r.l, r.t, false, false), (TR, r.r - n, r.t, true, false), (BL, r.l, r.b - n, false, true), (BR, r.r - n, r.b - n, true, true)] {
            if corners & corner == 0 {
                continue;
            }
            let b = PxRect::new(x0, y0, x0 + n, y0 + n).and(v);
            for y in b.t..b.b.max(b.t) {
                for x in b.l..b.r.max(b.l) {
                    let cx = if fx { x0 + n - 1 - x } else { x - x0 };
                    let cy = if fy { y0 + n - 1 - y } else { y - y0 };
                    let o = outer[(cy * n + cx) as usize] as i32;
                    let (ix, iy) = (cx - w, cy - w);
                    let i = if ix < 0 || iy < 0 {
                        0
                    } else if ix < m && iy < m {
                        inner[(iy * m + ix) as usize] as i32
                    } else {
                        255
                    };
                    let cov = (o - i).max(0) as u32;
                    if cov != 0 {
                        let p = &mut self.row(y, x, x + 1)[0];
                        *p = over(*p, scale(src, cov));
                    }
                }
            }
        }
    }

    /// A soft shadow around a rounded rectangle. Nothing is painted underneath `r` itself, so the
    /// caller must cover it with something opaque.
    pub fn shadow(&mut self, clip: PxRect, r: PxRect, radius: f32, blur: f32, dy: i32, c: Color) {
        let s = PxRect::new(r.l, r.t + dy, r.r, r.b + dy);
        let v = s.grow(blur.ceil() as i32).and(clip).and(self.area);
        if v.is_empty() || blur <= 0.0 {
            return;
        }
        let src = c.premul();
        let (hw, hh) = (s.w() as f32 * 0.5, s.h() as f32 * 0.5);
        let (cx, cy) = (s.l as f32 + hw, s.t as f32 + hh);
        // The falloff is wider than the corner, so the corner of the shadow is rounder too.
        let rad = (radius + blur * 0.5).min(hw).min(hh);
        for y in v.t..v.b {
            let qy = (y as f32 + 0.5 - cy).abs() - (hh - rad);
            for x in v.l..v.r {
                if y >= r.t && y < r.b && x >= r.l + radius as i32 && x < r.r - radius as i32 {
                    continue;
                }
                let qx = (x as f32 + 0.5 - cx).abs() - (hw - rad);
                let d = if qx > 0.0 && qy > 0.0 { (qx * qx + qy * qy).sqrt() } else { qx.max(qy) } - rad;
                // 1 well inside the edge, 0 at `blur` pixels outside it, eased at both ends.
                let t = ((blur - d) / (2.0 * blur)).clamp(0.0, 1.0);
                let k = t * t * (3.0 - 2.0 * t);
                let cov = (k * 255.0 + 0.5) as u32;
                if cov != 0 {
                    let p = &mut self.row(y, x, x + 1)[0];
                    *p = over(*p, scale(src, cov));
                }
            }
        }
    }

    /// One glyph or icon: coverage values tinted with a colour. `lut` turns coverage into opacity.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn mask(&mut self, clip: PxRect, x: i32, y: i32, w: i32, h: i32, data: &[u8], src: u32, lut: &[u8; 256]) {
        let v = PxRect::new(x, y, x + w, y + h).and(clip).and(self.area);
        if v.is_empty() {
            return;
        }
        for py in v.t..v.b {
            let from = (py - y) as usize * w as usize;
            let cov = &data[from + (v.l - x) as usize..from + (v.r - x) as usize];
            for (p, &c) in self.row(py, v.l, v.r).iter_mut().zip(cov) {
                if c != 0 {
                    match lut[c as usize] as u32 {
                        0 => {}
                        255 => *p = src,
                        a => *p = scale(src, a) + scale(*p, 255 - a),
                    }
                }
            }
        }
    }

    /// A picture stretched over `r`, with rounded corners and an opacity from 0 to 255.
    pub fn image(&mut self, clip: PxRect, r: PxRect, img: &Bitmap, radius: f32, opacity: u32, tabs: &mut CornerTables) {
        let v = r.and(clip).and(self.area);
        if v.is_empty() || opacity == 0 || img.w == 0 || img.h == 0 {
            return;
        }
        let radius = radius.min(r.w().min(r.h()) as f32 * 0.5);
        let (tab, n) = tabs.get(radius);
        let same = img.w as i32 == r.w() && img.h as i32 == r.h();
        let (iw, ih) = (img.w as usize, img.h as usize);
        // 16.16 fixed point, sampling at pixel centres.
        let sx = ((img.w as u64) << 16) / r.w() as u64;
        let sy = ((img.h as u64) << 16) / r.h() as u64;
        for y in v.t..v.b {
            let (ty, by) = ((y - r.t) as usize, (r.b - 1 - y) as usize);
            let edge = if ty < n { Some(ty) } else if by < n { Some(by) } else { None };
            let fy = (((y - r.t) as u64 * sy + sy / 2).saturating_sub(0x8000)) as usize;
            let (y0, wy) = ((fy >> 16).min(ih - 1), (fy >> 8 & 255) as u32);
            let y1 = (y0 + 1).min(ih - 1);
            let row = self.row(y, v.l, v.r);
            for (i, p) in row.iter_mut().enumerate() {
                let dx = (v.l - r.l) as usize + i;
                let mut s = if same {
                    img.px[ty * iw + dx]
                } else {
                    let fx = ((dx as u64 * sx + sx / 2).saturating_sub(0x8000)) as usize;
                    let (x0, wx) = ((fx >> 16).min(iw - 1), (fx >> 8 & 255) as u32);
                    let x1 = (x0 + 1).min(iw - 1);
                    let a = lerp(img.px[y0 * iw + x0], img.px[y0 * iw + x1], wx);
                    let b = lerp(img.px[y1 * iw + x0], img.px[y1 * iw + x1], wx);
                    lerp(a, b, wy)
                };
                if let Some(e) = edge {
                    let back = r.w() as usize - 1 - dx;
                    let cx = dx.min(back);
                    if cx < n {
                        s = scale(s, tab[e * n + cx] as u32);
                    }
                }
                if opacity < 255 {
                    s = scale(s, opacity);
                }
                *p = over(*p, s);
            }
        }
    }
}

/// Between two premultiplied pixels, `t` from 0 to 255.
#[inline(always)]
fn lerp(a: u32, b: u32, t: u32) -> u32 {
    if t == 0 || a == b {
        return a;
    }
    scale(a, 255 - t) + scale(b, t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canvas(w: i32, h: i32, f: impl FnOnce(&mut Target, PxRect, &mut CornerTables)) -> Vec<u32> {
        let mut px = vec![0xff00_0000; (w * h) as usize];
        let area = PxRect::new(0, 0, w, h);
        f(&mut Target { px: &mut px, stride: w as usize, area }, area, &mut CornerTables::default());
        px
    }

    #[test]
    fn blending_is_exact_at_the_ends() {
        assert_eq!(over(0xff12_3456, 0), 0xff12_3456);
        assert_eq!(over(0xff12_3456, 0xffab_cdef), 0xffab_cdef);
        assert_eq!(scale(0xffff_ffff, 255), 0xffff_ffff);
        assert_eq!(scale(0xffff_ffff, 0), 0);
    }

    #[test]
    fn blending_never_overflows_a_channel() {
        for a in 0..=255u32 {
            for v in [0u32, 1, 127, 128, 254, 255] {
                let s = Color(a << 24 | v << 16 | v << 8 | v).premul();
                let d = over(0xffff_ffff, s);
                assert_eq!(d >> 24, 255, "alpha {a} value {v}");
            }
        }
    }

    #[test]
    fn rounded_rect_is_symmetric() {
        let (w, h) = (23, 17);
        let px = canvas(w, h, |t, clip, tabs| t.round(clip, PxRect::new(0, 0, w, h), 6.0, ALL, Color::WHITE, Color::WHITE, tabs));
        for y in 0..h {
            for x in 0..w {
                let p = px[(y * w + x) as usize];
                assert_eq!(p, px[(y * w + w - 1 - x) as usize]);
                assert_eq!(p, px[((h - 1 - y) * w + x) as usize]);
            }
        }
        assert_eq!(px[0], 0xff00_0000, "the very corner stays empty");
        assert_eq!(px[(8 * w + 11) as usize], 0xffff_ffff);
    }

    #[test]
    fn thin_stroke_blends_once() {
        let c = Color(0x80ff_ffff);
        let px = canvas(3, 1, |t, clip, tabs| t.stroke(clip, clip, 0.0, 1, ALL, c, tabs));
        assert_eq!(px, vec![over(0xff00_0000, c.premul()); 3]);
    }

    #[test]
    fn stroke_leaves_the_middle_alone() {
        let (w, h) = (20, 20);
        let px = canvas(w, h, |t, clip, tabs| t.stroke(clip, PxRect::new(0, 0, w, h), 5.0, 1, ALL, Color::WHITE, tabs));
        assert_eq!(px[(10 * w + 10) as usize], 0xff00_0000);
        assert_eq!(px[10], 0xffff_ffff);
        assert_eq!(px[(10 * w) as usize], 0xffff_ffff);
    }

    #[test]
    fn painting_in_pieces_matches_painting_at_once() {
        let (w, h) = (64, 48);
        let draw = |t: &mut Target, clip: PxRect, tabs: &mut CornerTables| {
            t.shadow(clip, PxRect::new(12, 10, 50, 34), 6.0, 8.0, 3, Color::WHITE.a(0.5));
            t.round(clip, PxRect::new(12, 10, 50, 34), 6.0, ALL, Color::hex(0x3366ff), Color::hex(0xff6633), tabs);
            t.stroke(clip, PxRect::new(12, 10, 50, 34), 6.0, 2, TL | BR, Color::WHITE.a(0.4), tabs);
        };
        let whole = canvas(w, h, |t, c, tabs| draw(t, c, tabs));
        let tiles = canvas(w, h, |t, _, tabs| {
            for y in (0..h).step_by(7) {
                for x in (0..w).step_by(9) {
                    draw(t, PxRect::new(x, y, x + 9, y + 7), tabs);
                }
            }
        });
        assert!(whole == tiles);
    }
}
