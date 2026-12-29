//! Text with several lines, for notes and scripts. Everything that isn't about lines is the same
//! as in a field with one.

use gfx::{hash_of, Align, Canvas, Rect, Style};
use syntax::{Lang, Token};

use super::field::Move;
use super::wid::Bar;
use super::{Cursor, Field, Scroll, Ui, Wid};
use crate::cmd::Key;

/// What pressing Enter or Tab does besides breaking a line.
#[derive(Clone, Copy, Default, PartialEq)]
pub enum Writes {
    /// Lists carry on by themselves.
    #[default]
    Notes,
    /// Lines start where the one above did, and Tab moves them.
    Code,
}

/// How the text of a field is broken into lines on screen.
#[derive(Clone, Default)]
pub struct Lines {
    pub writes: Writes,
    pub lang: Option<&'static Lang>,
    pub scroll: Scroll,
    /// Where each one starts and ends in the text.
    rows: Vec<(usize, usize)>,
    /// Where each stretch of code ends, and what it is.
    parts: Vec<(usize, Token)>,
    /// The text and width these were made for.
    made: (u64, u32),
    h: f32,
    /// Where the caret would like to be sideways while it moves through shorter lines.
    want: Option<f32>,
    /// The caret that was last scrolled to.
    shown: Option<usize>,
}

const TAB: &str = "    ";

impl Lines {
    fn row_of(&self, i: usize) -> usize {
        self.rows.partition_point(|r| r.0 <= i).saturating_sub(1)
    }
    /// The last place in a row that is still shown in it. The end of a line that goes on below
    /// is the start of the next one.
    fn end_of(&self, row: usize, text: &str) -> usize {
        let Some(&(a, b)) = self.rows.get(row) else { return 0 };
        match self.rows.get(row + 1) {
            Some(next) if next.0 == b && b > a => text[..b].char_indices().next_back().map_or(a, |(i, _)| i).max(a),
            _ => b,
        }
    }
}

impl Field {
    /// Someone who types the sign of a list doesn't want the one that came by itself as well.
    pub fn one_sign(&mut self) {
        if self.lines.as_ref().is_some_and(|l| l.writes == Writes::Notes) {
            if let Some((a, b)) = note::twice(&self.text, self.caret) {
                self.text.replace_range(a..b, "");
                self.caret -= b - a;
                self.anchor = self.caret;
            }
        }
    }

    /// Turns it into a field with several lines.
    pub fn with_lines(&mut self, writes: Writes, lang: Option<&'static Lang>) {
        match &mut self.lines {
            Some(l) => (l.writes, l.lang) = (writes, lang),
            None => self.lines = Some(Box::new(Lines { writes, lang, ..Default::default() })),
        }
    }

    fn lay_out(&mut self, c: &mut Canvas, style: Style, w: f32) {
        let Some(l) = &mut self.lines else { return };
        let made = (hash_of(&(&self.text, l.lang.map(|x| x.name))), w.to_bits());
        if l.made == made && !l.rows.is_empty() {
            return;
        }
        l.made = made;
        l.rows = c.wrap(&self.text, style, w, usize::MAX);
        if self.text.is_empty() || self.text.ends_with('\n') {
            l.rows.push((self.text.len(), self.text.len()));
        }
        l.parts.clear();
        if let Some(lang) = l.lang {
            let (mut state, mut at, mut out) = (Default::default(), 0, Vec::new());
            for line in self.text.split_inclusive('\n') {
                out.clear();
                syntax::line(lang, &mut state, line.trim_end_matches('\n'), &mut out);
                l.parts.extend(out.iter().map(|&(end, t)| (at + end as usize, t)));
                at += line.len();
                l.parts.push((at, Token::Plain));
            }
        }
    }

    /// The place in the text closest to a point, counted from the top left of the text.
    pub(super) fn place_at(&self, c: &mut Canvas, x: f32, y: f32) -> usize {
        let (Some(l), Some(style)) = (&self.lines, self.style) else { return self.text.len() };
        if l.made.0 != hash_of(&(&self.text, l.lang.map(|x| x.name))) {
            return self.caret;
        }
        let row = ((y / l.h.max(1.0)).max(0.0) as usize).min(l.rows.len().saturating_sub(1));
        self.place_in(c, l, row, x, style)
    }
    fn place_in(&self, c: &mut Canvas, l: &Lines, row: usize, x: f32, style: Style) -> usize {
        let Some(&(a, _)) = l.rows.get(row) else { return self.text.len() };
        let end = l.end_of(row, &self.text);
        let (mut best, mut far) = (a, x.abs());
        for (i, ch) in self.text[a..end].char_indices() {
            let i = a + i + ch.len_utf8();
            let d = (c.measure(&self.text[a..i], style) - x).abs();
            if d > far {
                break;
            }
            (best, far) = (i, d);
        }
        best
    }

    fn go_to(&mut self, to: usize, extend: bool) {
        self.caret = to;
        if !extend {
            self.anchor = to;
        }
    }

    /// Up and down by lines on screen.
    fn go_rows(&mut self, c: &mut Canvas, by: isize, extend: bool) {
        let (Some(mut l), Some(style)) = (self.lines.take(), self.style) else { return };
        let row = l.row_of(self.caret);
        let x = l.want.unwrap_or_else(|| c.measure(&self.text[l.rows[row].0..self.caret], style));
        let to = row as isize + by;
        // Past the ends, the caret goes as far as it can.
        let at = if to < 0 {
            0
        } else if to >= l.rows.len() as isize {
            self.text.len()
        } else {
            self.place_in(c, &l, to as usize, x, style)
        };
        l.want = Some(x);
        self.lines = Some(l);
        self.go_to(at, extend);
    }

    /// Moves the marked lines sideways.
    fn indent(&mut self, back: bool) {
        let (a, b) = self.selection().unwrap_or((self.caret, self.caret));
        let from = self.text[..a].rfind('\n').map_or(0, |i| i + 1);
        // A line that is only marked up to its start isn't meant.
        let to = if b > a && self.text[..b].ends_with('\n') { b - 1 } else { b };
        let to = self.text[to..].find('\n').map_or(self.text.len(), |i| to + i);
        let moved: Vec<String> = self.text[from..to]
            .split('\n')
            .map(|s| if back { s[s.bytes().take(TAB.len()).take_while(|&c| c == b' ').count()..].into() } else if s.is_empty() { String::new() } else { format!("{TAB}{s}") })
            .collect();
        let new = moved.join("\n");
        self.select(from, to);
        self.insert(&new);
        self.select(from, from + new.len());
    }

    /// Keys that only make sense with several lines. Returns whether this was one.
    pub fn lines_key(&mut self, c: &mut Canvas, k: Key) -> bool {
        // Several events can arrive between frames. Row offsets must fit the current text.
        if matches!(k.code, 0x21..=0x24 | 0x26 | 0x28) {
            if let (Some(l), Some(style)) = (&self.lines, self.style) {
                self.lay_out(c, style, f32::from_bits(l.made.1));
            }
        }
        let Some(l) = &mut self.lines else { return false };
        if l.rows.is_empty() || k.alt {
            return false;
        }
        let (writes, page) = (l.writes, ((l.scroll.view / l.h.max(1.0)) as isize - 1).max(1));
        if !matches!(k.code, 0x26 | 0x28 | 0x21 | 0x22) {
            l.want = None;
        }
        match (k.code, k.ctrl) {
            (0x26, false) => self.go_rows(c, -1, k.shift),
            (0x28, false) => self.go_rows(c, 1, k.shift),
            (0x21, false) => self.go_rows(c, -page, k.shift),
            (0x22, false) => self.go_rows(c, page, k.shift),
            (0x24, true) => self.go(Move::Start, k.shift),
            (0x23, true) => self.go(Move::End, k.shift),
            (0x24, false) | (0x23, false) => {
                let row = l.row_of(self.caret);
                let start = l.rows[row].0;
                let to = if k.code == 0x23 {
                    l.end_of(row, &self.text)
                } else {
                    // First to where the words start, then to the edge.
                    let words = start + self.text[start..l.rows[row].1].bytes().take_while(|&b| b == b' ').count();
                    if self.caret == words { start } else { words }
                };
                self.go_to(to, k.shift);
            }
            (0x0d, false) => match writes {
                Writes::Notes => match note::enter(&self.text, self.caret).filter(|_| self.selection().is_none()) {
                    Some((from, to, s)) => {
                        self.select(from, to);
                        self.insert(&s);
                    }
                    None => self.insert("\n"),
                },
                Writes::Code => {
                    let a = self.selection().map_or(self.caret, |s| s.0);
                    let line = &self.text[self.text[..a].rfind('\n').map_or(0, |i| i + 1)..a];
                    let gap = line.len() - line.trim_start_matches(' ').len();
                    self.insert(&format!("\n{}", " ".repeat(gap)));
                }
            },
            (0x09, false) if writes == Writes::Code => {
                if k.shift || self.selected().contains('\n') {
                    self.indent(k.shift);
                } else {
                    self.insert(TAB);
                }
            }
            (0x42 | 0x49, true) if writes == Writes::Notes && !k.shift => self.wrap_in(if k.code == 0x42 { "**" } else { "*" }),
            _ => return false,
        }
        true
    }

    /// Puts marks around the marked words, or takes them away again.
    pub fn wrap_in(&mut self, mark: &str) {
        let (a, b) = self.selection().unwrap_or_else(|| self.word_at(self.caret));
        let n = mark.len();
        let around = self.text[..a].ends_with(mark) && self.text[b..].starts_with(mark);
        let words = self.text[a..b].to_string();
        if around {
            self.select(a - n, b + n);
            self.insert(&words);
            self.select(a - n, b - n);
        } else {
            self.select(a, b);
            self.insert(&format!("{mark}{words}{mark}"));
            self.select(a + n, b + n);
        }
    }

    /// Starts the marked lines with something, or takes that away when all of them have it.
    pub fn begin_with(&mut self, start: &str) {
        let (a, b) = self.selection().unwrap_or((self.caret, self.caret));
        let from = self.text[..a].rfind('\n').map_or(0, |i| i + 1);
        let to = if b > a && self.text[..b].ends_with('\n') { b - 1 } else { b };
        let to = self.text[to..].find('\n').map_or(self.text.len(), |i| to + i);
        let lines: Vec<&str> = self.text[from..to].split('\n').collect();
        let all = lines.iter().all(|s| s.starts_with(start));
        let new = lines
            .iter()
            .map(|s| if all { s[start.len()..].to_string() } else if s.starts_with(start) { s.to_string() } else { format!("{start}{}", bare(s)) })
            .collect::<Vec<_>>()
            .join("\n");
        let many = lines.len() > 1;
        self.select(from, to);
        self.insert(&new);
        if many {
            self.select(from, from + new.len());
        }
    }
}

/// A line without what makes it part of a list or a heading.
fn bare(s: &str) -> &str {
    ["- [ ] ", "- [x] ", "- ", "* ", "# ", "## ", "### ", "> "].iter().find_map(|m| s.strip_prefix(m)).unwrap_or(s)
}

impl Ui {
    /// The text, caret and selection of a field with several lines.
    pub fn area(&mut self, id: Wid, bar: Bar, f: &mut Field, r: Rect, hint: &str, focused: bool, style: Style) {
        self.hit_with(id, r, Cursor::Text, None);
        // Room for the scroll bar, so the lines don't break in other places once there is one.
        let text = Rect::new(r.x, r.y, r.w - 10.0, r.h);
        f.lay_out(&mut self.c, style, text.w);
        (f.area, f.style) = (text, Some(style));
        let Some(mut l) = f.lines.take() else { return };
        l.h = (style.size * 1.55).round();
        let tall = l.rows.len() as f32 * l.h + 4.0;
        (l.scroll.content, l.scroll.view) = (tall, r.h);
        let row = l.row_of(f.caret);
        if l.shown != Some(f.caret) {
            l.scroll.reveal(row as f32 * l.h, l.h, 4.0);
            if l.shown.is_none() {
                l.scroll.at = l.scroll.to;
            }
            l.shown = Some(f.caret);
        }
        l.scroll.step(self, tall, r.h);
        f.scroll = l.scroll.at;

        self.c.push_clip(r);
        if f.text.is_empty() {
            let (c, small) = (self.t.text3, style);
            let mut y = r.y;
            for line in hint.split('\n') {
                self.c.text(line, Rect::new(text.x, y, text.w, l.h), small, Align::Left, c);
                y += l.h;
            }
        }
        let first = (l.scroll.at / l.h).max(0.0) as usize;
        let last = (((l.scroll.at + r.h) / l.h) as usize + 1).min(l.rows.len());
        let marked = f.selection();
        for i in first..last {
            let (a, b) = l.rows[i];
            let y = r.y + i as f32 * l.h - l.scroll.at;
            let line = Rect::new(text.x, y, text.w + 12.0, l.h);
            if let Some((from, to)) = marked.filter(|m| m.0 <= b && m.1 > a) {
                let xa = self.c.measure(&f.text[a..from.max(a)], style);
                // A bit more where the line break is marked as well.
                let xb = self.c.measure(&f.text[a..to.min(b)], style) + if to > b { 5.0 } else { 0.0 };
                let c = if focused { self.t.accent.a(0.55) } else { self.t.select_dim };
                self.c.round(Rect::new(text.x + xa, y, xb - xa, l.h), 2.0, c);
            }
            if l.parts.is_empty() {
                let c = self.t.text;
                self.c.text(&f.text[a..b], line, style, Align::Left, c);
                continue;
            }
            let (mut at, mut k) = (a, l.parts.partition_point(|p| p.0 <= a));
            while at < b {
                let (end, token) = l.parts.get(k).map_or((b, Token::Plain), |p| (p.0.min(b), p.1));
                if end > at {
                    let x = self.c.measure(&f.text[a..at], style);
                    let c = self.t.code(token);
                    self.c.text(&f.text[at..end], Rect::new(text.x + x, y, text.w + 12.0 - x, l.h), style, Align::Left, c);
                    at = end;
                }
                k += 1;
            }
        }
        if focused && self.window_active {
            let since = self.now - f.touched;
            if since < 0.53 || (since / 0.53) as i64 % 2 == 0 {
                let k = self.c.scale;
                let w = k.round().max(1.0) / k;
                let x = self.c.measure(&f.text[l.rows[row].0..f.caret], style);
                let c = self.t.text;
                self.c.fill(Rect::new(text.x + x, r.y + row as f32 * l.h - l.scroll.at + 2.0, w, l.h - 4.0), c);
            }
            self.wake_in(0.53 - (since.max(0.0) % 0.53) + 0.001);
        }
        self.c.pop_clip();
        l.scroll.bar(self, Wid::Bar(bar), Rect::new(r.x, r.y, r.w + 6.0, r.h));
        f.lines = Some(l);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_after_paste_before_paint() {
        let (mut f, mut c) = area("a\nb", 400.0);
        f.select_all();
        f.insert("😀");
        let i = f.place_at(&mut c, 10.0, 20.0);
        assert!(f.text.is_char_boundary(i));
    }

    #[test]
    fn home_after_paste_before_paint() {
        let (mut f, mut c) = area("a\nb", 400.0);
        f.select_all();
        f.insert("😀");
        f.lines_key(&mut c, key(0x24));
        assert_eq!(f.caret, 0);
    }

    fn key(code: u16) -> Key {
        Key::new(code)
    }
    fn area(text: &str, w: f32) -> (Field, Canvas) {
        let mut c = Canvas::new(gfx::Fonts::new().unwrap());
        let mut f = Field::new(text);
        f.anchor = f.caret;
        f.with_lines(Writes::Notes, None);
        let style = Style::new(gfx::Family::Mono, 12.0, 400);
        f.lay_out(&mut c, style, w);
        f.style = Some(style);
        f.lines.as_mut().unwrap().h = 18.0;
        (f, c)
    }

    #[test]
    fn the_caret_keeps_its_column() {
        let (mut f, mut c) = area("long enough\nab\nlong again", 400.0);
        f.go_to(8, false);
        f.lines_key(&mut c, key(0x28));
        assert_eq!(f.caret, 14, "at the end of the short line");
        f.lines_key(&mut c, key(0x28));
        assert_eq!(f.caret, 15 + 8, "back in its column");
        f.lines_key(&mut c, key(0x28));
        assert_eq!(f.caret, f.text.len(), "nothing below");
        f.lines_key(&mut c, key(0x26));
        f.lines_key(&mut c, key(0x26));
        f.lines_key(&mut c, key(0x26));
        assert_eq!(f.caret, 0);
    }

    #[test]
    fn home_and_end_stay_in_the_line_on_screen() {
        let (mut f, mut c) = area("one two three four five six", 80.0);
        let l = f.lines.as_ref().unwrap();
        assert!(l.rows.len() > 2, "{:?}", l.rows);
        let (a, b) = l.rows[1];
        f.go_to(a + 2, false);
        f.lines_key(&mut c, key(0x23));
        assert!(f.caret < b && f.caret > a, "still in the same line: {} in {a}..{b}", f.caret);
        f.lines_key(&mut c, key(0x24));
        assert_eq!(f.caret, a);
        f.lines_key(&mut c, Key { ctrl: true, ..key(0x23) });
        assert_eq!(f.caret, f.text.len());
    }

    #[test]
    fn clicks_land_in_the_right_line() {
        let (f, mut c) = area("ab\n\ncd", 400.0);
        assert_eq!(f.place_at(&mut c, 0.0, 5.0), 0);
        assert_eq!(f.place_at(&mut c, 500.0, 5.0), 2);
        assert_eq!(f.place_at(&mut c, 500.0, 20.0), 3, "an empty line");
        assert_eq!(f.place_at(&mut c, 0.0, 40.0), 4);
        assert_eq!(f.place_at(&mut c, 500.0, 900.0), 6);
        assert_eq!(f.place_at(&mut c, 0.0, -50.0), 0);
    }

    #[test]
    fn lists_and_blocks_carry_on() {
        let (mut f, mut c) = area("- [x] milk", 400.0);
        f.lines_key(&mut c, key(0x0d));
        assert_eq!(f.text, "- [x] milk\n- [ ] ");
        f.lines_key(&mut c, key(0x0d));
        assert_eq!(f.text, "- [x] milk\n", "an empty one ends the list");
        let (mut f, mut c) = area("if x:\n    a", 400.0);
        f.with_lines(Writes::Code, None);
        f.lines_key(&mut c, key(0x0d));
        assert_eq!(f.text, "if x:\n    a\n    ");
        f.select_all();
        f.lines_key(&mut c, key(0x09));
        assert_eq!(f.text, "    if x:\n        a\n        ");
        f.lines_key(&mut c, Key { shift: true, ..key(0x09) });
        assert_eq!(f.text, "if x:\n    a\n    ");
    }

    #[test]
    fn marks_go_on_and_off() {
        let mut f = Field::new("some words here");
        f.with_lines(Writes::Notes, None);
        f.select(5, 10);
        f.wrap_in("**");
        assert_eq!((f.text.as_str(), f.selected()), ("some **words** here", "words"));
        f.wrap_in("**");
        assert_eq!((f.text.as_str(), f.selected()), ("some words here", "words"));
        f.set("one\n- two\nthree");
        f.select_all();
        f.begin_with("- [ ] ");
        assert_eq!(f.text, "- [ ] one\n- [ ] two\n- [ ] three");
        f.begin_with("- [ ] ");
        assert_eq!(f.text, "one\ntwo\nthree");
    }

    #[test]
    fn lines_break_and_tabs_become_spaces() {
        let mut f = Field::default();
        f.insert("a\nb");
        assert_eq!(f.text, "ab", "one line has no breaks");
        f.set("");
        f.with_lines(Writes::Code, None);
        f.insert("a\r\n\tb\u{7}");
        assert_eq!(f.text, "a\n    b");
    }
}
