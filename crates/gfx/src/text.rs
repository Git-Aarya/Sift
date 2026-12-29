//! Text through DirectWrite, with the glyph pixels cached here.
//!
//! Most names are plain Latin text, where each character maps to one glyph with a fixed width. That
//! path is a table lookup. Anything else (Arabic, Devanagari, CJK, emoji) goes through
//! a DirectWrite layout, which picks fallback fonts and shapes the text, and the result is kept.

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::rc::Rc;

use windows::core::{implement, ComObjectInterface, Interface, Ref, Result, BOOL, HSTRING, PCWSTR};
use windows::Win32::Foundation::E_NOTIMPL;
use windows::Win32::Graphics::DirectWrite::*;

use crate::color::Color;
use crate::hash::{hash_of, FxMap};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Family {
    Ui,
    /// Larger text: titles and big numbers.
    Display,
    Mono,
    Icons,
}

/// Size is in logical units. The canvas applies the monitor's scale.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Style {
    pub family: Family,
    pub size: f32,
    pub weight: u16,
}

impl Style {
    pub const fn new(family: Family, size: f32, weight: u16) -> Self {
        Self { family, size, weight }
    }
    pub const fn slanted(self) -> Self {
        Self { weight: self.weight % SLANTED + SLANTED, ..self }
    }
    pub const fn weighing(self, weight: u16) -> Self {
        Self { weight, ..self }
    }
}

/// Added to the weight of slanted text, so both travel in one number.
const SLANTED: u16 = 1000;

fn cut_of(weight: u16) -> (DWRITE_FONT_WEIGHT, DWRITE_FONT_STYLE) {
    (DWRITE_FONT_WEIGHT((weight % SLANTED) as i32), if weight >= SLANTED { DWRITE_FONT_STYLE_ITALIC } else { DWRITE_FONT_STYLE_NORMAL })
}

/// A glyph placed relative to the start of its text, in pixels.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Placed {
    pub face: u8,
    pub glyph: u16,
    pub size: f32,
    pub x: f32,
    pub y: f32,
    /// Emoji layers bring their own colours.
    pub color: Option<Color>,
}

struct Shaped {
    glyphs: Vec<Placed>,
    width: f32,
}

struct Face {
    com: IDWriteFontFace,
    upem: f32,
    ascent: f32,
    descent: f32,
    /// Glyph and width (in ems) for characters from 0x20 up to `DIRECT`.
    table: Box<[(u16, f32)]>,
    more: FxMap<u32, (u16, f32)>,
}

const DIRECT: u32 = 0x250;

#[derive(Clone, Copy)]
pub(crate) struct Mask {
    at: u32,
    pub w: u16,
    pub h: u16,
    pub left: i16,
    pub top: i16,
}

pub struct Fonts {
    dw: IDWriteFactory3,
    system: IDWriteFontCollection,
    wanted: [Vec<String>; 4],
    faces: Vec<Face>,
    by_style: FxMap<(Family, u16), u8>,
    masks: FxMap<u64, Mask>,
    pixels: Vec<u8>,
    shaped: FxMap<u64, Rc<Shaped>>,
    luts: FxMap<u32, Box<[u8; 256]>>,
}

/// Glyph pixels kept before starting over. A screenful of text needs about 100 KB.
const MAX_PIXELS: usize = 1 << 20;
const MAX_SHAPED: usize = 1024;

impl Fonts {
    pub fn new() -> Result<Self> {
        unsafe {
            let dw: IDWriteFactory3 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut system = None;
            let base: IDWriteFactory = dw.cast()?;
            base.GetSystemFontCollection(&mut system, false)?;
            let list = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
            Ok(Self {
                dw,
                system: system.ok_or_else(windows::core::Error::empty)?,
                wanted: [
                    list(&["Segoe UI Variable Text", "Segoe UI"]),
                    list(&["Segoe UI Variable Display", "Segoe UI"]),
                    list(&["Cascadia Mono", "Consolas"]),
                    list(&["Segoe Fluent Icons", "Segoe MDL2 Assets"]),
                ],
                faces: Vec::new(),
                by_style: FxMap::default(),
                masks: FxMap::default(),
                pixels: Vec::new(),
                shaped: FxMap::default(),
                luts: FxMap::default(),
            })
        }
    }

    /// Uses `name` for a family when it is installed. An empty name restores the default.
    pub fn set_family(&mut self, family: Family, name: &str) {
        let defaults: &[&str] = match family {
            Family::Ui => &["Segoe UI Variable Text", "Segoe UI"],
            Family::Display => &["Segoe UI Variable Display", "Segoe UI"],
            Family::Mono => &["Cascadia Mono", "Consolas"],
            Family::Icons => &["Segoe Fluent Icons", "Segoe MDL2 Assets"],
        };
        let mut list: Vec<String> = defaults.iter().map(|s| s.to_string()).collect();
        if !name.is_empty() {
            list.insert(0, name.to_string());
        }
        if self.wanted[family as usize] != list {
            self.wanted[family as usize] = list;
            self.by_style.clear();
            self.faces.clear();
            self.trim();
        }
    }

    /// Every installed family, sorted by name.
    pub fn installed(&self) -> Vec<String> {
        unsafe {
            let mut out: Vec<String> = (0..self.system.GetFontFamilyCount())
                .filter_map(|i| {
                    let names = self.system.GetFontFamily(i).ok()?.GetFamilyNames().ok()?;
                    let mut buf = [0u16; 128];
                    names.GetString(0, &mut buf).ok()?;
                    let n = buf.iter().position(|&c| c == 0)?;
                    Some(String::from_utf16_lossy(&buf[..n]))
                })
                .collect();
            out.sort_by_key(|s| s.to_lowercase());
            out
        }
    }

    /// Drops everything that can be rebuilt. Called when the app goes to the background.
    pub fn trim(&mut self) {
        self.masks = FxMap::default();
        self.pixels = Vec::new();
        self.shaped = FxMap::default();
        self.luts = FxMap::default();
    }

    fn face(&mut self, style: Style) -> u8 {
        if let Some(&f) = self.by_style.get(&(style.family, style.weight)) {
            return f;
        }
        let com = self.wanted[style.family as usize].iter().find_map(|n| self.find(n, style.weight)).or_else(|| unsafe {
            // A machine without any of the usual fonts still has something.
            let (weight, slant) = cut_of(style.weight);
            self.system.GetFontFamily(0).ok()?.GetFirstMatchingFont(weight, DWRITE_FONT_STRETCH_NORMAL, slant).ok()?.CreateFontFace().ok()
        });
        let id = match com {
            Some(com) => self.add(com),
            None => 0,
        };
        self.by_style.insert((style.family, style.weight), id);
        id
    }

    fn find(&self, name: &str, weight: u16) -> Option<IDWriteFontFace> {
        unsafe {
            let (mut at, mut ok) = (0u32, BOOL(0));
            self.system.FindFamilyName(&HSTRING::from(name), &mut at, &mut ok).ok()?;
            if !ok.as_bool() {
                return None;
            }
            let (weight, slant) = cut_of(weight);
            self.system.GetFontFamily(at).ok()?.GetFirstMatchingFont(weight, DWRITE_FONT_STRETCH_NORMAL, slant).ok()?.CreateFontFace().ok()
        }
    }

    fn add(&mut self, com: IDWriteFontFace) -> u8 {
        if let Some(i) = self.faces.iter().position(|f| f.com == com) {
            return i as u8;
        }
        if self.faces.len() == 255 {
            // Only text in hundreds of different fallback fonts gets here. Start again.
            self.faces.clear();
            self.by_style.clear();
            self.trim();
        }
        let mut m = DWRITE_FONT_METRICS::default();
        unsafe { com.GetMetrics(&mut m) };
        let upem = m.designUnitsPerEm.max(1) as f32;
        let mut face = Face { com, upem, ascent: m.ascent as f32 / upem, descent: m.descent as f32 / upem, table: Box::default(), more: FxMap::default() };
        let cps: Vec<u32> = (0x20..DIRECT).collect();
        face.table = face.lookup(&cps).into();
        self.faces.push(face);
        (self.faces.len() - 1) as u8
    }

    /// How far above and below the baseline this style reaches, in pixels.
    pub(crate) fn extent(&mut self, style: Style, scale: f32) -> (f32, f32) {
        let f = self.face(style) as usize;
        let k = style.size * scale;
        self.faces.get(f).map(|f| (f.ascent * k, f.descent * k)).unwrap_or((k, k * 0.25))
    }

    /// Width in pixels.
    pub(crate) fn measure_px(&mut self, s: &str, style: Style, scale: f32) -> f32 {
        let f = self.face(style);
        match self.simple(f, s) {
            Some(em) => em * style.size * scale,
            None => self.shape(s, style, scale, f32::MAX).width,
        }
    }

    /// Total width in ems if every character is one plain glyph of this face.
    fn simple(&mut self, face: u8, s: &str) -> Option<f32> {
        let f = self.faces.get_mut(face as usize)?;
        let mut w = 0.0;
        for c in s.chars() {
            w += f.glyph(c)?.1;
        }
        Some(w)
    }

    /// Lays out one line and returns its width. Text wider than `max` is cut with an ellipsis.
    pub(crate) fn layout(&mut self, s: &str, style: Style, scale: f32, max: f32, out: &mut Vec<Placed>) -> f32 {
        let id = self.face(style);
        let size = style.size * scale;
        let Some(total) = self.simple(id, s) else {
            let sh = self.shape(s, style, scale, max);
            out.extend_from_slice(&sh.glyphs);
            return sh.width;
        };
        let f = &mut self.faces[id as usize];
        // Half a pixel of slack: a label measured and then drawn at that width must not be cut.
        let cut = total * size > max + 0.5;
        let dots = if cut { f.glyph('…').unwrap_or((0, 0.0)) } else { (0, 0.0) };
        let limit = if cut { max - dots.1 * size } else { f32::MAX };
        let mut x = 0.0;
        for c in s.chars() {
            let (glyph, em) = f.glyph(c).unwrap_or((0, 0.0));
            let next = x + em * size;
            if next > limit {
                break;
            }
            if c != ' ' {
                out.push(Placed { face: id, glyph, size, x, y: 0.0, color: None });
            }
            x = next;
        }
        if cut && dots.1 * size <= max {
            out.push(Placed { face: id, glyph: dots.0, size, x, y: 0.0, color: None });
            x += dots.1 * size;
        }
        x
    }

    fn shape(&mut self, s: &str, style: Style, scale: f32, max: f32) -> Rc<Shaped> {
        let size = style.size * scale;
        let max = if max > 1e6 { 1e6 } else { max.max(0.0).round() };
        let key = hash_of(&(s, style.family, style.weight, size.to_bits(), max.to_bits()));
        if let Some(r) = self.shaped.get(&key) {
            return r.clone();
        }
        let (glyphs, width) = self.shape_new(s, style, size, max).unwrap_or_default();
        let r = Rc::new(Shaped { glyphs, width });
        if self.shaped.len() >= MAX_SHAPED {
            self.shaped.clear();
        }
        self.shaped.insert(key, r.clone());
        r
    }

    fn shape_new(&mut self, s: &str, style: Style, size: f32, max: f32) -> Result<(Vec<Placed>, f32)> {
        unsafe {
            let family = self.wanted[style.family as usize].iter().find(|n| self.find(n, style.weight).is_some()).cloned().unwrap_or_default();
            let (weight, slant) = cut_of(style.weight);
            let fmt = self.dw.CreateTextFormat(&HSTRING::from(family), None, weight, slant, DWRITE_FONT_STRETCH_NORMAL, size, PCWSTR(windows::core::w!("").as_ptr()))?;
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            let dots = self.dw.CreateEllipsisTrimmingSign(&fmt)?;
            fmt.SetTrimming(&DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 }, &dots)?;
            // Marks that turn the direction of writing around can make "invoice\u{202e}txt.exe" look like
            // "invoiceexe.txt". They show up as what they are instead.
            let text: Vec<u16> = s.encode_utf16().map(|u| if matches!(u, 0x202a..=0x202e | 0x2066..=0x2069) { 0xfffd } else { u }).collect();
            let layout = self.dw.CreateTextLayout(&text, &fmt, max, size * 2.0)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            let mut line = [DWRITE_LINE_METRICS::default()];
            let mut n = 0;
            let _ = layout.GetLineMetrics(Some(&mut line), &mut n);
            let runs = std::cell::RefCell::new(Vec::new());
            let sink: IDWriteTextRenderer = Catcher { out: &runs, dw: self.dw.clone() }.into();
            // `sink` holds a pointer to `runs`, and nothing keeps it past this call.
            layout.Draw(None, &sink, 0.0, -line[0].baseline)?;
            drop(sink);
            let mut out = Vec::new();
            for r in runs.into_inner() {
                let id = self.add(r.face);
                out.extend(r.glyphs.into_iter().map(|(glyph, x, y)| Placed { face: id, glyph, size: r.size, x, y, color: r.color }));
            }
            Ok((out, m.widthIncludingTrailingWhitespace.min(max)))
        }
    }

    pub(crate) fn key(face: u8, size: f32, glyph: u16, sub: u8) -> u64 {
        (face as u64) << 40 | (glyph as u64) << 24 | (((size * 16.0) as u64) & 0x3f_ffff) << 2 | sub as u64
    }

    /// The pixels for one glyph, drawn on first use. `sub` is its offset in quarter pixels.
    pub(crate) fn mask(&mut self, face: u8, size: f32, glyph: u16, sub: u8) -> (Mask, &[u8]) {
        let key = Self::key(face, size, glyph, sub);
        let m = match self.masks.get(&key) {
            Some(m) => *m,
            None => {
                if self.pixels.len() > MAX_PIXELS {
                    self.pixels.clear();
                    self.masks.clear();
                }
                let m = self.draw(face, size, glyph, sub).unwrap_or(Mask { at: 0, w: 0, h: 0, left: 0, top: 0 });
                self.masks.insert(key, m);
                m
            }
        };
        (m, &self.pixels[m.at as usize..][..m.w as usize * m.h as usize])
    }

    fn draw(&mut self, face: u8, size: f32, glyph: u16, sub: u8) -> Option<Mask> {
        let com = self.faces.get(face as usize)?.com.clone();
        let advance = 0f32;
        let offset = DWRITE_GLYPH_OFFSET::default();
        let run = DWRITE_GLYPH_RUN { fontFace: ManuallyDrop::new(Some(com)), fontEmSize: size, glyphCount: 1, glyphIndices: &glyph, glyphAdvances: &advance, glyphOffsets: &offset, isSideways: BOOL(0), bidiLevel: 0 };
        unsafe {
            // Outline mode for very large glyphs, which DirectWrite refuses to rasterise otherwise.
            let mode = if size > 200.0 { DWRITE_RENDERING_MODE1_NATURAL_SYMMETRIC_DOWNSAMPLED } else { DWRITE_RENDERING_MODE1_NATURAL_SYMMETRIC };
            let a = self.dw.CreateGlyphRunAnalysis(&run, None, mode, DWRITE_MEASURING_MODE_NATURAL, DWRITE_GRID_FIT_MODE_DEFAULT, DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE, sub as f32 / 4.0, 0.0);
            drop(ManuallyDrop::into_inner(run.fontFace));
            let a = a.ok()?;
            let b = a.GetAlphaTextureBounds(DWRITE_TEXTURE_ALIASED_1x1).ok()?;
            let (w, h) = ((b.right - b.left).max(0) as usize, (b.bottom - b.top).max(0) as usize);
            let at = self.pixels.len();
            self.pixels.resize(at + w * h, 0);
            if w * h > 0 && a.CreateAlphaTexture(DWRITE_TEXTURE_ALIASED_1x1, &b, &mut self.pixels[at..]).is_err() {
                self.pixels.truncate(at);
                return None;
            }
            Some(Mask { at: at as u32, w: w as u16, h: h as u16, left: b.left as i16, top: b.top as i16 })
        }
    }

    /// Turns glyph coverage into opacity for a text colour, the way Direct2D does: light text on a
    /// dark background needs a little more weight, dark text on light a little more contrast.
    pub(crate) fn lut(&mut self, c: Color) -> &[u8; 256] {
        // Constants for gamma 1.8 and grayscale contrast 1.0, the Windows defaults.
        const G: [f32; 4] = [0.148_05, -0.894_59, 1.475_9, -0.324_67];
        self.luts.entry(c.0).or_insert_with(|| {
            let (r, g, b) = (c.r() as f32 / 255.0, c.g() as f32 / 255.0, c.b() as f32 / 255.0);
            let k = (3.0 - 4.0 * (0.30 * r + 0.59 * g + 0.11 * b)).clamp(0.0, 1.0);
            let f = 0.25 * r + 0.5 * g + 0.25 * b;
            let mut t = Box::new([0u8; 256]);
            for (i, o) in t.iter_mut().enumerate() {
                let a = i as f32 / 255.0;
                let a = a * (k + 1.0) / (a * k + 1.0);
                let a = a + a * (1.0 - a) * ((G[0] * f + G[1]) * a + (G[2] * f + G[3]));
                *o = (a.clamp(0.0, 1.0) * c.alpha() as f32 + 0.5) as u8;
            }
            t
        })
    }
}

impl Face {
    fn lookup(&self, cps: &[u32]) -> Vec<(u16, f32)> {
        let mut glyphs = vec![0u16; cps.len()];
        let mut widths = vec![0i32; cps.len()];
        unsafe {
            if self.com.GetGlyphIndices(cps.as_ptr(), cps.len() as u32, glyphs.as_mut_ptr()).is_err() {
                return vec![(0, 0.0); cps.len()];
            }
            if let Ok(f) = self.com.cast::<IDWriteFontFace1>() {
                let _ = f.GetDesignGlyphAdvances(glyphs.len() as u32, glyphs.as_ptr(), widths.as_mut_ptr(), false);
            }
        }
        glyphs.into_iter().zip(widths).map(|(g, w)| (g, w as f32 / self.upem)).collect()
    }

    /// Glyph and width in ems, or `None` when this character needs real shaping or another font.
    #[inline]
    fn glyph(&mut self, c: char) -> Option<(u16, f32)> {
        let cp = c as u32;
        let g = if (0x20..DIRECT).contains(&cp) {
            self.table[(cp - 0x20) as usize]
        } else {
            // Scripts that map one character to one glyph, left to right, plus symbols and the
            // private range the icon fonts use.
            let plain = matches!(cp, 0x370..=0x3ff | 0x400..=0x482 | 0x48a..=0x52f | 0x1e00..=0x1fff | 0x2010..=0x2027 | 0x2030..=0x205e | 0x20a0..=0x20bf | 0x2100..=0x22ff | 0x25a0..=0x25ff | 0xe000..=0xf8ff);
            if !plain {
                return None;
            }
            match self.more.get(&cp) {
                Some(g) => *g,
                None => {
                    let g = self.lookup(&[cp])[0];
                    self.more.insert(cp, g);
                    g
                }
            }
        };
        (g.0 != 0).then_some(g)
    }
}

/// Collects the runs a text layout would draw.
#[implement(IDWriteTextRenderer)]
struct Catcher {
    out: *const std::cell::RefCell<Vec<Caught>>,
    dw: IDWriteFactory3,
}

struct Caught {
    face: IDWriteFontFace,
    size: f32,
    color: Option<Color>,
    glyphs: Vec<(u16, f32, f32)>,
}

impl Catcher {
    unsafe fn take(&self, run: &DWRITE_GLYPH_RUN, x: f32, y: f32, color: Option<Color>) {
        let Some(face) = run.fontFace.as_ref() else { return };
        let n = run.glyphCount as usize;
        if n == 0 || run.glyphIndices.is_null() {
            return;
        }
        let ids = std::slice::from_raw_parts(run.glyphIndices, n);
        let rtl = run.bidiLevel & 1 == 1;
        let mut pen = x;
        let mut glyphs = Vec::with_capacity(n);
        for (i, &id) in ids.iter().enumerate() {
            let adv = if run.glyphAdvances.is_null() { 0.0 } else { *run.glyphAdvances.add(i) };
            let off = if run.glyphOffsets.is_null() { DWRITE_GLYPH_OFFSET::default() } else { *run.glyphOffsets.add(i) };
            if rtl {
                pen -= adv;
            }
            glyphs.push((id, pen + if rtl { -off.advanceOffset } else { off.advanceOffset }, y - off.ascenderOffset));
            if !rtl {
                pen += adv;
            }
        }
        (*self.out).borrow_mut().push(Caught { face: face.clone(), size: run.fontEmSize, color, glyphs });
    }
}

#[allow(non_snake_case)]
impl IDWritePixelSnapping_Impl for Catcher_Impl {
    fn IsPixelSnappingDisabled(&self, _: *const c_void) -> Result<BOOL> {
        Ok(BOOL(1))
    }
    fn GetCurrentTransform(&self, _: *const c_void, t: *mut DWRITE_MATRIX) -> Result<()> {
        unsafe { *t = DWRITE_MATRIX { m11: 1.0, m22: 1.0, ..Default::default() } };
        Ok(())
    }
    fn GetPixelsPerDip(&self, _: *const c_void) -> Result<f32> {
        Ok(1.0)
    }
}

#[allow(non_snake_case)]
impl IDWriteTextRenderer_Impl for Catcher_Impl {
    fn DrawGlyphRun(&self, _: *const c_void, x: f32, y: f32, mode: DWRITE_MEASURING_MODE, run: *const DWRITE_GLYPH_RUN, desc: *const DWRITE_GLYPH_RUN_DESCRIPTION, _: Ref<windows::core::IUnknown>) -> Result<()> {
        unsafe {
            let run = &*run;
            let layers = self.dw.cast::<IDWriteFactory2>().and_then(|f| f.TranslateColorGlyphRun(x, y, run, Some(desc), mode, None, 0));
            if let Ok(layers) = layers {
                while layers.MoveNext()?.as_bool() {
                    let l = &*layers.GetCurrentRun()?;
                    let c = l.runColor;
                    let color = (l.paletteIndex != 0xffff).then(|| Color::rgba(c.r * 255.0, c.g * 255.0, c.b * 255.0, c.a));
                    self.take(&l.glyphRun, l.baselineOriginX, l.baselineOriginY, color);
                }
            } else {
                self.take(run, x, y, None);
            }
        }
        Ok(())
    }
    fn DrawUnderline(&self, _: *const c_void, _: f32, _: f32, _: *const DWRITE_UNDERLINE, _: Ref<windows::core::IUnknown>) -> Result<()> {
        Ok(())
    }
    fn DrawStrikethrough(&self, _: *const c_void, _: f32, _: f32, _: *const DWRITE_STRIKETHROUGH, _: Ref<windows::core::IUnknown>) -> Result<()> {
        Ok(())
    }
    fn DrawInlineObject(&self, ctx: *const c_void, x: f32, y: f32, object: Ref<IDWriteInlineObject>, sideways: BOOL, rtl: BOOL, effect: Ref<windows::core::IUnknown>) -> Result<()> {
        // The ellipsis arrives as an inline object, which draws itself back into this renderer.
        let me: windows::core::InterfaceRef<IDWriteTextRenderer> = self.as_interface_ref();
        match object.as_ref() {
            Some(o) => unsafe { o.Draw(Some(ctx), &*me, x, y, sideways.as_bool(), rtl.as_bool(), effect.as_ref()) },
            None => Err(E_NOTIMPL.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UI: Style = Style::new(Family::Ui, 13.0, 400);

    #[test]
    fn plain_text_measures_like_directwrite() {
        let mut f = Fonts::new().unwrap();
        let s = "Report 2026 (final).docx";
        let fast = f.measure_px(s, UI, 1.0);
        let slow = f.shape(s, UI, 1.0, f32::MAX).width;
        // Kerning is the only difference, and it is small at this size.
        assert!((fast - slow).abs() < 3.0, "{fast} {slow}");
    }

    #[test]
    fn long_text_is_cut_to_fit() {
        let mut f = Fonts::new().unwrap();
        for s in ["A rather long file name that will not fit.txt", "一个非常长的文件名放不下的那种文件.txt"] {
            let mut out = Vec::new();
            let w = f.layout(s, UI, 1.25, 90.0, &mut out);
            assert!(w <= 91.0 && w > 40.0, "{s}: {w}");
            assert!(!out.is_empty());
        }
    }

    #[test]
    fn a_name_can_not_hide_its_ending() {
        let mut f = Fonts::new().unwrap();
        for mark in ['\u{202e}', '\u{202d}', '\u{2066}', '\u{2067}'] {
            let (name, plain) = (format!("invoice{mark}txt.exe"), "invoice\u{fffd}txt.exe");
            let (mut a, mut b) = (Vec::new(), Vec::new());
            assert_eq!(f.layout(&name, UI, 1.0, 1e9, &mut a), f.layout(plain, UI, 1.0, 1e9, &mut b));
            let places = |v: &[Placed]| v.iter().map(|p| (p.glyph, p.x as i32)).collect::<Vec<_>>();
            assert_eq!(places(&a), places(&b));
            assert_eq!(a.len(), plain.chars().count());
        }
    }

    #[test]
    fn glyphs_are_antialiased() {
        let mut f = Fonts::new().unwrap();
        let id = f.face(UI);
        let g = f.faces[id as usize].glyph('S').unwrap().0;
        let (m, px) = f.mask(id, 16.0, g, 0);
        assert!(m.w > 4 && m.h > 6);
        assert!(px.iter().any(|&p| p > 20 && p < 235), "expected soft edges");
    }

    #[test]
    fn emoji_have_colour_and_other_scripts_have_glyphs() {
        let mut f = Fonts::new().unwrap();
        assert!(f.shape("🎉", UI, 1.0, f32::MAX).glyphs.iter().any(|g| g.color.is_some()));
        for s in ["مرحبا", "नमस्ते", "日本語", "한국어", "שלום"] {
            let sh = f.shape(s, UI, 1.0, f32::MAX);
            assert!(!sh.glyphs.is_empty() && sh.width > 10.0, "{s}");
        }
    }
}
