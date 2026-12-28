//! Shows tables: spreadsheets, lists of values, contacts. Only the cells in view are drawn.

use convert::Sheet;
use gfx::{Align, Canvas, Rect};

use crate::ui::{Fonts, Scroll, Ui, Wid};

const ROW: f32 = 25.0;
/// How wide a column can be, and the space beside its text.
const LEAST: f32 = 46.0;
const MOST: f32 = 300.0;
const SIDE: f32 = 9.0;

pub struct Grid {
    pub sheets: Vec<Sheet>,
    /// The one that is shown.
    pub at: usize,
    /// How wide its columns are, once they were measured, and whether they hold numbers.
    widths: Vec<(f32, bool)>,
    /// Its first row says what the columns are, and stays on top.
    head: bool,
    /// How far it is scrolled sideways, and how far it can be.
    pub side: f32,
    over: f32,
}

/// Whether a cell holds a number, also one with a currency, a percent sign or separators.
fn is_number(s: &str) -> bool {
    let s = s.trim();
    let digits = s.chars().filter(char::is_ascii_digit).count();
    digits > 0 && s.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | ' ' | '-' | '+' | '%' | '$' | '\u{20ac}' | '\u{a3}' | '\u{a5}' | '\u{a0}' | '\'' | '(' | ')' | 'E' | 'e'))
}

impl Grid {
    pub fn new(mut sheets: Vec<Sheet>) -> Self {
        for c in sheets.iter_mut().flat_map(|s| &mut s.cells).flatten() {
            if c.contains(['\n', '\r', '\t']) {
                *c = c.split_whitespace().collect::<Vec<_>>().join(" ");
            }
        }
        Self { sheets, at: 0, widths: Vec::new(), head: false, side: 0.0, over: 0.0 }
    }

    pub fn show(&mut self, i: usize) {
        if i < self.sheets.len() && i != self.at {
            self.at = i;
            self.widths.clear();
            self.side = 0.0;
        }
    }

    pub fn sheet(&self) -> Option<&Sheet> {
        self.sheets.get(self.at)
    }

    /// The table as programs exchange it: tabs between cells and a line for each row.
    pub fn text(&self) -> String {
        self.sheet().map(|s| s.cells.iter().map(|r| r.join("\t")).collect::<Vec<_>>().join("\r\n")).unwrap_or_default()
    }

    pub fn move_side(&mut self, by: f32) {
        self.side = (self.side + by).clamp(0.0, self.over);
    }

    fn measure(&mut self, c: &mut Canvas, f: &Fonts) {
        let Some(s) = self.sheets.get(self.at).filter(|_| self.widths.is_empty()) else { return };
        let columns = s.cells.iter().map(Vec::len).max().unwrap_or(0);
        let cell = |row: &Vec<String>, i: usize| row.get(i).map(String::as_str).unwrap_or("").to_string();
        // A row of words above rows with numbers or more words is a heading, when nothing is
        // missing in it.
        self.head = s.cells.len() > 1 && s.cells[0].len() * 3 > columns * 2 && s.cells[0].iter().all(|c| !c.trim().is_empty() && !is_number(c));
        for i in 0..columns {
            let (mut wide, mut numbers, mut filled) = (0.0f32, 0, 0);
            for (n, row) in s.cells.iter().take(200).enumerate() {
                let t = cell(row, i);
                if t.is_empty() {
                    continue;
                }
                let head = n == 0 && self.head;
                // The longest text is long enough to know that it doesn't fit.
                let cut = t.char_indices().nth(60).map_or(t.len(), |c| c.0);
                wide = wide.max(c.measure(&t[..cut], if head { f.strong } else { f.body }));
                if !head {
                    filled += 1;
                    numbers += is_number(&t) as usize;
                }
            }
            self.widths.push(((wide + SIDE * 2.0 + 2.0).clamp(LEAST, MOST), numbers > 0 && numbers * 10 >= filled * 7));
        }
        if self.widths.is_empty() {
            self.widths.push((LEAST, false));
        }
    }

    /// Returns where the rows are, which is what scrolls.
    pub fn draw(&mut self, ui: &mut Ui, scroll: &mut Scroll, r: Rect, id: Wid) -> Rect {
        let f = ui.f;
        self.measure(&mut ui.c, &f);
        let Some(s) = self.sheets.get(self.at) else { return r };
        let first = self.head as usize;
        let digits = s.cells.len().max(1).ilog10() as f32 + 1.0;
        let gutter = digits * 7.0 + 20.0;
        let total: f32 = self.widths.iter().map(|w| w.0).sum();
        self.over = (total - (r.w - gutter - 14.0)).max(0.0);
        self.side = self.side.clamp(0.0, self.over);
        let mut body = r;
        let top = if self.head { body.cut_top(ROW + 2.0) } else { Rect::default() };
        scroll.step(ui, (s.cells.len() - first) as f32 * ROW + 12.0, body.h);
        ui.hit(id, r);

        let (line, faint, ink, soft) = (ui.t.text.a(0.07), ui.t.text3, ui.t.text, ui.t.text2);
        let columns = |ui: &mut Ui, row: &[String], y: f32, head: bool| {
            let mut x = r.x + gutter - self.side;
            for (i, (w, number)) in self.widths.iter().enumerate() {
                if x > r.right() {
                    break;
                }
                if let Some(t) = row.get(i).filter(|t| !t.is_empty() && x + w > r.x + gutter) {
                    let align = if *number { Align::Right } else { Align::Left };
                    let (style, c) = if head { (f.strong, soft) } else { (f.body, ink) };
                    ui.c.text(t, Rect::new(x + SIDE, y, w - SIDE * 2.0, ROW), style, align, c);
                }
                x += w;
            }
        };
        let cells = Rect::new(r.x + gutter, r.y, r.w - gutter, r.h);
        let from = (scroll.at / ROW) as usize;
        let to = (from + (body.h / ROW) as usize + 2).min(s.cells.len() - first);
        ui.c.push_clip(body);
        for i in from..to {
            let y = body.y + i as f32 * ROW - scroll.at;
            ui.c.text(&(i + first + 1).to_string(), Rect::new(r.x, y, gutter - 10.0, ROW), f.small, Align::Right, faint);
            ui.c.push_clip(cells);
            columns(ui, &s.cells[i + first], y, false);
            ui.c.pop_clip();
            ui.c.line_h(r.x, y + ROW - 1.0, r.w, line);
        }
        ui.c.pop_clip();
        if self.head {
            let back = ui.t.text.a(0.045);
            ui.c.fill(top, back);
            ui.c.push_clip(top.and(&cells));
            columns(ui, &s.cells[0], top.y, true);
            ui.c.pop_clip();
            let c = ui.t.border;
            ui.c.line_h(top.x, top.bottom() - 1.0, top.w, c);
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid(rows: &[&[&str]]) -> Grid {
        let cells: Vec<Vec<String>> = rows.iter().map(|r| r.iter().map(|c| c.to_string()).collect()).collect();
        let mut g = Grid::new(vec![Sheet { name: String::new(), rows: cells.len(), cells }]);
        let mut c = Canvas::new(gfx::Fonts::new().unwrap());
        c.begin(100, 100, 1.0);
        g.measure(&mut c, &Fonts::new());
        g
    }

    #[test]
    fn finds_numbers_and_headings() {
        assert!(is_number("1,204.50") && is_number("$ 3.20") && is_number("-7 %") && is_number("1e5"));
        assert!(!is_number("2026-12-28x") && !is_number("") && !is_number("-") && !is_number("easy"));
        let g = grid(&[&["What", "Price"], &["Gravel", "120.00"], &["Oak", "80"]]);
        assert!(g.head);
        assert_eq!(g.widths.iter().map(|w| w.1).collect::<Vec<_>>(), [false, true]);
        assert!(!grid(&[&["1", "2"], &["3", "4"]]).head, "numbers aren't a heading");
        assert!(!grid(&[&["only one row"]]).head);
        assert!(!grid(&[&["a", ""], &["b", "c"]]).head, "a gap in the first row");
    }

    #[test]
    fn copies_as_text() {
        assert_eq!(grid(&[&["a", "b\nc"], &["1", "2"]]).text(), "a\tb c\r\n1\t2");
        let mut empty = Grid::new(Vec::new());
        assert_eq!(empty.text(), "");
        empty.show(3);
        assert_eq!(empty.at, 0);
    }
}
