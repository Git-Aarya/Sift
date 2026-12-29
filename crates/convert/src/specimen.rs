//! Draw a page from one face of a font without adding it to the system collection.
use super::{bad, Look, Result};
use std::{fs::File, io::Read, mem::ManuallyDrop, path::Path, ptr};
use windows::core::{implement, w, Interface, IUnknown};
use windows::Win32::Graphics::DirectWrite::*;

const LIMIT: u64 = 64 << 20;

// DirectWrite holds this reference instead of making another copy of the font.
#[implement()]
struct Bytes(Vec<u8>);

// The same for one that Windows unpacked.
#[implement()]
struct Fragment(IDWriteFontFileStream, *mut std::ffi::c_void);

impl Drop for Fragment {
    fn drop(&mut self) {
        unsafe { self.0.ReleaseFileFragment(self.1) }
    }
}

// DirectWrite reads tables on demand. A cut-off file can still have its name and alphabet.
fn check_tables(data: &[u8], page: u32) -> Result<()> {
    let number = |offset: usize| -> Result<u32> {
        let bytes = data.get(offset..).and_then(|b| b.get(..4)).ok_or_else(bad)?;
        Ok(u32::from_be_bytes(bytes.try_into().map_err(|_| bad())?))
    };
    let start = if data.starts_with(b"ttcf") {
        let count = number(8)?;
        if count == 0 || count as usize > (data.len() - 12) / 4 {
            return Err(bad());
        }
        number(12 + page.min(count - 1) as usize * 4)? as usize
    } else {
        0
    };
    let header = data.get(start..).filter(|b| b.len() >= 12).ok_or_else(bad)?;
    let count = u16::from_be_bytes([header[4], header[5]]) as usize;
    if !(1..=4095).contains(&count) || count > (header.len() - 12) / 16 {
        return Err(bad());
    }
    for i in 0..count {
        let entry = start + 12 + i * 16;
        if number(entry + 8)? as u64 + number(entry + 12)? as u64 > data.len() as u64 {
            return Err(bad());
        }
    }
    Ok(())
}

/// Name, alphabet and a sentence in several sizes, or a grid of signs.
pub fn draw(src: &Path, w: u32, h: u32, page: u32) -> Result<Look> {
    let w = w.min(1600).min((h * 4 + 1) / 3);
    let h = h.min((w * 3 + 2) / 4);
    open(src, w, h, page, |c, face, ui| c.layout(face, ui))
}

/// Two letters that show what a font is like at the size of an icon, or a few of its signs.
pub fn font_sample(src: &Path, size: u32) -> Result<Look> {
    let w = size.clamp(16, 1024);
    open(src, w, w * 3 / 4, 0, |c, face, _| c.sample(face))
}

type Paint = fn(&mut Card, &IDWriteFontFace3, &IDWriteFontFace3) -> Result<()>;

fn open(src: &Path, w: u32, h: u32, page: u32, paint: Paint) -> Result<Look> {
    let file = File::open(src)?;
    let len = file.metadata()?.len();
    if !(12..=LIMIT).contains(&len) {
        return Err(bad());
    }
    let mut data = vec![0; len as usize];
    file.take(LIMIT).read_exact(&mut data).map_err(|_| bad())?;
    unsafe {
        let dw: IDWriteFactory5 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let loader = dw.CreateInMemoryFontFileLoader()?;
        dw.RegisterFontFileLoader(&loader)?;
        let result = render(&dw, &loader, data, w, h, page, paint);
        let _ = dw.UnregisterFontFileLoader(&loader);
        result.map_err(|_| bad())
    }
}

fn render(dw: &IDWriteFactory5, loader: &IDWriteInMemoryFontFileLoader, data: Vec<u8>, w: u32, h: u32, page: u32, paint: Paint) -> Result<Look> {
    unsafe {
        let ptr = data.as_ptr().cast();
        let size = data.len() as u32;
        let kind = dw.AnalyzeContainerType(ptr, size);
        let font = if kind == DWRITE_CONTAINER_TYPE_UNKNOWN {
            check_tables(&data, page)?;
            let bytes = Bytes(data);
            let ptr = bytes.0.as_ptr().cast();
            let owner: IUnknown = bytes.into();
            loader.CreateInMemoryFontFileReference(dw, ptr, size, &owner)?
        } else {
            // Check the expanded size before Windows starts decompressing.
            if data.len() < 44 || u32::from_be_bytes([data[16], data[17], data[18], data[19]]) as u64 > LIMIT {
                return Err(bad());
            }
            let stream = dw.UnpackFontFile(kind, ptr, size)?;
            drop(data);
            let len = stream.GetFileSize()?;
            if !(12..=LIMIT).contains(&len) {
                return Err(bad());
            }
            let (mut start, mut context) = (ptr::null_mut(), ptr::null_mut());
            stream.ReadFileFragment(&mut start, 0, len, &mut context)?;
            let owner: IUnknown = Fragment(stream, context).into();
            loader.CreateInMemoryFontFileReference(dw, start, len as u32, &owner)?
        };
        let (mut supported, mut ty, mut face_type, mut pages) = Default::default();
        font.Analyze(&mut supported, &mut ty, Some(&mut face_type), &mut pages)?;
        if !supported.as_bool() || pages == 0 {
            return Err(bad());
        }
        let face: IDWriteFontFace3 = dw.CreateFontFace(face_type, &[Some(font)], page.min(pages - 1), DWRITE_FONT_SIMULATIONS_NONE)?.cast()?;
        let (mut collection, mut index, mut found) = (None, 0, Default::default());
        dw.GetSystemFontCollection(false, &mut collection, false)?;
        let collection = collection.ok_or_else(bad)?;
        collection.FindFamilyName(w!("Segoe UI"), &mut index, &mut found)?;
        if !found.as_bool() {
            return Err(bad());
        }
        let family = collection.GetFontFamily(index)?;
        let ui = family.GetFirstMatchingFont(DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL)?.CreateFontFace()?.cast()?;
        let mut card = Card { dw, image: Look { w, h, pages, px: vec![255; (w * h * 4) as usize] } };
        paint(&mut card, &face, &ui)?;
        Ok(card.image)
    }
}

fn name(names: IDWriteLocalizedStrings) -> Result<String> {
    unsafe {
        let (mut i, mut found) = (0, Default::default());
        names.FindLocaleName(w!("en-us"), &mut i, &mut found)?;
        if !found.as_bool() {
            i = 0;
        }
        let n = names.GetStringLength(i)? as usize;
        if n == 0 || n > 1024 {
            return Err(bad());
        }
        let mut buf = vec![0; n + 1];
        names.GetString(i, &mut buf)?;
        Ok(String::from_utf16_lossy(&buf[..n]).split_whitespace().collect::<Vec<_>>().join(" "))
    }
}

fn detail(face: &IDWriteFontFace3, id: DWRITE_INFORMATIONAL_STRING_ID) -> Option<String> {
    let (mut names, mut found) = (None, Default::default());
    unsafe { face.GetInformationalStrings(id, &mut names, &mut found).ok()? };
    name(names?).ok().filter(|s| !s.is_empty())
}

fn glyphs(face: &IDWriteFontFace3, text: &str) -> Result<Vec<u16>> {
    let codes: Vec<_> = text.chars().take(128).map(u32::from).collect();
    let mut ids = vec![0; codes.len()];
    unsafe { face.GetGlyphIndices(codes.as_ptr(), codes.len() as u32, ids.as_mut_ptr())? };
    Ok(ids)
}

struct Card<'a> {
    dw: &'a IDWriteFactory5,
    image: Look,
}

const UPPER: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
const LOWER: &str = "abcdefghijklmnopqrstuvwxyz";
const FOX: &str = "The quick brown fox jumps over the lazy dog";

impl Card<'_> {
    fn layout(&mut self, face: &IDWriteFontFace3, ui: &IDWriteFontFace3) -> Result<()> {
        let title = unsafe { format!("{} {}", name(face.GetFamilyNames()?)?, name(face.GetFaceNames()?)?) };
        let symbol = unsafe { face.IsSymbolFont().as_bool() };
        let latin = !symbol && !glyphs(face, UPPER)?.contains(&0) && !glyphs(face, LOWER)?.contains(&0);
        let heading = if !symbol && !glyphs(face, &title)?.contains(&0) { face } else { ui };
        let s = self.image.w as f32 / 1000.0;
        let margin = (52.0 * s).round() as i32;
        let width = self.image.w as i32 - margin * 2;
        let mut line = |font, text: &str, size: f32, y: f32, grey, fit| {
            let ids = glyphs(font, text)?;
            self.paint(font, &ids, (size * s).max(11.0), margin, (y * s).round() as i32, width, grey, fit, false)
        };
        line(heading, &title, 70., 81., false, true)?;
        if let Some(info) = detail(face, DWRITE_INFORMATIONAL_STRING_VERSION_STRINGS).or_else(|| detail(face, DWRITE_INFORMATIONAL_STRING_MANUFACTURER)) {
            line(ui, &info, 24., 147., true, true)?;
        }
        if !latin {
            let (cols, rows) = if width < 340 { (10, 6) } else { (14, 8) };
            let top = self.image.h as i32 / 4;
            return self.grid(face, margin, top, self.image.h as i32 - top - margin, cols, rows);
        }
        for (text, y) in [(UPPER, 226.), (LOWER, 285.), ("0123456789  . , : ; ! ?  & @ # $ %  ( ) + -", 344.)] {
            line(face, text, 50., y, false, true)?;
        }
        let sizes: &[(f32, f32)] = if s < 0.36 {
            &[(42., 438.), (63., 529.), (95., 651.)]
        } else if s < 0.5 {
            &[(31., 421.), (45., 482.), (65., 558.), (94., 660.)]
        } else {
            &[(23., 410.), (32., 454.), (44., 508.), (64., 575.), (91., 660.)]
        };
        for &(size, y) in sizes {
            line(face, FOX, size, y, false, false)?;
        }
        Ok(())
    }

    fn sample(&mut self, face: &IDWriteFontFace3) -> Result<()> {
        let (w, h) = (self.image.w as i32, self.image.h as i32);
        let letters = glyphs(face, "Aa")?;
        let symbol = unsafe { face.IsSymbolFont().as_bool() };
        if !symbol && !letters.contains(&0) && self.paint(face, &letters, h as f32 * 0.62, w / 12, h / 2, w - w / 6, false, true, true)? {
            return Ok(());
        }
        self.grid(face, w / 10, h / 10, h - h / 5, 3, 2)
    }

    /// The first signs of a font, between two margins at the sides.
    fn grid(&mut self, face: &IDWriteFontFace3, margin: i32, top: i32, height: i32, cols: i32, rows: i32) -> Result<()> {
        let width = self.image.w as i32 - margin * 2;
        let mut n = 0;
        unsafe { let _ = face.GetUnicodeRanges(None, &mut n); }
        if n == 0 || n > 65536 {
            return Err(bad());
        }
        let mut ranges = vec![DWRITE_UNICODE_RANGE::default(); n as usize];
        unsafe { face.GetUnicodeRanges(Some(&mut ranges), &mut n)? };
        let size = (width / cols) as f32 * 0.64;
        let mut count = 0;
        let mut seen = std::collections::HashSet::new();
        let codes = ranges.iter().flat_map(|r| r.first.max(33)..=r.last.min(0x10ffff));
        for code in codes.take(4096) {
            let mut id = 0;
            unsafe { face.GetGlyphIndices(&code, 1, &mut id)? };
            if id == 0 || !seen.insert(id) {
                continue;
            }
            let x = margin + count % cols * width / cols;
            let y = top + (2 * (count / cols) + 1) * height / (2 * rows);
            if self.paint(face, &[id], size, x, y, width / cols, false, false, true)? {
                count += 1;
                if count == rows * cols {
                    break;
                }
            }
        }
        if count == 0 { Err(bad()) } else { Ok(()) }
    }

    fn paint(&mut self, face: &IDWriteFontFace3, ids: &[u16], mut size: f32, x: i32, y: i32, width: i32, grey: bool, fit: bool, center: bool) -> Result<bool> {
        if ids.is_empty() || size <= 0.0 {
            return Ok(false);
        }
        let mut metrics = DWRITE_FONT_METRICS1::default();
        let mut advances = vec![0; ids.len()];
        unsafe {
            face.GetMetrics(&mut metrics);
            face.GetDesignGlyphAdvances(ids.len() as u32, ids.as_ptr(), advances.as_mut_ptr(), false)?;
        }
        let em = metrics.Base.designUnitsPerEm as f32;
        if em < 16. || advances.iter().any(|&a| a < 0 || a as f32 > em * 16.) {
            return Err(bad());
        }
        let length = advances.iter().sum::<i32>() as f32 / em;
        if fit && length > 0. {
            size = size.min((width as f32 / length).max(11.));
        }
        let advances: Vec<_> = advances.iter().map(|&a| a as f32 * size / em).collect();
        let run = DWRITE_GLYPH_RUN {
            fontFace: ManuallyDrop::new(Some(face.cast()?)), fontEmSize: size,
            glyphCount: ids.len() as u32, glyphIndices: ids.as_ptr(), glyphAdvances: advances.as_ptr(),
            ..Default::default()
        };
        let analysis = unsafe {
            self.dw.CreateGlyphRunAnalysis(&run, None, DWRITE_RENDERING_MODE1_NATURAL_SYMMETRIC, DWRITE_MEASURING_MODE_NATURAL,
                DWRITE_GRID_FIT_MODE_DEFAULT, DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE, 0., 0.)
        };
        drop(ManuallyDrop::into_inner(run.fontFace));
        let a = analysis?;
        let texture = DWRITE_TEXTURE_ALIASED_1x1;
        let mut b = unsafe { a.GetAlphaTextureBounds(texture)? };
        // Clip before allocating, even if the font claims enormous bounds.
        let w = b.right.saturating_sub(b.left).min(width);
        let h = b.bottom.saturating_sub(b.top);
        if w <= 0 || h <= 0 {
            return Ok(false);
        }
        if h > (size * 4.) as i32 {
            return Err(bad());
        }
        b.right = b.left + w;
        let mut mask = vec![0; (w * h) as usize];
        unsafe { a.CreateAlphaTexture(texture, &b, &mut mask)? };
        let left = if center { x + (width - w) / 2 } else { x };
        let top = y - h / 2;
        let ink = if grey { [116, 109, 104] } else { [33, 29, 28] };
        let mut visible = false;
        for (row, pixels) in mask.chunks_exact(w as usize).enumerate() {
            let dy = top + row as i32;
            if !(0..self.image.h as i32).contains(&dy) {
                continue;
            }
            let at = (dy as usize * self.image.w as usize + left as usize) * 4;
            for (p, &alpha) in self.image.px[at..].chunks_exact_mut(4).zip(pixels) {
                if alpha != 0 {
                    visible = true;
                    let t = alpha as u32;
                    let opacity = 2 * t * 255 / (255 + t);
                    for (channel, c) in p.iter_mut().zip(ink) {
                        *channel = (255 - (255 - c) * opacity / 255) as u8;
                    }
                }
            }
        }
        Ok(visible)
    }
}
