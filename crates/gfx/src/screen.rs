//! Puts a [`Canvas`] on a window, repainting only the tiles that differ from the last frame.
//!
//! There is no full-size back buffer. The window manager already keeps the window's pixels, so a
//! strip about a megabyte in size is enough, however large the window is.

use std::hash::{Hash, Hasher};

use windows::Win32::Graphics::Gdi::*;

use crate::canvas::Canvas;
use crate::geom::PxRect;
use crate::hash::FxHasher;
use crate::image::Bitmap;
use crate::raster::CornerTables;

const TILE_W: i32 = 128;
const TILE_H: i32 = 32;
const STRIP_H: i32 = 128;

#[derive(Default)]
pub struct Screen {
    strip: Option<Strip>,
    tiles: Vec<u64>,
    size: (i32, i32),
    tabs: CornerTables,
}

struct Strip {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    w: i32,
}

impl Drop for Strip {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

impl Strip {
    fn new(w: i32) -> Option<Self> {
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -STRIP_H, biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
            let mut bits = std::ptr::null_mut();
            match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bitmap) if !bits.is_null() => {
                    let old = SelectObject(dc, bitmap.into());
                    Some(Self { dc, bitmap, old, bits: bits as *mut u32, w })
                }
                _ => {
                    let _ = DeleteDC(dc);
                    None
                }
            }
        }
    }
}

impl Screen {
    pub fn new() -> Self {
        Self::default()
    }

    /// Paints the frame. `all` repaints everything, for when the window's own copy was lost.
    /// Returns how many pixels were painted.
    pub fn present(&mut self, c: &mut Canvas, dc: HDC, all: bool) -> usize {
        let (w, h) = (c.w, c.h);
        if w <= 0 || h <= 0 {
            return 0;
        }
        let tiles = hash_tiles(c);
        let same = self.size == (w, h) && self.tiles.len() == tiles.len() && !all;
        let changed: Vec<bool> = if same { tiles.iter().zip(&self.tiles).map(|(a, b)| a != b).collect() } else { vec![true; tiles.len()] };
        self.tiles = tiles;
        self.size = (w, h);

        let mut painted = 0;
        for r in regions(&changed, w, h) {
            let need = (r.w() + TILE_W - 1) / TILE_W * TILE_W;
            if self.strip.as_ref().is_none_or(|s| s.w < need) {
                self.strip = None;
                self.strip = Strip::new(need.max(w));
            }
            let Some(s) = &self.strip else { return painted };
            let mut y = r.t;
            while y < r.b {
                let part = PxRect::new(r.l, y, r.r, (y + STRIP_H).min(r.b));
                // The bitmap is w * STRIP_H pixels and `part` is never larger than that.
                let px = unsafe { std::slice::from_raw_parts_mut(s.bits, (s.w * STRIP_H) as usize) };
                for row in 0..part.h() as usize {
                    px[row * s.w as usize..][..part.w() as usize].fill(0);
                }
                c.paint(px, s.w as usize, part, &mut self.tabs);
                unsafe {
                    let _ = BitBlt(dc, part.l, part.t, part.w(), part.h(), Some(s.dc), 0, 0, SRCCOPY);
                }
                painted += (part.w() * part.h()) as usize;
                y = part.b;
            }
        }
        // GDI may still be reading the strip. Finish before the next frame writes to it.
        unsafe {
            let _ = GdiFlush();
        }
        painted
    }

    /// Paints a frame into a picture, without a window.
    pub fn snapshot(c: &mut Canvas) -> Bitmap {
        let (w, h) = (c.w.max(1), c.h.max(1));
        let mut px = vec![0u32; (w * h) as usize].into_boxed_slice();
        c.paint(&mut px, w as usize, PxRect::new(0, 0, w, h), &mut CornerTables::default());
        Bitmap::new(w as u32, h as u32, px)
    }

    /// Frees the strip and forgets the last frame, so the next one repaints everything.
    pub fn trim(&mut self) {
        *self = Self::default();
    }
}

/// One hash per tile over everything that touches it, in painting order.
fn hash_tiles(c: &Canvas) -> Vec<u64> {
    let (cols, rows) = ((c.w + TILE_W - 1) / TILE_W, (c.h + TILE_H - 1) / TILE_H);
    let mut tiles = vec![FxHasher::default(); (cols * rows) as usize];
    for it in &c.items {
        let r = it.reach;
        for y in r.t / TILE_H..=(r.b - 1) / TILE_H {
            for x in r.l / TILE_W..=(r.r - 1) / TILE_W {
                it.hash.hash(&mut tiles[(y * cols + x) as usize]);
            }
        }
    }
    tiles.iter().map(|h| h.finish()).collect()
}

/// Joins changed tiles into as few rectangles as a simple pass can find.
fn regions(changed: &[bool], w: i32, h: i32) -> Vec<PxRect> {
    let cols = (w + TILE_W - 1) / TILE_W;
    let mut done: Vec<PxRect> = Vec::new();
    let mut open: Vec<PxRect> = Vec::new();
    for (y, row) in changed.chunks(cols as usize).enumerate() {
        let (t, b) = (y as i32 * TILE_H, ((y as i32 + 1) * TILE_H).min(h));
        let mut runs = Vec::new();
        let mut x = 0;
        while x < row.len() {
            if row[x] {
                let from = x;
                while x < row.len() && row[x] {
                    x += 1;
                }
                runs.push(PxRect::new(from as i32 * TILE_W, t, (x as i32 * TILE_W).min(w), b));
            } else {
                x += 1;
            }
        }
        // A run directly below an equal one extends it.
        for o in open.drain(..) {
            match runs.iter_mut().find(|r| r.l == o.l && r.r == o.r) {
                Some(r) => r.t = o.t,
                None => done.push(o),
            }
        }
        open = runs;
    }
    done.extend(open);
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Align, Color, Family, Fonts, Rect, Style};

    fn scene(c: &mut Canvas, hot: usize) {
        c.begin(1000, 700, 1.25);
        c.fill(Rect::new(0.0, 0.0, 800.0, 560.0), Color::hex(0x0f1013));
        for i in 0..14 {
            let r = Rect::new(20.0, 20.0 + i as f32 * 36.0, 700.0, 32.0);
            if i == hot {
                c.round(r, 6.0, Color::hex(0x17191d));
            }
            c.text(&format!("Row number {i}.txt"), r.inset(12.0, 0.0), Style::new(Family::Ui, 13.0, 400), Align::Left, Color::hex(0xf5f5f7));
        }
        c.shadow(Rect::new(300.0, 100.0, 200.0, 120.0), 8.0, 20.0, 6.0, Color::BLACK.a(0.5));
        c.round(Rect::new(300.0, 100.0, 200.0, 120.0), 8.0, Color::hex(0x22252b));
    }

    #[test]
    fn repainting_changed_tiles_gives_the_same_picture() {
        let mut c = Canvas::new(Fonts::new().unwrap());
        let mut tabs = CornerTables::default();
        scene(&mut c, 2);
        let before = hash_tiles(&c);
        let mut px = Screen::snapshot(&mut c).px;
        scene(&mut c, 9);
        let after = hash_tiles(&c);
        let changed: Vec<bool> = before.iter().zip(&after).map(|(a, b)| a != b).collect();
        let part = changed.iter().filter(|&&d| d).count();
        assert!(part > 0 && part < changed.len() / 3, "only two rows should repaint, got {part} of {}", changed.len());
        for r in regions(&changed, 1000, 700) {
            for y in r.t..r.b {
                px[(y * 1000 + r.l) as usize..(y * 1000 + r.r) as usize].fill(0);
            }
            let from = (r.t * 1000 + r.l) as usize;
            c.paint(&mut px[from..], 1000, r, &mut tabs);
        }
        assert!(px == Screen::snapshot(&mut c).px, "partial repaint differs from a full one");
    }

    #[test]
    fn regions_cover_exactly_the_changed_tiles() {
        // 4 by 3 tiles, last column and row cut short.
        let (w, h) = (4 * TILE_W - 10, 3 * TILE_H - 5);
        let f = [false, true, true, false, false, true, true, false, true, false, false, true];
        let rs = regions(&f, w, h);
        assert_eq!(rs.len(), 3);
        let total: i32 = rs.iter().map(|r| r.w() * r.h()).sum();
        assert_eq!(total, 2 * TILE_W * 2 * TILE_H + TILE_W * (TILE_H - 5) + (TILE_W - 10) * (TILE_H - 5));
    }
}
