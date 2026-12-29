//! Shows text and code. Only the rows in view are drawn, so a file of a megabyte costs no more than
//! a small one.

use gfx::{Align, Rect, Style};
use syntax::Token;

use crate::ui::{Cursor, Scroll, Ui, Wid};

pub const ROW: f32 = 18.0;
const TAB: usize = 4;
/// Files with longer lines than this are always wrapped.
const LONGEST: usize = 1000;
/// So much of a growing log is kept.
const MOST: usize = 2 << 20;
/// Space above the first row and below the last one.
const PAD: f32 = 8.0;

const TOKENS: [Token; 15] = [
    Token::Plain,
    Token::Keyword,
    Token::Type,
    Token::Function,
    Token::String,
    Token::Number,
    Token::Comment,
    Token::Meta,
    Token::Name,
    Token::Operator,
    Token::Heading,
    Token::Strong,
    Token::Link,
    Token::Added,
    Token::Removed,
];

/// What a helper says about a text: where each stretch of it ends, and what it is.
pub fn pack(parts: &[(u32, Token)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(parts.len() * 5);
    for (end, t) in parts {
        out.extend_from_slice(&end.to_le_bytes());
        out.push(TOKENS.iter().position(|x| x == t).unwrap_or(0) as u8);
    }
    out
}
pub fn unpack(b: &[u8]) -> Vec<(u32, Token)> {
    b.chunks_exact(5).map(|c| (u32::from_le_bytes([c[0], c[1], c[2], c[3]]), TOKENS.get(c[4] as usize).copied().unwrap_or(Token::Plain))).collect()
}

/// How many columns a character takes in a font where all letters are equally wide.
fn width(c: char) -> usize {
    match c as u32 {
        0..=0x2ff => 1,
        0x300..=0x36f | 0x200b..=0x200f | 0x20d0..=0x20ff | 0xfe00..=0xfe0f => 0,
        0x1100..=0x115f | 0x2e80..=0xa4cf | 0xac00..=0xd7a3 | 0xf900..=0xfaff | 0xfe30..=0xfe6f | 0xff00..=0xff60 | 0xffe0..=0xffe6 | 0x1f300..=0x1faff | 0x20000..=0x3fffd => 2,
        _ => 1,
    }
}
fn step(c: char, column: usize) -> usize {
    if c == '\t' { TAB - column % TAB } else { width(c) }
}
fn columns(s: &str) -> usize {
    if s.is_ascii() && !s.contains('\t') { s.len() } else { s.chars().fold(0, |n, c| n + step(c, n)) }
}

pub struct Source {
    pub text: String,
    parts: Vec<(u32, Token)>,
    pub lang: Option<String>,
    /// Lines that don't fit go on in the next row.
    pub wrap: bool,
    numbers: bool,
    pub lines: usize,
    widest: usize,
    /// Where each row starts, and the line it belongs to.
    rows: Vec<(u32, u32)>,
    /// How many columns the rows were made for. Nothing inside means lines stay whole.
    made: Option<Option<usize>>,
    /// How far it is scrolled sideways, and how far it can be.
    pub side: f32,
    over: f32,
    /// What is marked: where the mouse was pressed, and where it is now.
    mark: Option<(u32, u32)>,
    /// Where the first letter is on screen, and the part of the window it is seen through.
    origin: (f32, f32),
    pub area: Rect,
    letter: f32,
}

impl Source {
    pub fn new(text: String, parts: Vec<(u32, Token)>, lang: Option<String>) -> Self {
        let mut s = Self {
            wrap: lang.is_none(),
            numbers: lang.is_some(),
            text,
            parts,
            lang,
            lines: 0,
            widest: 0,
            rows: Vec::new(),
            made: None,
            side: 0.0,
            over: 0.0,
            mark: None,
            origin: (0.0, 0.0),
            area: Rect::default(),
            letter: 7.0,
        };
        s.count();
        s
    }

    fn count(&mut self) {
        let (lines, widest) = self.text.split('\n').fold((0, 0), |(n, w), l| (n + 1, w.max(columns(l))));
        self.lines = if self.text.ends_with('\n') { lines - 1 } else { lines };
        self.widest = widest;
        self.made = None;
    }

    /// Puts more behind it, for logs that are still written. The oldest part goes when it gets long.
    pub fn add(&mut self, more: &str, parts: &[(u32, Token)]) {
        let base = self.text.len() as u32;
        self.text.push_str(more);
        self.parts.extend(parts.iter().map(|p| (base + p.0, p.1)));
        if self.text.len() > MOST {
            let half = self.text.len() - MOST / 2;
            let at = self.text.as_bytes()[half..].iter().position(|b| *b == b'\n')
                .map(|i| half + i + 1).filter(|&i| i < self.text.len()).unwrap_or_else(|| self.text.ceil_char_boundary(half));
            self.text.drain(..at);
            // A click can come before the next frame makes rows for the shorter text.
            self.rows.clear();
            let at = at as u32;
            self.parts.retain_mut(|p| {
                p.0 = p.0.saturating_sub(at);
                p.0 > 0
            });
            self.mark = None;
        }
        self.count();
    }

    /// Splits the lines into rows.
    fn lay(&mut self, fits: Option<usize>) {
        let mut rows = std::mem::take(&mut self.rows);
        rows.clear();
        let mut at = 0u32;
        for (n, l) in self.text.split('\n').take(self.lines.max(1)).enumerate() {
            let n = n as u32;
            rows.push((at, n));
            if let Some(most) = fits.filter(|&m| l.len() > m || l.contains('\t')) {
                let (mut from, mut column, mut gap) = (0, 0, None);
                for (i, c) in l.char_indices() {
                    if column + step(c, column) > most && i > from {
                        // After the last space, unless that would leave most of the row empty.
                        let cut = gap.filter(|g| columns(&l[from..*g]) * 2 > most).unwrap_or(i);
                        rows.push((at + cut as u32, n));
                        (from, gap) = (cut, None);
                        column = columns(&l[cut..i]);
                    }
                    column += step(c, column);
                    if matches!(c, ' ' | '\t' | ',' | ';' | '/' | '&') {
                        gap = Some(i + c.len_utf8());
                    }
                }
            }
            at += l.len() as u32 + 1;
        }
        self.rows = rows;
        self.made = Some(fits);
    }

    /// The text of a row, as offsets.
    fn row(&self, i: usize) -> (usize, usize) {
        let from = self.rows[i].0 as usize;
        let to = self.rows.get(i + 1).map_or(self.text.len(), |r| r.0 as usize);
        (from, if self.text[from..to].ends_with('\n') { to - 1 } else { to })
    }

    /// Lays it out for an area, and tells the scrolling how high that makes it. Returns how wide
    /// the column with the numbers is.
    pub fn fit(&mut self, ui: &mut Ui, scroll: &mut Scroll, r: Rect) -> f32 {
        let letter = ui.c.measure("0000000000", ui.f.mono) / 10.0;
        let digits = self.lines.max(10).ilog10() as f32 + 1.0;
        let gutter = if self.numbers { digits * letter + 28.0 } else { 14.0 };
        let room = (r.w - gutter - 14.0).max(40.0);
        let wrap = self.wrap || self.widest > LONGEST;
        let fits = wrap.then_some(((room / letter) as usize).max(12));
        let mut top = None;
        if self.made != Some(fits) {
            // The same line stays on top when the width changes.
            top = self.rows.get((scroll.at / ROW) as usize).map(|r| r.0).filter(|t| *t > 0);
            self.lay(fits);
        }
        (scroll.content, scroll.view) = (self.rows.len() as f32 * ROW + PAD * 2.0, r.h);
        if let Some(top) = top {
            let i = self.rows.partition_point(|r| r.0 <= top).saturating_sub(1);
            scroll.jump(i as f32 * ROW);
        }
        self.over = if wrap { 0.0 } else { (self.widest as f32 * letter - room).max(0.0) };
        self.side = self.side.clamp(0.0, self.over);
        self.letter = letter;
        gutter
    }

    pub fn draw(&mut self, ui: &mut Ui, scroll: &mut Scroll, r: Rect, id: Wid) {
        let gutter = self.fit(ui, scroll, r);
        let (style, letter) = (ui.f.mono, self.letter);
        let (content, view) = (scroll.content, scroll.view);
        scroll.step(ui, content, view);
        self.area = r;
        self.origin = (r.x + gutter - self.side, r.y + PAD - scroll.at);
        ui.hit_with(id, r, Cursor::Text, None);

        let first = ((scroll.at - PAD) / ROW).max(0.0) as usize;
        let last = (first + (r.h / ROW) as usize + 2).min(self.rows.len());
        if self.numbers {
            ui.c.push_clip(r);
            let c = ui.t.text3.a(0.75);
            for i in first..last {
                let line = self.rows[i].1;
                if i == 0 || self.rows[i - 1].1 != line {
                    let y = self.origin.1 + i as f32 * ROW;
                    ui.c.text(&(line + 1).to_string(), Rect::new(r.x + 4.0, y, gutter - 20.0, ROW), style, Align::Right, c);
                }
            }
            ui.c.pop_clip();
        }
        let seen = Rect::new(r.x + gutter - 6.0, r.y, r.w - gutter + 6.0, r.h);
        ui.c.push_clip(seen);
        let marked = self.marked();
        for i in first..last {
            let (from, to) = self.row(i);
            let y = self.origin.1 + i as f32 * ROW;
            if let Some((a, b)) = marked.filter(|m| m.0 <= to && m.1 >= from && m.0 < m.1) {
                let x = |at: usize| self.origin.0 + columns(&self.text[from..at.clamp(from, to)]) as f32 * letter;
                // The line break is marked as well.
                let more = if b > to { letter * 0.6 } else { 0.0 };
                let (xa, xb) = (x(a), x(b) + more);
                let c = ui.t.accent.a(0.42);
                ui.c.fill(Rect::new(xa, y, xb - xa, ROW), c);
            }
            self.draw_row(ui, from, to, y, style, seen);
        }
        ui.c.pop_clip();
    }

    fn draw_row(&self, ui: &mut Ui, from: usize, to: usize, y: f32, style: Style, seen: Rect) {
        let x = |column: usize| self.origin.0 + column as f32 * self.letter;
        let mut k = self.parts.partition_point(|p| p.0 as usize <= from);
        let (mut at, mut column) = (from, 0);
        while at < to && x(column) < seen.right() {
            let (end, token) = self.parts.get(k).map_or((to, Token::Plain), |p| ((p.0 as usize).min(to), p.1));
            let (ink, style) = (ui.t.code(token), if matches!(token, Token::Heading | Token::Strong) { style.weighing(700) } else { style });
            let part = &self.text[at..end];
            // Letters that may come from another font, and be wider there, are placed one by one.
            let (mut start, mut first) = (0, column);
            let put = |ui: &mut Ui, s: &str, first: usize, last: usize| {
                if !s.is_empty() && x(last) > seen.x && x(first) < seen.right() {
                    ui.c.text(s, Rect::new(x(first), y, 100_000.0, ROW), style, Align::Left, ink);
                }
            };
            for (i, c) in part.char_indices() {
                let w = step(c, column);
                if (c == '\t' || c as u32 > 0x24f) && w > 0 {
                    put(ui, &part[start..i], first, column);
                    let next = i + c.len_utf8();
                    if c != '\t' {
                        put(ui, &part[i..next], column, column + w);
                    }
                    (start, first) = (next, column + w);
                }
                column += w;
            }
            put(ui, &part[start..], first, column);
            at = end.max(at + 1);
            k += 1;
        }
    }

    /// The offset in the text at a point of the window.
    fn at(&self, x: f32, y: f32) -> u32 {
        if self.rows.is_empty() {
            return 0;
        }
        let i = ((y - self.origin.1) / ROW).max(0.0) as usize;
        let (from, to) = self.row(i.min(self.rows.len() - 1));
        let want = (x - self.origin.0) / self.letter;
        let mut column = 0;
        for (n, c) in self.text[from..to].char_indices() {
            let w = step(c, column);
            if column as f32 + w as f32 * 0.5 > want {
                return (from + n) as u32;
            }
            column += w;
        }
        to as u32
    }

    /// A press of the mouse: one starts to mark, two mark a word and three a line.
    pub fn press(&mut self, x: f32, y: f32, clicks: u8, more: bool) {
        let at = self.at(x, y);
        self.mark = Some(match clicks {
            2 => {
                let part = |c: char| c.is_alphanumeric() || c == '_';
                let (a, b) = self.text.split_at(at as usize);
                let from = a.char_indices().rev().take_while(|c| part(c.1)).last().map_or(a.len(), |c| c.0);
                let to = b.char_indices().find(|c| !part(c.1)).map_or(b.len(), |c| c.0);
                (from as u32, at + to as u32)
            }
            3 => {
                let from = self.text[..at as usize].rfind('\n').map_or(0, |i| i + 1);
                let to = self.text[at as usize..].find('\n').map_or(self.text.len(), |i| at as usize + i + 1);
                (from as u32, to as u32)
            }
            _ if more => (self.mark.map_or(at, |m| m.0), at),
            _ => (at, at),
        });
    }
    pub fn drag(&mut self, x: f32, y: f32) {
        let at = self.at(x, y);
        if let Some(m) = &mut self.mark {
            m.1 = at;
        }
    }
    pub fn mark_all(&mut self) {
        self.mark = Some((0, self.text.len() as u32));
    }
    pub fn clear_mark(&mut self) {
        self.mark = None;
    }
    fn marked(&self) -> Option<(usize, usize)> {
        self.mark.map(|(a, b)| (a.min(b) as usize, a.max(b) as usize))
    }
    /// The marked text.
    pub fn picked(&self) -> &str {
        self.marked().map_or("", |(a, b)| &self.text[a..b])
    }

    /// Whether there is a choice. Very long lines are always broken.
    pub fn can_wrap(&self) -> bool {
        self.widest <= LONGEST
    }

    pub fn move_side(&mut self, by: f32) {
        self.side = (self.side + by).clamp(0.0, self.over);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_while_a_log_is_trimmed() {
        let mut s = plain("a\nb\n");
        s.lay(None);
        s.add(&("x".repeat(MOST) + "\n\u{754c}"), &[]);
        // The next frame hasn't laid out the shorter text yet.
        s.press(0.0, ROW, 1, false);
        assert!(s.picked().is_empty());
    }

    #[test]
    fn tabs_wrap_short_lines() {
        let mut s = plain("\t\t\t\tX");
        s.lay(Some(12));
        assert_eq!(s.rows.len(), 2);
    }

    #[test]
    fn long_log_keeps_tail() {
        let mut s = plain("");
        s.add(&("界".repeat(MOST / 3) + "end"), &[]);
        assert!(s.text.ends_with("end") && s.text.len() <= MOST);
    }

    fn plain(text: &str) -> Source {
        Source::new(text.into(), vec![(text.len() as u32, Token::Plain)], None)
    }

    #[test]
    fn long_lines_go_on_in_the_next_row() {
        let mut s = plain("one two three four\nshort\n\nabcdefghijklmnop\n");
        assert_eq!((s.lines, s.widest), (4, 18));
        s.lay(Some(10));
        let rows: Vec<(&str, u32)> = (0..s.rows.len()).map(|i| (&s.text[s.row(i).0..s.row(i).1], s.rows[i].1)).collect();
        assert_eq!(rows, [("one two ", 0), ("three four", 0), ("short", 1), ("", 2), ("abcdefghij", 3), ("klmnop", 3)]);
        s.lay(None);
        assert_eq!(s.rows.len(), 4);
        assert_eq!(s.row(3), (26, 42));
    }

    #[test]
    fn wide_letters_and_tabs_take_more_columns() {
        assert_eq!(columns("a\tb"), 5);
        assert_eq!(columns("\u{65e5}\u{672c}"), 4);
        assert_eq!(columns("e\u{301}"), 1);
        assert_eq!(columns("na\u{ef}ve"), 5);
    }

    #[test]
    fn marks_words_and_lines() {
        let mut s = plain("let some_name = 3;\nnext\n");
        s.lay(None);
        (s.letter, s.origin) = (10.0, (0.0, 0.0));
        s.press(62.0, 5.0, 2, false);
        assert_eq!(s.picked(), "some_name");
        s.press(62.0, 5.0, 3, false);
        assert_eq!(s.picked(), "let some_name = 3;\n");
        s.press(0.0, 5.0, 1, false);
        s.drag(31.0, ROW + 2.0);
        assert_eq!(s.picked(), "let some_name = 3;\nnex");
        s.drag(31.0, 500.0);
        assert_eq!(s.picked(), "let some_name = 3;\nnex", "below the end is the last row");
        assert_eq!(s.at(-20.0, -20.0), 0);
    }

    #[test]
    fn a_growing_log_stays_small() {
        let mut s = plain("start\n");
        let line = "0123456789012345678901234567890123456789\n".repeat(1000);
        for _ in 0..80 {
            s.add(&line, &[(line.len() as u32, Token::Plain)]);
            assert!(s.text.len() <= MOST);
            assert_eq!(s.parts.last().map(|p| p.0 as usize), Some(s.text.len()));
        }
        assert!(s.text.starts_with("0123456789") && s.text.ends_with('\n'));
        s.lay(None);
        assert_eq!(s.rows.len(), s.lines);
    }

    #[test]
    fn what_a_text_is_made_of_survives_the_trip() {
        let parts = vec![(3, Token::Keyword), (9, Token::Plain), (70_000, Token::Removed)];
        assert_eq!(unpack(&pack(&parts)), parts);
    }
}
