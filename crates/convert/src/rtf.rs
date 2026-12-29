//! The words of a rich text file. Not every PC has something that reads them out.

use std::collections::HashMap;

use windows::Win32::Globalization::{MultiByteToWideChar, MULTI_BYTE_TO_WIDE_CHAR_FLAGS};

/// Groups inside each other beyond this don't get a memory of their own.
const DEEPEST: usize = 500;

/// What holds inside a pair of braces, and ends with it.
#[derive(Clone, Copy)]
struct Group {
    /// Nothing in here is meant to be read.
    skip: bool,
    /// Words that are there but not shown.
    hidden: bool,
    /// The list of fonts.
    fonts: bool,
    /// How the letters beyond the usual ones are written.
    page: u32,
    /// How many letters follow one that is given by its number, for programs that don't know it.
    spare: usize,
}

pub fn is_rich(bytes: &[u8]) -> bool {
    bytes.trim_ascii_start().starts_with(b"{\\rtf")
}

/// The words, a paragraph per line, up to about `most` letters. Nothing if it is something else, or
/// if `stop` says so.
pub fn text(bytes: &[u8], most: usize, stop: &dyn Fn() -> bool) -> Option<String> {
    if !is_rich(bytes) {
        return None;
    }
    let mut r = Reader {
        b: bytes,
        at: 0,
        out: Vec::new(),
        raw: Vec::new(),
        now: Group { skip: false, hidden: false, fonts: false, page: 1252, spare: 1 },
        usual: 1252,
        first: None,
        fonts: HashMap::new(),
        font: 0,
        pass: 0,
    };
    let mut outer: Vec<Group> = Vec::new();
    let mut deeper = 0usize;
    let mut turns = 0u32;
    while let Some(&c) = r.b.get(r.at) {
        turns = turns.wrapping_add(1);
        if turns % 65_536 == 0 && stop() {
            return None;
        }
        if r.out.len() + r.raw.len() >= most {
            break;
        }
        r.at += 1;
        match c {
            b'{' => {
                r.flush();
                r.pass = 0;
                if outer.len() < DEEPEST { outer.push(r.now) } else { deeper += 1 }
            }
            b'}' => {
                r.flush();
                r.pass = 0;
                if deeper > 0 {
                    deeper -= 1;
                } else {
                    match outer.pop() {
                        Some(g) => r.now = g,
                        None => break,
                    }
                    if outer.is_empty() {
                        break;
                    }
                }
            }
            b'\\' => r.sign(),
            b'\r' | b'\n' => {}
            b'\t' => r.put('\t'),
            0..0x20 => {}
            _ => r.byte(c),
        }
    }
    r.flush();
    let mut said = String::from_utf16_lossy(&r.out);
    said.truncate(said.trim_end().len());
    Some(said)
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
    out: Vec<u16>,
    /// Letters that still have to be looked up.
    raw: Vec<u8>,
    now: Group,
    /// What counts where no font says anything else.
    usual: u32,
    /// The font that text without one has.
    first: Option<i32>,
    fonts: HashMap<i32, u32>,
    font: i32,
    /// How many letters still stand for the one before them.
    pass: usize,
}

impl Reader<'_> {
    /// Whether what comes now is for nobody.
    fn quiet(&self) -> bool {
        self.now.skip || self.now.hidden
    }
    fn byte(&mut self, c: u8) {
        if self.pass > 0 {
            self.pass -= 1;
        } else if !self.quiet() {
            self.raw.push(c);
            // A space is never half of a letter.
            if c == b' ' && self.raw.len() > 32_768 {
                self.flush();
            }
        }
    }
    fn put(&mut self, c: char) {
        if self.pass > 0 {
            self.pass -= 1;
        } else if !self.quiet() {
            self.flush();
            self.out.extend_from_slice(c.encode_utf16(&mut [0; 2]));
        }
    }
    fn flush(&mut self) {
        if self.raw.is_empty() {
            return;
        }
        if self.raw.is_ascii() {
            self.out.extend(self.raw.iter().map(|&b| b as u16));
        } else {
            let at = self.out.len();
            self.out.resize(at + self.raw.len(), 0);
            let look = |page: u32, out: &mut [u16]| unsafe { MultiByteToWideChar(page, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), &self.raw, Some(out)) }.max(0) as usize;
            let mut n = look(self.now.page, &mut self.out[at..]);
            if n == 0 {
                n = look(1252, &mut self.out[at..]);
            }
            self.out.truncate(at + n);
        }
        self.raw.clear();
    }
    /// How the letters of a font are written.
    fn page_of(&self, font: i32) -> u32 {
        self.fonts.get(&font).copied().unwrap_or(self.usual)
    }

    /// What follows a backslash.
    fn sign(&mut self) {
        let Some(&c) = self.b.get(self.at) else { return };
        if !c.is_ascii_alphabetic() {
            self.at += 1;
            match c {
                b'\'' => {
                    let hex = |c: Option<&u8>| c.and_then(|&c| (c as char).to_digit(16)).map(|d| d as u8);
                    if let (Some(a), Some(b)) = (hex(self.b.get(self.at)), hex(self.b.get(self.at + 1))) {
                        self.at += 2;
                        self.byte(a << 4 | b);
                    }
                }
                b'\\' | b'{' | b'}' => self.byte(c),
                b'~' => self.put(' '),
                b'_' => self.put('-'),
                b'\r' | b'\n' => self.put('\n'),
                // Only programs that know what comes now should read it.
                b'*' => self.now.skip = true,
                _ => {}
            }
            return;
        }
        let start = self.at;
        while self.b.get(self.at).is_some_and(u8::is_ascii_alphabetic) && self.at - start < 32 {
            self.at += 1;
        }
        let word = std::str::from_utf8(&self.b[start..self.at]).unwrap_or_default();
        let digits = self.at + (self.b.get(self.at) == Some(&b'-')) as usize;
        let mut end = digits;
        while self.b.get(end).is_some_and(u8::is_ascii_digit) && end - digits < 10 {
            end += 1;
        }
        let number = (end > digits).then(|| std::str::from_utf8(&self.b[self.at..end]).ok()?.parse::<i32>().ok()).flatten();
        if end > digits {
            self.at = end;
        }
        // One space ends the word and doesn't belong to the text.
        if self.b.get(self.at) == Some(&b' ') {
            self.at += 1;
        }
        self.word(word, number);
    }

    fn word(&mut self, word: &str, number: Option<i32>) {
        if word == "bin" {
            self.at = self.at.saturating_add(number.unwrap_or(0).max(0) as usize).min(self.b.len());
            return;
        }
        // Whatever it is, it is one of the signs that stand for the letter before.
        if self.pass > 0 && word != "u" && word != "uc" {
            self.pass -= 1;
            return;
        }
        let on = number != Some(0);
        match word {
            "par" | "line" | "sect" | "page" | "column" | "softline" | "row" | "nestrow" => self.put('\n'),
            "tab" | "cell" | "nestcell" => self.put('\t'),
            "emdash" => self.put('\u{2014}'),
            "endash" => self.put('\u{2013}'),
            "bullet" => self.put('\u{2022}'),
            "lquote" => self.put('\u{2018}'),
            "rquote" => self.put('\u{2019}'),
            "ldblquote" => self.put('\u{201c}'),
            "rdblquote" => self.put('\u{201d}'),
            "emspace" | "enspace" | "qmspace" => self.put(' '),
            "u" => {
                let unit = number.unwrap_or(0) as u16;
                if !self.quiet() && unit != 0 {
                    self.flush();
                    self.out.push(unit);
                }
                self.pass = self.now.spare;
            }
            "uc" => self.now.spare = number.unwrap_or(1).clamp(0, 100) as usize,
            "ansicpg" => {
                self.flush();
                self.usual = number.filter(|n| *n > 0).unwrap_or(1252) as u32;
                self.now.page = self.usual;
            }
            "mac" | "pc" | "pca" => {
                self.usual = match word { "mac" => 10_000, "pc" => 437, _ => 850 };
                self.now.page = self.usual;
            }
            "deff" => self.first = number,
            "f" if self.now.fonts => self.font = number.unwrap_or(0),
            "f" => {
                self.flush();
                self.now.page = self.page_of(number.unwrap_or(0));
            }
            "plain" => {
                self.flush();
                self.now.page = self.first.map_or(self.usual, |f| self.page_of(f));
            }
            "fcharset" if self.now.fonts => {
                if let Some(page) = page_of_set(number.unwrap_or(1)).filter(|_| self.fonts.len() < 10_000) {
                    self.fonts.insert(self.font, page);
                }
            }
            "fonttbl" => (self.now.skip, self.now.fonts) = (true, true),
            // The words in a box that was drawn, which are inside of something to leave out.
            "shptxt" => self.now.skip = false,
            "v" | "deleted" => {
                self.flush();
                self.now.hidden = on;
            }
            "colortbl" | "stylesheet" | "info" | "pict" | "objdata" | "objclass" | "objname" | "fldinst" | "shprslt" | "nonshppict" | "listtable" | "listoverridetable" | "revtbl" | "filetbl" | "ftnsep"
            | "ftnsepc" | "aftnsep" | "aftnsepc" | "header" | "headerl" | "headerr" | "headerf" | "footer" | "footerl" | "footerr" | "footerf" | "xe" | "tc" | "bkmkstart" | "bkmkend" | "sn" | "sv" => {
                self.now.skip = true;
            }
            _ => {}
        }
    }
}

/// The way of writing that belongs to a set of characters.
fn page_of_set(set: i32) -> Option<u32> {
    Some(match set {
        0 => 1252,
        77 => 10_000,
        128 => 932,
        129 => 949,
        130 => 1361,
        134 => 936,
        136 => 950,
        161 => 1253,
        162 => 1254,
        163 => 1258,
        177 => 1255,
        178 => 1256,
        186 => 1257,
        204 => 1251,
        222 => 874,
        238 => 1250,
        254 => 437,
        255 => 850,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(s: &str) -> String {
        text(s.as_bytes(), 100_000, &|| false).unwrap_or_else(|| "nothing".into())
    }

    #[test]
    fn words_and_signs() {
        assert_eq!(said(r"{\rtf1\ansi Red roses\par and\tab violets}"), "Red roses\nand\tviolets");
        assert_eq!(said("{\\rtf1 one\\\r\ntwo \\{three\\} \\\\ four\r\nfive\\~six}"), "one\ntwo {three} \\ fourfive six");
        assert_eq!(said(r"{\rtf1 \ldblquote Yes\rdblquote  \endash  it\rquote s}"), "\u{201c}Yes\u{201d} \u{2013} it\u{2019}s");
        assert_eq!(said(r"{\rtf1 a{\b bold}b{\i0 c}}rest"), "aboldbc");
        assert_eq!(said(r"{\rtf1\trowd one\cell two\cell\row three\cell\row}"), "one\ttwo\t\nthree");
        assert_eq!(said("plain text"), "nothing");
        assert_eq!(said(r"{\rtf1}"), "");
    }

    #[test]
    fn what_nobody_reads() {
        let head = r"{\rtf1\ansi{\fonttbl{\f0\fswiss Arial;}{\f1 Times;}}{\colortbl;\red0\green0\blue0;}{\stylesheet{\s0 Normal;}}{\info{\title Secret}{\author Someone}}{\*\generator Riched20;}";
        assert_eq!(said(&format!(r"{head}{{\header Top}}\pard\f0 Words{{\pict\pngblip 89504e47}} here{{\*\bkmkstart x}}.\par}}")), "Words here.");
        assert_eq!(said(r#"{\rtf1 See {\field{\*\fldinst HYPERLINK "https://example.com"}{\fldrslt the page}} now}"#), "See the page now");
        assert_eq!(said(r"{\rtf1 a{\v hidden}b\v c\v0 d}"), "abd");
        // What is left out stays out, even when something in it is shown.
        assert_eq!(said(r"{\rtf1{\stylesheet{\s0\v0 Normal;}}{\header\deleted0 Top}{\*\htmltag72 <p>\v0 x}\htmlrtf {\htmlrtf0 Words\htmlrtf\par}\htmlrtf0 here}"), "Words\nhere");
        assert_eq!(said(r"{\rtf1 a{\shp{\*\shpinst\shpleft0{\sp{\sn x}{\sv 1}}{\shptxt in a box\par}}{\shprslt in a box}}b}"), "ain a box\nb");
        assert_eq!(said("{\\rtf1 a{\\pict\\bin5 }}}}}x}b}"), "ab");
    }

    #[test]
    fn letters_of_all_kinds() {
        assert_eq!(said(r"{\rtf1\ansi\ansicpg1252 Gr\'fc\'dfe und Caf\'e9}"), "Gr\u{fc}\u{df}e und Caf\u{e9}");
        assert_eq!(said(r"{\rtf1\ansi\ansicpg1250 \'b9 \'e6}"), "\u{105} \u{107}");
        let fonts = r"{\fonttbl{\f0\fcharset0 Arial;}{\f1\fcharset204 Arial Cyr;}{\f2\fcharset128 MS Gothic;}{\f3\fcharset2 Symbol;}}";
        assert_eq!(said(&format!(r"{{\rtf1\ansi{fonts}\f1 \'cc\'e8\'f0{{\f0  \'e9}} \'e4\plain \'e4}}")), "\u{41c}\u{438}\u{440} \u{e9} \u{434}\u{e4}");
        // The second half of a letter may be an ordinary one.
        assert_eq!(said(&format!(r"{{\rtf1\ansi{fonts}\f2 \'83\'65\'83X\'83g}}")), "\u{30c6}\u{30b9}\u{30c8}");
        assert_eq!(said(r"{\rtf1 \u8364?5 \u26085\'93\u26412\'96{\uc0\u233 x}\uc2\u233 ab.}"), "\u{20ac}5 \u{65e5}\u{672c}\u{e9}x\u{e9}.");
        assert_eq!(said(r"{\rtf1 \u-10179?\u-8704?!}"), "\u{1f600}!");
        assert_eq!(said(r"{\rtf1\ud\u8211\endash x\u8211 {y}}"), "\u{2013}x\u{2013}y");
    }

    #[test]
    fn damaged_ones() {
        for s in ["{\\rtf1", "{\\rtf1 a\\", "{\\rtf1 a\\'", "{\\rtf1 a\\'4", "{\\rtf1 a\\u", "{\\rtf1 a}}}}}}", "{\\rtf1 a\\bin99999999999 x", "{\\rtf1 a\\bin-5 {{{", "{\\rtf1 a\\u99999999999?"] {
            assert!(said(s).starts_with('a') || said(s).is_empty(), "{s}");
        }
        let deep = format!("{{\\rtf1 {}a{}b}}", "{".repeat(100_000), "}".repeat(100_000));
        assert_eq!(said(&deep), "ab");
        let mut n = 99u32;
        let mut next = move || {
            n ^= n << 13;
            n ^= n >> 17;
            n ^= n << 5;
            n as usize
        };
        let parts = ["{", "}", "\\", "\\'e4", "\\u8364", "\\uc3", "\\f1", "\\fonttbl", "\\fcharset128", "\\*", "\\bin3", "\\v", "\\par", " ", "x", "\\'8", "-", "7", "\u{e9}", "\\ansicpg932", "\\ansicpg99999"];
        for _ in 0..3000 {
            let s: String = (0..next() % 40).map(|_| parts[next() % parts.len()]).collect();
            let _ = said(&format!("{{\\rtf1{s}"));
        }
        assert_eq!(text(b"{\\rtf1 aaaaaaaa\\par bbbb}", 5, &|| false).as_deref(), Some("aaaaa"));
        // Nothing but letters, more than fit at once.
        let long = "word ".repeat(30_000);
        // The last letter is a space, which goes.
        assert_eq!(said(&format!("{{\\rtf1 {long}")).len(), 99_999);
        assert_eq!(text(format!("{{\\rtf1 {long}").as_bytes(), usize::MAX, &|| false).unwrap(), long.trim_end());
    }
}
