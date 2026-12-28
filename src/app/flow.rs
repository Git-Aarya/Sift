//! Where each item of a list goes. Details, tiles and the icon grid are all the same thing here:
//! cells in columns, broken up by group headings.

use std::ops::Range;

use gfx::Rect;

use crate::config::Mode;

#[derive(Clone, Default, Debug)]
pub struct Flow {
    pub mode: Mode,
    pub cols: usize,
    /// Size of a cell, and the distance from one to the next.
    pub cell: (f32, f32),
    pub step: (f32, f32),
    pub pad: f32,
    pub head: f32,
    /// First item and top edge of every group. One entry without groups.
    parts: Vec<(usize, f32)>,
    pub n: usize,
    pub height: f32,
}

/// What a layout is made from.
pub struct Make<'a> {
    pub mode: Mode,
    pub width: f32,
    /// Row height in details, icon size in the grid.
    pub row: f32,
    pub icon: f32,
    pub n: usize,
    /// First item of each group, or empty.
    pub groups: &'a [usize],
}

impl Flow {
    pub fn new(m: Make) -> Self {
        let w = m.width.max(1.0);
        let (pad, gap, want, h) = match m.mode {
            Mode::Details | Mode::Columns => (6.0, 0.0, w, m.row),
            Mode::Tiles => (8.0, 4.0, 236.0, 58.0),
            Mode::Grid => (8.0, 4.0, m.icon + 28.0, m.icon + 58.0),
        };
        let room = (w - pad * 2.0).max(1.0);
        let cols = if matches!(m.mode, Mode::Details | Mode::Columns) { 1 } else { (((room + gap) / (want + gap)) as usize).max(1) };
        // Spread what is left over the columns, so the right edge lines up.
        let cw = (room - gap * (cols - 1) as f32) / cols as f32;
        let head = if m.groups.is_empty() { 0.0 } else { 36.0 };
        let mut f = Flow { mode: m.mode, cols, cell: (cw, h), step: (cw + gap, h + gap), pad, head, parts: Vec::with_capacity(m.groups.len().max(1)), n: m.n, height: 0.0 };
        let mut y = if head > 0.0 { 0.0 } else { pad };
        let starts = if m.groups.is_empty() { &[0][..] } else { m.groups };
        for (i, &s) in starts.iter().enumerate() {
            let end = starts.get(i + 1).copied().unwrap_or(m.n);
            f.parts.push((s, y));
            y += head + (end - s).div_ceil(cols) as f32 * f.step.1;
        }
        f.height = y + pad;
        f
    }

    fn part_of(&self, i: usize) -> usize {
        self.parts.partition_point(|p| p.0 <= i).max(1) - 1
    }
    fn end_of(&self, part: usize) -> usize {
        self.parts.get(part + 1).map(|p| p.0).unwrap_or(self.n)
    }

    /// Where item `i` goes, from the top left of the content.
    pub fn rect(&self, i: usize) -> Rect {
        let (first, y) = self.parts[self.part_of(i)];
        let k = i - first;
        Rect::new(self.pad + (k % self.cols) as f32 * self.step.0, y + self.head + (k / self.cols) as f32 * self.step.1, self.cell.0, self.cell.1)
    }

    /// Items at least partly between two heights.
    pub fn range(&self, top: f32, bottom: f32) -> Range<usize> {
        let at = |y: f32, up: bool| {
            let p = self.parts.partition_point(|p| p.1 <= y).max(1) - 1;
            let (first, py) = self.parts[p];
            let row = (y - py - self.head) / self.step.1;
            let row = if up { row.ceil() } else { row.floor() }.max(0.0) as usize;
            (first + row * self.cols).min(self.end_of(p))
        };
        let (a, b) = (at(top, false), at(bottom, true));
        a.min(self.n)..b.min(self.n).max(a.min(self.n))
    }

    /// Group headings between two heights, as (group, top edge).
    pub fn heads(&self, top: f32, bottom: f32) -> impl Iterator<Item = (usize, f32)> + '_ {
        self.parts.iter().enumerate().filter(move |(_, p)| self.head > 0.0 && p.1 < bottom && p.1 + self.head > top).map(|(i, p)| (i, p.1))
    }
    /// The group a height falls in, and where that group ends.
    pub fn part_at(&self, y: f32) -> (usize, f32) {
        let p = self.parts.partition_point(|p| p.1 <= y).max(1) - 1;
        (p, self.parts.get(p + 1).map(|q| q.1).unwrap_or(self.height))
    }

    /// Items touched by a rectangle, for selecting with the mouse.
    pub fn touched(&self, r: Rect) -> Vec<usize> {
        self.range(r.y, r.bottom()).filter(|&i| self.rect(i).touches(&r)).collect()
    }

    /// The item an arrow key leads to.
    pub fn step(&self, i: usize, dx: i32, dy: i32) -> usize {
        if self.n == 0 {
            return 0;
        }
        let i = i.min(self.n - 1);
        if dx != 0 {
            return (i as i64 + dx as i64).clamp(0, self.n as i64 - 1) as usize;
        }
        let (mut part, mut i) = (self.part_of(i), i);
        for _ in 0..dy.unsigned_abs() {
            let first = self.parts[part].0;
            let col = (i - first) % self.cols;
            if dy > 0 {
                let end = self.end_of(part);
                if i + self.cols < end {
                    i += self.cols;
                } else if (i - first) / self.cols < (end - 1 - first) / self.cols {
                    // The row below is shorter.
                    i = end - 1;
                } else if part + 1 < self.parts.len() {
                    part += 1;
                    i = (self.parts[part].0 + col).min(self.end_of(part) - 1);
                } else {
                    break;
                }
            } else if i >= first + self.cols {
                i -= self.cols;
            } else if part > 0 {
                part -= 1;
                let (f, e) = (self.parts[part].0, self.end_of(part));
                i = (f + (e - 1 - f) / self.cols * self.cols + col).min(e - 1);
            } else {
                break;
            }
        }
        i
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid(width: f32, n: usize, groups: &[usize]) -> Flow {
        Flow::new(Make { mode: Mode::Grid, width, row: 30.0, icon: 96.0, n, groups })
    }

    #[test]
    fn rows_are_found_by_height() {
        let f = Flow::new(Make { mode: Mode::Details, width: 500.0, row: 30.0, icon: 0.0, n: 1000, groups: &[] });
        assert_eq!(f.rect(0).y, 6.0);
        assert_eq!(f.range(0.0, 300.0), 0..10);
        assert_eq!(f.range(306.0, 336.0), 10..11);
        assert_eq!(f.range(1e9, 2e9), 1000..1000);
        assert_eq!(f.height, 1000.0 * 30.0 + 12.0);
    }

    #[test]
    fn every_visible_item_is_in_the_range() {
        for groups in [&[][..], &[0, 1, 9, 40][..]] {
            let f = grid(700.0, 61, groups);
            assert!(f.cols > 2);
            for top in (0..f.height as i32).step_by(37) {
                let (a, b) = (top as f32, top as f32 + 250.0);
                let r = f.range(a, b);
                for i in 0..61 {
                    let q = f.rect(i);
                    if q.y < b && q.bottom() > a {
                        assert!(r.contains(&i), "{i} at {q:?} is missing from {r:?} for {a}..{b}");
                    }
                }
            }
        }
    }

    #[test]
    fn arrows_move_between_groups() {
        let f = grid(700.0, 20, &[0, 7]);
        let c = f.cols;
        assert_eq!(f.step(0, 0, 1), c.min(6));
        assert_eq!(f.step(6, 0, 1), 7 + (6 % c));
        assert_eq!(f.step(7, 0, -1), 6 / c * c);
        assert_eq!(f.step(19, 0, 1), 19);
        assert_eq!(f.step(0, -1, 0), 0);
        assert_eq!(f.step(3, 1, 0), 4);
        assert_eq!(grid(700.0, 0, &[]).step(5, 0, 1), 0);
    }
}
