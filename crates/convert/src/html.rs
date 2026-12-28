//! Reads web pages into the same tree as Markdown, so they can become Markdown or plain text.

use syntax::markdown::{Align, Block, Item, Span};

use super::tags::{decode, parts, Part, Tag};

/// Something that is open while reading.
enum Open {
    Body,
    Quote,
    List(Option<u32>, Vec<Item>),
    Item(Option<bool>),
    Table(Vec<Vec<Vec<Span>>>),
    Cell,
}

struct Reader {
    stack: Vec<(Open, Vec<Block>)>,
    spans: Vec<Span>,
    look: Vec<(String, Span)>,
    heading: u8,
    /// Inside `<pre>`, where spaces and lines count, with the language when it is known.
    pre: Option<String>,
}

pub fn read(html: &str) -> Vec<Block> {
    let mut r = Reader { stack: vec![(Open::Body, Vec::new())], spans: Vec::new(), look: Vec::new(), heading: 0, pre: None };
    let mut skip: Option<String> = None;
    for p in parts(html) {
        if let Some(s) = &skip {
            if matches!(&p, Part::Close(n) if n.eq_ignore_ascii_case(s)) {
                skip = None;
            }
            continue;
        }
        match p {
            Part::Open(t) => {
                let name = t.name.to_ascii_lowercase();
                if !t.empty && matches!(name.as_str(), "head" | "script" | "style" | "svg" | "template" | "noscript" | "select" | "button" | "iframe" | "object") {
                    skip = Some(name);
                } else {
                    r.open(&name, &t);
                }
            }
            Part::Close(n) => r.close(&n.to_ascii_lowercase()),
            Part::Text(s) => r.text(&decode(s)),
        }
    }
    r.flush();
    while r.stack.len() > 1 {
        r.pop();
    }
    r.stack.pop().unwrap().1
}

impl Reader {
    fn look(&self) -> Span {
        self.look.last().map(|l| l.1.clone()).unwrap_or_default()
    }

    fn text(&mut self, s: &str) {
        let look = self.look();
        let text = if self.pre.is_some() {
            s.replace('\r', "")
        } else {
            // Any amount of space counts as one, and none at the start of a line.
            let blank = self.spans.last().is_none_or(|l| l.stop || l.image.is_none() && l.text.ends_with(' '));
            let mut out = String::new();
            let mut space = blank;
            for c in s.chars() {
                if matches!(c, ' ' | '\n' | '\r' | '\t' | '\u{c}') {
                    if !space {
                        out.push(' ');
                    }
                    space = true;
                } else {
                    out.push(if c == '\u{a0}' { ' ' } else { c });
                    space = false;
                }
            }
            out
        };
        if text.is_empty() {
            return;
        }
        match self.spans.last_mut() {
            Some(l) if !l.stop && l.image.is_none() && (l.bold, l.italic, l.strike, l.code, &l.link) == (look.bold, look.italic, look.strike, look.code, &look.link) => l.text.push_str(&text),
            _ => self.spans.push(Span { text, ..look }),
        }
    }

    /// Ends the paragraph that is being read.
    fn flush(&mut self) {
        let mut s = std::mem::take(&mut self.spans);
        let level = std::mem::take(&mut self.heading);
        if let Some(lang) = self.pre.take() {
            let text: String = s.iter().map(|s| if s.stop { "\n" } else { s.text.as_str() }).collect();
            if !text.trim().is_empty() {
                self.add(Block::Code { lang, text: text.trim_matches('\n').into() });
            }
            return;
        }
        while s.last().is_some_and(|l| l.stop || l.image.is_none() && l.text.trim().is_empty()) {
            s.pop();
        }
        if let Some(l) = s.last_mut() {
            l.text.truncate(l.text.trim_end().len());
        }
        if s.is_empty() {
            return;
        }
        self.add(if level > 0 { Block::Heading(level, s.into_iter().map(|s| Span { bold: false, ..s }).collect()) } else { Block::Para(s) });
    }

    fn add(&mut self, b: Block) {
        self.stack.last_mut().unwrap().1.push(b);
    }

    fn push(&mut self, o: Open) {
        // Broken pages can open far more than they close.
        if self.stack.len() < 200 {
            self.stack.push((o, Vec::new()));
        }
    }

    /// Closes the innermost open thing.
    fn pop(&mut self) {
        let Some((o, blocks)) = self.stack.pop() else { return };
        let Some((above, list)) = self.stack.last_mut() else {
            self.stack.push((o, blocks));
            return;
        };
        match o {
            Open::Body => list.extend(blocks),
            Open::Quote => list.push(Block::Quote(blocks)),
            Open::List(start, items) if !items.is_empty() => list.push(Block::List { start, items }),
            Open::Item(done) => match above {
                Open::List(_, items) => items.push(Item { done, line: 0, blocks }),
                _ => list.extend(blocks),
            },
            Open::Table(rows) => {
                let width = rows.iter().map(Vec::len).max().unwrap_or(0);
                // Pages that use a table only to place things have one cell per row.
                if width < 2 {
                    list.extend(rows.into_iter().flatten().filter(|c| !c.is_empty()).map(Block::Para));
                } else {
                    let rows = rows.into_iter().filter(|r| !r.is_empty()).map(|mut r| {
                        r.resize(width, Vec::new());
                        r
                    });
                    list.push(Block::Table { align: vec![Align::Left; width], rows: rows.collect() });
                }
            }
            Open::Cell => {
                if let Open::Table(rows) = above {
                    let mut cell: Vec<Span> = Vec::new();
                    for b in blocks {
                        if !cell.is_empty() {
                            cell.push(Span { stop: true, ..Default::default() });
                        }
                        flat(b, &mut cell);
                    }
                    match rows.last_mut() {
                        Some(r) => r.push(cell),
                        None => rows.push(vec![cell]),
                    }
                }
            }
            _ => {}
        }
    }

    /// Closes everything up to the innermost thing of this kind, when there is one.
    fn close_to(&mut self, is: fn(&Open) -> bool, stop: fn(&Open) -> bool) {
        let Some(at) = self.stack.iter().rposition(|(o, _)| is(o) || stop(o)) else { return };
        if at == 0 || !is(&self.stack[at].0) {
            return;
        }
        self.flush();
        while self.stack.len() > at {
            self.pop();
        }
    }

    fn open(&mut self, name: &str, t: &Tag) {
        let mut look = self.look();
        match name {
            "p" | "div" | "section" | "article" | "header" | "footer" | "main" | "nav" | "aside" | "figure" | "figcaption" | "address" | "dl" | "dt" | "dd" | "form" | "fieldset" | "details" | "summary" if self.pre.is_none() => self.flush(),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.flush();
                self.heading = name.as_bytes()[1] - b'0';
            }
            "br" => self.spans.push(Span { stop: true, ..look }),
            "hr" => {
                self.flush();
                self.add(Block::Rule);
            }
            "pre" => {
                self.flush();
                self.pre = Some(String::new());
            }
            "blockquote" => {
                self.flush();
                self.push(Open::Quote);
            }
            "ul" | "ol" | "menu" => {
                self.flush();
                let start = (name == "ol").then(|| t.attr("start").and_then(|s| s.parse().ok()).unwrap_or(1));
                self.push(Open::List(start, Vec::new()));
            }
            "li" => {
                self.close_to(|o| matches!(o, Open::Item(_)), |o| matches!(o, Open::List(..)));
                self.flush();
                self.push(Open::Item(None));
            }
            "input" if t.attr("type").is_some_and(|t| t.eq_ignore_ascii_case("checkbox")) => {
                if let Some((Open::Item(done), _)) = self.stack.last_mut() {
                    *done = Some(t.attr("checked").is_some());
                }
            }
            "table" => {
                self.flush();
                self.push(Open::Table(Vec::new()));
            }
            "tr" => {
                self.close_to(|o| matches!(o, Open::Cell), |o| matches!(o, Open::Table(_)));
                if let Some((Open::Table(rows), _)) = self.stack.last_mut() {
                    rows.push(Vec::new());
                }
            }
            "td" | "th" => {
                self.close_to(|o| matches!(o, Open::Cell), |o| matches!(o, Open::Table(_)));
                self.flush();
                self.push(Open::Cell);
            }
            "img" => {
                let src = t.attr("src").unwrap_or_default().into_owned();
                // An image with its data inside would fill pages.
                if !src.is_empty() && !src.starts_with("data:") {
                    self.spans.push(Span { text: t.attr("alt").unwrap_or_default().into_owned(), image: Some(src), ..look });
                }
            }
            "b" | "strong" | "i" | "em" | "s" | "del" | "strike" | "code" | "tt" | "kbd" | "samp" | "a" if !t.empty => {
                match name {
                    "b" | "strong" => look.bold = true,
                    "i" | "em" => look.italic = true,
                    "s" | "del" | "strike" => look.strike = true,
                    "a" => look.link = t.attr("href").filter(|h| !h.is_empty() && !h.starts_with("javascript:")).map(|h| h.into_owned()).or(look.link),
                    _ => {
                        if let (Some(p), Some(c)) = (&mut self.pre, t.attr("class")) {
                            *p = c.split(' ').find_map(|c| c.strip_prefix("language-")).unwrap_or("").into();
                        }
                        look.code = self.pre.is_none();
                    }
                }
                if self.look.len() < 200 {
                    self.look.push((name.into(), look));
                }
            }
            _ => {}
        }
    }

    fn close(&mut self, name: &str) {
        match name {
            "p" | "div" | "section" | "article" | "header" | "footer" | "figure" | "dt" | "dd" | "summary" | "details" if self.pre.is_none() => self.flush(),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "pre" => self.flush(),
            "blockquote" => self.close_to(|o| matches!(o, Open::Quote), |_| false),
            "ul" | "ol" | "menu" => self.close_to(|o| matches!(o, Open::List(..)), |o| matches!(o, Open::Cell)),
            "li" => self.close_to(|o| matches!(o, Open::Item(_)), |o| matches!(o, Open::List(..))),
            "td" | "th" => self.close_to(|o| matches!(o, Open::Cell), |o| matches!(o, Open::Table(_))),
            "table" => self.close_to(|o| matches!(o, Open::Table(_)), |_| false),
            _ => {
                if let Some(i) = self.look.iter().rposition(|(n, _)| n == name) {
                    self.look.truncate(i);
                }
            }
        }
    }
}

/// The text of a block on one line, for places that can't hold more.
fn flat(b: Block, out: &mut Vec<Span>) {
    match b {
        Block::Heading(_, s) | Block::Para(s) => out.extend(s),
        Block::Code { text, .. } => out.push(Span { text: text.replace('\n', " "), code: true, ..Default::default() }),
        Block::Quote(b) => b.into_iter().for_each(|b| flat(b, out)),
        Block::List { items, .. } => {
            for (i, item) in items.into_iter().enumerate() {
                if i > 0 {
                    out.push(Span { stop: true, ..Default::default() });
                }
                out.push(Span { text: "• ".into(), ..Default::default() });
                item.blocks.into_iter().for_each(|b| flat(b, out));
            }
        }
        Block::Table { rows, .. } => rows.into_iter().flatten().for_each(|c| {
            out.extend(c);
            out.push(Span { text: " ".into(), ..Default::default() });
        }),
        Block::Rule | Block::Html(_) => {}
    }
}
