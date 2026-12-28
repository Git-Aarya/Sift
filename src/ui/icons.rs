//! Sift's own file and folder icons, drawn from shapes so they stay sharp at any size and follow
//! the theme.

use std::sync::Arc;

use gfx::{Align, Bitmap, Color, Family, FxMap, Layer, Paint, Rect, Shape, Style};

use super::{glyph, Ui};
use crate::sys::kind::Kind;

/// Icons are drawn on a 32 by 32 grid.
const GRID: f32 = 32.0;

#[derive(Default)]
pub struct Icons {
    drawn: FxMap<(Art, u32), Arc<Bitmap>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Art {
    Folder(Color),
    File(Kind),
}

/// The colour people learn to recognise a type by.
pub fn color(kind: Kind) -> Color {
    Color::hex(match kind {
        Kind::Folder => 0x2f6bff,
        Kind::Image => 0x16ad8a,
        Kind::Video => 0x9b5cf6,
        Kind::Audio => 0xf0487f,
        Kind::Pdf => 0xe8413a,
        Kind::Document => 0x2f7cf6,
        Kind::Sheet => 0x1f9d57,
        Kind::Slides => 0xee7330,
        Kind::Text => 0x78818f,
        Kind::Code => 0x5a67d8,
        Kind::Data => 0x0e9bb8,
        Kind::Web => 0x2a9fdc,
        Kind::Archive => 0xd39a1c,
        Kind::Font => 0x96754b,
        Kind::Model => 0xd6568f,
        Kind::Ebook => 0xb3673a,
        Kind::Mail => 0x4a8bd6,
        Kind::Database => 0x5b7bc0,
        Kind::DiskImage => 0x7f8694,
        Kind::App | Kind::Installer | Kind::Shortcut => 0x687285,
        Kind::System => 0x646b78,
        Kind::Other => 0x828997,
    })
}

fn folder(c: Color) -> Vec<Layer> {
    let dark = c.mix(Color::BLACK, 0.24);
    let light = c.mix(Color::WHITE, 0.22);
    vec![
        // The back, with its tab.
        Layer { shape: Shape::svg("M2.5 8.2A2.7 2.7 0 0 1 5.2 5.5h6.5c.8 0 1.5.3 2 .9L15.4 8.300h11.4a2.700 2.700 0 0 1 2.700 2.700V20h-27z"), paint: Paint::Vertical(dark, c.mix(Color::BLACK, 0.12), 5.0, 14.0) },
        // A sheet of paper peeking out.
        Layer { shape: Shape::rect(5.0, 10.0, 22.0, 8.0, 1.2), paint: Paint::Flat(Color::WHITE.a(0.55)) },
        // The front.
        Layer { shape: Shape::rect(2.5, 11.8, 27.0, 15.0, 2.7), paint: Paint::Vertical(light, c, 11.8, 26.8) },
        // Light catching its upper edge.
        Layer { shape: Shape::rect(4.6, 11.8, 22.8, 0.7, 0.3), paint: Paint::Flat(Color::WHITE.a(0.34)) },
    ]
}

fn page(kind: Kind) -> Vec<Layer> {
    let c = color(kind);
    let white = |s: Shape| Layer { shape: s, paint: Paint::Flat(Color::WHITE.a(0.94)) };
    let mut v = vec![
        Layer { shape: Shape::svg("M8.2 2.5H18.600L26.500 10.400V26.800a2.700 2.700 0 0 1-2.700 2.700H8.200a2.700 2.700 0 0 1-2.700-2.700V5.200A2.700 2.700 0 0 1 8.200 2.500z"), paint: Paint::Vertical(c.mix(Color::WHITE, 0.16), c.mix(Color::BLACK, 0.06), 2.5, 29.5) },
        Layer { shape: Shape::svg("M18.600 2.500L26.500 10.400H20.800a2.200 2.200 0 0 1-2.200-2.200z"), paint: Paint::Flat(c.mix(Color::WHITE, 0.55)) },
    ];
    let line = |y: f32, w: f32| white(Shape::rect(10.0, y, w, 1.8, 0.9));
    match kind {
        Kind::Text | Kind::Document | Kind::Pdf | Kind::Ebook => v.extend([line(14.0, 12.0), line(18.2, 12.0), line(22.4, 7.5)]),
        Kind::Sheet => {
            v.push(white(Shape::rect(9.5, 13.5, 13.0, 11.0, 1.4)));
            let cut = |s: Shape| Layer { shape: s, paint: Paint::Flat(c) };
            v.extend([cut(Shape::rect(9.5, 16.6, 13.0, 1.1, 0.0)), cut(Shape::rect(9.5, 20.3, 13.0, 1.1, 0.0)), cut(Shape::rect(13.6, 13.5, 1.1, 11.0, 0.0))]);
        }
        Kind::Slides => {
            v.push(white(Shape::rect(9.2, 14.0, 13.6, 10.0, 1.5)));
            let bar = |x: f32, h: f32| Layer { shape: Shape::rect(x, 22.0 - h, 2.0, h, 0.4), paint: Paint::Flat(c) };
            v.extend([bar(11.8, 2.8), bar(15.0, 4.6), bar(18.2, 6.2)]);
        }
        Kind::Archive => {
            for i in 0..5 {
                v.push(white(Shape::rect(if i % 2 == 0 { 11.0 } else { 13.4 }, 4.6 + i as f32 * 2.4, 2.4, 1.7, 0.3)));
            }
            v.push(Layer { shape: Shape::rect(10.6, 17.4, 5.6, 7.0, 1.5).less(Shape::rect(12.4, 20.8, 2.0, 2.0, 0.6)), paint: Paint::Flat(Color::WHITE.a(0.94)) });
        }
        Kind::App | Kind::Installer | Kind::Shortcut => {
            v.push(Layer { shape: Shape::rect(9.2, 13.6, 13.6, 10.8, 1.7).less(Shape::rect(10.7, 17.2, 10.6, 5.7, 0.6)), paint: Paint::Flat(Color::WHITE.a(0.94)) });
        }
        Kind::Database => {
            for i in 0..3 {
                v.push(white(Shape::rect(10.0, 13.2 + i as f32 * 4.0, 12.0, 3.0, 1.5)));
            }
        }
        Kind::Model => {
            v.push(white(Shape::svg("M16 12.600l5.600 3.100v6.400L16 25.200l-5.600-3.100v-6.400z")));
            v.push(Layer { shape: Shape::line(&[(10.9, 16.0), (16.0, 18.9), (21.1, 16.0)], 1.1).and(Shape::line(&[(16.0, 18.9), (16.0, 24.6)], 1.1)), paint: Paint::Flat(c) });
        }
        _ => {}
    }
    v
}

/// Kinds whose mark is a character and not a shape.
fn mark(kind: Kind) -> Option<(char, f32)> {
    Some(match kind {
        Kind::Image => (glyph::PICTURE, 0.40),
        Kind::Video => (glyph::PLAY, 0.36),
        Kind::Audio => (glyph::MUSIC, 0.40),
        Kind::Code => (glyph::CODE, 0.42),
        Kind::Web => (glyph::GLOBE, 0.38),
        Kind::Font => (glyph::FONT, 0.40),
        Kind::Mail => (glyph::MAIL, 0.38),
        Kind::DiskImage => (glyph::DISC, 0.40),
        Kind::System => (glyph::SETTINGS, 0.36),
        _ => return None,
    })
}

impl Icons {
    pub fn clear(&mut self) {
        self.drawn.clear();
    }

    fn get(&mut self, art: Art, px: u32) -> Arc<Bitmap> {
        // One theme needs about 25 of these per size. Zooming the grid makes many sizes.
        if self.drawn.len() > 160 {
            self.drawn.clear();
        }
        self.drawn
            .entry((art, px))
            .or_insert_with(|| {
                let layers = match art {
                    Art::Folder(c) => folder(c),
                    Art::File(k) => page(k),
                };
                Arc::new(Bitmap::icon(&layers, GRID, px))
            })
            .clone()
    }

    /// Draws a folder in a square of side `s` centred on `r`, with an optional symbol on its front.
    pub fn folder(&mut self, ui: &mut Ui, r: Rect, s: f32, c: Color, symbol: Option<char>, alpha: f32) {
        let b = r.center(s, s);
        let img = self.get(Art::Folder(c), (s * ui.c.scale).round() as u32);
        ui.c.image(&img, b, 0.0, alpha);
        if let Some(ch) = symbol {
            let ink = if c.luminance() > 0.5 { Color::BLACK.a(0.55) } else { Color::WHITE.a(0.92) };
            ui.c.icon(ch, Rect::new(b.x, b.y + s * 0.37, s, s * 0.46), s * 0.32, ink.a(alpha));
        }
    }

    pub fn file(&mut self, ui: &mut Ui, r: Rect, s: f32, kind: Kind, ext: &[u8], alpha: f32) {
        let b = r.center(s, s);
        let img = self.get(Art::File(kind), (s * ui.c.scale).round() as u32);
        ui.c.image(&img, b, 0.0, alpha);
        let ink = Color::WHITE.a(0.95 * alpha);
        let big = s >= 44.0;
        if let Some((ch, k)) = mark(kind) {
            let y = if big { 0.36 } else { 0.38 };
            ui.c.icon(ch, Rect::new(b.x, b.y + s * y, s, s * 0.42), s * k, ink);
        } else if kind == Kind::Data {
            let st = Style::new(Family::Mono, s * 0.34, 700);
            ui.c.text("{ }", Rect::new(b.x, b.y + s * 0.40, s, s * 0.40), st, Align::Center, ink);
        }
        // Room for the extension only on large icons, and only where the shape leaves space for it.
        if big && !ext.is_empty() && ext.len() <= 5 {
            let st = Style::new(Family::Ui, s * 0.115, 700);
            let label = String::from_utf8_lossy(ext).to_uppercase();
            let c = Color::WHITE.a(0.82 * alpha);
            ui.c.text(&label, Rect::new(b.x + s * 0.22, b.y + s * 0.11, s * 0.36, s * 0.16), st, Align::Left, c);
        }
    }
}
