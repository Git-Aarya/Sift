//! Just enough PDF to put pages together and take them apart. Page contents are copied as they
//! are, so nothing loses quality.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::Path;
use std::rc::Rc;

use super::{bad, Error, Result};

pub type Dict = Vec<(Vec<u8>, Obj)>;

#[derive(Clone, Debug, PartialEq)]
pub enum Obj {
    /// Numbers, strings and words, exactly as they were written.
    Raw(Vec<u8>),
    /// Without its slash.
    Name(Vec<u8>),
    Arr(Vec<Obj>),
    Dict(Dict),
    Ref(u32),
}

fn find<'a>(d: &'a Dict, key: &str) -> Option<&'a Obj> {
    d.iter().find(|(k, _)| k == key.as_bytes()).map(|(_, v)| v)
}
fn is_name(d: &Dict, key: &str, value: &str) -> bool {
    matches!(find(d, key), Some(Obj::Name(n)) if n == value.as_bytes())
}
fn is_space(c: u8) -> bool {
    matches!(c, 0 | 9 | 10 | 12 | 13 | 32)
}
fn is_edge(c: u8) -> bool {
    is_space(c) || matches!(c, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%')
}

struct Parser<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Parser<'a> {
    fn new(b: &'a [u8], at: usize) -> Self {
        Self { b, at: at.min(b.len()) }
    }
    fn space(&mut self) {
        while let Some(&c) = self.b.get(self.at) {
            if c == b'%' {
                while self.b.get(self.at).is_some_and(|c| !matches!(c, 10 | 13)) {
                    self.at += 1;
                }
            } else if is_space(c) {
                self.at += 1;
            } else {
                return;
            }
        }
    }
    fn word(&mut self) -> &'a [u8] {
        let start = self.at;
        while self.b.get(self.at).is_some_and(|c| !is_edge(*c)) {
            self.at += 1;
        }
        &self.b[start..self.at]
    }
    fn takes(&mut self, w: &[u8]) -> bool {
        self.space();
        let ok = self.b.get(self.at..).is_some_and(|b| b.starts_with(w));
        if ok {
            self.at += w.len();
        }
        ok
    }
    fn number(&mut self) -> Result<usize> {
        self.space();
        std::str::from_utf8(self.word()).ok().and_then(|s| s.parse().ok()).ok_or_else(bad)
    }

    fn obj(&mut self, depth: u32) -> Result<Obj> {
        if depth > 80 {
            return Err(bad());
        }
        self.space();
        let start = self.at;
        match *self.b.get(self.at).ok_or_else(bad)? {
            b'/' => {
                self.at += 1;
                Ok(Obj::Name(self.word().to_vec()))
            }
            b'(' => {
                let mut open = 0;
                while let Some(&c) = self.b.get(self.at) {
                    self.at += 1;
                    match c {
                        b'\\' => self.at += 1,
                        b'(' => open += 1,
                        b')' => {
                            open -= 1;
                            if open == 0 {
                                return Ok(Obj::Raw(self.b[start..self.at].to_vec()));
                            }
                        }
                        _ => {}
                    }
                }
                Err(bad())
            }
            b'<' if self.b.get(self.at + 1) == Some(&b'<') => {
                self.at += 2;
                let mut d = Dict::new();
                loop {
                    if self.takes(b">>") {
                        return Ok(Obj::Dict(d));
                    }
                    let Obj::Name(k) = self.obj(depth + 1)? else { return Err(bad()) };
                    let v = self.obj(depth + 1)?;
                    d.push((k, v));
                }
            }
            b'<' => {
                let len = self.b[start..].iter().position(|c| *c == b'>').ok_or_else(bad)?;
                self.at += len + 1;
                Ok(Obj::Raw(self.b[start..self.at].to_vec()))
            }
            b'[' => {
                self.at += 1;
                let mut a = Vec::new();
                while !self.takes(b"]") {
                    a.push(self.obj(depth + 1)?);
                }
                Ok(Obj::Arr(a))
            }
            c if c.is_ascii_digit() => {
                let w = self.word();
                // "12 0 R" points at another object.
                let back = self.at;
                if w.iter().all(u8::is_ascii_digit) && self.number().is_ok() && self.takes(b"R") && self.b.get(self.at).is_none_or(|c| is_edge(*c)) {
                    return std::str::from_utf8(w).ok().and_then(|s| s.parse().ok()).map(Obj::Ref).ok_or_else(bad);
                }
                self.at = back;
                Ok(Obj::Raw(w.to_vec()))
            }
            _ => match self.word() {
                [] => Err(bad()),
                w => Ok(Obj::Raw(w.to_vec())),
            },
        }
    }
}

#[derive(Clone, Copy)]
enum Spot {
    At(usize),
    /// Packed together with others inside this stream.
    In(u32),
}

type Packed = Rc<(HashMap<u32, usize>, Vec<u8>)>;

pub struct Reader<'a> {
    b: &'a [u8],
    spots: HashMap<u32, Spot>,
    trailer: Dict,
    packed: RefCell<HashMap<u32, Option<Packed>>>,
    /// How many streams are being read one within the other, to find out how long they are.
    deep: Cell<u8>,
    pages: Vec<Page>,
}

/// A page with everything it takes over from the parts of the document around it.
pub struct Page {
    num: Option<u32>,
    dict: Dict,
}

impl<'a> Reader<'a> {
    pub fn open(b: &'a [u8]) -> Result<Self> {
        // Positions count from the header, which some files have a few bytes in front of.
        let head = b.windows(5).take(1024).position(|w| w == b"%PDF-").ok_or_else(bad)?;
        let mut r = Self { b: &b[head..], spots: HashMap::new(), trailer: Dict::new(), packed: Default::default(), deep: Cell::new(0), pages: Vec::new() };
        if r.tables().is_err() || !r.gather() {
            // The table at the end is missing or wrong, so go by what is really there.
            r.scan();
            if !r.gather() {
                return Err(bad());
            }
        }
        Ok(r)
    }

    pub fn pages(&self) -> &[Page] {
        &self.pages
    }

    fn int(&self, d: &Dict, key: &str) -> Option<usize> {
        match self.resolve(find(d, key)?) {
            Obj::Raw(v) => std::str::from_utf8(&v).ok()?.parse().ok(),
            _ => None,
        }
    }
    fn resolve(&self, o: &Obj) -> Obj {
        let mut o = o.clone();
        for _ in 0..16 {
            let Obj::Ref(n) = o else { return o };
            o = self.get(n).map_or(Obj::Raw(b"null".to_vec()), |g| g.0);
        }
        o
    }

    fn tables(&mut self) -> Result<()> {
        let tail = self.b.len().saturating_sub(2048);
        let at = self.b[tail..].windows(9).rposition(|w| w == b"startxref").ok_or_else(bad)?;
        let mut next = Some(Parser::new(self.b, tail + at + 9).number()?);
        let mut seen = HashSet::new();
        while let Some(at) = next.filter(|n| seen.insert(*n)) {
            let mut p = Parser::new(self.b, at);
            let d = if p.takes(b"xref") {
                while !p.takes(b"trailer") {
                    let (first, count) = (p.number()?, p.number()?);
                    for i in 0..count {
                        let at = p.number()?;
                        p.number()?;
                        p.space();
                        if p.word() == b"n" {
                            self.spots.entry(u32::try_from(first.checked_add(i).ok_or_else(bad)?).map_err(|_| bad())?).or_insert(Spot::At(at));
                        }
                    }
                }
                let Obj::Dict(d) = p.obj(0)? else { return Err(bad()) };
                if let Some(more) = self.int(&d, "XRefStm") {
                    self.table_stream(more)?;
                }
                d
            } else {
                self.table_stream(at)?
            };
            next = self.int(&d, "Prev");
            for (k, v) in d {
                if find(&self.trailer, &String::from_utf8_lossy(&k)).is_none() {
                    self.trailer.push((k, v));
                }
            }
        }
        Ok(())
    }

    /// A table of contents that is itself a compressed stream.
    fn table_stream(&mut self, at: usize) -> Result<Dict> {
        let (_, o, raw) = self.object_at(at).ok_or_else(bad)?;
        let (Obj::Dict(d), Some(raw)) = (o, raw) else { return Err(bad()) };
        let data = self.unpack(&d, raw).ok_or_else(bad)?;
        let ints = |k: &str| match find(&d, k) {
            Some(Obj::Arr(a)) => a.iter().filter_map(|v| if let Obj::Raw(v) = v { std::str::from_utf8(v).ok()?.parse::<usize>().ok() } else { None }).collect(),
            _ => Vec::new(),
        };
        let w = ints("W");
        if w.len() < 3 || w.iter().any(|w| *w > 8) || w.iter().sum::<usize>() == 0 {
            return Err(bad());
        }
        let mut index = ints("Index");
        if index.is_empty() {
            index = vec![0, self.int(&d, "Size").ok_or_else(bad)?];
        }
        let mut rows = data.chunks_exact(w.iter().sum());
        for part in index.chunks_exact(2) {
            for i in 0..part[1] {
                let Some(row) = rows.next() else { break };
                let field = |from: usize, len: usize| row[from..from + len].iter().fold(0usize, |v, b| (v << 8) | *b as usize);
                let kind = if w[0] == 0 { 1 } else { field(0, w[0]) };
                let value = field(w[0], w[1]);
                let spot = match kind {
                    1 => Spot::At(value),
                    2 => Spot::In(value as u32),
                    _ => continue,
                };
                self.spots.entry(u32::try_from(part[0].checked_add(i).ok_or_else(bad)?).map_err(|_| bad())?).or_insert(spot);
            }
        }
        Ok(d)
    }

    /// Finds every object by looking through the whole file.
    fn scan(&mut self) {
        self.spots.clear();
        self.trailer.clear();
        self.packed.borrow_mut().clear();
        let mut at = 0;
        let mut streams = Vec::new();
        while let Some(i) = self.b[at..].windows(4).position(|w| w == b" obj").map(|i| at + i) {
            at = i + 4;
            let digits = |end: usize| (0..end).rev().take_while(|&k| self.b[k].is_ascii_digit()).last();
            let Some(gen) = digits(i) else { continue };
            let Some(end) = gen.checked_sub(1).filter(|&e| is_space(self.b[e])) else { continue };
            let Some(num) = digits(end) else { continue };
            let Some(n) = std::str::from_utf8(&self.b[num..end]).ok().and_then(|s| s.parse::<u32>().ok()) else { continue };
            self.spots.insert(n, Spot::At(num));
            if let Some((_, Obj::Dict(d), raw)) = self.object_at(num) {
                if is_name(&d, "Type", "ObjStm") {
                    streams.push(n);
                }
                if is_name(&d, "Type", "Catalog") {
                    self.trailer.retain(|(k, _)| k != b"Root");
                    self.trailer.push((b"Root".to_vec(), Obj::Ref(n)));
                }
                if find(&d, "Encrypt").is_some() {
                    self.trailer.push((b"Encrypt".to_vec(), Obj::Ref(0)));
                }
                // Skipping the data keeps this quick, and what looks like an object in there isn't one.
                if let Some(raw) = raw {
                    at = at.max(raw.as_ptr() as usize - self.b.as_ptr() as usize + raw.len());
                }
            }
        }
        if self.b.windows(8).any(|w| w == b"/Encrypt") {
            self.trailer.push((b"Encrypt".to_vec(), Obj::Ref(0)));
        }
        for s in streams {
            let Some(p) = self.packed(s) else { continue };
            for &n in p.0.keys() {
                self.spots.entry(n).or_insert(Spot::In(s));
            }
            if find(&self.trailer, "Root").is_none() {
                for &n in p.0.keys() {
                    if matches!(self.get(n), Some((Obj::Dict(d), _)) if is_name(&d, "Type", "Catalog")) {
                        self.trailer.push((b"Root".to_vec(), Obj::Ref(n)));
                    }
                }
            }
        }
    }

    fn object_at(&self, at: usize) -> Option<(u32, Obj, Option<&'a [u8]>)> {
        let mut p = Parser::new(self.b, at);
        let n = p.number().ok()?;
        p.number().ok()?;
        if !p.takes(b"obj") {
            return None;
        }
        let o = p.obj(0).ok()?;
        let mut raw = None;
        if let Obj::Dict(d) = &o {
            if p.takes(b"stream") {
                if self.b.get(p.at) == Some(&13) {
                    p.at += 1;
                }
                if self.b.get(p.at) == Some(&10) {
                    p.at += 1;
                }
                let start = p.at;
                // The stated length can be wrong, so check that the data ends there.
                let said = self.length(d).and_then(|l| start.checked_add(l)).filter(|&e| Parser::new(self.b, e).takes(b"endstream"));
                let end = said.or_else(|| {
                    let e = start + self.b[start..].windows(9).position(|w| w == b"endstream")?;
                    let trimmed = self.b[start..e].strip_suffix(b"\n").map_or(e, |s| start + s.len());
                    Some(self.b[start..trimmed].strip_suffix(b"\r").map_or(trimmed, |s| start + s.len()))
                })?;
                raw = Some(&self.b[start..end]);
            }
        }
        Some((n as u32, o, raw))
    }

    /// How long a stream says it is. That can be in another object, which in a broken document can
    /// be the stream itself.
    fn length(&self, d: &Dict) -> Option<usize> {
        let deep = self.deep.get();
        if deep > 8 {
            return None;
        }
        self.deep.set(deep + 1);
        let n = self.int(d, "Length");
        self.deep.set(deep);
        n
    }

    fn get(&self, n: u32) -> Option<(Obj, Option<&'a [u8]>)> {
        match *self.spots.get(&n)? {
            Spot::At(at) => self.object_at(at).filter(|o| o.0 == n).map(|o| (o.1, o.2)),
            Spot::In(s) => {
                let p = self.packed(s)?;
                Parser::new(&p.1, *p.0.get(&n)?).obj(0).ok().map(|o| (o, None))
            }
        }
    }

    fn packed(&self, s: u32) -> Option<Packed> {
        if let Some(p) = self.packed.borrow().get(&s) {
            return p.clone();
        }
        // In place first, so a stream that contains itself can't go around forever.
        self.packed.borrow_mut().insert(s, None);
        let made = (|| {
            let Some(Spot::At(at)) = self.spots.get(&s) else { return None };
            let (_, Obj::Dict(d), Some(raw)) = self.object_at(*at)? else { return None };
            let data = self.unpack(&d, raw)?;
            let (count, first) = (self.int(&d, "N")?, self.int(&d, "First")?);
            let mut p = Parser::new(&data, 0);
            let mut at = HashMap::new();
            for _ in 0..count {
                let (n, off) = (p.number().ok()?, p.number().ok()?);
                at.insert(n as u32, first.checked_add(off)?);
            }
            Some(Rc::new((at, data)))
        })();
        self.packed.borrow_mut().insert(s, made.clone());
        made
    }

    /// Undoes the compression of a stream. Only needed for the document's own structure.
    fn unpack(&self, d: &Dict, raw: &[u8]) -> Option<Vec<u8>> {
        let one = |k: &str| {
            let v = self.resolve(find(d, k)?);
            match v {
                Obj::Arr(a) if a.len() > 1 => Some(Obj::Raw(b"?".to_vec())),
                Obj::Arr(a) => a.first().map(|v| self.resolve(v)),
                v => Some(v),
            }
        };
        let mut data = match one("Filter") {
            None => raw.to_vec(),
            Some(Obj::Name(n)) if n == b"FlateDecode" || n == b"Fl" => {
                let mut v = Vec::new();
                // Whatever came out before an error is still good.
                let _ = flate2::read::ZlibDecoder::new(raw).take(512 << 20).read_to_end(&mut v);
                v
            }
            _ => return None,
        };
        if let Some(Obj::Dict(p)) = one("DecodeParms") {
            if self.int(&p, "Predictor").unwrap_or(1) >= 10 {
                let size = |k, or| self.int(&p, k).unwrap_or(or);
                let pixel = (size("Colors", 1).checked_mul(size("BitsPerComponent", 8))?).div_ceil(8).max(1);
                let row = size("Columns", 1).checked_mul(size("Colors", 1))?.checked_mul(size("BitsPerComponent", 8))?.div_ceil(8);
                // Only a row that is really there.
                if row > data.len() {
                    return None;
                }
                data = unfilter(&data, row, pixel);
            }
        }
        Some(data)
    }

    /// Lists the pages. False when there are none to be found.
    fn gather(&mut self) -> bool {
        self.pages.clear();
        let Some(Obj::Dict(root)) = find(&self.trailer, "Root").map(|r| self.resolve(r)) else { return false };
        let Some(top) = find(&root, "Pages") else { return false };
        let mut out = Vec::new();
        self.walk(top, &Dict::new(), &mut HashSet::new(), &mut out, 0);
        self.pages = out;
        !self.pages.is_empty()
    }

    fn walk(&self, node: &Obj, above: &Dict, seen: &mut HashSet<u32>, out: &mut Vec<Page>, depth: u32) {
        let num = if let Obj::Ref(n) = node { Some(*n) } else { None };
        if num.is_some_and(|n| !seen.insert(n)) || depth > 64 || out.len() > 100_000 {
            return;
        }
        let Obj::Dict(mut d) = self.resolve(node) else { return };
        for key in ["Resources", "MediaBox", "CropBox", "Rotate"] {
            if let (None, Some(v)) = (find(&d, key), find(above, key)) {
                d.push((key.into(), v.clone()));
            }
        }
        match find(&d, "Kids").map(|k| self.resolve(k)) {
            Some(Obj::Arr(kids)) => kids.iter().for_each(|k| self.walk(k, &d, seen, out, depth + 1)),
            _ => out.push(Page { num, dict: d }),
        }
    }

    fn is_locked(&self) -> bool {
        find(&self.trailer, "Encrypt").is_some()
    }
}

/// Undoes the row filters PDF borrowed from PNG.
fn unfilter(data: &[u8], row: usize, pixel: usize) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::with_capacity(data.len());
    if row == 0 {
        return out;
    }
    for line in data.chunks(row + 1) {
        let start = out.len();
        for (i, &v) in line[1..].iter().enumerate() {
            let left = if i >= pixel { out[start + i - pixel] } else { 0 };
            let up = if start > 0 { out[start + i - row] } else { 0 };
            let corner = if start > 0 && i >= pixel { out[start + i - row - pixel] } else { 0 };
            let add = match line[0] {
                1 => left,
                2 => up,
                3 => ((left as u16 + up as u16) / 2) as u8,
                4 => {
                    let p = left as i32 + up as i32 - corner as i32;
                    let (a, b, c) = ((p - left as i32).abs(), (p - up as i32).abs(), (p - corner as i32).abs());
                    if a <= b && a <= c {
                        left
                    } else if b <= c {
                        up
                    } else {
                        corner
                    }
                }
                _ => 0,
            };
            out.push(v.wrapping_add(add));
        }
        // A last row that was cut off would shift everything below it.
        out.resize(start + row, 0);
    }
    out
}

/// Writes a new document, page by page.
pub struct Writer {
    f: BufWriter<File>,
    at: u64,
    /// Where each object starts. Number 1 comes first.
    spots: Vec<u64>,
    pages: Vec<u32>,
}

const CATALOG: u32 = 1;
const PAGES: u32 = 2;

impl Writer {
    pub fn new(path: &Path) -> Result<Self> {
        let mut w = Self { f: BufWriter::new(File::create_new(path)?), at: 0, spots: vec![0; 2], pages: Vec::new() };
        // Four high bytes tell other programs that this isn't text.
        w.raw(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n")?;
        Ok(w)
    }
    fn raw(&mut self, b: &[u8]) -> Result<()> {
        self.at += b.len() as u64;
        Ok(self.f.write_all(b)?)
    }
    fn reserve(&mut self) -> u32 {
        self.spots.push(0);
        self.spots.len() as u32
    }
    fn put(&mut self, id: u32, body: &[u8], stream: Option<&[u8]>) -> Result<()> {
        self.spots[id as usize - 1] = self.at;
        self.raw(format!("{id} 0 obj\n").as_bytes())?;
        self.raw(body)?;
        if let Some(s) = stream {
            self.raw(b"\nstream\n")?;
            self.raw(s)?;
            self.raw(b"\nendstream")?;
        }
        self.raw(b"\nendobj\n")
    }

    /// Adds a page that is one picture. `kind` says how `data` is packed, in PDF's own words.
    pub fn picture(&mut self, w: u32, h: u32, kind: &str, data: &[u8]) -> Result<()> {
        // As large as on screen, but never larger than a sheet of paper.
        let scale = (842.0 / w.max(h) as f64).min(0.75);
        let (pw, ph) = (w as f64 * scale, h as f64 * scale);
        let (image, content, page) = (self.reserve(), self.reserve(), self.reserve());
        self.put(image, format!("<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceRGB /BitsPerComponent 8 {kind} /Length {} >>", data.len()).as_bytes(), Some(data))?;
        let draw = format!("q {pw:.3} 0 0 {ph:.3} 0 0 cm /Im Do Q");
        self.put(content, format!("<< /Length {} >>", draw.len()).as_bytes(), Some(draw.as_bytes()))?;
        self.put(page, format!("<< /Type /Page /Parent {PAGES} 0 R /MediaBox [0 0 {pw:.3} {ph:.3}] /Resources << /XObject << /Im {image} 0 R >> >> /Contents {content} 0 R >>").as_bytes(), None)?;
        self.pages.push(page);
        Ok(())
    }

    pub fn append(&mut self, pdf: &[u8]) -> Result<()> {
        let doc = Reader::open(pdf)?;
        self.append_pages(&doc, &(0..doc.pages.len()).collect::<Vec<_>>())
    }

    pub fn append_pages(&mut self, doc: &Reader, which: &[usize]) -> Result<()> {
        if doc.is_locked() {
            return Err(Error::Unreadable("This PDF is protected, so its pages can\u{2019}t be copied.".into()));
        }
        // Links to pages that don't come along lead nowhere.
        let mut map: HashMap<u32, Option<u32>> = doc.pages.iter().filter_map(|p| Some((p.num?, None))).collect();
        let picked: Vec<(&Page, u32)> = which.iter().filter_map(|&i| doc.pages.get(i)).map(|p| (p, self.reserve())).collect();
        for (p, id) in &picked {
            if let Some(n) = p.num {
                map.insert(n, Some(*id));
            }
        }
        let mut todo = Vec::new();
        for (p, id) in picked {
            let mut d: Dict = p.dict.iter().filter(|(k, _)| k != b"Parent" && k != b"B" && k != b"StructParents").cloned().collect();
            d.push((b"Parent".to_vec(), Obj::Raw(format!("{PAGES} 0 R").into_bytes())));
            if find(&d, "Resources").is_none() {
                d.push((b"Resources".to_vec(), Obj::Dict(Dict::new())));
            }
            let mut body = Vec::new();
            self.write(&Obj::Dict(d), &mut map, &mut todo, &mut body);
            self.put(id, &body, None)?;
            self.pages.push(id);
        }
        while let Some((old, new)) = todo.pop() {
            let mut body = Vec::new();
            match doc.get(old) {
                // These lead to every page of the document.
                Some((Obj::Dict(d), _)) if ["Pages", "Catalog", "StructTreeRoot", "StructElem"].iter().any(|t| is_name(&d, "Type", t)) => self.put(new, b"null", None)?,
                Some((Obj::Dict(mut d), Some(raw))) => {
                    d.retain(|(k, _)| k != b"Length");
                    d.push((b"Length".to_vec(), Obj::Raw(raw.len().to_string().into_bytes())));
                    self.write(&Obj::Dict(d), &mut map, &mut todo, &mut body);
                    self.put(new, &body, Some(raw))?;
                }
                Some((o, _)) => {
                    self.write(&o, &mut map, &mut todo, &mut body);
                    self.put(new, &body, None)?;
                }
                None => self.put(new, b"null", None)?,
            }
        }
        Ok(())
    }

    /// Writes a value with every reference pointing to its new number.
    fn write(&mut self, o: &Obj, map: &mut HashMap<u32, Option<u32>>, todo: &mut Vec<(u32, u32)>, out: &mut Vec<u8>) {
        match o {
            Obj::Raw(v) => out.extend(v),
            Obj::Name(n) => {
                out.push(b'/');
                out.extend(n);
            }
            Obj::Arr(a) => {
                out.push(b'[');
                for (i, v) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(b' ');
                    }
                    self.write(v, map, todo, out);
                }
                out.push(b']');
            }
            Obj::Dict(d) => {
                out.extend(b"<<");
                for (k, v) in d {
                    out.push(b'/');
                    out.extend(k);
                    out.push(b' ');
                    self.write(v, map, todo, out);
                }
                out.extend(b">>");
            }
            Obj::Ref(n) => {
                let to = *map.entry(*n).or_insert_with(|| {
                    self.spots.push(0);
                    let new = self.spots.len() as u32;
                    todo.push((*n, new));
                    Some(new)
                });
                match to {
                    Some(n) => out.extend(format!("{n} 0 R").bytes()),
                    None => out.extend(b"null"),
                }
            }
        }
    }

    pub fn finish(mut self) -> Result<()> {
        if self.pages.is_empty() {
            return Err(bad());
        }
        let kids: Vec<String> = self.pages.iter().map(|p| format!("{p} 0 R")).collect();
        self.put(PAGES, format!("<< /Type /Pages /Count {} /Kids [{}] >>", kids.len(), kids.join(" ")).as_bytes(), None)?;
        self.put(CATALOG, format!("<< /Type /Catalog /Pages {PAGES} 0 R >>").as_bytes(), None)?;
        let (at, count) = (self.at, self.spots.len() + 1);
        let mut end = format!("xref\n0 {count}\n0000000000 65535 f \n");
        for s in &self.spots {
            end.push_str(&format!("{s:010} 00000 n \n"));
        }
        end.push_str(&format!("trailer\n<< /Size {count} /Root {CATALOG} 0 R >>\nstartxref\n{at}\n%%EOF\n"));
        self.raw(end.as_bytes())?;
        self.f.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(s: &str) -> Obj {
        Parser::new(s.as_bytes(), 0).obj(0).unwrap()
    }

    #[test]
    fn values() {
        let Obj::Dict(d) = obj("<</A 12 0 R/B[1 2.5 -3 (a\\)(b)) <0aF>]/C true%x\n/D/E#20F>>") else { panic!() };
        assert_eq!(find(&d, "A"), Some(&Obj::Ref(12)));
        assert_eq!(find(&d, "C"), Some(&Obj::Raw(b"true".to_vec())));
        assert_eq!(find(&d, "D"), Some(&Obj::Name(b"E#20F".to_vec())));
        let Some(Obj::Arr(a)) = find(&d, "B") else { panic!() };
        assert_eq!(a[3], Obj::Raw(b"(a\\)(b))".to_vec()));
        assert_eq!(a.len(), 5);
        assert!(Parser::new(b"<</A", 0).obj(0).is_err());
        assert!(Parser::new(&b"[".repeat(5000), 0).obj(0).is_err(), "too deep");
    }

    #[test]
    fn endless_rows() {
        let packed = {
            use std::io::Write;
            let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            z.write_all(&[2, 1, 1, 1, 0, 0, 0, 0]).unwrap();
            z.finish().unwrap()
        };
        for columns in ["1000000000000", "18446744073709551615", "3"] {
            let mut b = b"%PDF-1.5\n".to_vec();
            b.extend(format!("1 0 obj\n<</Type/XRef/Size 2/W[1 1 1]/Root 1 0 R/Filter/FlateDecode/DecodeParms<</Predictor 12/Columns {columns}>>/Length {}>>stream\n", packed.len()).bytes());
            b.extend(&packed);
            b.extend(b"\nendstream\nendobj\nstartxref\n9\n%%EOF");
            assert!(Reader::open(&b).map_or(true, |r| r.pages().is_empty()));
        }
    }

    /// A small document with shared resources, a link between its pages and a wrong table.
    fn sample(broken: bool) -> Vec<u8> {
        let mut b = b"%PDF-1.4\n".to_vec();
        let mut at = vec![];
        for (i, body) in [
            "<</Type/Catalog/Pages 2 0 R>>",
            "<</Type/Pages/Count 2/Kids[3 0 R 4 0 R]/MediaBox[0 0 200 100]/Resources<</Font<</F 6 0 R>>>>>>",
            "<</Type/Page/Parent 2 0 R/Contents 5 0 R/Annots[<</Subtype/Link/Dest[4 0 R/Fit]>>]>>",
            "<</Type/Page/Parent 2 0 R/Contents 5 0 R/Rotate 90>>",
            "<</Length 7 0 R>>stream\nBT /F 12 Tf (Hi) Tj ET\nendstream",
            "<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>",
            "22",
        ]
        .iter()
        .enumerate()
        {
            at.push(b.len() + if broken { 5 } else { 0 });
            b.extend(format!("{} 0 obj\n{body}\nendobj\n", i + 1).bytes());
        }
        let x = b.len();
        b.extend(b"xref\n0 8\n0000000000 65535 f \n");
        at.iter().for_each(|a| b.extend(format!("{a:010} 00000 n \n").bytes()));
        b.extend(format!("trailer <</Size 8/Root 1 0 R>>\nstartxref\n{x}\n%%EOF").bytes());
        b
    }

    #[test]
    fn pages_move_between_documents() {
        let dir = std::env::temp_dir().join(format!("sift-pdf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for broken in [false, true] {
            let src = sample(broken);
            let doc = Reader::open(&src).unwrap();
            assert_eq!(doc.pages().len(), 2);
            let out = dir.join(format!("out-{broken}.pdf"));
            let mut w = Writer::new(&out).unwrap();
            w.append_pages(&doc, &[1]).unwrap();
            w.append(&src).unwrap();
            w.finish().unwrap();
            let made = std::fs::read(&out).unwrap();
            let doc = Reader::open(&made).unwrap();
            assert_eq!(doc.pages().len(), 3);
            let p = &doc.pages()[0].dict;
            assert!(find(p, "MediaBox").is_some() && find(p, "Rotate").is_some(), "takes over what was shared");
            let (_, raw) = doc.get(if let Some(Obj::Ref(n)) = find(p, "Contents") { *n } else { panic!() }).unwrap();
            assert_eq!(raw.unwrap(), b"BT /F 12 Tf (Hi) Tj ET");
            // The second copy still links from its first page to its second.
            let Some(Obj::Arr(a)) = find(&doc.pages()[1].dict, "Annots") else { panic!() };
            let Obj::Dict(link) = &a[0] else { panic!() };
            let Some(Obj::Arr(dest)) = find(link, "Dest") else { panic!() };
            assert_eq!(dest[0], Obj::Ref(doc.pages()[2].num.unwrap()));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn protected_and_damaged_files() {
        let mut locked = sample(false);
        let at = locked.windows(7).rposition(|w| w == b"/Size 8").unwrap();
        locked.splice(at..at, b"/Encrypt 6 0 R".iter().copied());
        let doc = Reader::open(&locked).unwrap();
        assert!(doc.is_locked());
        assert!(Reader::open(b"%PDF-1.4 nothing").is_err());
        assert!(Reader::open(b"hello").is_err());
    }

    #[test]
    fn streams_that_lead_to_themselves() {
        let b = b"%PDF-1.4\n1 0 obj <</Type /Catalog /Pages 2 0 R /Length 1 0 R>> stream\nx\nendstream endobj\n2 0 obj <</Length 3 0 R /Kids [2 0 R]>> stream\ny\nendstream endobj\n3 0 obj <</Length 2 0 R>> stream\nz\nendstream endobj\ntrailer <</Root 1 0 R>>\nstartxref\n0\n%%EOF";
        assert!(Reader::open(b).is_err());
    }

    #[test]
    fn broken_pdf_offsets() {
        for table in ["", "xref\n18446744073709551615 2\n0 0 n\n0 0 n\n"] {
            let at = if table.is_empty() { usize::MAX } else { 9 };
            let b = format!("%PDF-1.4\n{table}startxref\n{at}\n%%EOF");
            assert!(Reader::open(b.as_bytes()).is_err());
        }
    }

    #[test]
    fn rows() {
        // Up, then Paeth.
        assert_eq!(unfilter(&[2, 1, 2, 2, 1, 1, 4, 1, 1], 2, 1), [1, 2, 2, 3, 3, 4]);
    }
}
