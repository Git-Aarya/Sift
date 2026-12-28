//! Vector icons. Shapes are written as SVG path data and drawn once per size into a bitmap.

use crate::color::Color;
use crate::image::Bitmap;
use crate::raster::{over, scale};

/// A flattened outline: closed loops of points.
#[derive(Clone, Default)]
pub struct Shape {
    loops: Vec<Vec<(f32, f32)>>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Paint {
    Flat(Color),
    /// Top colour, bottom colour, and the span of the icon's grid they stretch over.
    Vertical(Color, Color, f32, f32),
}

/// One coloured shape of an icon. Layers are painted in order.
#[derive(Clone)]
pub struct Layer {
    pub shape: Shape,
    pub paint: Paint,
}

impl Shape {
    /// Parses SVG path data: M L H V C S Q T A Z, absolute and relative. Anything malformed ends
    /// the path there, which shows up at once as a broken icon.
    pub fn svg(d: &str) -> Shape {
        let mut s = Shape::default();
        let mut nums = Tokens { s: d.as_bytes(), at: 0 };
        let (mut x, mut y, mut sx, mut sy) = (0f32, 0f32, 0f32, 0f32);
        let (mut px, mut py) = (0f32, 0f32); // the last control point, for S and T
        let mut last = b' ';
        let mut cmd = b' ';
        while let Some(c) = nums.command(cmd) {
            cmd = c;
            let rel = c.is_ascii_lowercase();
            let (ox, oy) = if rel { (x, y) } else { (0.0, 0.0) };
            let up = c.to_ascii_uppercase();
            macro_rules! n {
                () => {
                    match nums.number() {
                        Some(v) => v,
                        None => return s,
                    }
                };
            }
            match up {
                b'M' => {
                    (x, y) = (ox + n!(), oy + n!());
                    (sx, sy) = (x, y);
                    s.loops.push(vec![(x, y)]);
                    cmd = if rel { b'l' } else { b'L' };
                }
                b'L' => {
                    (x, y) = (ox + n!(), oy + n!());
                    s.point(x, y);
                }
                b'H' => {
                    x = ox + n!();
                    s.point(x, y);
                }
                b'V' => {
                    y = oy + n!();
                    s.point(x, y);
                }
                b'C' | b'S' => {
                    let (x1, y1) = if up == b'C' {
                        (ox + n!(), oy + n!())
                    } else if matches!(last, b'C' | b'S') {
                        (2.0 * x - px, 2.0 * y - py)
                    } else {
                        (x, y)
                    };
                    let (x2, y2) = (ox + n!(), oy + n!());
                    let (x3, y3) = (ox + n!(), oy + n!());
                    s.cubic((x, y), (x1, y1), (x2, y2), (x3, y3));
                    (px, py, x, y) = (x2, y2, x3, y3);
                }
                b'Q' | b'T' => {
                    let (x1, y1) = if up == b'Q' {
                        (ox + n!(), oy + n!())
                    } else if matches!(last, b'Q' | b'T') {
                        (2.0 * x - px, 2.0 * y - py)
                    } else {
                        (x, y)
                    };
                    let (x2, y2) = (ox + n!(), oy + n!());
                    let k = 2.0 / 3.0;
                    s.cubic((x, y), (x + (x1 - x) * k, y + (y1 - y) * k), (x2 + (x1 - x2) * k, y2 + (y1 - y2) * k), (x2, y2));
                    (px, py, x, y) = (x1, y1, x2, y2);
                }
                b'A' => {
                    let (rx, ry, rot, large, sweep) = (n!(), n!(), n!(), n!() != 0.0, n!() != 0.0);
                    let (x2, y2) = (ox + n!(), oy + n!());
                    s.arc((x, y), rx, ry, rot, large, sweep, (x2, y2));
                    (x, y) = (x2, y2);
                }
                b'Z' => {
                    (x, y) = (sx, sy);
                    // Drawing may go on from the start point without a new M.
                    s.loops.push(vec![(x, y)]);
                }
                _ => return s,
            }
            last = up;
        }
        s.loops.retain(|l| l.len() > 2);
        s
    }

    pub fn circle(cx: f32, cy: f32, r: f32) -> Shape {
        let n = 48;
        let pts = (0..n).map(|i| (i as f32 / n as f32 * std::f32::consts::TAU).sin_cos()).map(|(s, c)| (cx + r * c, cy + r * s)).collect();
        Shape { loops: vec![pts] }
    }

    /// A rounded rectangle.
    pub fn rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Shape {
        let r = r.min(w * 0.5).min(h * 0.5);
        let mut pts = Vec::with_capacity(32);
        for (cx, cy, a0) in [(x + w - r, y + r, 270f32), (x + w - r, y + h - r, 0.0), (x + r, y + h - r, 90.0), (x + r, y + r, 180.0)] {
            for i in 0..=8 {
                let (s, c) = (a0 + i as f32 * 11.25).to_radians().sin_cos();
                pts.push((cx + r * c, cy + r * s));
            }
        }
        Shape { loops: vec![pts] }
    }

    /// A line through the points, `w` wide with round ends and joins.
    pub fn line(pts: &[(f32, f32)], w: f32) -> Shape {
        let r = w * 0.5;
        let mut s = Shape::default();
        for &(x, y) in pts {
            s.loops.extend(Shape::circle(x, y, r).loops);
        }
        for p in pts.windows(2) {
            let ((x0, y0), (x1, y1)) = (p[0], p[1]);
            let len = ((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt().max(1e-6);
            let (nx, ny) = (-(y1 - y0) / len * r, (x1 - x0) / len * r);
            // Wound the same way as `circle`, so overlaps add up instead of cancelling.
            s.loops.push(vec![(x0 - nx, y0 - ny), (x1 - nx, y1 - ny), (x1 + nx, y1 + ny), (x0 + nx, y0 + ny)]);
        }
        s
    }

    pub fn and(mut self, o: Shape) -> Shape {
        self.loops.extend(o.loops);
        self
    }

    /// Cuts `o` out of this shape. It must lie entirely inside.
    pub fn less(mut self, o: Shape) -> Shape {
        let sign = |l: &[(f32, f32)]| area(l) > 0.0;
        let own = self.loops.first().map(|l| sign(l)).unwrap_or(true);
        for mut l in o.loops {
            if sign(&l) == own {
                l.reverse();
            }
            self.loops.push(l);
        }
        self
    }

    pub fn moved(mut self, dx: f32, dy: f32, k: f32) -> Shape {
        for p in self.loops.iter_mut().flatten() {
            *p = (p.0 * k + dx, p.1 * k + dy);
        }
        self
    }

    fn point(&mut self, x: f32, y: f32) {
        if let Some(l) = self.loops.last_mut() {
            l.push((x, y));
        }
    }

    fn cubic(&mut self, a: (f32, f32), b: (f32, f32), c: (f32, f32), d: (f32, f32)) {
        // Icons are at most a few hundred pixels across, so a fixed split is smooth enough.
        for i in 1..=16 {
            let t = i as f32 / 16.0;
            let u = 1.0 - t;
            let f = |a: f32, b: f32, c: f32, d: f32| u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d;
            self.point(f(a.0, b.0, c.0, d.0), f(a.1, b.1, c.1, d.1));
        }
    }

    /// An elliptical arc, following the conversion in the SVG specification (appendix B.2.4).
    #[allow(clippy::too_many_arguments)]
    fn arc(&mut self, a: (f32, f32), rx: f32, ry: f32, rot: f32, large: bool, sweep: bool, b: (f32, f32)) {
        let (mut rx, mut ry) = (rx.abs(), ry.abs());
        if rx < 1e-6 || ry < 1e-6 || a == b {
            return self.point(b.0, b.1);
        }
        let (sr, cr) = rot.to_radians().sin_cos();
        let (dx, dy) = ((a.0 - b.0) * 0.5, (a.1 - b.1) * 0.5);
        let (x1, y1) = (cr * dx + sr * dy, -sr * dx + cr * dy);
        let l = (x1 / rx).powi(2) + (y1 / ry).powi(2);
        if l > 1.0 {
            rx *= l.sqrt();
            ry *= l.sqrt();
        }
        let num = (rx * ry).powi(2) - (rx * y1).powi(2) - (ry * x1).powi(2);
        let den = (rx * y1).powi(2) + (ry * x1).powi(2);
        let k = (num / den).max(0.0).sqrt() * if large == sweep { -1.0 } else { 1.0 };
        let (cx1, cy1) = (k * rx * y1 / ry, -k * ry * x1 / rx);
        let (cx, cy) = (cr * cx1 - sr * cy1 + (a.0 + b.0) * 0.5, sr * cx1 + cr * cy1 + (a.1 + b.1) * 0.5);
        let start = ((y1 - cy1) / ry).atan2((x1 - cx1) / rx);
        let end = ((-y1 - cy1) / ry).atan2((-x1 - cx1) / rx);
        let mut sweep_by = end - start;
        if sweep && sweep_by < 0.0 {
            sweep_by += std::f32::consts::TAU;
        } else if !sweep && sweep_by > 0.0 {
            sweep_by -= std::f32::consts::TAU;
        }
        let n = ((sweep_by.abs() / 0.13).ceil() as i32).max(2);
        for i in 1..=n {
            let (s, c) = (start + sweep_by * i as f32 / n as f32).sin_cos();
            self.point(cr * rx * c - sr * ry * s + cx, sr * rx * c + cr * ry * s + cy);
        }
    }

    /// Coverage per pixel, with the shape scaled by `k`.
    fn coverage(&self, w: usize, h: usize, k: f32) -> Vec<u8> {
        // Each edge adds its signed area to the pixels it crosses; a running sum along the row
        // then gives how much of every pixel is inside. The spare cells take the overshoot.
        let mut acc = vec![0f32; w * h + 2];
        for l in &self.loops {
            for i in 0..l.len() {
                let (a, b) = (l[i], l[(i + 1) % l.len()]);
                edge(&mut acc, w, h, (a.0 * k, a.1 * k), (b.0 * k, b.1 * k));
            }
        }
        let mut out = vec![0u8; w * h];
        for y in 0..h {
            let mut sum = 0f32;
            for x in 0..w {
                sum += acc[y * w + x];
                out[y * w + x] = (sum.abs().min(1.0) * 255.0 + 0.5) as u8;
            }
        }
        out
    }
}

fn area(l: &[(f32, f32)]) -> f32 {
    (0..l.len()).map(|i| (l[i], l[(i + 1) % l.len()])).map(|(a, b)| a.0 * b.1 - b.0 * a.1).sum()
}

fn edge(acc: &mut [f32], w: usize, h: usize, a: (f32, f32), b: (f32, f32)) {
    if a.1 == b.1 {
        return;
    }
    let (dir, a, b) = if a.1 < b.1 { (1.0, a, b) } else { (-1.0, b, a) };
    let slope = (b.0 - a.0) / (b.1 - a.1);
    let max_x = w as f32;
    let mut x = a.0;
    if a.1 < 0.0 {
        x -= a.1 * slope;
    }
    for y in (a.1.max(0.0) as usize)..h.min(b.1.ceil().max(0.0) as usize) {
        let row = y * w;
        let dy = ((y + 1) as f32).min(b.1) - (y as f32).max(a.1);
        let next = x + slope * dy;
        let d = dy * dir;
        // Off either side, the edge still counts for the pixels to its right.
        let (x0, x1) = if x < next { (x, next) } else { (next, x) };
        let (x0, x1) = (x0.clamp(0.0, max_x), x1.clamp(0.0, max_x));
        let first = x0.floor();
        let i0 = first as usize;
        let last = x1.ceil();
        if i0 >= w {
            x = next;
            continue;
        }
        let mut put = |i: usize, v: f32| {
            // The final cell of a row spills into the next row, which would tint its first pixel.
            if i < w {
                acc[row + i] += v;
            }
        };
        if last as usize <= i0 + 1 {
            let mid = (x0 + x1) * 0.5 - first;
            put(i0, d * (1.0 - mid));
            put(i0 + 1, d * mid);
        } else {
            let s = 1.0 / (x1 - x0);
            let f0 = x0 - first;
            let a0 = 0.5 * s * (1.0 - f0) * (1.0 - f0);
            let f1 = x1 - last + 1.0;
            let am = 0.5 * s * f1 * f1;
            put(i0, d * a0);
            let i1 = last as usize;
            if i1 == i0 + 2 {
                put(i0 + 1, d * (1.0 - a0 - am));
            } else {
                let a1 = s * (1.5 - f0);
                put(i0 + 1, d * (a1 - a0));
                for i in i0 + 2..i1 - 1 {
                    put(i, d * s);
                }
                let a2 = a1 + (i1 - i0 - 3) as f32 * s;
                put(i1 - 1, d * (1.0 - a2 - am));
            }
            put(i1, d * am);
        }
        x = next;
    }
}

impl Bitmap {
    /// Paints an icon drawn on a `grid` by `grid` square at `size` by `size` pixels.
    pub fn icon(layers: &[Layer], grid: f32, size: u32) -> Bitmap {
        let n = size as usize;
        let k = size as f32 / grid;
        let mut px = vec![0u32; n * n].into_boxed_slice();
        for l in layers {
            let cov = l.shape.coverage(n, n, k);
            for y in 0..n {
                let src = match l.paint {
                    Paint::Flat(c) => c,
                    Paint::Vertical(a, b, from, to) => a.mix(b, ((y as f32 + 0.5) / k - from) / (to - from)),
                }
                .premul();
                for x in 0..n {
                    let c = cov[y * n + x] as u32;
                    if c != 0 {
                        let p = &mut px[y * n + x];
                        *p = over(*p, scale(src, c));
                    }
                }
            }
        }
        Bitmap::new(size, size, px)
    }
}

struct Tokens<'a> {
    s: &'a [u8],
    at: usize,
}

impl Tokens<'_> {
    fn skip(&mut self) {
        while self.at < self.s.len() && (self.s[self.at].is_ascii_whitespace() || self.s[self.at] == b',') {
            self.at += 1;
        }
    }
    /// The next command letter, or the current one again if more numbers follow.
    fn command(&mut self, current: u8) -> Option<u8> {
        self.skip();
        let c = *self.s.get(self.at)?;
        if c.is_ascii_alphabetic() {
            self.at += 1;
            return Some(c);
        }
        (current != b' ' && !matches!(current, b'z' | b'Z')).then_some(current)
    }
    fn number(&mut self) -> Option<f32> {
        self.skip();
        let from = self.at;
        let mut dot = false;
        while let Some(&c) = self.s.get(self.at) {
            match c {
                b'0'..=b'9' => {}
                b'-' | b'+' if self.at == from => {}
                b'.' if !dot => dot = true,
                _ => break,
            }
            self.at += 1;
        }
        std::str::from_utf8(&self.s[from..self.at]).ok()?.parse().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filled(s: &Shape, n: usize) -> f32 {
        s.coverage(n, n, 1.0).iter().map(|&c| c as f32 / 255.0).sum()
    }

    #[test]
    fn coverage_adds_up_to_the_area() {
        assert!((filled(&Shape::rect(2.0, 2.0, 10.5, 7.25, 0.0), 16) - 76.125).abs() < 0.5);
        assert!((filled(&Shape::circle(16.0, 16.0, 10.0), 32) - 314.16).abs() < 2.5);
        assert!((filled(&Shape::svg("M2 2h12v12H2z"), 16) - 144.0).abs() < 0.5);
    }

    #[test]
    fn cutting_a_hole_removes_its_area() {
        let ring = Shape::circle(16.0, 16.0, 10.0).less(Shape::circle(16.0, 16.0, 5.0));
        assert!((filled(&ring, 32) - 235.6).abs() < 3.0);
    }

    #[test]
    fn nothing_leaks_past_the_right_edge() {
        // A shape that runs off the right side must not tint the start of the next row.
        let c = Shape::rect(4.0, 0.0, 20.0, 8.0, 0.0).coverage(8, 8, 1.0);
        for y in 0..8 {
            assert_eq!(&c[y * 8..y * 8 + 4], &[0, 0, 0, 0]);
            assert_eq!(c[y * 8 + 7], 255);
        }
    }

    #[test]
    fn arcs_match_circles() {
        let a = Shape::svg("M6 16a10 10 0 1 1 20 0a10 10 0 1 1-20 0z");
        assert!((filled(&a, 32) - 314.16).abs() < 2.5);
    }

    #[test]
    fn broken_path_data_does_not_panic() {
        for d in ["", "M", "M1", "L 4 4", "M1 1 L", "M0 0 A 1 1", "z", "M1 1 k 4", "M1,1,2,2,3"] {
            let _ = Shape::svg(d);
        }
    }
}
