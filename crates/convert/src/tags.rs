//! Reads the tags of XML and web pages, one after another, and the ZIP files that Office wraps
//! them in.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{Read, Write};

use super::{bad, Result};

pub enum Part<'a> {
    Open(Tag<'a>),
    Close(&'a str),
    /// Not decoded yet.
    Text(&'a str),
}

pub struct Tag<'a> {
    /// Without a prefix such as `w:`.
    pub name: &'a str,
    attrs: &'a str,
    /// Closed right away, as in `<br/>`.
    pub empty: bool,
}

impl<'a> Tag<'a> {
    pub fn attr(&self, name: &str) -> Option<Cow<'a, str>> {
        self.attrs().find(|(n, _)| local(n).eq_ignore_ascii_case(name)).map(|(_, v)| decode(v))
    }
    pub fn is(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
    }
    /// Every attribute as it was written, with its prefix.
    pub fn attrs(&self) -> impl Iterator<Item = (&'a str, &'a str)> {
        let mut rest = self.attrs;
        std::iter::from_fn(move || {
            rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '/');
            let end = rest.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(rest.len());
            if end == 0 {
                // A lone `=` would otherwise be found again and again.
                rest = "";
                return None;
            }
            let name = &rest[..end];
            rest = rest[end..].trim_start();
            let Some(v) = rest.strip_prefix('=') else { return Some((name, "")) };
            let v = v.trim_start();
            let (value, left) = match v.chars().next() {
                Some(q @ ('"' | '\'')) => v[1..].split_once(q).unwrap_or((&v[1..], "")),
                _ => v.split_at(v.find(char::is_whitespace).unwrap_or(v.len())),
            };
            rest = left;
            Some((name, value))
        })
    }
}

fn local(n: &str) -> &str {
    n.rsplit(':').next().unwrap_or(n)
}

/// `&amp;` and the like as the characters they stand for.
pub fn decode(s: &str) -> Cow<'_, str> {
    if !s.contains('&') {
        return s.into();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        match rest.find(';').filter(|e| *e < 12).and_then(|e| Some((syntax::markdown::entity(&rest[1..e])?, e + 1))) {
            Some((c, used)) => {
                out.push(c);
                rest = &rest[used..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out.into()
}

pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

pub struct Parts<'a> {
    s: &'a str,
    /// Inside a script or style, where `<` means nothing until the closing tag.
    raw: Option<&'static str>,
}

pub fn parts(s: &str) -> Parts<'_> {
    Parts { s, raw: None }
}

impl<'a> Iterator for Parts<'a> {
    type Item = Part<'a>;
    fn next(&mut self) -> Option<Part<'a>> {
        loop {
            if self.s.is_empty() {
                return None;
            }
            if let Some(tag) = self.raw.take() {
                let low = self.s.as_bytes();
                let end = low.windows(tag.len()).position(|w| w.eq_ignore_ascii_case(tag.as_bytes())).unwrap_or(self.s.len());
                let (t, rest) = self.s.split_at(end);
                self.s = rest;
                if t.is_empty() {
                    continue;
                }
                return Some(Part::Text(t));
            }
            if !self.s.starts_with('<') {
                let end = self.s.find('<').unwrap_or(self.s.len());
                let (t, rest) = self.s.split_at(end);
                self.s = rest;
                return Some(Part::Text(t));
            }
            let skip = |s: &'a str, end: &str| s.find(end).map_or("", |i| &s[i + end.len()..]);
            if let Some(c) = self.s.strip_prefix("<![CDATA[") {
                let (t, rest) = c.split_once("]]>").unwrap_or((c, ""));
                self.s = rest;
                return Some(Part::Text(t));
            }
            if self.s.starts_with("<!--") {
                self.s = skip(self.s, "-->");
                continue;
            }
            if self.s.starts_with("<!") || self.s.starts_with("<?") {
                // A document type can bring its own definitions along in brackets.
                let (close, open) = (self.s.find('>'), self.s.find('['));
                let inner = open.is_some_and(|o| close.is_none_or(|c| o < c));
                self.s = skip(self.s, if inner { "]>" } else { ">" });
                continue;
            }
            // The end of the tag, but not a `>` inside a quoted value.
            let mut quote = None;
            let end = self.s.bytes().position(|c| {
                match (quote, c) {
                    (None, b'"' | b'\'') => quote = Some(c),
                    (Some(q), c) if q == c => quote = None,
                    (None, b'>') => return true,
                    _ => {}
                }
                false
            });
            let Some(end) = end.or_else(|| self.s.find('>')) else {
                let t = std::mem::take(&mut self.s);
                return Some(Part::Text(t));
            };
            let inner = &self.s[1..end];
            if !inner.starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '_') {
                // Just a "less than" in some text.
                let (t, rest) = self.s.split_at(1);
                self.s = rest;
                return Some(Part::Text(t));
            }
            self.s = &self.s[end + 1..];
            if let Some(n) = inner.strip_prefix('/') {
                return Some(Part::Close(local(n.trim())));
            }
            let empty = inner.ends_with('/');
            let inner = inner.strip_suffix('/').unwrap_or(inner);
            let (name, attrs) = inner.split_at(inner.find(char::is_whitespace).unwrap_or(inner.len()));
            // Word has a "w:style" of its own, which is something else.
            if !empty && !name.contains(':') {
                self.raw = [("script", "</script"), ("style", "</style")].iter().find(|(n, _)| name.eq_ignore_ascii_case(n)).map(|r| r.1);
            }
            let name = local(name);
            return Some(Part::Open(Tag { name, attrs, empty }));
        }
    }
}

/// The files inside a ZIP that is held in memory.
pub struct Zip<'a> {
    b: &'a [u8],
    files: HashMap<String, (u16, usize, usize, usize, u32)>,
}

/// No part of a document is reasonably larger than this.
const MOST: usize = 512 << 20;

impl<'a> Zip<'a> {
    pub fn open(b: &'a [u8]) -> Result<Self> {
        let n2 = |i: usize| b.get(i..i + 2).map(|v| u16::from_le_bytes([v[0], v[1]])).ok_or_else(bad);
        let n4 = |i: usize| b.get(i..i + 4).map(|v| u32::from_le_bytes([v[0], v[1], v[2], v[3]]) as usize).ok_or_else(bad);
        let tail = b.len().saturating_sub(66_000);
        let end = tail + b[tail..].windows(4).rposition(|w| w == b"PK\x05\x06").ok_or_else(bad)?;
        let mut at = n4(end + 16)?;
        let mut files = HashMap::new();
        for _ in 0..n2(end + 10)? {
            if n4(at)? != 0x0201_4b50 {
                return Err(bad());
            }
            let (flags, method, packed, size) = (n2(at + 8)?, n2(at + 10)?, n4(at + 20)?, n4(at + 24)?);
            let (name, extra, note, local) = (n2(at + 28)? as usize, n2(at + 30)? as usize, n2(at + 32)? as usize, n4(at + 42)?);
            let text = String::from_utf8_lossy(b.get(at + 46..at + 46 + name).ok_or_else(bad)?).into_owned();
            let start = local + 30 + n2(local + 26)? as usize + n2(local + 28)? as usize;
            if flags & 1 == 0 {
                files.insert(text, (method, start, packed, size, n4(at + 16)? as u32));
            }
            at += 46 + name + extra + note;
        }
        Ok(Self { b, files })
    }
    pub fn read(&self, name: &str) -> Option<Vec<u8>> {
        let &(method, start, packed, size, expected) = self.files.get(name)?;
        let raw = self.b.get(start..start.checked_add(packed)?)?;
        if size > MOST {
            return None;
        }
        let data = match method {
            0 if packed == size => raw.to_vec(),
            8 => {
                let mut v = Vec::with_capacity(size.min(16 << 20));
                // One extra byte tells us if the size in the list was too small.
                flate2::read::DeflateDecoder::new(raw).take(size as u64 + 1).read_to_end(&mut v).ok()?;
                v
            }
            _ => return None,
        };
        let mut crc = flate2::Crc::new();
        crc.update(&data);
        (data.len() == size && crc.sum() == expected).then_some(data)
    }
    pub fn text(&self, name: &str) -> Option<String> {
        self.read(name).map(|v| String::from_utf8_lossy(&v).trim_start_matches('\u{feff}').to_string())
    }
}

/// A ZIP with these files in it.
pub fn zip(files: &[(&str, &[u8])]) -> Result<Vec<u8>> {
    let (mut out, mut list) = (Vec::new(), Vec::new());
    for (name, data) in files {
        let mut crc = flate2::Crc::new();
        crc.update(data);
        let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(data)?;
        let packed = z.finish()?;
        // Version, flags, method, time, date, checksum, sizes, length of the name, no extras.
        let mut head = Vec::new();
        for v in [20u16, 0x0800, 8, 0, 0x5a21] {
            head.extend(v.to_le_bytes());
        }
        for v in [crc.sum(), packed.len() as u32, data.len() as u32] {
            head.extend(v.to_le_bytes());
        }
        head.extend((name.len() as u16).to_le_bytes());
        head.extend([0, 0]);
        let at = out.len() as u32;
        out.extend(b"PK\x03\x04");
        out.extend(&head);
        out.extend(name.bytes());
        out.extend(packed);
        list.extend(b"PK\x01\x02\x14\x00");
        list.extend(&head);
        list.extend([0; 10]);
        list.extend(at.to_le_bytes());
        list.extend(name.bytes());
    }
    let (at, count) = (out.len() as u32, files.len() as u16);
    out.extend(&list);
    out.extend(b"PK\x05\x06\0\0\0\0");
    out.extend(count.to_le_bytes());
    out.extend(count.to_le_bytes());
    out.extend((list.len() as u32).to_le_bytes());
    out.extend(at.to_le_bytes());
    out.extend([0, 0]);
    Ok(out)
}
