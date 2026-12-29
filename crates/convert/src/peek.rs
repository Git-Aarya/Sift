//! What a file says, read for looking at it: text with its colours, formatted pages and tables.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde::{Deserialize, Serialize};
use syntax::markdown::{self, Block};
use syntax::Token;

use super::data::{cells, decode_text, notebook_pages, separated};
use super::sheet::{self, Table};
use super::{docx, html, words, Control, Error, Result};

/// How to look at a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum How {
    /// The way that suits it best.
    #[default]
    Auto,
    /// Its text, even where it could be shown formatted.
    Source,
    /// The way a web page reads.
    Page,
    /// Byte by byte.
    Hex,
}

pub enum Said {
    Text(Text),
    /// Formatted text.
    Page(Vec<Block>),
    /// Tables by name. Most files have one, without a name.
    Table(Vec<Sheet>),
    /// Nothing anyone could read.
    Nothing,
}

pub struct Text {
    pub text: String,
    /// The language it is written in. Nothing for plain text.
    pub lang: Option<&'static str>,
    /// What each stretch of it is, as (where it ends, what it is), without gaps.
    pub parts: Vec<(u32, Token)>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Sheet {
    pub name: String,
    pub cells: Table,
    /// How many rows there are in all. Only the first ones are here.
    pub rows: usize,
}

pub struct Peek {
    pub said: Said,
    /// How large the file is, and which part of it this is.
    pub size: u64,
    pub from: u64,
    pub to: u64,
    /// The other way it can be shown.
    pub other: Option<How>,
}

/// More text than this at once is of no use to anyone who is only looking.
const MOST: u64 = 1 << 20;
/// Documents have to be read as a whole.
const LARGEST: u64 = 80 << 20;
const MOST_ROWS: usize = 1000;
const MOST_COLUMNS: usize = 100;
/// How much is shown byte by byte.
const HEX: u64 = 64 << 10;

/// Looks into a file. `name` decides what it is, as `path` may be a copy with another name. With
/// `from`, only what comes after that many bytes is read, for files that are still being written.
/// `end` starts near the end, where a log is most interesting.
pub fn peek(path: &Path, name: &str, how: How, from: Option<u64>, end: bool, c: &Control) -> Result<Peek> {
    let mut f = File::open(path)?;
    let size = f.metadata()?.len();
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default();
    let whole = |said, other| Ok(Peek { said, size, from: 0, to: size, other });
    if how == How::Hex {
        let mut b = Vec::new();
        f.take(HEX).read_to_end(&mut b)?;
        let to = b.len() as u64;
        return Ok(Peek { said: Said::Text(hex(&b)), size, from: 0, to, other: Some(How::Auto) });
    }
    if from.is_none() && size <= LARGEST {
        match (ext.as_str(), how) {
            ("docx" | "docm" | "dotx", _) => {
                let blocks = docx::read(path)?;
                return whole(if blocks.is_empty() { Said::Nothing } else { Said::Page(blocks) }, None);
            }
            ("xlsx" | "xlsm" | "xltx", _) => return whole(Said::Table(sheet::read(path, c)?.into_iter().map(|(n, t)| cut(n, t)).collect()), None),
            ("doc" | "rtf" | "odt" | "ods" | "odp" | "xls" | "ppt" | "pptx" | "pptm" | "ppsx" | "potx", _) => {
                let stop = || c.check().is_err();
                let said = words(path, MOST as usize, &stop).filter(|s| !s.trim().is_empty()).map_or(Said::Nothing, |s| Said::Text(plain(s)));
                return whole(said, None);
            }
            _ => {}
        }
    }

    // How it is written shows at the start, wherever the reading starts.
    let mut mark = [0u8; 2];
    let wide = f.read(&mut mark)? == 2 && (mark == [0xff, 0xfe] || mark == [0xfe, 0xff]);
    let at = match from {
        Some(n) if n > size => return Err(Error::Cancelled),
        Some(n) => n.max(size.saturating_sub(MOST)),
        None if end => size.saturating_sub(MOST),
        None => 0,
    };
    let at = if wide { at & !1 } else { at };
    f.seek(SeekFrom::Start(at))?;
    let mut b = Vec::with_capacity((size - at).min(MOST) as usize + 1);
    f.take(MOST).read_to_end(&mut b)?;
    c.check()?;
    let mut to = at + b.len() as u64;
    let mut start = at;
    if at > 0 && from.is_none_or(|n| n != at) {
        // Started in the middle, so the first line is only part of one.
        if let Some(i) = b.iter().position(|c| *c == b'\n').filter(|_| !wide) {
            b.drain(..=i);
            start += i as u64 + 1;
        }
    }
    if from.is_some() {
        // A character may not have been written completely yet.
        let keep = whole_characters(&b, wide);
        to -= (b.len() - keep) as u64;
        b.truncate(keep);
    } else if to < size {
        if let Some(i) = b.iter().rposition(|c| *c == b'\n').filter(|_| !wide) {
            to -= (b.len() - i - 1) as u64;
            b.truncate(i + 1);
        }
    }
    if from.is_none() && !is_text(&b) {
        return Ok(Peek { said: Said::Nothing, size, from: 0, to: 0, other: Some(How::Hex) });
    }
    if wide && at > 0 {
        b.splice(..0, mark);
    }
    let text = lines(&decode_text(&b));
    drop(b);
    let done = |said, other| Ok(Peek { said, size, from: start, to, other });
    if from.is_none() && start == 0 {
        match (ext.as_str(), how) {
            ("md" | "markdown" | "mdx" | "mdown", How::Auto | How::Page) => return done(Said::Page(markdown::parse(&text)), Some(How::Source)),
            ("csv" | "tsv" | "tab", How::Auto | How::Page) => {
                let t = separated(&text, ext != "csv");
                if t.iter().any(|r| r.len() > 1) {
                    return done(Said::Table(vec![cut(String::new(), t)]), Some(How::Source));
                }
            }
            ("html" | "htm" | "xhtml", How::Page) => return done(Said::Page(html::read(&text)), Some(How::Source)),
            ("ipynb", How::Auto | How::Page) => {
                if let Ok(blocks) = notebook_pages(&text) {
                    return done(Said::Page(blocks), Some(How::Source));
                }
            }
            ("vcf" | "ics", How::Auto | How::Page) => {
                let t = cells(&text, ext == "vcf");
                if t.len() > 1 {
                    return done(Said::Table(vec![cut(String::new(), t)]), Some(How::Source));
                }
            }
            _ => {}
        }
    }
    let other = match (ext.as_str(), how) {
        ("md" | "markdown" | "mdx" | "mdown" | "csv" | "tsv" | "tab" | "ipynb" | "vcf" | "ics" | "html" | "htm" | "xhtml", How::Source | How::Auto) => Some(How::Page),
        _ => None,
    };
    // Programs write JSON for each other on a single line, which nobody can read.
    let text = match &*ext {
        "json" | "geojson" | "webmanifest" if how == How::Auto && start == 0 && to == size && text.lines().any(|l| l.len() > 400) => {
            serde_json::from_str::<serde_json::Value>(&text).ok().and_then(|v| serde_json::to_string_pretty(&v).ok()).unwrap_or(text)
        }
        _ => text,
    };
    done(Said::Text(coloured(text, &ext, name)), other)
}

fn cut(name: String, mut cells: Table) -> Sheet {
    let rows = cells.len();
    cells.truncate(MOST_ROWS);
    for r in &mut cells {
        r.truncate(MOST_COLUMNS);
        for c in r.iter_mut().filter(|c| c.len() > 400) {
            let end = (0..=400).rev().find(|&i| c.is_char_boundary(i)).unwrap_or(0);
            c.truncate(end);
            c.push('\u{2026}');
        }
    }
    Sheet { name, cells, rows }
}

fn plain(text: String) -> Text {
    let end = text.len() as u32;
    Text { text, lang: None, parts: vec![(end, Token::Plain)] }
}

fn coloured(text: String, ext: &str, name: &str) -> Text {
    let Some(lang) = syntax::lang(ext, name, text.lines().next().unwrap_or("")) else { return plain(text) };
    let mut parts: Vec<(u32, Token)> = Vec::new();
    let mut state = syntax::State::default();
    let mut line = Vec::new();
    let mut at = 0;
    for l in text.split('\n') {
        // Files made by programs can have everything on one line. Colours are of no use there.
        if l.len() < 20_000 {
            line.clear();
            syntax::line(lang, &mut state, l, &mut line);
            for &(end, t) in &line {
                push(&mut parts, at + end, t);
            }
        }
        // The line break belongs to what came before it.
        let end = (at as usize + l.len() + 1).min(text.len()) as u32;
        match parts.last_mut() {
            Some(p) if p.0 == at + l.len() as u32 && !l.is_empty() => p.0 = end,
            _ => push(&mut parts, end, Token::Plain),
        }
        at = end;
    }
    Text { text, lang: Some(lang.name), parts }
}

fn push(parts: &mut Vec<(u32, Token)>, end: u32, t: Token) {
    match parts.last_mut() {
        Some(p) if p.1 == t => p.0 = end,
        Some(p) if p.0 >= end => {}
        _ => parts.push((end, t)),
    }
}

/// One kind of line break, and nothing that is only there for terminals.
fn lines(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\r' => {
                it.next_if_eq(&'\n');
                out.push('\n');
            }
            // Colours: ESC [ numbers, then a letter.
            '\u{1b}' if it.peek() == Some(&'[') => {
                it.next();
                while it.next_if(|c| !c.is_ascii_alphabetic() && *c != '\n').is_some() {}
                it.next_if(char::is_ascii_alphabetic);
            }
            '\n' | '\t' => out.push(c),
            c if c.is_control() || c == '\u{feff}' => {}
            c => out.push(c),
        }
    }
    out
}

/// How much of this ends with a complete character.
fn whole_characters(b: &[u8], wide: bool) -> usize {
    if wide {
        return b.len() & !1;
    }
    match std::str::from_utf8(b) {
        Err(e) if e.error_len().is_none() => e.valid_up_to(),
        _ => b.len(),
    }
}

/// Whether this is text, judged by its start.
pub fn is_text(b: &[u8]) -> bool {
    let head = &b[..b.len().min(8192)];
    if head.is_empty() || [&[0xef, 0xbb, 0xbf][..], &[0xff, 0xfe], &[0xfe, 0xff]].iter().any(|m| head.starts_with(m)) {
        return true;
    }
    let zeros = |from: usize| head.iter().skip(from).step_by(2).filter(|c| **c == 0).count();
    let (even, odd) = (zeros(0), zeros(1));
    if even + odd > 0 {
        // Two bytes a character, with nearly every other one a zero.
        return (even == 0 || odd == 0) && (even + odd) * 10 >= head.len() * 3;
    }
    let strange = head.iter().filter(|c| matches!(**c, 1..=8 | 11 | 14..=26 | 28..=31 | 127)).count();
    strange * 100 <= head.len() + 200
}

fn hex(b: &[u8]) -> Text {
    let mut text = String::with_capacity(b.len() * 5);
    let mut parts = Vec::new();
    for (i, row) in b.chunks(16).enumerate() {
        text.push_str(&format!("{:06x}  ", i * 16));
        push(&mut parts, text.len() as u32, Token::Comment);
        for k in 0..16 {
            match row.get(k) {
                Some(c) => text.push_str(&format!("{c:02x} ")),
                None => text.push_str("   "),
            }
            if k == 7 {
                text.push(' ');
            }
        }
        push(&mut parts, text.len() as u32, Token::Plain);
        text.push(' ');
        text.extend(row.iter().map(|c| if (32..127).contains(c) { *c as char } else { '\u{b7}' }));
        push(&mut parts, text.len() as u32, Token::String);
        text.push('\n');
    }
    push(&mut parts, text.len() as u32, Token::Plain);
    Text { text, lang: None, parts }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    fn file(name: &str, b: &[u8]) -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("peek-test-{}-{n}", std::process::id()));
        std::fs::create_dir(&d).unwrap();
        let p = d.join(name);
        std::fs::write(&p, b).unwrap();
        p
    }
    fn look(name: &str, b: &[u8], how: How) -> Peek {
        let p = file(name, b);
        let stop = AtomicBool::new(false);
        let r = peek(&p, name, how, None, false, &Control { cancel: &stop, progress: &|_| {} }).unwrap();
        std::fs::remove_dir_all(p.parent().unwrap()).unwrap();
        r
    }
    fn text(p: Peek) -> Text {
        match p.said {
            Said::Text(t) => t,
            _ => panic!("not text"),
        }
    }

    #[test]
    fn code_has_colours_without_gaps() {
        let t = text(look("a.rs", "// hi\r\nfn main() {\r\n\tlet é = \"夏\";\r\n}\r\n".as_bytes(), How::Auto));
        assert_eq!(t.text, "// hi\nfn main() {\n\tlet é = \"夏\";\n}\n");
        assert_eq!(t.lang, Some("Rust"));
        assert_eq!(t.parts.last().unwrap().0 as usize, t.text.len());
        assert!(t.parts.windows(2).all(|w| w[0].0 < w[1].0), "{:?}", t.parts);
        assert!(t.parts.iter().all(|p| t.text.is_char_boundary(p.0 as usize)));
        assert_eq!(t.parts[0], (6, Token::Comment));
        for odd in ["", "\n", "\n\n", "x", "/*", "\"", "\n/*\n\n*/\n"] {
            let t = text(look("b.rs", odd.as_bytes(), How::Auto));
            assert_eq!(t.parts.last().map_or(0, |p| p.0) as usize, t.text.len(), "{odd:?}");
        }
    }

    #[test]
    fn picks_what_suits_a_file() {
        assert!(matches!(look("a.md", b"# Hi\n\n- [x] a", How::Auto).said, Said::Page(b) if b.len() == 2));
        assert!(matches!(look("a.md", b"# Hi", How::Source).said, Said::Text(_)));
        assert!(matches!(look("a.csv", b"a;b\n1;2\n", How::Auto).said, Said::Table(t) if t[0].cells[1] == ["1", "2"]));
        assert!(matches!(look("a.bin", &[0, 1, 2, 3, 0, 0, 7], How::Auto).said, Said::Nothing));
        assert!(matches!(look("a.html", b"<p>Hi <b>you</b></p>", How::Page).said, Said::Page(_)));
        assert_eq!(text(look("a.json", format!("{{\"a\":[{}1]}}", "1,".repeat(300)).as_bytes(), How::Auto)).text.lines().nth(1), Some("  \"a\": ["));
        assert_eq!(text(look("LICENSE", b"Hi\x1b[31m red\x1b[0m\x07", How::Auto)).text, "Hi red");
        let wide: Vec<u8> = [0xff, 0xfe].into_iter().chain("é夏\r\nb".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(text(look("w.txt", &wide, How::Auto)).text, "é夏\nb");
        assert!(text(look("x.exe", b"MZ\0\x01", How::Hex)).text.starts_with("000000  4d 5a 00 01 "));
    }

    #[test]
    fn follows_a_file_that_grows() {
        let p = file("grow.log", "one\ntwo é".as_bytes());
        let stop = AtomicBool::new(false);
        let c = Control { cancel: &stop, progress: &|_| {} };
        let first = peek(&p, "grow.log", How::Auto, None, true, &c).unwrap();
        assert_eq!((first.from, first.to), (0, 10));
        // Half of a character arrives first.
        let mut b = std::fs::read(&p).unwrap();
        b.extend_from_slice(&"\nthree 夏".as_bytes()[..8]);
        std::fs::write(&p, &b).unwrap();
        let next = peek(&p, "grow.log", How::Auto, Some(first.to), true, &c).unwrap();
        assert_eq!(next.to, 17);
        assert_eq!(text(next).text, "\nthree ");
        assert!(peek(&p, "grow.log", How::Auto, Some(500), true, &c).is_err(), "it was started over");
        // A long one is read from near its end, starting with a whole line.
        std::fs::write(&p, "0123456789\n".repeat(200_000)).unwrap();
        let end = peek(&p, "grow.log", How::Auto, None, true, &c).unwrap();
        assert_eq!(end.to, end.size);
        assert!(end.from > 0 && end.from.is_multiple_of(11));
        std::fs::remove_dir_all(p.parent().unwrap()).unwrap();
    }

    #[test]
    fn tells_text_from_other_things() {
        assert!(is_text("Ein Satz mit Ümlauten.".as_bytes()) && is_text(b"") && is_text(&[0xe9, 0xe8, b'a']));
        assert!(is_text(&"abcdef".encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>()));
        assert!(!is_text(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR") && !is_text(&[1, 2, 3, 4, 5, 6]));
    }
}
