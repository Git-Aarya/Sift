//! Text editing.

use gfx::{Canvas, Rect, Style};

use super::area::Lines;

#[derive(Default, Clone)]
pub struct Field {
    pub text: String,
    /// Byte offsets, always on character boundaries.
    pub caret: usize,
    pub anchor: usize,
    pub scroll: f32,
    /// When the caret last moved, so it doesn't blink while typing.
    pub touched: f64,
    /// Where it was drawn, for placing the caret with the mouse.
    pub area: Rect,
    pub style: Option<Style>,
    undo: Vec<(String, usize)>,
    /// Shows dots in place of the text.
    pub secret: bool,
    /// Set when it can have several lines.
    pub lines: Option<Box<Lines>>,
}

/// Movement of the caret.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Move {
    Left,
    Right,
    WordLeft,
    WordRight,
    Start,
    End,
}

impl Field {
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        Self { caret: text.len(), anchor: 0, text, ..Default::default() }
    }
    pub fn set(&mut self, text: &str) {
        self.text = text.into();
        self.caret = self.text.len();
        self.anchor = self.caret;
        self.scroll = 0.0;
        self.undo.clear();
    }
    pub fn select(&mut self, from: usize, to: usize) {
        (self.anchor, self.caret) = (from.min(self.text.len()), to.min(self.text.len()));
    }
    pub fn select_all(&mut self) {
        self.select(0, self.text.len());
    }
    /// The selected range, in order.
    pub fn selection(&self) -> Option<(usize, usize)> {
        (self.caret != self.anchor).then(|| (self.caret.min(self.anchor), self.caret.max(self.anchor)))
    }
    pub fn selected(&self) -> &str {
        self.selection().map(|(a, b)| &self.text[a..b]).unwrap_or("")
    }

    /// Whether there is nothing behind the caret, and nothing marked.
    pub fn at_end(&self) -> bool {
        self.caret == self.text.len() && self.selection().is_none()
    }

    fn remember(&mut self) {
        if self.undo.last().is_none_or(|(t, _)| *t != self.text) {
            self.undo.push((self.text.clone(), self.caret));
            if self.undo.len() > 60 {
                self.undo.remove(0);
            }
        }
    }
    pub fn undo(&mut self) -> bool {
        while let Some((t, c)) = self.undo.pop() {
            if t != self.text {
                self.text = t;
                self.caret = c.min(self.text.len());
                self.anchor = self.caret;
                return true;
            }
        }
        false
    }

    /// Replaces the selection. Control characters are left out, and so are line breaks where there
    /// is only one line.
    pub fn insert(&mut self, s: &str) {
        let many = self.lines.is_some();
        let s = if many { s.replace("\r\n", "\n").replace('\r', "\n").replace('\t', "    ") } else { s.into() };
        let clean: String = s.chars().filter(|&c| !c.is_control() || many && c == '\n').collect();
        self.remember();
        let (a, b) = self.selection().unwrap_or((self.caret, self.caret));
        self.text.replace_range(a..b, &clean);
        self.caret = a + clean.len();
        self.anchor = self.caret;
    }
    pub fn erase(&mut self, forward: bool, word: bool) -> bool {
        if self.selection().is_none() {
            let to = self.target(match (forward, word) {
                (false, false) => Move::Left,
                (false, true) => Move::WordLeft,
                (true, false) => Move::Right,
                (true, true) => Move::WordRight,
            });
            if to == self.caret {
                return false;
            }
            self.anchor = to;
        }
        self.remember();
        if let Some((a, b)) = self.selection() {
            self.text.replace_range(a..b, "");
            self.caret = a;
            self.anchor = a;
        }
        true
    }

    fn target(&self, m: Move) -> usize {
        let t = &self.text;
        let word = |c: char| c.is_alphanumeric();
        match m {
            Move::Start => 0,
            Move::End => t.len(),
            Move::Left => t[..self.caret].char_indices().next_back().map_or(0, |(i, _)| i),
            Move::Right => t[self.caret..].chars().next().map_or(self.caret, |c| self.caret + c.len_utf8()),
            Move::WordLeft => {
                let mut seen = false;
                for (i, c) in t[..self.caret].char_indices().rev() {
                    if word(c) {
                        seen = true;
                    } else if seen {
                        return i + c.len_utf8();
                    }
                }
                0
            }
            Move::WordRight => {
                let mut seen = false;
                for (i, c) in t[self.caret..].char_indices() {
                    if word(c) {
                        if seen {
                            return self.caret + i;
                        }
                    } else {
                        seen = true;
                    }
                }
                t.len()
            }
        }
    }
    pub fn go(&mut self, m: Move, extend: bool) {
        // Left and right first collapse a selection to its edge.
        if !extend {
            if let (Some((a, b)), Move::Left | Move::Right) = (self.selection(), m) {
                self.caret = if m == Move::Left { a } else { b };
                self.anchor = self.caret;
                return;
            }
        }
        self.caret = self.target(m);
        if !extend {
            self.anchor = self.caret;
        }
    }

    /// The character boundary closest to a point on screen.
    pub fn index_at(&self, c: &mut Canvas, x: f32, y: f32) -> usize {
        if self.lines.is_some() {
            return self.place_at(c, x - self.area.x, y - self.area.y + self.scroll);
        }
        let Some(style) = self.style else { return self.text.len() };
        let want = x - self.area.x + self.scroll;
        let (mut best, mut far) = (0, want.abs());
        for (n, (i, ch)) in self.text.char_indices().enumerate() {
            let end = i + ch.len_utf8();
            let w = if self.secret { c.measure(&"\u{2022}".repeat(n + 1), style) } else { c.measure(&self.text[..end], style) };
            let d = (w - want).abs();
            if d > far {
                break;
            }
            (best, far) = (end, d);
        }
        best
    }
    pub fn word_at(&self, i: usize) -> (usize, usize) {
        let word = |c: char| c.is_alphanumeric();
        let a = self.text[..i].char_indices().rev().take_while(|(_, c)| word(*c)).last().map_or(i, |(j, _)| j);
        let b = self.text[i..].char_indices().find(|(_, c)| !word(*c)).map_or(self.text.len(), |(j, _)| i + j);
        (a, b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_cr_lines() {
        let mut f = Field::default();
        f.with_lines(Default::default(), None);
        f.insert("one\rtwo\r\nthree");
        assert_eq!(f.text, "one\ntwo\nthree");
    }

    #[test]
    fn typing_and_erasing() {
        let mut f = Field::default();
        f.insert("hello wörld\n");
        assert_eq!(f.text, "hello wörld");
        f.erase(false, true);
        assert_eq!(f.text, "hello ");
        f.go(Move::Start, false);
        f.go(Move::WordRight, true);
        assert_eq!(f.selected(), "hello ");
        f.insert("é");
        assert_eq!((f.text.as_str(), f.caret), ("é", 2));
        f.erase(false, false);
        assert_eq!(f.text, "");
        assert!(!f.erase(false, false));
        assert!(f.undo());
        assert_eq!(f.text, "é");
    }

    #[test]
    fn arrows_collapse_a_selection() {
        let mut f = Field::new("abc");
        f.select_all();
        f.go(Move::Left, false);
        assert_eq!((f.caret, f.anchor), (0, 0));
        f.select_all();
        f.go(Move::Right, false);
        assert_eq!(f.caret, 3);
    }
}
