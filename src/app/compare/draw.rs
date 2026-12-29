use super::*;
use crate::sys::kind;
use crate::ui::{icons::Icons, wid::Bar, Button, Cursor, Scroll, Ui};
use data::columns;
use data::Text;
use gfx::Align;

/// How wide the strip is that shows where the differences are.
const MAP: f32 = 12.;
const BAR: f32 = 38.;
const CHIP_ROW: f32 = 32.;
const TEXT_FILTERS: [(&str, char); 4] = [
    ("Ignore spaces", glyph::CODE),
    ("Ignore capitals", glyph::FONT),
    ("Ignore blank lines", glyph::LIST),
    ("Only differences", glyph::FILTER),
];

fn halves(mut r: Rect) -> [Rect; 2] {
    [r.cut_left((r.w * 0.5).floor()), r]
}

impl App {
    pub fn draw_compare(&mut self, side: u8, mut r: Rect) {
        let Some(p) = self.side_pane(side) else { return };
        let Some(mut c) = p.compare.take() else { return };
        let mut scroll = p.scroll;
        p.area = r;
        self.ui.c.push_clip(r);
        let text = matches!(c.content, Content::Text(_));
        let tree = matches!(c.content, Content::Tree(_));
        let chips = self.compare_chips(&c, r.w);
        let chip_height = chips.last().map_or(0., |(_, _, b)| b.bottom() + 10.);
        let mut head = if c.meta.is_some() { 76. } else { 58. };
        let one_bar = text && r.h < head + BAR + chip_height + 1. + 4. * ROW;
        let bar_height = if one_bar { 32. } else { BAR };
        let one_line = one_bar && r.h < head + bar_height + 1. + 4. * ROW;
        if one_line {
            head = 30.;
        }
        self.compare_headers(&c, r.cut_top(head), one_line);
        let mut bar = r.cut_top(bar_height).inset(10., 4.);
        let button_width = if one_bar { (bar.w / 8.).min(32.) } else { 32. };
        let status = match &c.content {
            Content::Tree(t) if !t.picked.is_empty() => format!("{} selected", fmt::count(t.picked.len() as u64)),
            Content::Tree(t) => format!("{} shown", fmt::count(t.shown.len() as u64)),
            Content::Text(t) if t.blocks.is_empty() => "Both are the same".into(),
            Content::Text(t) => {
                let all = fmt::plural(t.blocks.len() as u64, "difference", "differences");
                match t.current.and_then(|i| t.blocks.binary_search(&i).ok()) {
                    Some(k) => format!("{} of {all}", fmt::count(k as u64 + 1)),
                    None => all,
                }
            }
            Content::Binary(true) => "Both are the same".into(),
            Content::Binary(false) => "The contents differ".into(),
            _ => "Compare".into(),
        };
        let status = c.progress.map_or(status, |n| if n == 0 { "Comparing\u{2026}".into() } else { format!("{} checked", fmt::count(n as u64)) });
        for (i, (ch, tip)) in [
            (glyph::REFRESH, "Read again  F5"),
            (glyph::SWAP, "Swap sides  S"),
            (glyph::DOWN, "Next difference  N or F3"),
            (glyph::CHEVRON_UP, "Previous difference  P or Shift+F3"),
        ]
        .into_iter()
        .enumerate()
        {
            if i >= 2 && !text {
                break;
            }
            let id = self.on(move |app| match i {
                0 => app.reload(app.here().id),
                1 => app.swap_compare(),
                _ => app.difference(i == 3),
            });
            let b = bar.cut_right(button_width).inset(2., 1.);
            let enabled = i < 2 || matches!(&c.content, Content::Text(t) if !t.changes.is_empty());
            self.ui.icon_button(id, b, ch, b.w.min(14.), tip, enabled, false);
            if enabled {
                self.ui.focus_ring(id, b, 6.);
            }
        }
        if tree {
            let mut buttons = if bar.w < 440. { r.cut_top(BAR).inset(10., 4.) } else { bar.cut_right(324.) };
            for right in [true, false] {
                let id = self.on(move |app| app.compare_copy(right));
                let b = buttons.cut_right(154f32.min(buttons.w / if right { 2. } else { 1. })).inset(3., 1.);
                let label = if right { "Copy to the right" } else { "Copy to the left" };
                self.ui.button(id, b, label, Some(if right { glyph::FORWARD } else { glyph::BACK }), Button::Plain, c.progress.is_none());
            }
        }
        if one_bar {
            for (i, ((label, ch), (_, on, _))) in TEXT_FILTERS.iter().zip(chips).enumerate() {
                let id = self.on(move |a| a.compare_option(i));
                let b = bar.cut_left(button_width).inset(2., 1.);
                self.ui.icon_button(id, b, *ch, b.w.min(14.), label, true, on);
                self.ui.focus_ring(id, b, 7.);
            }
        } else {
            let ui = &mut self.ui;
            ui.c.text(&status, bar.inset(6., 0.), ui.f.strong, Align::Left, ui.t.text);
            let origin = r.cut_top(chip_height);
            self.draw_compare_chips(chips, origin);
        }
        self.ui.c.line_h(r.x, r.y, r.w, self.ui.t.border);
        r.cut_top(1.);
        if tree {
            let ui = &mut self.ui;
            let mut head = r.cut_top(27.);
            ui.c.fill(head, ui.t.hover);
            head.cut_right(12.);
            let [title, left, state, right] = cells(head);
            ui.c.text("Name", title.inset(12., 0.), ui.f.tiny, Align::Left, ui.t.text2);
            for (b, s) in [(left, "Left"), (state, "State"), (right, "Right")] {
                ui.c.text(s, b, ui.f.tiny, Align::Center, ui.t.text2);
            }
        }
        c.body = r;
        let (length, h) = match &c.content {
            Content::Tree(t) => (t.shown.len(), ITEM),
            Content::Text(t) => (t.shown.len(), ROW),
            _ => (0, ROW),
        };
        scroll.step(&mut self.ui, length as f32 * h, r.h.max(1.));
        let first = (scroll.at / h) as usize;
        let range = first..(first + (r.h / h) as usize + 2).min(length);
        let top = r.y - scroll.at;
        self.ui.c.push_clip(r);
        match &mut c.content {
            Content::Text(t) => {
                let map = r.cut_right(MAP);
                self.compare_map(map, t, &scroll);
                let ui = &mut self.ui;
                let letter = ui.c.measure("0000000000", ui.f.mono) / 10.;
                let digits = t.rows.len().max(10).ilog10() + 1;
                let gutter = digits as f32 * letter + 22.;
                c.over = (t.files.iter().map(|f| f.width).max().unwrap_or(0) as f32 * letter + gutter + 12. - r.w * 0.5).max(0.);
                c.offset = c.offset.min(c.over);
                ui.c.line_v(r.cx(), r.y, r.h, ui.t.border);
                for i in range {
                    let row = Rect::new(r.x, top + i as f32 * ROW, r.w, ROW);
                    let span = &t.shown[i];
                    if span.len() > 1 {
                        let id = self.on(move |app| {
                            if let Some(Content::Text(t)) = app.here_mut().compare.as_mut().map(|c| &mut c.content) {
                                t.expand(i);
                            }
                        });
                        let ui = &mut self.ui;
                        ui.hit_with(id, row, Cursor::Hand, Some("Show equal lines  Enter"));
                        ui.c.fill(row, ui.t.accent.a(0.08));
                        ui.wash(id, row, 0.);
                        ui.focus_ring(id, row.inset(3., 2.), 3.);
                        ui.c.text(&format!("{} equal lines", fmt::count(span.len() as u64)), row, ui.f.small, Align::Center, ui.t.link);
                    } else {
                        code_row(&mut self.ui, t, span.start, row, c.offset, letter, gutter);
                    }
                }
                if let Some(b) = t.current.map(|i| t.block(i)) {
                    let ui = &mut self.ui;
                    let all = Rect::new(r.x, top + b.start as f32 * ROW, r.w, b.len() as f32 * ROW);
                    // Only the part that can be seen, or a long one would have an outline of a million pixels.
                    let y = all.y.max(r.y - ROW);
                    ui.c.stroke(Rect::new(all.x, y, all.w, all.bottom().min(r.bottom() + ROW) - y), 0., ui.t.link);
                }
                if length == 0 {
                    message(&mut self.ui, r, "Both are the same");
                }
            }
            Content::Tree(t) => {
                for i in range {
                    let row = Rect::new(r.x, top + i as f32 * ITEM, r.w - 12., ITEM);
                    folder_row(&mut self.ui, &mut self.icons, t, i, row, Wid::PageButton(side, (i % 199) as u8));
                }
                if length == 0 {
                    message(&mut self.ui, r, if t.counts[0] == t.counts[4] { "Both folders are the same" } else { "No items match this filter" });
                }
                scroll.bar(&mut self.ui, Wid::Bar(Bar::Pane(side)), r);
            }
            Content::Binary(_) => {
                for (i, half) in halves(r).into_iter().enumerate() {
                    self.file_art(&c.paths[i], false, c.meta.map_or(0, |m| m[i].modified as i64), half, (half.w.min(half.h) - 36.).clamp(32., 600.));
                }
            }
            Content::Message(s) => message(&mut self.ui, r, s),
            Content::Waiting => (),
        }
        self.ui.c.pop_clip();
        self.ui.c.pop_clip();
        if let Some(p) = self.side_pane(side) {
            p.scroll = scroll;
            p.compare = Some(c);
        }
    }

    fn compare_headers(&mut self, c: &Compare, mut r: Rect, one_line: bool) {
        self.ui.c.fill(r, self.ui.t.hover);
        // The strip beside the text doesn't belong to either side.
        r.cut_right(if matches!(c.content, Content::Text(_)) { MAP } else { 0. });
        self.ui.c.line_v(r.cx(), r.y + 10., r.h - 20., self.ui.t.border);
        for (i, half) in halves(r).into_iter().enumerate() {
            let path = &c.paths[i];
            let parent = path.parent().unwrap_or(path);
            let dest = if c.meta.is_some() { parent } else { path }.to_path_buf();
            let id = self.on(move |app| app.go(Place::Folder(dest.clone())));
            let mut b = half.inset(14., 7.);
            let ui = &mut self.ui;
            ui.hit_with(id, half, Cursor::Hand, Some(&format!("Open folder\n{}", path.display())));
            ui.focus_ring(id, half.inset(5., 5.), 6.);
            ui.wash(id, half, 0.);
            let mut title = b.cut_top(if one_line || parent.as_os_str().is_empty() && c.meta.is_none() { b.h } else { 23. });
            let art = title.cut_left(24.);
            let art = Rect::new(art.x, art.y, 18., art.h);
            if c.meta.is_some() {
                let ext = path.extension().map(|x| x.as_encoded_bytes()).unwrap_or_default();
                self.icons.file(ui, art, 18., kind::of(ext), ext, 1.);
            } else {
                self.icons.folder(ui, art, 18., ui.t.folder, None, 1.);
            }
            ui.c.text(&name(path), title, ui.f.strong, Align::Left, ui.t.text);
            if one_line {
                continue;
            }
            let folder = parent.to_string_lossy();
            ui.c.text_keep_end(&folder, folder.rfind('\\').map_or(0, |a| folder.len() - a), b.cut_top(19.), ui.f.small, ui.t.text2);
            if let Some(meta) = c.meta {
                ui.small(&format!("{}   \u{b7}   {}", fmt::size(meta[i].size), fmt::date(meta[i].modified as i64)), b, ui.t.text2);
            }
        }
    }

    fn compare_chips(&mut self, c: &Compare, width: f32) -> Vec<(String, bool, Rect)> {
        let o = c.options;
        let tabs: Vec<_> = if let Content::Tree(t) = &c.content {
            ["All", "Different", "Only left", "Only right", "Same"]
                .iter()
                .enumerate()
                .map(|(i, s)| (format!("{s}  {}", fmt::count(t.counts[i] as u64)), if i == 0 { o.filter == 30 } else { o.filter & (1 << i) != 0 }))
                .collect()
        } else if matches!(c.content, Content::Text(_)) {
            TEXT_FILTERS.iter().zip([o.ignore.space, o.ignore.case, o.ignore.blank_lines, o.only]).map(|((s, _), on)| ((*s).into(), on)).collect()
        } else {
            return Vec::new();
        };
        let row = Rect::new(0., 0., width, CHIP_ROW).inset(12., 3.);
        let mut line = row;
        tabs.into_iter()
            .map(|(s, on)| {
                let w = self.ui.c.measure(&s, self.ui.f.small).ceil() + 24.;
                if line.w < w && line.x > row.x {
                    line = row.offset(0., line.y - row.y + CHIP_ROW);
                }
                (s, on, line.cut_left(w).inset(2., 0.))
            })
            .collect()
    }

    fn draw_compare_chips(&mut self, chips: Vec<(String, bool, Rect)>, origin: Rect) {
        for (i, (s, on, b)) in chips.into_iter().enumerate() {
            let b = b.offset(origin.x, origin.y);
            let id = self.on(move |a| a.compare_option(i));
            let ui = &mut self.ui;
            ui.hit(id, b);
            ui.focus_ring(id, b, 7.);
            ui.c.round(b, 7., if on { ui.t.select } else { ui.t.hover });
            ui.wash(id, b, 7.);
            ui.c.text(&s, b, ui.f.small, Align::Center, if on { ui.t.link } else { ui.t.text2 });
        }
    }

    fn compare_map(&mut self, map: Rect, t: &Text, s: &Scroll) {
        let id = self.on(move |app| {
            let Some((_, y)) = app.ui.mouse else { return };
            let p = app.here_mut();
            let Some(Content::Text(t)) = p.compare.as_mut().map(|c| &mut c.content) else { return };
            let row = ((y - map.y) / map.h * t.rows.len() as f32) as usize;
            let i = t.shown.partition_point(|r| r.end <= row);
            p.scroll.jump(i as f32 * ROW - p.scroll.view * 0.5);
        });
        let ui = &mut self.ui;
        ui.hit_with(id, map, Cursor::Hand, Some("Jump to a line\nShift+wheel to scroll sideways"));
        ui.c.fill(map, ui.t.hover);
        let scale = map.h / t.rows.len().max(1) as f32;
        let mut k = 0;
        while let Some(&i) = t.changes.get(k) {
            let n = t.shown[i].start;
            let y = (n as f32 * scale).floor();
            let row = &t.rows[n];
            let ink = if row.left.is_none() {
                ui.t.good
            } else if row.right.is_none() {
                ui.t.bad
            } else {
                ui.t.warn
            };
            ui.c.fill(Rect::new(map.x + 2., map.y + y, 8., scale.max(2.)), ink);
            k += 1;
            k += t.changes[k..].partition_point(|&j| t.shown[j].start as f32 * scale < y + 1.);
        }
        if let Some(first) = t.shown.get((s.at / ROW) as usize) {
            let last = t.shown.get(((s.at + s.view) / ROW) as usize).map_or(t.rows.len(), |r| r.end);
            ui.c.fill(Rect::new(map.x, map.y + first.start as f32 * scale, map.w, ((last - first.start) as f32 * scale).max(5.)), ui.t.text.a(0.12));
        }
    }
}

fn message(ui: &mut Ui, r: Rect, s: &str) {
    ui.para(s, Rect::new(r.x + 16., r.cy() - 24., r.w - 32., 80.), ui.f.body, 20., 4, Align::Center, ui.t.text2);
}

fn code_row(ui: &mut Ui, t: &mut Text, i: usize, r: Rect, offset: f32, letter: f32, gutter: f32) {
    let row = &t.rows[i];
    for (j, mut side) in halves(r).into_iter().enumerate() {
        let (number, parts) = if j == 0 { (row.left, &row.left_parts) } else { (row.right, &row.right_parts) };
        let Some(n) = number else {
            ui.c.fill(side, ui.t.text3.a(0.09));
            continue;
        };
        let ink = if row.left.is_none() {
            ui.t.good
        } else if row.right.is_none() {
            ui.t.bad
        } else {
            ui.t.warn
        };
        if !row.same {
            ui.c.fill(side, ink.a(0.12));
        }
        let mut margin = side.cut_left(gutter);
        margin.cut_right(10.);
        ui.c.text(&(n + 1).to_string(), margin, ui.f.mono, Align::Right, ui.t.text3);
        let file = &mut t.files[j];
        let Some(line) = file.lines.get(n as usize) else { continue };
        let x = side.x - offset;
        ui.c.push_clip(side);
        let text = &file.text[line.clone()];
        let mut last = 0;
        let mut col = 0;
        for part in parts {
            let (a, b) = (part.start as usize, part.end as usize);
            col = columns(&text[last..a], col);
            let start = x + col as f32 * letter;
            if start >= side.right() {
                break;
            }
            col = columns(&text[a..b], col);
            last = b;
            ui.c.fill(Rect::new(start, r.y, (x + col as f32 * letter - start).max(2.), r.h), ink.a(0.3));
        }
        // Clip the input as well as the canvas. A generated line can be megabytes long.
        let skip = (offset / letter) as usize;
        let mut pos = if text.is_ascii() && !text.contains('\t') { skip.min(text.len()) } else { 0 };
        let mut col = pos;
        let mut k = file.tokens.partition_point(|p| p.0 as usize <= line.start + pos);
        while pos < text.len() && x + col as f32 * letter < side.right() {
            let (end, token) =
                file.tokens.get(k).map_or((text.len(), syntax::Token::Plain), |&(e, t)| ((e as usize - line.start).min(text.len()), t));
            let style = if matches!(token, syntax::Token::Heading | syntax::Token::Strong) { ui.f.mono.weighing(700) } else { ui.f.mono };
            let limit = text.floor_char_boundary((pos + 256).min(end));
            for part in text[pos..limit].split_inclusive('\t') {
                let next = columns(part, col);
                if next > skip {
                    let at = Rect::new(x + col as f32 * letter, r.y, 4096., r.h);
                    ui.c.text(part.trim_end_matches('\t'), at, style, Align::Left, ui.t.code(token));
                }
                col = next;
            }
            pos = limit;
            if pos == end {
                k += 1;
            }
        }
        ui.c.pop_clip();
    }
}

fn cells(mut r: Rect) -> [Rect; 4] {
    let w = (r.w * 0.245).min(210.);
    let title = r.cut_left((r.w - w * 2. - 86.).max(r.w * 0.28));
    let left = r.cut_left(w.min(r.w * 0.4));
    let right = r.cut_right(left.w);
    [title, left, r, right]
}

fn folder_row(ui: &mut Ui, icons: &mut Icons, t: &Tree, i: usize, r: Rect, id: Wid) {
    let e = &t.entries[t.shown[i]];
    let (label, ink) = match e.state {
        Same => ("Same", ui.t.text2),
        Different => ("Different", ui.t.warn),
        OnlyLeft => ("Only left", ui.t.link),
        OnlyRight => ("Only right", ui.t.good),
        Unclear => ("Unclear", ui.t.bad),
    };
    let mut tip = e.path.to_string_lossy().into_owned();
    for (what, meta) in [("Left", e.left), ("Right", e.right)] {
        if let Some(info) = meta {
            tip.push_str(&format!("\n{what}   {}", fmt::date(info.modified as i64)));
        }
    }
    if let Some(why) = &e.why {
        tip.push('\n');
        tip.push_str(why);
    }
    ui.hit_with(id, r, Cursor::Arrow, Some(&tip));
    if t.picked.contains(&i) {
        ui.c.round(r.inset(4., 1.), 6., ui.t.select);
    }
    ui.wash(id, r.inset(4., 1.), 6.);
    if t.cursor == Some(i) {
        ui.c.round(Rect::new(r.x + 4., r.y + 9., 3., r.h - 18.), 2., ui.t.link);
    }
    let narrow = r.w < 510.;
    let [title, a, state, b] = cells(r);
    let mut title = title.inset(12., 3.);
    let art = title.cut_left(28.);
    let art = Rect::new(art.x, art.y, 18., art.h);
    if e.dir {
        let c = ui.t.folder;
        icons.folder(ui, art, 18., c, None, 1.);
    } else {
        let ext = e.path.extension().map(|x| x.as_encoded_bytes()).unwrap_or_default();
        icons.file(ui, art, 18., kind::of(ext), ext, 1.);
    }
    let parent = e.path.parent().filter(|p| !p.as_os_str().is_empty());
    let file = if parent.is_some() { title.cut_top(20.) } else { title };
    ui.text(&name(&e.path), file, ui.t.text);
    if let Some(p) = parent {
        ui.small(&p.to_string_lossy(), title, ui.t.text2);
    }
    let badge = state.center(state.w.min(76.), 23.);
    ui.c.round(badge, 6., ink.a(0.12));
    ui.c.text(
        if narrow {
            match e.state {
                Same => "=",
                Different => "\u{2260}",
                OnlyLeft => "\u{2190}",
                OnlyRight => "\u{2192}",
                Unclear => "?",
            }
        } else {
            label
        },
        badge,
        ui.f.small,
        Align::Center,
        ink,
    );
    for (mut cell, info, other) in [(a, e.left, e.right), (b, e.right, e.left)] {
        let Some(info) = info else { continue };
        if e.dir {
            ui.c.text("Folder", cell, ui.f.small, Align::Center, ui.t.text2);
            continue;
        }
        let newer = other.is_some_and(|v| info.modified > v.modified);
        let color = if newer { ui.t.link } else { ui.t.text2 };
        cell = cell.inset(4., 3.);
        ui.c.text(&fmt::size(info.size), cell.cut_top(20.), ui.f.small, Align::Center, ui.t.text);
        let mut date = fmt::date(info.modified as i64);
        if ui.c.measure(&date, ui.f.small) > cell.w {
            // The day says more than half of both.
            date.truncate(date.find("  ").unwrap_or(date.len()));
        }
        ui.c.text(&date, cell, ui.f.small, Align::Center, color);
    }
}
