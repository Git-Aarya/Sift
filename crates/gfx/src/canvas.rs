//! Records what a frame looks like. Nothing is painted until [`crate::Screen`] decides which parts
//! of it are new.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use crate::color::Color;
use crate::geom::{PxRect, Rect};
use crate::hash::FxHasher;
use crate::image::Bitmap;
use crate::raster::{self, CornerTables, Target};
use crate::text::{Fonts, Placed, Style};

/// Stands for three columns. The icon font doesn't have them, so they are drawn.
const THREE_COLUMNS: char = '\u{f0fe}';

/// Which corners of a shape are rounded.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Corners(pub u8);

impl Corners {
    pub const ALL: Corners = Corners(raster::ALL);
    pub const TOP: Corners = Corners(raster::TL | raster::TR);
    pub const BOTTOM: Corners = Corners(raster::BL | raster::BR);
    pub const LEFT: Corners = Corners(raster::TL | raster::BL);
    pub const RIGHT: Corners = Corners(raster::TR | raster::BR);
    pub const TOP_LEFT: Corners = Corners(raster::TL);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy)]
struct Glyph {
    x: i32,
    y: i32,
    size: f32,
    glyph: u16,
    face: u8,
    sub: u8,
    /// Set when this glyph has its own colour.
    color: Option<Color>,
}

enum Op {
    Fill(Color),
    Round { radius: f32, corners: u8, top: Color, bottom: Color },
    Stroke { radius: f32, width: i32, corners: u8, color: Color },
    Shadow { radius: f32, blur: f32, dy: i32, color: Color },
    Text { from: u32, to: u32, color: Color },
    Image { index: u32, radius: f32, opacity: u32 },
}

pub(crate) struct Item {
    op: Op,
    /// The shape itself. Painting may reach further only for shadows.
    r: PxRect,
    /// Everything this item can touch.
    pub reach: PxRect,
    pub hash: u64,
}

pub struct Canvas {
    pub fonts: Fonts,
    /// Pixels per logical unit.
    pub scale: f32,
    pub(crate) w: i32,
    pub(crate) h: i32,
    pub(crate) items: Vec<Item>,
    glyphs: Vec<Glyph>,
    images: Vec<Arc<Bitmap>>,
    clips: Vec<PxRect>,
    fade: f32,
    scratch: Vec<Placed>,
}

impl Canvas {
    pub fn new(fonts: Fonts) -> Self {
        Self { fonts, scale: 1.0, w: 0, h: 0, items: Vec::new(), glyphs: Vec::new(), images: Vec::new(), clips: Vec::new(), fade: 1.0, scratch: Vec::new() }
    }

    /// Starts a frame of `w` by `h` pixels.
    pub fn begin(&mut self, w: i32, h: i32, scale: f32) {
        self.items.clear();
        self.glyphs.clear();
        self.images.clear();
        self.clips.clear();
        self.clips.push(PxRect::new(0, 0, w, h));
        self.fade = 1.0;
        (self.w, self.h, self.scale) = (w, h, scale);
    }

    /// Frees the lists of a finished frame. They grow back on the next one.
    pub fn trim(&mut self) {
        self.items = Vec::new();
        self.glyphs = Vec::new();
        self.images = Vec::new();
        self.scratch = Vec::new();
        self.fonts.trim();
    }

    pub fn size(&self) -> (f32, f32) {
        (self.w as f32 / self.scale, self.h as f32 / self.scale)
    }

    /// Snaps to whole pixels, so edges stay sharp at every scale.
    pub fn px(&self, r: Rect) -> PxRect {
        let k = self.scale;
        PxRect::new((r.x * k).round() as i32, (r.y * k).round() as i32, (r.right() * k).round() as i32, (r.bottom() * k).round() as i32)
    }
    /// The width of a thin line: one pixel, or two on very dense screens.
    pub fn hair(&self) -> f32 {
        (self.scale * 0.6).round().max(1.0) / self.scale
    }

    pub fn push_clip(&mut self, r: Rect) {
        let c = self.px(r).and(self.clip());
        self.clips.push(c);
    }
    pub fn pop_clip(&mut self) {
        if self.clips.len() > 1 {
            self.clips.pop();
        }
    }
    fn clip(&self) -> PxRect {
        self.clips.last().copied().unwrap_or_default()
    }
    /// The part of the canvas that can be drawn on right now.
    pub fn seen(&self) -> Rect {
        let (c, k) = (self.clip(), 1.0 / self.scale);
        Rect::new(c.l as f32 * k, c.t as f32 * k, c.w() as f32 * k, c.h() as f32 * k)
    }
    /// Whether anything drawn in `r` would show.
    pub fn visible(&self, r: Rect) -> bool {
        !self.px(r).and(self.clip()).is_empty()
    }
    /// Everything drawn from here on is `a` times as opaque. Returns the previous value.
    pub fn set_fade(&mut self, a: f32) -> f32 {
        std::mem::replace(&mut self.fade, a.clamp(0.0, 1.0))
    }

    fn push(&mut self, op: Op, r: PxRect, reach: PxRect, hash: u64) {
        let reach = reach.and(self.clip());
        if reach.is_empty() {
            return;
        }
        let mut h = FxHasher::default();
        (hash, r, reach).hash(&mut h);
        self.items.push(Item { op, r, reach, hash: h.finish() });
    }

    pub fn fill(&mut self, r: Rect, c: Color) {
        let c = c.a(self.fade);
        if c.alpha() > 0 {
            let r = self.px(r);
            self.push(Op::Fill(c), r, r, 1 << 40 | c.0 as u64);
        }
    }

    pub fn round(&mut self, r: Rect, radius: f32, c: Color) {
        self.shaded(r, radius, Corners::ALL, c, c);
    }
    pub fn round_some(&mut self, r: Rect, radius: f32, corners: Corners, c: Color) {
        self.shaded(r, radius, corners, c, c);
    }
    /// A rounded rectangle that goes from `top` to `bottom`.
    pub fn shaded(&mut self, r: Rect, radius: f32, corners: Corners, top: Color, bottom: Color) {
        let (top, bottom) = (top.a(self.fade), bottom.a(self.fade));
        if top.alpha() | bottom.alpha() > 0 {
            let radius = radius * self.scale;
            let r = self.px(r);
            let h = crate::hash::hash_of(&(2u8, radius.to_bits(), corners.0, top, bottom));
            self.push(Op::Round { radius, corners: corners.0, top, bottom }, r, r, h);
        }
    }

    /// A thin outline just inside `r`.
    pub fn stroke(&mut self, r: Rect, radius: f32, c: Color) {
        let w = self.hair();
        self.stroke_w(r, radius, w, Corners::ALL, c);
    }
    pub fn stroke_w(&mut self, r: Rect, radius: f32, width: f32, corners: Corners, c: Color) {
        let color = c.a(self.fade);
        if color.alpha() > 0 {
            let (radius, width) = (radius * self.scale, (width * self.scale).round().max(1.0) as i32);
            let r = self.px(r);
            let h = crate::hash::hash_of(&(3u8, radius.to_bits(), width, corners.0, color));
            self.push(Op::Stroke { radius, width, corners: corners.0, color }, r, r, h);
        }
    }

    pub fn line_h(&mut self, x: f32, y: f32, w: f32, c: Color) {
        let h = self.hair();
        self.fill(Rect::new(x, y, w, h), c);
    }
    pub fn line_v(&mut self, x: f32, y: f32, h: f32, c: Color) {
        let w = self.hair();
        self.fill(Rect::new(x, y, w, h), c);
    }

    /// A soft shadow. Draw the opaque shape it belongs to right after.
    pub fn shadow(&mut self, r: Rect, radius: f32, blur: f32, dy: f32, c: Color) {
        let color = c.a(self.fade);
        if color.alpha() > 0 {
            let (radius, blur, dy) = (radius * self.scale, blur * self.scale, (dy * self.scale).round() as i32);
            let r = self.px(r);
            let g = blur.ceil() as i32 + 1;
            let reach = PxRect::new(r.l - g, r.t - g + dy.min(0), r.r + g, r.b + g + dy.max(0));
            let h = crate::hash::hash_of(&(4u8, radius.to_bits(), blur.to_bits(), dy, color));
            self.push(Op::Shadow { radius, blur, dy, color }, r, reach, h);
        }
    }

    /// A picture stretched over `r`.
    pub fn image(&mut self, img: &Arc<Bitmap>, r: Rect, radius: f32, opacity: f32) {
        let opacity = (opacity * self.fade * 255.0 + 0.5) as u32;
        let r = self.px(r);
        if opacity > 0 && !r.is_empty() {
            let radius = radius * self.scale;
            let h = crate::hash::hash_of(&(5u8, img.id, radius.to_bits(), opacity));
            let index = self.images.len() as u32;
            self.images.push(img.clone());
            self.push(Op::Image { index, radius, opacity }, r, r, h);
        }
    }

    /// Width in logical units.
    pub fn measure(&mut self, s: &str, style: Style) -> f32 {
        self.fonts.measure_px(s, style, self.scale) / self.scale
    }

    /// One line of text, centred vertically in `r` and cut with an ellipsis if it is too wide.
    /// Returns the width it took.
    pub fn text(&mut self, s: &str, r: Rect, style: Style, align: Align, c: Color) -> f32 {
        if s.is_empty() || r.w <= 0.0 {
            return 0.0;
        }
        let (up, down) = self.fonts.extent(style, self.scale);
        let mut placed = std::mem::take(&mut self.scratch);
        placed.clear();
        let w = self.fonts.layout(s, style, self.scale, r.w * self.scale, &mut placed);
        let x = match align {
            Align::Left => r.x * self.scale,
            Align::Center => (r.x + r.w * 0.5) * self.scale - w * 0.5,
            Align::Right => r.right() * self.scale - w,
        };
        let top = (r.y + r.h * 0.5) * self.scale - (up + down) * 0.5;
        self.place(&placed, x, (top + up).round(), up, down, w, c);
        self.scratch = placed;
        w / self.scale
    }

    /// Like [`Canvas::text`] from the left, but a long name loses its middle and keeps its last
    /// `tail` bytes, so the extension stays readable.
    pub fn text_keep_end(&mut self, s: &str, tail: usize, r: Rect, style: Style, c: Color) -> f32 {
        let full = self.measure(s, style);
        let split = s.len().saturating_sub(tail);
        if full <= r.w + 0.5 || tail == 0 || split == 0 || !s.is_char_boundary(split) {
            return self.text(s, r, style, Align::Left, c);
        }
        let end = self.measure(&s[split..], style);
        if end > r.w * 0.6 {
            return self.text(s, r, style, Align::Left, c);
        }
        let used = self.text(&s[..split], Rect::new(r.x, r.y, r.w - end, r.h), style, Align::Left, c);
        self.text(&s[split..], Rect::new(r.x + used, r.y, r.w - used + 1.0, r.h), style, Align::Left, c);
        used + end
    }

    /// An icon font glyph centred on `r`.
    pub fn icon(&mut self, ch: char, r: Rect, size: f32, c: Color) {
        if ch == THREE_COLUMNS {
            let b = r.center(size, (size * 0.84).round());
            self.stroke(b, size * 0.16, c);
            for k in [1.0, 2.0] {
                self.line_v(b.x + (b.w * k / 3.0 * self.scale).round() / self.scale, b.y + self.hair(), b.h - self.hair() * 2.0, c);
            }
            return;
        }
        let mut buf = [0u8; 4];
        let style = Style::new(crate::Family::Icons, size, 400);
        // Icon glyphs fill their em square, so centre that square and not the line height.
        let k = self.scale;
        let em = size * k;
        let mut placed = std::mem::take(&mut self.scratch);
        placed.clear();
        let w = self.fonts.layout(ch.encode_utf8(&mut buf), style, k, f32::MAX, &mut placed);
        let x = (r.cx() * k - w * 0.5).round();
        let y = (r.cy() * k - em * 0.5).round() + em;
        self.place(&placed, x, y.round(), em * 1.1, em * 0.3, w, c);
        self.scratch = placed;
    }

    #[allow(clippy::too_many_arguments)]
    fn place(&mut self, placed: &[Placed], x: f32, y: f32, up: f32, down: f32, w: f32, c: Color) {
        let color = c.a(self.fade);
        if placed.is_empty() || color.alpha() == 0 {
            return;
        }
        let from = self.glyphs.len();
        let mut h = FxHasher::default();
        (6u8, color).hash(&mut h);
        for p in placed {
            let gx = x + p.x;
            let ix = gx.floor();
            let sub = ((gx - ix) * 4.0) as u8 & 3;
            let g = Glyph { x: ix as i32, y: (y + p.y).round() as i32, size: p.size, glyph: p.glyph, face: p.face, sub, color: p.color.map(|k| k.a(c.alpha() as f32 / 255.0 * self.fade)) };
            (g.x, g.y, Fonts::key(g.face, g.size, g.glyph, g.sub), g.color).hash(&mut h);
            self.glyphs.push(g);
        }
        // Glyphs can lean past their box a little, and painting is clipped to `reach`.
        let pad = (up * 0.35).ceil() + 1.0;
        let reach = PxRect::new((x - pad) as i32, (y - up - pad * 0.5) as i32, (x + w + pad).ceil() as i32, (y + down + pad * 0.5).ceil() as i32);
        self.push(Op::Text { from: from as u32, to: self.glyphs.len() as u32, color }, reach, reach, h.finish());
    }

    /// Splits text into at most `max_lines` lines no wider than `w`. Breaks at spaces where it can.
    pub fn wrap(&mut self, s: &str, style: Style, w: f32, max_lines: usize) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut start = 0;
        let mut buf = [0u8; 4];
        'lines: while start < s.len() && out.len() < max_lines {
            let (mut width, mut brk) = (0.0, None);
            for (i, c) in s[start..].char_indices() {
                let at = start + i;
                if c == '\n' {
                    out.push((start, at));
                    start = at + 1;
                    continue 'lines;
                }
                width += self.measure(c.encode_utf8(&mut buf), style);
                if width > w && at > start && c != ' ' {
                    let end = brk.unwrap_or(at);
                    out.push((start, end));
                    start = end;
                    continue 'lines;
                }
                // Break after a space, or after punctuation that joins words in file names.
                if matches!(c, ' ' | '-' | '_' | '.' | ',' | '/' | '\\') {
                    brk = Some(at + c.len_utf8());
                }
            }
            out.push((start, s.len()));
            start = s.len();
        }
        if start < s.len() {
            if let Some(l) = out.last_mut() {
                l.1 = s.len();
            }
        }
        out
    }

    /// Paints every item that touches `area` into `px`.
    pub(crate) fn paint(&mut self, px: &mut [u32], stride: usize, area: PxRect, tabs: &mut CornerTables) {
        let mut t = Target { px, stride, area };
        for it in &self.items {
            let clip = it.reach.and(area);
            if clip.is_empty() {
                continue;
            }
            match it.op {
                Op::Fill(c) => t.fill(clip, it.r, c),
                Op::Round { radius, corners, top, bottom } => t.round(clip, it.r, radius, corners, top, bottom, tabs),
                Op::Stroke { radius, width, corners, color } => t.stroke(clip, it.r, radius, width, corners, color, tabs),
                Op::Shadow { radius, blur, dy, color } => t.shadow(clip, it.r, radius, blur, dy, color),
                Op::Image { index, radius, opacity } => t.image(clip, it.r, &self.images[index as usize], radius, opacity, tabs),
                Op::Text { from, to, color } => {
                    let base = *self.fonts.lut(color);
                    let src = color.opaque().0;
                    for g in &self.glyphs[from as usize..to as usize] {
                        // Skip glyphs that can't reach this area before touching the cache.
                        let em = g.size as i32 + 2;
                        if g.x - em > clip.r || g.x + em * 2 < clip.l {
                            continue;
                        }
                        let (lut, src) = match g.color {
                            Some(c) => (*self.fonts.lut(c), c.opaque().0),
                            None => (base, src),
                        };
                        let (m, data) = self.fonts.mask(g.face, g.size, g.glyph, g.sub);
                        t.mask(clip, g.x + m.left as i32, g.y + m.top as i32, m.w as i32, m.h as i32, data, src, &lut);
                    }
                }
            }
        }
    }
}
