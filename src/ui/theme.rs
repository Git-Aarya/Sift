//! Colours. A theme is a handful of base colours; every hover, selection and shadow is worked out
//! from them, so a custom theme needs only a few choices to look finished.

use gfx::Color;
use serde::{Deserialize, Serialize};
use syntax::Token;

mod hex {
    use gfx::Color;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(c: &Color, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&c.to_hex())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Color, D::Error> {
        let s = String::deserialize(d)?;
        Color::parse(&s).ok_or_else(|| serde::de::Error::custom("expected a colour such as #0047ff"))
    }
}

/// The base colours, as stored in a settings file.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Palette {
    pub name: String,
    pub dark: bool,
    /// The window itself, behind everything.
    #[serde(with = "hex")]
    pub back: Color,
    /// The sheet files are listed on.
    #[serde(with = "hex")]
    pub surface: Color,
    /// Menus, cards and fields.
    #[serde(with = "hex")]
    pub raised: Color,
    #[serde(with = "hex")]
    pub border: Color,
    #[serde(with = "hex")]
    pub text: Color,
    #[serde(with = "hex")]
    pub text2: Color,
    #[serde(with = "hex")]
    pub text3: Color,
    #[serde(with = "hex")]
    pub accent: Color,
    /// The accent when it is used for text or thin lines.
    #[serde(with = "hex")]
    pub link: Color,
    #[serde(with = "hex")]
    pub folder: Color,
}

impl Palette {
    /// The base colours by the names the theme editor shows.
    pub const PARTS: [(&'static str, &'static str); 10] = [
        ("Accent", "Buttons, selection and highlights"),
        ("Accent text", "Links and small coloured text"),
        ("Folders", "Folder icons"),
        ("Background", "Behind everything"),
        ("Surface", "The file list"),
        ("Raised", "Menus, cards and fields"),
        ("Borders", "Thin lines"),
        ("Text", "Names and titles"),
        ("Secondary text", "Dates, sizes and details"),
        ("Faint text", "Hints and headings"),
    ];
    pub fn part(&mut self, i: usize) -> &mut Color {
        match i {
            0 => &mut self.accent,
            1 => &mut self.link,
            2 => &mut self.folder,
            3 => &mut self.back,
            4 => &mut self.surface,
            5 => &mut self.raised,
            6 => &mut self.border,
            7 => &mut self.text,
            8 => &mut self.text2,
            _ => &mut self.text3,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn p(name: &str, dark: bool, back: u32, surface: u32, raised: u32, border: u32, text: u32, text2: u32, text3: u32, accent: u32, link: u32, folder: u32) -> Palette {
    let c = Color::hex;
    Palette { name: name.into(), dark, back: c(back), surface: c(surface), raised: c(raised), border: c(border), text: c(text), text2: c(text2), text3: c(text3), accent: c(accent), link: c(link), folder: c(folder) }
}

/// Built-in themes. The first dark and first light one are the defaults.
pub fn presets() -> Vec<Palette> {
    vec![
        p("Studio", true, 0x000000, 0x0f1013, 0x17191d, 0x23252b, 0xf5f5f7, 0xa1a1a6, 0x6e6e73, 0x0047ff, 0x5b8cff, 0x2f6bff),
        p("Studio Light", false, 0xeff1f5, 0xffffff, 0xffffff, 0xdfe2e8, 0x0b0c0e, 0x5a5d65, 0x868a93, 0x0047ff, 0x0047ff, 0x2f6bff),
        p("Graphite", true, 0x1a1a1c, 0x232326, 0x2d2d31, 0x3a3a3f, 0xf2f2f3, 0xb3b3b8, 0x808087, 0x3b82f6, 0x7db1ff, 0xf5c04f),
        p("Daylight", false, 0xf0f1f3, 0xfbfbfc, 0xffffff, 0xe0e1e5, 0x1a1a1c, 0x5c5d63, 0x8a8b92, 0x0067c0, 0x005fb8, 0xf5b83d),
        p("Midnight", true, 0x090d19, 0x0f1524, 0x172034, 0x243049, 0xe8ecf8, 0x9ba7c4, 0x66728f, 0x6d5cff, 0xa79bff, 0x7a86ff),
        p("Evergreen", true, 0x0a110f, 0x101a17, 0x172420, 0x243630, 0xe9f3ef, 0x9fb5ad, 0x687e76, 0x12915c, 0x4fd39c, 0x35b97f),
        p("Ember", true, 0x130f0d, 0x1c1613, 0x271f1a, 0x3b2f28, 0xf8f0ea, 0xc2afa3, 0x88776b, 0xe8551f, 0xff9a6b, 0xf08a4b),
        p("Orchid", true, 0x150e16, 0x1e1520, 0x291d2c, 0x3d2c41, 0xf7edf7, 0xc1abc3, 0x87728a, 0xc93c86, 0xff8fc8, 0xe06cab),
        p("Paper", false, 0xf3ede3, 0xfbf8f2, 0xfffdf9, 0xe2d8c8, 0x2a251f, 0x685f54, 0x978c7e, 0xb4552d, 0xa0481f, 0xd59a52),
        p("Lavender", false, 0xf0eef8, 0xfbfaff, 0xffffff, 0xe0dbef, 0x1d192a, 0x5d5774, 0x8d86a6, 0x6549f0, 0x5638e0, 0x8a75fb),
        p("Contrast", true, 0x000000, 0x000000, 0x0c0c0c, 0x8a8a8a, 0xffffff, 0xf0f0f0, 0xc8c8c8, 0x1a5cff, 0x8fb4ff, 0xffd60a),
    ]
}

/// A palette plus everything derived from it.
#[derive(Clone)]
pub struct Theme {
    pub p: Palette,
    /// Laid over whatever is underneath, so they work on any surface.
    pub hover: Color,
    pub press: Color,
    pub select: Color,
    pub select_hover: Color,
    /// Selection in a pane that doesn't have the keyboard.
    pub select_dim: Color,
    pub on_accent: Color,
    pub accent_hover: Color,
    pub field: Color,
    pub shadow: Color,
    pub scrim: Color,
    pub scroll: Color,
    pub good: Color,
    pub warn: Color,
    pub bad: Color,
}

impl std::ops::Deref for Theme {
    type Target = Palette;
    fn deref(&self) -> &Palette {
        &self.p
    }
}

impl Theme {
    pub fn new(p: Palette) -> Self {
        let ink = if p.dark { Color::WHITE } else { Color::BLACK };
        let k = if p.dark { 1.0 } else { 0.72 };
        Self {
            hover: ink.a(0.065 * k),
            press: ink.a(0.11 * k),
            select: p.accent.a(if p.dark { 0.30 } else { 0.14 }),
            select_hover: p.accent.a(if p.dark { 0.40 } else { 0.20 }),
            select_dim: ink.a(0.09 * k),
            on_accent: p.accent.ink(),
            accent_hover: p.accent.mix(Color::WHITE, 0.10),
            field: if p.dark { p.raised } else { p.surface.mix(p.back, 0.35) },
            shadow: Color::BLACK.a(if p.dark { 0.62 } else { 0.20 }),
            scrim: Color::BLACK.a(if p.dark { 0.55 } else { 0.28 }),
            scroll: ink.a(0.24),
            good: Color::hex(if p.dark { 0x34c759 } else { 0x1a8f3c }),
            warn: Color::hex(if p.dark { 0xffb340 } else { 0xb26a00 }),
            bad: Color::hex(if p.dark { 0xff6b6b } else { 0xd1242f }),
            p,
        }
    }

    /// The colour of a part of code or of formatted text.
    pub fn code(&self, t: Token) -> Color {
        let c = |dark: u32, light: u32| Color::hex(if self.dark { dark } else { light });
        match t {
            Token::Plain | Token::Strong => self.text,
            Token::Keyword => c(0xc99bff, 0x8b2fc9),
            Token::Type => c(0x6ad4c8, 0x0b7a75),
            Token::Function => c(0x7ab8ff, 0x1f5fcc),
            Token::String => c(0x9fd98a, 0x2a7d2e),
            Token::Number => c(0xf2b26b, 0xb35900),
            Token::Comment => self.text3,
            Token::Meta => c(0xe6c07b, 0x8a6100),
            Token::Name => c(0x8ac7ff, 0x1668b8),
            Token::Operator => self.text2,
            Token::Heading | Token::Link => self.link,
            Token::Added => self.good,
            Token::Removed => self.bad,
        }
    }
}

/// The colours people can give a tag or a folder.
pub const TAGS: [(&str, Color); 8] = [
    ("Red", Color::hex(0xff5a52)),
    ("Orange", Color::hex(0xff9f0a)),
    ("Yellow", Color::hex(0xf2c40f)),
    ("Green", Color::hex(0x34c759)),
    ("Teal", Color::hex(0x2dc5d6)),
    ("Blue", Color::hex(0x4b8bff)),
    ("Purple", Color::hex(0xb06cf0)),
    ("Gray", Color::hex(0x8e8e93)),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preset_is_readable() {
        for p in presets() {
            for bg in [p.back, p.surface, p.raised] {
                assert!(p.text.contrast(bg) >= 9.0, "{}: text on {bg:?}", p.name);
                assert!(p.text2.contrast(bg) >= 4.5, "{}: secondary text on {bg:?} is {}", p.name, p.text2.contrast(bg));
                assert!(p.link.contrast(bg) >= 4.0, "{}: links on {bg:?} are {}", p.name, p.link.contrast(bg));
            }
            // Names stay readable when their row is selected.
            let t = Theme::new(p.clone());
            assert!(p.text.contrast(t.select_hover.over(p.surface)) >= 6.0, "{}: selected row", p.name);
            assert!(t.on_accent.contrast(p.accent) >= 3.0, "{}: text on the accent", p.name);
            assert_eq!(p.dark, p.back.luminance() < 0.2);
        }
    }

    #[test]
    fn palettes_survive_json() {
        for p in presets() {
            let s = serde_json::to_string(&p).unwrap();
            assert_eq!(serde_json::from_str::<Palette>(&s).unwrap(), p);
        }
        assert!(serde_json::from_str::<Palette>("{\"name\":\"x\"}").is_err());
    }
}
