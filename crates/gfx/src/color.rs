/// A colour as `0xAARRGGBB`, not premultiplied.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Default)]
pub struct Color(pub u32);

impl std::fmt::Debug for Color {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "#{:08x}", self.0)
    }
}

impl Color {
    pub const CLEAR: Color = Color(0);
    pub const WHITE: Color = Color(0xffff_ffff);
    pub const BLACK: Color = Color(0xff00_0000);

    /// An opaque colour from `0xRRGGBB`.
    pub const fn hex(rgb: u32) -> Self {
        Color(0xff00_0000 | rgb)
    }
    pub const fn r(self) -> u32 {
        (self.0 >> 16) & 255
    }
    pub const fn g(self) -> u32 {
        (self.0 >> 8) & 255
    }
    pub const fn b(self) -> u32 {
        self.0 & 255
    }
    pub const fn alpha(self) -> u32 {
        self.0 >> 24
    }
    pub fn rgba(r: f32, g: f32, b: f32, a: f32) -> Self {
        let c = |v: f32| (v.clamp(0.0, 255.0) + 0.5) as u32;
        Color(c(a * 255.0) << 24 | c(r) << 16 | c(g) << 8 | c(b))
    }
    /// The same colour with its opacity multiplied by `a`.
    pub fn a(self, a: f32) -> Self {
        let v = (self.alpha() as f32 * a.clamp(0.0, 1.0) + 0.5) as u32;
        Color(self.0 & 0x00ff_ffff | v << 24)
    }
    pub fn opaque(self) -> Self {
        Color(self.0 | 0xff00_0000)
    }
    /// From this colour (`t` = 0) to `o` (`t` = 1).
    pub fn mix(self, o: Color, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let m = |a: u32, b: u32| a as f32 + (b as f32 - a as f32) * t;
        Color::rgba(m(self.r(), o.r()), m(self.g(), o.g()), m(self.b(), o.b()), m(self.alpha(), o.alpha()) / 255.0)
    }
    /// What this colour looks like painted on top of `bg`.
    pub fn over(self, bg: Color) -> Self {
        let a = self.alpha() as f32 / 255.0;
        let m = |s: u32, d: u32| s as f32 * a + d as f32 * (1.0 - a);
        let out = a + bg.alpha() as f32 / 255.0 * (1.0 - a);
        Color::rgba(m(self.r(), bg.r()), m(self.g(), bg.g()), m(self.b(), bg.b()), out)
    }
    /// Relative luminance, from 0 (black) to 1 (white), as WCAG defines it.
    pub fn luminance(self) -> f32 {
        let l = |v: u32| {
            let c = v as f32 / 255.0;
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * l(self.r()) + 0.7152 * l(self.g()) + 0.0722 * l(self.b())
    }
    /// WCAG contrast ratio between two opaque colours, from 1 to 21.
    pub fn contrast(self, o: Color) -> f32 {
        let (a, b) = (self.luminance() + 0.05, o.luminance() + 0.05);
        a.max(b) / a.min(b)
    }
    /// Black or white, whichever is easier to read on this colour.
    pub fn ink(self) -> Color {
        // White is kept a little past the exact midpoint: it reads better on saturated blues and reds.
        if self.contrast(Color::WHITE) >= 3.0 {
            Color::WHITE
        } else {
            Color::hex(0x0b0c0e)
        }
    }
    /// Hue in degrees, then saturation and value from 0 to 1.
    pub fn to_hsv(self) -> (f32, f32, f32) {
        let (r, g, b) = (self.r() as f32 / 255.0, self.g() as f32 / 255.0, self.b() as f32 / 255.0);
        let max = r.max(g).max(b);
        let d = max - r.min(g).min(b);
        let h = if d == 0.0 {
            0.0
        } else if max == r {
            60.0 * ((g - b) / d).rem_euclid(6.0)
        } else if max == g {
            60.0 * ((b - r) / d + 2.0)
        } else {
            60.0 * ((r - g) / d + 4.0)
        };
        (h, if max == 0.0 { 0.0 } else { d / max }, max)
    }
    pub fn from_hsv(h: f32, s: f32, v: f32) -> Self {
        let c = v * s;
        let x = c * (1.0 - ((h / 60.0).rem_euclid(2.0) - 1.0).abs());
        let (r, g, b) = match (h.rem_euclid(360.0) / 60.0) as u32 {
            0 => (c, x, 0.0),
            1 => (x, c, 0.0),
            2 => (0.0, c, x),
            3 => (0.0, x, c),
            4 => (x, 0.0, c),
            _ => (c, 0.0, x),
        };
        let m = v - c;
        Color::rgba((r + m) * 255.0, (g + m) * 255.0, (b + m) * 255.0, 1.0)
    }
    /// Reads `#rgb`, `#rrggbb` or `#rrggbbaa`. The `#` is optional.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim().trim_start_matches('#');
        if !s.is_ascii() || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let v = u32::from_str_radix(s, 16).ok()?;
        match s.len() {
            3 => {
                let (r, g, b) = (v >> 8, v >> 4 & 15, v & 15);
                Some(Color::hex(r * 17 << 16 | g * 17 << 8 | b * 17))
            }
            6 => Some(Color::hex(v)),
            8 => Some(Color(v >> 8 | (v & 255) << 24)),
            _ => None,
        }
    }
    pub fn to_hex(self) -> String {
        if self.alpha() == 255 {
            format!("#{:06x}", self.0 & 0x00ff_ffff)
        } else {
            format!("#{:06x}{:02x}", self.0 & 0x00ff_ffff, self.alpha())
        }
    }
    /// Premultiplied, as the pixel buffers store it.
    #[inline]
    pub fn premul(self) -> u32 {
        let a = self.alpha();
        if a == 255 {
            return self.0;
        }
        let m = |v: u32| (v * a + 127) / 255;
        a << 24 | m(self.r()) << 16 | m(self.g()) << 8 | m(self.b())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips() {
        for s in ["#0047ff", "#0f1013", "#0047ff2e"] {
            assert_eq!(Color::parse(s).unwrap().to_hex(), s);
        }
        assert_eq!(Color::parse("fff"), Some(Color::WHITE));
        assert_eq!(Color::parse("#12"), None);
        assert_eq!(Color::parse("#gggggg"), None);
        assert_eq!(Color::parse("é"), None);
    }

    #[test]
    fn hsv_round_trips() {
        for c in [0x0047ff, 0x34c759, 0xff6b6b, 0x808080, 0x000000, 0xffffff] {
            let c = Color::hex(c);
            let (h, s, v) = c.to_hsv();
            let d = Color::from_hsv(h, s, v);
            assert!((c.r() as i32 - d.r() as i32).abs() <= 1 && (c.g() as i32 - d.g() as i32).abs() <= 1 && (c.b() as i32 - d.b() as i32).abs() <= 1, "{c:?} {d:?}");
        }
    }

    #[test]
    fn ink_is_readable() {
        assert_eq!(Color::hex(0x0047ff).ink(), Color::WHITE);
        assert_ne!(Color::hex(0xffe066).ink(), Color::WHITE);
    }
}
