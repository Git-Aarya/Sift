//! Reads Word documents without Word: headings, lists, tables, links and marks. Everything else
//! about how they look is left behind, as Markdown and plain text couldn't show it anyway.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use syntax::markdown::{Align, Block, Item, Span};

use super::tags::{decode, parts, Part, Zip};
use super::{bad, Error, Result};

#[derive(Default)]
struct Para {
    spans: Vec<Span>,
    level: u8,
    /// Which list it belongs to, and how deep.
    list: Option<(String, usize)>,
    quote: bool,
}

/// One table being read. They can contain others.
#[derive(Default)]
struct Grid {
    rows: Vec<Vec<Vec<Span>>>,
}

pub fn read(src: &Path) -> Result<Vec<Block>> {
    let bytes = fs::read(src)?;
    if bytes.starts_with(&[0xd0, 0xcf, 0x11, 0xe0]) {
        return Err(Error::Unreadable("This document has a password, or it\u{2019}s in the format of an older Word.".into()));
    }
    let z = Zip::open(&bytes)?;
    let xml = z.text("word/document.xml").ok_or_else(bad)?;
    let mut links = HashMap::new();
    for p in parts(&z.text("word/_rels/document.xml.rels").unwrap_or_default()) {
        if let Part::Open(t) = p {
            if let (Some(id), Some(to)) = (t.attr("Id"), t.attr("Target")) {
                links.insert(id.into_owned(), to.into_owned());
            }
        }
    }
    let levels = headings(&z.text("word/styles.xml").unwrap_or_default());
    let numbered = numbering(&z.text("word/numbering.xml").unwrap_or_default());

    let mut out: Vec<(Para, Option<Block>)> = Vec::new();
    let mut grids: Vec<Grid> = Vec::new();
    let mut para = Para::default();
    let mut look = Span::default();
    let (mut in_run, mut in_text, mut deleted) = (false, false, 0);
    for p in parts(&xml) {
        match p {
            Part::Open(t) => {
                let on = || t.attr("val").is_none_or(|v| !matches!(&*v, "0" | "false" | "none"));
                match t.name {
                    // A cell can hold several paragraphs, which stay together there.
                    "p" if grids.is_empty() => para = Para::default(),
                    "p" if !para.spans.is_empty() => para.spans.push(Span { stop: true, ..Default::default() }),
                    "pStyle" => {
                        let v = t.attr("val").unwrap_or_default();
                        para.level = levels.get(&*v).copied().unwrap_or(0);
                        para.quote = v.to_lowercase().contains("quote");
                    }
                    "numId" => {
                        let id = t.attr("val").unwrap_or_default();
                        if id != "0" {
                            para.list = Some((id.into_owned(), para.list.as_ref().map_or(0, |l| l.1)));
                        }
                    }
                    "ilvl" => para.list = Some((para.list.take().map_or_else(String::new, |l| l.0), t.attr("val").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0).min(8))),
                    "hyperlink" => look.link = t.attrs().find(|(n, _)| n.ends_with(":id")).and_then(|(_, v)| links.get(v)).cloned(),
                    "r" => {
                        in_run = true;
                        look = Span { link: look.link.take(), ..Default::default() };
                    }
                    "b" if in_run => look.bold = on(),
                    "i" if in_run => look.italic = on(),
                    "strike" | "dstrike" if in_run => look.strike = on(),
                    "t" => in_text = !t.empty,
                    "tab" if in_run => add(&mut para.spans, &look, "\t"),
                    "br" | "cr" if in_run && t.attr("type").is_none() => para.spans.push(Span { stop: true, ..Default::default() }),
                    "noBreakHyphen" => add(&mut para.spans, &look, "-"),
                    "del" | "moveFrom" if !t.empty => deleted += 1,
                    "docPr" => {
                        if let Some(d) = t.attr("descr").filter(|d| !d.is_empty()) {
                            para.spans.push(Span { text: format!("[{d}]"), italic: true, ..Default::default() });
                        }
                    }
                    "tbl" => {
                        grids.push(Grid::default());
                        para = Para::default();
                    }
                    "tr" => {
                        if let Some(g) = grids.last_mut() {
                            g.rows.push(Vec::new());
                        }
                    }
                    "tc" => para = Para::default(),
                    _ => {}
                }
            }
            Part::Text(s) if in_text && deleted == 0 => add(&mut para.spans, &look, &decode(s)),
            Part::Close(name) => match name {
                "t" => in_text = false,
                "r" => in_run = false,
                "hyperlink" => look.link = None,
                "del" | "moveFrom" => deleted = (deleted - 1).max(0),
                "p" if grids.is_empty() => out.push((std::mem::take(&mut para), None)),
                "tc" => {
                    if let Some(r) = grids.last_mut().and_then(|g| g.rows.last_mut()) {
                        r.push(std::mem::take(&mut para.spans));
                    }
                }
                "tbl" => {
                    if let Some(g) = grids.pop() {
                        let width = g.rows.iter().map(Vec::len).max().unwrap_or(0);
                        let rows: Vec<_> = g.rows.into_iter().filter(|r| !r.is_empty()).map(|mut r| {
                            r.resize(width, Vec::new());
                            r
                        }).collect();
                        // A table inside a cell becomes part of that cell's text.
                        if !grids.is_empty() {
                            para.spans = rows.into_iter().flatten().flat_map(|mut c| {
                                c.push(Span { text: " ".into(), ..Default::default() });
                                c
                            }).collect();
                        } else if width > 0 {
                            out.push((Para::default(), Some(Block::Table { align: vec![Align::Left; width], rows })));
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    let mut blocks = Vec::new();
    let mut list: Vec<(usize, Option<u32>, Vec<Span>)> = Vec::new();
    for (p, block) in out {
        if let Some((id, depth)) = p.list.filter(|_| p.level == 0 && !p.spans.is_empty()) {
            let start = numbered.get(&(id, depth)).copied().unwrap_or(false).then_some(1);
            list.push((depth, start, p.spans));
            continue;
        }
        if !list.is_empty() {
            blocks.push(nest(&mut std::mem::take(&mut list).into_iter().peekable(), 0));
        }
        if let Some(b) = block {
            blocks.push(b);
        } else if !p.spans.iter().all(|s| s.text.trim().is_empty()) {
            blocks.push(match p.level {
                0 if p.quote => Block::Quote(vec![Block::Para(p.spans)]),
                0 => Block::Para(p.spans),
                n => Block::Heading(n, p.spans.into_iter().map(|s| Span { bold: false, ..s }).collect()),
            });
        }
    }
    if !list.is_empty() {
        blocks.push(nest(&mut list.into_iter().peekable(), 0));
    }
    Ok(blocks)
}

fn add(spans: &mut Vec<Span>, look: &Span, text: &str) {
    match spans.last_mut() {
        Some(l) if !l.stop && (l.bold, l.italic, l.strike, &l.link) == (look.bold, look.italic, look.strike, &look.link) => l.text.push_str(text),
        _ => spans.push(Span { text: text.into(), ..look.clone() }),
    }
}

type Flat = std::iter::Peekable<std::vec::IntoIter<(usize, Option<u32>, Vec<Span>)>>;

/// Turns a flat run of list paragraphs into lists inside lists.
fn nest(rest: &mut Flat, depth: usize) -> Block {
    let start = rest.peek().and_then(|p| p.1);
    let mut items: Vec<Item> = Vec::new();
    while let Some((d, ..)) = rest.peek() {
        let d = *d;
        if d < depth && depth > 0 {
            break;
        }
        if d > depth && !items.is_empty() {
            let inner = nest(rest, d);
            items.last_mut().unwrap().blocks.push(inner);
        } else {
            let (_, _, spans) = rest.next().unwrap();
            items.push(Item { done: None, line: 0, blocks: vec![Block::Para(spans)] });
        }
    }
    Block::List { start, items }
}

/// Which styles are headings, and of which level.
fn headings(xml: &str) -> HashMap<String, u8> {
    let mut out = HashMap::new();
    let mut id = String::new();
    for p in parts(xml) {
        let Part::Open(t) = p else { continue };
        match t.name {
            "style" => id = t.attr("styleId").unwrap_or_default().into_owned(),
            // The name is English in every language, while the id may be translated.
            "name" => {
                let n = t.attr("val").unwrap_or_default().to_lowercase();
                let level = if n == "title" { Some(1) } else { n.strip_prefix("heading ").and_then(|n| n.parse().ok()) };
                if let Some(l) = level.filter(|l| (1..=6).contains(l)) {
                    out.insert(id.clone(), l);
                }
            }
            "outlineLvl" => {
                if let Some(l) = t.attr("val").and_then(|v| v.parse::<u8>().ok()).filter(|l| *l < 6) {
                    out.entry(id.clone()).or_insert(l + 1);
                }
            }
            _ => {}
        }
    }
    out
}

/// Which lists count, by list and depth.
fn numbering(xml: &str) -> HashMap<(String, usize), bool> {
    let mut kinds: HashMap<(String, usize), bool> = HashMap::new();
    let mut out = HashMap::new();
    let (mut kind, mut level, mut num) = (String::new(), 0, String::new());
    for p in parts(xml) {
        let Part::Open(t) = p else { continue };
        let val = |n: &str| t.attr(n).unwrap_or_default().into_owned();
        match t.name {
            "abstractNum" => kind = val("abstractNumId"),
            "lvl" => level = val("ilvl").parse().unwrap_or(0),
            "numFmt" => {
                kinds.insert((kind.clone(), level), !matches!(val("val").as_str(), "bullet" | "none"));
            }
            "num" => num = val("numId"),
            "abstractNumId" => {
                let of = val("val");
                for l in 0..9 {
                    if let Some(&k) = kinds.get(&(of.clone(), l)) {
                        out.insert((num.clone(), l), k);
                    }
                }
            }
            _ => {}
        }
    }
    out
}
