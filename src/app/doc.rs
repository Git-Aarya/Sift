//! Shows formatted text: Markdown, Word documents, notebooks and notes.
//!
//! The blocks are laid out once for a width into pieces with a place each. Drawing then only has
//! to find the ones in view.

use gfx::{Align, Canvas, Family, Rect, Style};
use syntax::markdown::{self, Block, Span};
use syntax::Token;

use crate::ui::{glyph, Cursor, Fonts, Scroll, Ui, Wid};

/// Lines longer than this are hard to read.
const WIDEST: f32 = 740.0;
const PAD: f32 = 16.0;
const LINE: f32 = 20.0;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Ink {
    Text,
    Soft,
    Faint,
    Link,
    Code(Token),
}

#[derive(Debug)]
enum What {
    Text { text: String, style: Style, ink: Ink, link: Option<u16>, strike: bool, key: bool },
    /// Behind code and the first row of a table.
    Card { edge: bool },
    /// Left of something quoted.
    Bar,
    Rule,
    Tick { done: bool, line: usize },
    Dot,
    Icon(char),
}

#[derive(Debug)]
struct Piece {
    r: Rect,
    what: What,
}

#[derive(Default)]
pub struct Doc {
    pub blocks: Vec<Block>,
    pieces: Vec<Piece>,
    links: Vec<String>,
    /// The width it was laid out for, and how high that made it.
    width: f32,
    pub height: f32,
    pub area: Rect,
    /// Which of the cards with notes it is in, counted from 1. Tells its links and ticks apart
    /// from those of others on screen.
    pub card: u8,
}

const LINKS: u16 = 10_000;
const TICKS: u32 = 10_000_000;

/// The card and the number of a link, from `Wid::Link`.
pub fn link_of(n: u16) -> (u8, u16) {
    ((n / LINKS) as u8, n % LINKS)
}
/// The card and the line of a task, from `Wid::Tick`.
pub fn tick_of(n: u32) -> (u8, usize) {
    ((n / TICKS) as u8, (n % TICKS) as usize)
}

impl Doc {
    pub fn new(blocks: Vec<Block>) -> Self {
        Self { blocks, ..Default::default() }
    }

    /// Lays it out for a width, unless it is already.
    pub fn fit(&mut self, c: &mut Canvas, f: &Fonts, width: f32) {
        if self.width == width {
            return;
        }
        self.width = width;
        let mut l = Lay { c, f, small: self.card > 0, out: Vec::new(), links: Vec::new() };
        self.height = l.blocks(&self.blocks, Rect::new(0.0, 0.0, width, 0.0), Ink::Text, false);
        (self.pieces, self.links) = (l.out, l.links);
    }

    pub fn link(&self, i: u16) -> Option<&str> {
        self.links.get(i as usize).map(String::as_str)
    }

    /// In a scrolling area of its own.
    pub fn draw(&mut self, ui: &mut Ui, scroll: &mut Scroll, r: Rect) {
        let w = (r.w - PAD * 2.0).clamp(80.0, WIDEST);
        let f = ui.f;
        self.fit(&mut ui.c, &f, w.round());
        scroll.step(ui, self.height + PAD * 2.0, r.h);
        self.area = r;
        ui.c.push_clip(r);
        self.paint(ui, ((r.x + (r.w - w) * 0.5).round(), (r.y + PAD - scroll.at).round()), false);
        ui.c.pop_clip();
    }

    /// Paints it with its corner at a point. Links can be clicked, and ticks when `live`.
    pub fn paint(&self, ui: &mut Ui, at: (f32, f32), live: bool) {
        let seen = ui.c.seen();
        for p in &self.pieces {
            let r = p.r.offset(at.0, at.1);
            if r.bottom() < seen.y || r.y > seen.bottom() {
                continue;
            }
            match &p.what {
                What::Text { text, style, ink, link, strike, key } => {
                    let mut c = match ink {
                        Ink::Text => ui.t.text,
                        Ink::Soft => ui.t.text2,
                        Ink::Faint => ui.t.text3,
                        Ink::Link => ui.t.link,
                        Ink::Code(t) => ui.t.code(*t),
                    };
                    if *key {
                        let back = ui.t.text.a(0.08);
                        ui.c.round(r.inset(-3.0, 1.0), 4.0, back);
                    }
                    if let Some(i) = *link {
                        let id = Wid::Link(i.min(LINKS - 1) + self.card as u16 * LINKS);
                        ui.hit_with(id, r, Cursor::Hand, self.links.get(i as usize).map(String::as_str));
                        if ui.hot == id {
                            c = ui.t.text;
                        }
                        ui.c.line_h(r.x, r.cy() + style.size * 0.62, r.w, c.a(0.45));
                    }
                    ui.c.text(text, Rect::new(r.x, r.y, r.w + 40.0, r.h), *style, Align::Left, c);
                    if *strike {
                        ui.c.line_h(r.x, r.cy() + 1.0, r.w, c);
                    }
                }
                What::Card { edge } => {
                    let (fill, line) = (ui.t.text.a(0.045), ui.t.border);
                    ui.c.round(r, 7.0, fill);
                    if *edge {
                        ui.c.stroke(r, 7.0, line);
                    }
                }
                What::Bar => {
                    let c = ui.t.link.a(0.55);
                    ui.c.round(r, 1.5, c);
                }
                What::Rule => {
                    let c = ui.t.border;
                    ui.c.line_h(r.x, r.cy(), r.w, c);
                }
                What::Tick { done, line } => {
                    if live {
                        ui.hit_with(Wid::Tick(*line as u32 + self.card as u32 * TICKS), r.inset(-4.0, -3.0), Cursor::Hand, None);
                    }
                    let c = ui.t.accent;
                    ui.check(r, *done, c);
                }
                What::Dot => {
                    let c = ui.t.text2;
                    ui.c.round(r.center(5.0, 5.0), 2.5, c);
                }
                What::Icon(ch) => {
                    let c = ui.t.text3;
                    ui.c.icon(*ch, r, 14.0, c);
                }
            }
        }
    }

    /// All of it as plain text, for copying.
    pub fn text(&self) -> String {
        let mut out = String::new();
        write(&self.blocks, "", &mut out);
        out.trim_end().to_string()
    }
}

fn line_of(spans: &[Span]) -> String {
    spans.iter().map(|s| if s.stop { format!("{}\n", s.text) } else { s.text.clone() }).collect()
}

fn write(blocks: &[Block], indent: &str, out: &mut String) {
    fn say(out: &mut String, indent: &str, s: &str) {
        for l in s.lines() {
            out.push_str(indent);
            out.push_str(l);
            out.push('\n');
        }
    }
    for b in blocks {
        match b {
            Block::Heading(_, s) | Block::Para(s) => say(out, indent, &line_of(s)),
            Block::Code { text, .. } => say(out, indent, text),
            Block::Table { rows, .. } => rows.iter().for_each(|r| say(out, indent, &r.iter().map(|c| line_of(c)).collect::<Vec<_>>().join("\t"))),
            Block::Rule => say(out, indent, "---"),
            Block::Html(s) => say(out, indent, &bare(s)),
            Block::Quote(b) => {
                write(b, &format!("{indent}    "), out);
                continue;
            }
            Block::List { start, items } => {
                for (n, i) in items.iter().enumerate() {
                    let mark = match (i.done, start) {
                        (Some(true), _) => "[x] ".to_string(),
                        (Some(false), _) => "[ ] ".to_string(),
                        (None, Some(s)) => format!("{}. ", *s as usize + n),
                        (None, None) => "\u{2022} ".to_string(),
                    };
                    let mut inner = String::new();
                    write(&i.blocks, "", &mut inner);
                    for (k, l) in inner.trim_end().lines().enumerate() {
                        out.push_str(indent);
                        out.push_str(&if k == 0 { mark.clone() } else { " ".repeat(mark.chars().count()) });
                        out.push_str(l);
                        out.push('\n');
                    }
                }
            }
        }
        out.push('\n');
    }
}

/// The text of a piece of a web page, without its tags.
fn bare(html: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for c in html.chars() {
        match c {
            '<' => inside = true,
            '>' if inside => inside = false,
            _ if !inside => out.push(c),
            _ => {}
        }
    }
    let mut text = String::new();
    let mut rest = out.as_str();
    while let Some(i) = rest.find('&') {
        text.push_str(&rest[..i]);
        rest = &rest[i..];
        match rest[1..].find(';').filter(|n| *n < 12).and_then(|n| Some((markdown::entity(&rest[1..=n])?, n + 2))) {
            Some((c, used)) => {
                text.push(c);
                rest = &rest[used..];
            }
            None => {
                text.push('&');
                rest = &rest[1..];
            }
        }
    }
    text.push_str(rest);
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The ending of files in the language a piece of code says it is in.
fn ending(lang: &str) -> &str {
    match lang {
        "rust" => "rs",
        "python" | "python3" => "py",
        "javascript" | "node" => "js",
        "typescript" => "ts",
        "csharp" | "c#" => "cs",
        "c++" => "cpp",
        "shell" | "bash" | "zsh" | "console" => "sh",
        "powershell" | "pwsh" => "ps1",
        "ruby" => "rb",
        "golang" => "go",
        "kotlin" => "kt",
        "markdown" => "md",
        "yml" => "yaml",
        l => l,
    }
}

/// How spans are written: where, how high a line is, and in which style.
#[derive(Clone, Copy)]
struct Run {
    r: Rect,
    line: f32,
    style: Style,
    ink: Ink,
    align: markdown::Align,
}

struct Lay<'a> {
    c: &'a mut Canvas,
    f: &'a Fonts,
    /// Headings that suit a card.
    small: bool,
    out: Vec<Piece>,
    links: Vec<String>,
}

impl Lay<'_> {
    /// Puts blocks below each other from the top of `r`. Returns where they end.
    fn blocks(&mut self, all: &[Block], r: Rect, ink: Ink, tight: bool) -> f32 {
        let gap = if tight { 4.0 } else { 12.0 };
        let body = Run { r, line: LINE, style: self.f.body, ink, align: markdown::Align::Left };
        let mut y = r.y;
        for (n, b) in all.iter().enumerate() {
            if n > 0 {
                y += gap;
            }
            let at = Rect { y, ..r };
            y = match b {
                Block::Heading(level, s) => {
                    let (size, line) = match level {
                        1 | 2 if self.small => (15.5, 22.0),
                        _ if self.small => (13.5, LINE),
                        1 => (22.0, 30.0),
                        2 => (18.0, 25.0),
                        3 => (15.5, 22.0),
                        _ => (14.0, LINE),
                    };
                    let top = if n > 0 && *level <= 3 { 8.0 } else { 0.0 };
                    let family = if *level <= 2 { Family::Display } else { Family::Ui };
                    self.spans(s, Run { r: Rect { y: y + top, ..r }, line, style: Style::new(family, size, 650), ..body })
                }
                Block::Para(s) => self.spans(s, Run { r: at, ..body }),
                Block::Code { lang, text } => self.code(lang, text, at),
                Block::Quote(b) => {
                    let end = self.blocks(b, Rect::new(r.x + 16.0, y + 2.0, r.w - 16.0, 0.0), Ink::Soft, false);
                    self.out.push(Piece { r: Rect::new(r.x, y, 3.0, end + 2.0 - y), what: What::Bar });
                    end + 2.0
                }
                Block::List { start, items } => {
                    let wide = if start.is_some() { 14.0 + (*start.as_ref().unwrap_or(&1) as usize + items.len()).to_string().len() as f32 * 8.0 } else { 22.0 };
                    let mut y = y;
                    for (k, i) in items.iter().enumerate() {
                        if k > 0 {
                            y += 4.0;
                        }
                        let mark = Rect::new(r.x, y, wide - 8.0, LINE);
                        let what = match (i.done, start) {
                            (Some(done), _) => Piece { r: mark.center(15.0, 15.0), what: What::Tick { done, line: i.line } },
                            (None, Some(s)) => {
                                let text = format!("{}.", *s as usize + k);
                                Piece { r: mark, what: What::Text { text, style: self.f.body, ink: Ink::Soft, link: None, strike: false, key: false } }
                            }
                            (None, None) => Piece { r: mark, what: What::Dot },
                        };
                        self.out.push(what);
                        let ink = if i.done == Some(true) { Ink::Faint } else { ink };
                        y = self.blocks(&i.blocks, Rect::new(r.x + wide, y, r.w - wide, 0.0), ink, true).max(y + LINE);
                    }
                    y
                }
                Block::Table { align, rows } => self.table(align, rows, at),
                Block::Rule => {
                    self.out.push(Piece { r: Rect::new(r.x, y, r.w, 13.0), what: What::Rule });
                    y + 13.0
                }
                Block::Html(s) => {
                    let text = bare(s);
                    if text.is_empty() {
                        y - if n > 0 { gap } else { 0.0 }
                    } else {
                        self.spans(&[Span { text, ..Default::default() }], Run { r: at, ink: Ink::Soft, ..body })
                    }
                }
            };
        }
        y
    }

    /// Writes text into lines. Returns where the last one ends.
    fn spans(&mut self, spans: &[Span], run: Run) -> f32 {
        let r = run.r;
        let (mut x, mut y) = (0.0f32, r.y);
        let mut first = self.out.len();
        let shift = |out: &mut Vec<Piece>, first: usize, used: f32| {
            let by = match run.align {
                markdown::Align::Left => return,
                markdown::Align::Center => ((r.w - used) * 0.5).max(0.0),
                markdown::Align::Right => (r.w - used).max(0.0),
            };
            out[first..].iter_mut().for_each(|p| p.r.x += by);
        };
        for s in spans {
            let mut style = run.style;
            if s.bold {
                style = style.weighing(700);
            }
            if s.code {
                style = Style::new(Family::Mono, style.size - 1.0, style.weight);
            }
            if s.italic {
                style = style.slanted();
            }
            let link = s.link.as_ref().map(|to| {
                self.links.push(to.clone());
                (self.links.len() - 1).min(u16::MAX as usize) as u16
            });
            let mut ink = if link.is_some() { Ink::Link } else { run.ink };
            if s.image.is_some() {
                if x + 20.0 > r.w {
                    shift(&mut self.out, first, x);
                    (x, y, first) = (0.0, y + run.line, self.out.len());
                }
                self.out.push(Piece { r: Rect::new(r.x + x, y, 16.0, run.line), what: What::Icon(glyph::PICTURE) });
                x += 21.0;
                ink = Ink::Faint;
            }
            if s.code && x > 0.0 {
                x += 3.0;
            }
            // Words are collected and written together.
            let (mut text, mut from) = (String::new(), x);
            macro_rules! flush {
                () => {
                    if !text.is_empty() {
                        let w = self.c.measure(text.trim_end(), style);
                        let what = What::Text { text: std::mem::take(&mut text), style, ink, link, strike: s.strike, key: s.code };
                        self.out.push(Piece { r: Rect::new(r.x + from, y, w, run.line), what });
                    }
                };
            }
            for word in s.text.split_inclusive(' ') {
                let w = self.c.measure(word.trim_end(), style);
                if x > 0.0 && x + w > r.w {
                    flush!();
                    shift(&mut self.out, first, x);
                    (x, y, first) = (0.0, y + run.line, self.out.len());
                    from = 0.0;
                }
                if w > r.w {
                    // Not even a line of its own is enough, such as for a long address.
                    let mut buf = [0u8; 4];
                    for c in word.chars() {
                        let cw = self.c.measure(c.encode_utf8(&mut buf), style);
                        if x > 0.0 && x + cw > r.w {
                            flush!();
                            (x, y, first) = (0.0, y + run.line, self.out.len());
                            from = 0.0;
                        }
                        text.push(c);
                        x += cw;
                    }
                    continue;
                }
                text.push_str(word);
                x = from + self.c.measure(&text, style);
            }
            flush!();
            if s.code {
                x += 3.0;
            }
            if s.stop {
                shift(&mut self.out, first, x);
                (x, y, first) = (0.0, y + run.line, self.out.len());
            }
        }
        shift(&mut self.out, first, x);
        if x > 0.0 || y == r.y { y + run.line } else { y }
    }

    fn code(&mut self, lang: &str, text: &str, r: Rect) -> f32 {
        const ROW: f32 = 17.5;
        let style = self.f.mono;
        let letter = self.c.measure("0000000000", style) / 10.0;
        let fits = (((r.w - 24.0) / letter) as usize).max(8);
        let card = self.out.len();
        self.out.push(Piece { r, what: What::Card { edge: true } });
        let known = syntax::lang(ending(&lang.to_lowercase()), "", "");
        let mut state = syntax::State::default();
        let mut parts = Vec::new();
        let mut y = r.y + 9.0;
        for l in text.trim_end_matches('\n').split('\n') {
            parts.clear();
            match known {
                Some(k) => syntax::line(k, &mut state, l, &mut parts),
                None => parts.push((l.len() as u32, Token::Plain)),
            }
            let (mut at, mut column) = (0usize, 0usize);
            for &(end, token) in &parts {
                let mut rest = &l[at..end as usize];
                at = end as usize;
                while !rest.is_empty() {
                    if column >= fits {
                        (column, y) = (0, y + ROW);
                    }
                    let cut = rest.char_indices().nth(fits - column).map_or(rest.len(), |c| c.0);
                    let (now, later) = rest.split_at(cut);
                    let n = now.chars().count();
                    if !now.trim().is_empty() {
                        let r = Rect::new(r.x + 12.0 + column as f32 * letter, y, n as f32 * letter, ROW);
                        self.out.push(Piece { r, what: What::Text { text: now.into(), style, ink: Ink::Code(token), link: None, strike: false, key: false } });
                    }
                    column += n;
                    rest = later;
                }
            }
            y += ROW;
        }
        self.out[card].r.h = y + 9.0 - r.y;
        y + 9.0
    }

    fn table(&mut self, align: &[markdown::Align], rows: &[Vec<Vec<Span>>], r: Rect) -> f32 {
        const SIDE: f32 = 10.0;
        let n = rows.iter().map(Vec::len).max().unwrap_or(0);
        if n == 0 {
            return r.y;
        }
        let head = self.f.body.weighing(600);
        // As wide as the text, or a fair share when that is too much.
        let mut want = vec![24.0f32; n];
        for (i, row) in rows.iter().enumerate().take(200) {
            for (c, cell) in row.iter().enumerate() {
                let w: f32 = cell.iter().map(|s| self.c.measure(&s.text, if i == 0 || s.bold { head } else { self.f.body }) + if s.code { 8.0 } else { 0.0 }).sum();
                want[c] = want[c].max(w + 2.0);
            }
        }
        let room = r.w - SIDE * 2.0 * n as f32;
        let all: f32 = want.iter().sum();
        if all > room {
            // Narrow columns keep their width, and the wide ones share what is left.
            let mut left = room.max(30.0 * n as f32);
            let mut order: Vec<usize> = (0..n).collect();
            order.sort_by(|a, b| want[*a].total_cmp(&want[*b]));
            for (k, c) in order.into_iter().enumerate() {
                want[c] = want[c].min(left / (n - k) as f32).max(30.0);
                left -= want[c];
            }
        }
        let wide: f32 = want.iter().sum::<f32>() + SIDE * 2.0 * n as f32;
        let mut y = r.y;
        for (i, row) in rows.iter().enumerate() {
            let card = self.out.len();
            if i == 0 {
                self.out.push(Piece { r: Rect::new(r.x, y, wide, 0.0), what: What::Card { edge: false } });
            }
            let mut x = r.x;
            let mut end = y + LINE + 10.0;
            for (c, cell) in row.iter().enumerate() {
                let style = if i == 0 { head } else { self.f.body };
                let run = Run { r: Rect::new(x + SIDE, y + 5.0, want[c], 0.0), line: LINE, style, ink: Ink::Text, align: align.get(c).copied().unwrap_or_default() };
                end = end.max(self.spans(cell, run) + 5.0);
                x += want[c] + SIDE * 2.0;
            }
            if i == 0 {
                self.out[card].r.h = end - y;
            } else {
                self.out.push(Piece { r: Rect::new(r.x, end - 0.5, wide, 1.0), what: What::Rule });
            }
            y = end;
        }
        y
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn laid(text: &str, width: f32) -> Doc {
        let mut c = Canvas::new(gfx::Fonts::new().unwrap());
        c.begin(100, 100, 1.0);
        let mut d = Doc::new(markdown::parse(text));
        d.fit(&mut c, &Fonts::new(), width);
        d
    }
    fn texts(d: &Doc) -> Vec<(String, f32)> {
        d.pieces.iter().filter_map(|p| if let What::Text { text, .. } = &p.what { Some((text.trim_end().to_string(), p.r.y)) } else { None }).collect()
    }

    #[test]
    fn text_is_broken_into_lines() {
        let d = laid("one two three four five six seven eight nine ten eleven twelve", 120.0);
        let t = texts(&d);
        assert!(t.len() >= 3, "{t:?}");
        assert!(d.pieces.iter().all(|p| p.r.right() <= 121.0), "{:?}", d.pieces);
        assert_eq!(t.iter().map(|t| t.0.as_str()).collect::<Vec<_>>().join(" "), "one two three four five six seven eight nine ten eleven twelve");
        assert!(t.windows(2).all(|w| w[1].1 - w[0].1 == LINE));
        assert_eq!(d.height, t.len() as f32 * LINE);
    }

    #[test]
    fn a_word_that_is_too_long_is_cut() {
        let d = laid("https://example.com/a/very/long/address/that/never/ends/and/goes/on", 90.0);
        assert!(texts(&d).len() > 3);
        assert!(d.pieces.iter().all(|p| p.r.right() <= 92.0));
    }

    #[test]
    fn lists_tables_and_links() {
        let d = laid("- [x] done\n- [ ] open\n\n| a | b |\n|---|--:|\n| 1 | 2 |\n\n[site](https://example.com) and **bold**", 300.0);
        let ticks: Vec<(bool, usize)> = d.pieces.iter().filter_map(|p| if let What::Tick { done, line } = p.what { Some((done, line)) } else { None }).collect();
        assert_eq!(ticks, [(true, 0), (false, 1)]);
        assert_eq!(d.link(0), Some("https://example.com"));
        assert_eq!(d.text(), "[x] done\n[ ] open\n\na\tb\n1\t2\n\nsite and bold");
    }

    #[test]
    fn code_keeps_its_lines() {
        let d = laid("```rust\nfn main() {\n    let a_long_name = 12345678901234567890;\n}\n```", 160.0);
        let ys: std::collections::BTreeSet<i32> = texts(&d).iter().map(|t| t.1 as i32).collect();
        assert!(ys.len() > 3, "the long line goes on below");
        assert!(d.pieces.iter().skip(1).all(|p| p.r.right() <= 160.0));
        assert_eq!(bare("<p align=\"center\">A &amp; B<br></p>"), "A & B");
    }
}
