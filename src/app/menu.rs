//! Menus. Built from plain lists of items when they open, so each one fits what was clicked.

use std::path::PathBuf;
use std::rc::Rc;

use gfx::{hash_of, Align, Color, Rect};

use super::arrange::Section;
use super::chrome::MORE_CRUMBS;
use super::pane::Pane;
use super::place::Place;
use super::App;
use crate::cmd::{Cmd, Key};
use crate::config::{Column, Group, Mode};
use crate::sys::kind::Kind;
use crate::ui::theme::TAGS;
use crate::ui::wid::Bar;
use crate::ui::{glyph, Scroll, Ui, Wid};

pub type Do = Rc<dyn Fn(&mut App)>;

#[derive(Clone, Default)]
pub struct Item {
    pub label: String,
    pub glyph: Option<char>,
    pub tint: Option<Color>,
    /// The shortcut, or another small note on the right.
    pub keys: String,
    pub run: Option<Do>,
    pub sub: Vec<Item>,
    /// A thin line above this item.
    pub line: bool,
    /// A quiet heading that can't be chosen.
    pub head: bool,
    pub on: bool,
    pub off: bool,
    pub danger: bool,
    pub swatches: Option<Swatches>,
}

/// A row of colours to choose from.
#[derive(Clone)]
pub struct Swatches {
    /// What each is called, and whether it is on. The one after the last colour stands for none.
    each: Vec<(String, bool)>,
    run: Rc<dyn Fn(&mut App, u8)>,
}

impl Item {
    pub fn new(label: impl Into<String>, glyph: char, run: impl Fn(&mut App) + 'static) -> Self {
        Self { label: label.into(), glyph: Some(glyph), run: Some(Rc::new(run)), ..Default::default() }
    }
    pub fn plain(label: impl Into<String>, run: impl Fn(&mut App) + 'static) -> Self {
        Self { label: label.into(), run: Some(Rc::new(run)), ..Default::default() }
    }
    pub fn sub(label: impl Into<String>, glyph: char, sub: Vec<Item>) -> Self {
        Self { label: label.into(), glyph: Some(glyph), sub, ..Default::default() }
    }
    pub fn heading(label: impl Into<String>) -> Self {
        Self { label: label.into(), head: true, ..Default::default() }
    }
    pub fn line(mut self) -> Self {
        self.line = true;
        self
    }
    pub fn on(mut self, on: bool) -> Self {
        self.on = on;
        self
    }
    pub fn off(mut self, off: bool) -> Self {
        self.off = off;
        self
    }
    pub fn keys(mut self, keys: impl Into<String>) -> Self {
        self.keys = keys.into();
        self
    }
    fn height(&self) -> f32 {
        let line = if self.line { 9.0 } else { 0.0 };
        line + if self.head { 26.0 } else if self.swatches.is_some() { 36.0 } else { 30.0 }
    }
    fn can_pick(&self) -> bool {
        !self.head && !self.off
    }
}

struct Level {
    items: Vec<Item>,
    /// What it belongs to. It opens below or beside this.
    from: Rect,
    beside: bool,
    r: Rect,
    picked: Option<usize>,
    /// Which one is lit when a row of colours is picked.
    dot: u8,
    scroll: Scroll,
    born: f64,
}

pub struct Menu {
    levels: Vec<Level>,
    /// The button that opened it, which stays lit and closes it when clicked again.
    pub owner: Wid,
    /// The item that the mouse rests on, and since when. Without a time, its submenu was closed by
    /// hand and stays that way.
    rest: Option<(usize, usize, Option<f64>)>,
}

impl Menu {
    /// More came to light that belongs in a button's menu.
    pub fn renew(&mut self, owner: Wid, items: Vec<Item>) {
        if let [level] = &mut self.levels[..] {
            if self.owner == owner {
                // Windows can add formats above the item already chosen with the keyboard.
                level.picked = level.picked.and_then(|i| level.items.get(i))
                    .and_then(|old| items.iter().position(|item| item.label == old.label && item.can_pick()));
                self.rest = None;
                level.items = items;
            }
        }
    }
}

const PAD: f32 = 5.0;
/// From one colour to the next.
const DOT: f32 = 26.0;

impl App {
    pub(super) fn focus_menu_item(&mut self, level: usize, index: usize, collapse: bool) {
        let Some(menu) = &mut self.menu else { return };
        if collapse { menu.levels.truncate(level + 1); }
        if let Some(l) = menu.levels.get_mut(level) { l.picked = Some(index); }
    }

    /// Opens a menu at a point, or below a button.
    pub fn open_menu(&mut self, items: Vec<Item>, from: Rect, owner: Wid) {
        if items.is_empty() {
            return;
        }
        let born = self.ui.now;
        self.menu = Some(Menu { levels: vec![Level { items, from, beside: false, r: Rect::default(), picked: None, dot: 0, scroll: Scroll::default(), born }], owner, rest: None });
    }
    pub fn pick_first_item(&mut self) {
        if let Some(l) = self.menu.as_mut().and_then(|m| m.levels.last_mut()) {
            l.picked = l.items.iter().position(Item::can_pick);
        }
    }
    pub fn menu_at_mouse(&mut self, items: Vec<Item>) {
        let (x, y) = self.ui.mouse.unwrap_or((40.0, 40.0));
        self.open_menu(items, Rect::new(x, y, 0.0, 0.0), Wid::None);
    }

    pub fn draw_menu(&mut self) {
        let App { ui, menu, .. } = self;
        let Some(m) = menu else { return };
        let (w, h) = ui.c.size();
        ui.hit(Wid::Scrim, Rect::new(0.0, 0.0, w, h));
        // Resting on an item opens its submenu, and moving to another closes it.
        if let Wid::Menu(l, i) = ui.hot {
            let (l, i) = (l as usize, i as usize);
            if let Some(level) = m.levels.get_mut(l) {
                if level.items.get(i).is_some_and(Item::can_pick) {
                    level.picked = Some(i);
                }
                if m.rest.is_none_or(|r| (r.0, r.1) != (l, i)) {
                    m.rest = Some((l, i, Some(ui.now)));
                }
            }
        } else {
            m.rest = None;
        }
        if let Some((l, i, Some(since))) = m.rest.filter(|r| r.0 < m.levels.len()) {
            let wait = 0.13 - (ui.now - since);
            let shown = m.levels.get(l + 1).is_some_and(|_| m.levels[l].picked == Some(i) && m.levels[l + 1].from == item_rect(&m.levels[l], i));
            if wait > 0.0 {
                ui.wake_in(wait);
            } else if !shown {
                m.levels.truncate(l + 1);
                open_sub(m, l, i, ui.now);
            }
        }
        for l in 0..m.levels.len() {
            let deepest = l + 1 == m.levels.len();
            draw_level(ui, &mut m.levels[l], l as u8, w, h, deepest);
        }
    }

    /// Handles a click on an item. Returns whether the menu took it.
    pub fn menu_click(&mut self, id: Wid) {
        let Some(m) = &mut self.menu else { return };
        match id {
            Wid::Menu(l, i) => {
                let (l, i) = (l as usize, i as usize);
                let Some(item) = m.levels.get(l).and_then(|v| v.items.get(i)).cloned() else { return };
                if !item.can_pick() {
                    return;
                }
                if !item.sub.is_empty() {
                    m.levels.truncate(l + 1);
                    m.levels[l].picked = Some(i);
                    open_sub(m, l, i, self.ui.now);
                    return;
                }
                self.menu = None;
                if let Some(run) = item.run {
                    run(self);
                }
            }
            Wid::Swatch(i, c) => {
                let found = m.levels.iter().rev().find_map(|l| l.items.get(i as usize).and_then(|it| it.swatches.clone()));
                self.menu = None;
                if let Some(s) = found {
                    (s.run)(self, c);
                }
            }
            _ => {}
        }
    }

    pub fn menu_key(&mut self, k: Key) {
        let now = self.ui.now;
        let Some(m) = &mut self.menu else { return };
        let at = m.levels.len() - 1;
        let level = &mut m.levels[at];
        let n = level.items.len();
        let step = |from: Option<usize>, back: bool, items: &[Item]| {
            let mut i = from.unwrap_or(if back { 0 } else { n - 1 });
            for _ in 0..n {
                i = if back { (i + n - 1) % n } else { (i + 1) % n };
                if items[i].can_pick() {
                    return Some(i);
                }
            }
            None
        };
        // Along a row of colours it goes from one to the next.
        let row = level.picked.and_then(|i| Some((i, level.items[i].swatches.as_ref()?.each.len() as u8)));
        match (k.code, row) {
            (0x25, Some(_)) if level.dot > 0 => return level.dot -= 1,
            (0x27, Some((_, dots))) => return level.dot = (level.dot + 1).min(dots - 1),
            (0x0d, Some((i, _))) => {
                let dot = level.dot;
                return self.menu_click(Wid::Swatch(i as u16, dot));
            }
            _ => level.dot = 0,
        }
        match k.code {
            0x26 => level.picked = step(level.picked, true, &level.items),
            0x28 => level.picked = step(level.picked, false, &level.items),
            0x24 => level.picked = step(Some(n - 1), false, &level.items),
            0x23 => level.picked = step(Some(0), true, &level.items),
            0x1b | 0x25 if at > 0 => {
                m.levels.pop();
                m.rest = m.levels[at - 1].picked.map(|i| (at - 1, i, None));
                return;
            }
            0x1b => {
                self.menu = None;
                return;
            }
            0x27 | 0x0d => {
                if let Some(i) = level.picked {
                    if !level.items[i].sub.is_empty() {
                        open_sub(m, at, i, now);
                        let sub = m.levels.last_mut().unwrap();
                        sub.picked = sub.items.iter().position(Item::can_pick);
                    } else if k.code == 0x0d {
                        self.menu_click(Wid::Menu(at as u8, i as u16));
                    }
                }
                return;
            }
            c if k.ctrl || k.alt || !matches!(c, 0x30..=0x39 | 0x41..=0x5a) => return,
            c => {
                // A letter jumps to the next item starting with it, and picks it if it's the only one.
                let ch = char::from_u32(c as u32).unwrap_or(' ').to_ascii_lowercase();
                let starts: Vec<usize> = (0..n).filter(|&i| level.items[i].can_pick() && level.items[i].label.to_lowercase().starts_with(ch)).collect();
                if let Some(&i) = starts.iter().find(|&&i| level.picked.is_none_or(|p| i > p)).or(starts.first()) {
                    level.picked = Some(i);
                    if starts.len() == 1 && level.items[i].sub.is_empty() {
                        self.menu_click(Wid::Menu(at as u8, i as u16));
                        return;
                    }
                }
            }
        }
        if let Some(m) = &mut self.menu {
            m.rest = None;
            if let Some(l) = m.levels.last_mut() {
                if let Some(i) = l.picked {
                    let y: f32 = l.items[..i].iter().map(Item::height).sum();
                    l.scroll.reveal(y, 30.0, 4.0);
                }
            }
        }
    }

    pub fn menu_wheel(&mut self, d: f32) {
        if let (Some(m), Wid::Menu(l, _) | Wid::Bar(Bar::Menu(l))) = (&mut self.menu, self.ui.at_mouse()) {
            if let Some(l) = m.levels.get_mut(l as usize) {
                l.scroll.by(d);
            }
        }
    }
    pub fn menu_scroll(&mut self, l: u8) -> Option<(&mut Scroll, Rect)> {
        self.menu.as_mut()?.levels.get_mut(l as usize).map(|l| (&mut l.scroll, l.r.inset(0.0, PAD)))
    }
}

fn open_sub(m: &mut Menu, l: usize, i: usize, now: f64) {
    m.levels.truncate(l + 1);
    let items = m.levels[l].items[i].sub.clone();
    if items.is_empty() {
        return;
    }
    let from = item_rect(&m.levels[l], i);
    m.levels.push(Level { items, from, beside: true, r: Rect::default(), picked: None, dot: 0, scroll: Scroll::default(), born: now });
}

fn item_rect(l: &Level, i: usize) -> Rect {
    let y: f32 = l.items[..i].iter().map(Item::height).sum();
    Rect::new(l.r.x, l.r.y + PAD + y - l.scroll.at, l.r.w, l.items[i].height())
}

fn draw_level(ui: &mut Ui, l: &mut Level, n: u8, sw: f32, sh: f32, deepest: bool) {
    let (body, small) = (ui.f.body, ui.f.small);
    let mut w: f32 = 190.0;
    for i in &l.items {
        let keys = if i.keys.is_empty() { 0.0 } else { ui.c.measure(&i.keys, small) + 26.0 };
        let arrow = if i.sub.is_empty() { 0.0 } else { 22.0 };
        w = w.max(ui.c.measure(&i.label, body) + keys + arrow + 58.0);
    }
    for s in l.items.iter().filter_map(|i| i.swatches.as_ref()) {
        w = w.max(s.each.len() as f32 * DOT + 24.0);
    }
    let w = w.min(420.0).min(sw - 12.0);
    let content: f32 = l.items.iter().map(Item::height).sum();
    let h = (content + PAD * 2.0).min(sh - 12.0);
    let (mut x, mut y);
    if l.beside {
        x = l.from.right() - 4.0;
        y = l.from.y - PAD;
        if x + w > sw - 6.0 {
            x = l.from.x - w + 4.0;
        }
    } else {
        (x, y) = (l.from.x, l.from.bottom() + if l.from.h > 0.0 { 5.0 } else { 0.0 });
        if y + h > sh - 6.0 && l.from.y - h - 5.0 >= 6.0 {
            y = l.from.y - h - if l.from.h > 0.0 { 5.0 } else { 0.0 };
        }
        if x + w > sw - 6.0 {
            x = if l.from.w > 0.0 { l.from.right() - w } else { x - w };
        }
    }
    (x, y) = (x.clamp(6.0, (sw - w - 6.0).max(6.0)), y.clamp(6.0, (sh - h - 6.0).max(6.0)));
    let v = ui.ease(hash_of(&("menu", n, l.born.to_bits())), 0.0, 1.0, 0.035);
    let old = ui.c.set_fade(v);
    let r = Rect::new(x, y - (1.0 - v) * 6.0, w, h);
    l.r = Rect::new(x, y, w, h);
    ui.panel(r, 11.0);
    ui.hit(Wid::Solid, r);
    let inner = r.inset(0.0, PAD);
    l.scroll.step(ui, content, inner.h);
    ui.c.push_clip(inner);
    let mut y = inner.y - l.scroll.at;
    for (i, item) in l.items.iter().enumerate() {
        let full = Rect::new(r.x, y, r.w, item.height());
        y += full.h;
        if full.bottom() < inner.y || full.y > inner.bottom() {
            continue;
        }
        let mut b = full;
        if item.line {
            let c = ui.t.border;
            let top = b.cut_top(9.0);
            ui.c.line_h(top.x + 12.0, top.cy(), top.w - 24.0, c);
        }
        if item.head {
            let (f, c) = (ui.f.tiny, ui.t.text3);
            ui.c.text(&item.label, b.inset(15.0, 0.0), f, Align::Left, c);
            continue;
        }
        if let Some(s) = &item.swatches {
            for (k, (name, on)) in s.each.iter().enumerate() {
                let c = Rect::new(b.x + 13.0 + k as f32 * DOT, b.cy() - 12.0, 24.0, 24.0);
                let id = Wid::Swatch(i as u16, k as u8);
                ui.describe(id, |n| { n.role = access::Role::MenuItem; n.checked = Some(*on); });
                ui.hit_with(id, c, Default::default(), Some(name));
                let lit = deepest && l.picked == Some(i) && l.dot == k as u8;
                if lit {
                    let ring = ui.t.link;
                    ui.c.stroke_w(c.inset(0.5, 0.5), 11.5, 1.5, gfx::Corners::ALL, ring);
                    ui.spoken_focus(id);
                }
                let g = ui.glow(id);
                let d = 15.0 + 3.0 * g;
                let dot = c.center(d, d);
                if k < TAGS.len() {
                    ui.c.round(dot, d * 0.5, TAGS[k].1);
                    if *on {
                        ui.c.icon(glyph::CHECK, dot, 9.0, TAGS[k].1.ink());
                    }
                } else {
                    let e = ui.t.text3;
                    ui.c.stroke_w(dot, d * 0.5, 1.5, gfx::Corners::ALL, e);
                }
            }
            continue;
        }
        let id = Wid::Menu(n, i as u16);
        ui.hit(id, b);
        ui.describe(id, |node| {
            node.name = item.label.clone();
            node.role = access::Role::MenuItem;
            node.enabled = item.can_pick();
            node.help = item.keys.clone();
            node.checked = item.on.then_some(true);
            node.expanded = (!item.sub.is_empty()).then_some(!deepest && l.picked == Some(i));
        });
        if deepest && l.picked == Some(i) { ui.spoken_focus(id); }
        let q = b.inset(PAD, 0.5);
        let lit = l.picked == Some(i) && (deepest || !item.sub.is_empty()) && item.can_pick();
        if lit {
            let c = if item.danger { ui.t.bad.a(0.16) } else { ui.t.hover };
            ui.c.round(q, 6.0, c);
        }
        let dim = if item.off { 0.4 } else { 1.0 };
        let ink = if item.danger { ui.t.bad } else { ui.t.text };
        let mark = item.tint.unwrap_or(if item.danger { ui.t.bad } else { ui.t.text2 });
        let icon = Rect::new(b.x + 13.0, b.y, 16.0, b.h);
        if item.on {
            let c = ui.t.link;
            ui.c.icon(glyph::CHECK, icon, 12.0, c.a(dim));
        } else if let Some(ch) = item.glyph {
            if ch == glyph::DOT {
                ui.c.round(icon.center(10.0, 10.0), 5.0, mark);
            } else {
                ui.c.icon(ch, icon, 14.0, mark.a(dim));
            }
        }
        let mut t = Rect::new(b.x + 39.0, b.y, b.w - 53.0, b.h);
        let c3 = ui.t.text3;
        if !item.sub.is_empty() {
            let a = t.cut_right(10.0);
            ui.c.icon(glyph::RIGHT, a, 8.0, c3);
            t.cut_right(8.0);
        }
        if !item.keys.is_empty() {
            let kw = ui.c.measure(&item.keys, small);
            let k = t.cut_right(kw + 1.0);
            ui.c.text(&item.keys, k, small, Align::Left, c3.a(dim));
            t.cut_right(14.0);
        }
        ui.c.text(&item.label, t, body, Align::Left, ink.a(dim));
    }
    ui.c.pop_clip();
    l.scroll.bar(ui, Wid::Bar(Bar::Menu(n)), inner);
    ui.c.set_fade(old);
}

/// What each menu holds.
impl App {
    /// An item for a command, with its shortcut.
    pub fn item(&self, c: Cmd) -> Item {
        Item { label: c.title().into(), glyph: Some(c.icon()), keys: self.keys.label(c), run: Some(Rc::new(move |app| app.run(c))), ..Default::default() }
    }

    pub fn new_items(&self) -> Vec<Item> {
        let make = |label: &str, glyph: char, name: &'static str| Item::new(label, glyph, move |app| app.make_file(name));
        let mut out = vec![
            self.item(Cmd::NewFolder),
            make("Text file", glyph::PAGE, "New text file.txt").line().keys(self.keys.label(Cmd::NewFile)),
            make("Markdown document", glyph::DOCUMENT, "New document.md"),
            make("Word document", glyph::DOCUMENT, "New document.docx"),
            make("Excel workbook", glyph::LIST, "New workbook.xlsx"),
            make("PowerPoint presentation", glyph::CHART, "New presentation.pptx"),
        ];
        // What the programs here can start with, such as an empty database.
        for (i, (label, ext)) in self.new_kinds.iter().flatten().take(12).enumerate() {
            let sign = if crate::sys::kind::of(ext.as_bytes()) == Kind::Archive { glyph::ZIP } else { glyph::PAGE };
            let name = format!("New {label}.{ext}");
            let name = if fileops::name_problem(&name).is_none() { name } else { format!("New file.{ext}") };
            let item = Item::new(label.as_str(), sign, move |app| app.make_file(&name));
            out.push(if i == 0 { item.line() } else { item });
        }
        out.push(Item::new("Other file\u{2026}", glyph::ADD, |app| app.make_file("New file")).line());
        out
    }

    pub fn sort_items(&self) -> Vec<Item> {
        let v = &self.here().view;
        let mut out = vec![Item::heading("Sort by")];
        if matches!(self.here().place, Place::Search { .. }) {
            out.push(Item::plain(Column::Rank.title(), |app| app.sort_by(Column::Rank, Some(false))).on(v.sort == Column::Rank));
        }
        for c in [Column::Name, Column::Modified, Column::Size, Column::Type, Column::Created, Column::Tags] {
            out.push(Item::plain(c.title(), move |app| app.sort_by(c, None)).on(v.sort == c));
        }
        let (up, down) = (v.down, !v.down);
        out.push(Item::plain("Ascending", |app| app.set_view(|v| v.down = false)).on(!up).line());
        out.push(Item::plain("Descending", |app| app.set_view(|v| v.down = true)).on(!down));
        out.push(Item { line: true, ..Item::heading("Group by") });
        for (g, name) in [(Group::None, "Nothing"), (Group::Type, "Type"), (Group::Date, "Date"), (Group::Size, "Size"), (Group::Letter, "First letter")] {
            out.push(Item::plain(name, move |app| app.set_view(|v| v.group = g)).on(v.group == g));
        }
        let first = self.cfg.folders_first;
        out.push(
            Item::plain("Folders first", move |app| {
                app.cfg.folders_first = !first;
                app.changed();
                app.rearrange();
            })
            .on(first)
            .line(),
        );
        out
    }

    pub fn view_items(&self) -> Vec<Item> {
        let p = self.here();
        let v = &p.view;
        let mut out: Vec<Item> = [(Mode::Details, Cmd::AsDetails), (Mode::Tiles, Cmd::AsTiles), (Mode::Grid, Cmd::AsGrid), (Mode::Columns, Cmd::AsColumns)].into_iter().map(|(m, c)| Item { glyph: Some(m.icon()), ..self.item(c) }.on(v.mode == m)).collect();
        out.push(self.item(Cmd::Bigger).line());
        out.push(self.item(Cmd::Smaller));
        let toggle = |c: Cmd, on: bool| self.item(c).on(on);
        out.push(toggle(Cmd::ToggleHidden, self.cfg.show_hidden).line());
        out.push(toggle(Cmd::ToggleExt, self.cfg.show_ext));
        out.push(toggle(Cmd::TogglePreview, self.cfg.preview));
        if self.cfg.preview {
            let below = self.cfg.preview_below;
            out.push(Item::plain("Preview below the files", move |app| app.set(|c| c.preview_below = !below)).on(below));
        }
        out.push(toggle(Cmd::ToggleSidebar, self.cfg.sidebar));
        out.push(self.item(Cmd::ColumnMenu).line());
        if p.own_view {
            out.push(Item::new("Use the default view here", glyph::UNDO, |app| app.forget_view()));
            out.push(Item::new("Make this the default view", glyph::CHECK, |app| app.view_to_default()));
        }
        out
    }

    pub fn column_items(&self) -> Vec<Item> {
        let mut out = vec![Item::heading("Columns")];
        for c in Column::CHOICES {
            let on = self.cfg.columns.contains(&c);
            out.push(
                Item::plain(c.title(), move |app| {
                    if on {
                        app.cfg.columns.retain(|x| *x != c);
                    } else {
                        // Before the first one that usually comes after it. The others stay where they are.
                        let usual = |c: Column| Column::CHOICES.iter().position(|x| *x == c);
                        let at = app.cfg.columns.iter().position(|x| usual(*x) > usual(c)).unwrap_or(app.cfg.columns.len());
                        app.cfg.columns.insert(at, c);
                    }
                    app.changed();
                })
                .on(on),
            );
        }
        out.push(
            Item::new("Reset widths", glyph::UNDO, |app| {
                app.cfg.widths.clear();
                app.changed();
            })
            .line(),
        );
        out
    }

    pub fn readable_archive(&self, pos: usize) -> bool {
        let p = self.here();
        if !p.on_disk() || !matches!(p.entry(pos).kind, Kind::Archive | Kind::DiskImage) { return false; }
        let path = p.path(pos);
        archive::is_archive(&path) && !matches!(super::openers::ending(&path).as_str(), "jar" | "war" | "xpi")
    }

    /// The menu for the files that are selected.
    pub fn file_items(&self) -> Vec<Item> {
        let p = self.here();
        let chosen = p.chosen();
        let Some(&first) = chosen.first() else { return Vec::new() };
        if matches!(p.place, Place::Net(_)) {
            return self.net_items();
        }
        let (one, disk) = (chosen.len() == 1, p.on_disk());
        let e = p.entry(first);
        let all = |f: &dyn Fn(&crate::sys::list::Entry) -> bool| chosen.iter().all(|&c| f(p.entry(c)));
        let mut out = vec![self.item(Cmd::Open)];
        if one && e.is_dir() {
            out.push(self.item(Cmd::OpenInTab));
            out.push(self.item(Cmd::OpenBeside));
        } else if one && disk {
            if self.readable_archive(first) && self.opener(&p.path(first)) != super::openers::By::Sift {
                if e.kind == Kind::DiskImage && self.opener(&p.path(first)) == super::openers::By::Windows {
                    out[0].label = "Mount".into();
                }
                out.push(self.item(Cmd::LookInside));
            }
            out.push(self.item(Cmd::OpenWith));
            if matches!(e.kind, Kind::App | Kind::Installer | Kind::Shortcut) {
                out.push(self.item(Cmd::OpenAdmin));
            }
            if e.kind.is_text() {
                out.push(self.item(Cmd::EditFile));
            }
        }
        if one && !matches!(p.place, Place::Folder(_)) && disk {
            out.push(self.item(Cmd::Reveal));
        }
        let may_go = disk || p.caps.delete;
        if may_go {
            out.push(self.item(Cmd::Cut).line());
        }
        let copy = self.item(Cmd::Copy);
        out.push(if may_go { copy } else { copy.line() });
        if may_go {
            out.push(self.item(Cmd::MoveTo));
        }
        out.push(self.item(Cmd::CopyTo));
        if matches!(p.place, Place::Archive { .. }) {
            out.push(self.item(Cmd::Extract));
        }
        if one && e.is_dir() && disk {
            // On a folder, this means into it.
            let to = p.path(first);
            let run: Do = Rc::new(move |app| app.paste_into(to.clone()));
            out.push(Item { label: "Paste into it".into(), run: Some(run), keys: String::new(), ..self.item(Cmd::Paste) }.off(!self.can_paste()));
        }
        if disk {
            out.push(Item::sub("Copy as", glyph::LINK, self.copy_as_items()));
            out.push(self.item(if one { Cmd::Rename } else { Cmd::BulkRename }).line());
            out.push(self.item(Cmd::Duplicate));
        }
        if !disk && p.caps.rename {
            out.push(self.item(if one { Cmd::Rename } else { Cmd::BulkRename }).line());
        }
        if disk || p.caps.delete {
            out.push(Item { danger: true, ..self.item(Cmd::Delete) });
        }
        if disk {
            if chosen.iter().all(|&c| self.readable_archive(c)) {
                out.push(self.item(Cmd::Extract).line());
                out.push(self.item(Cmd::ExtractTo));
                out.push(self.item(Cmd::Compress));
            } else {
                out.push(self.item(Cmd::Compress).line());
                out.push(self.item(Cmd::CompressAs));
            }
            if all(&|e| !e.is_dir()) {
                out.extend(self.convert_item());
            }
            let each = self.tag_state().into_iter().enumerate().map(|(t, on)| (self.names().tag(t as u8), on)).collect();
            out.push(Item { swatches: Some(Swatches { each, run: Rc::new(|app, c| app.toggle_tag(c)) }), line: true, ..Default::default() });
            if one {
                out.push(self.note_item(Some(&p.path(first))));
            }
            if all(&|e| e.is_dir()) {
                out.push(Item::sub("Folder colour", glyph::PALETTE, vec![folder_colors()]));
                if one {
                    out.push(self.item(if self.is_pinned(&p.path(first)) { Cmd::Unpin } else { Cmd::Pin }));
                }
            }
            let (synced, kept) = self.synced_choice();
            if !synced.is_empty() {
                out.push(self.item(Cmd::KeepHere).on(kept).line());
                out.push(self.item(Cmd::FreeUp));
            }
            out.push(Item::sub("More", glyph::MORE, self.more_items()).line());
            out.push(self.item(Cmd::WindowsMenu));
        }
        if disk {
            out.push(self.item(Cmd::Properties));
        }
        out
    }

    /// The types these files can become, right in the menu. Everything else is in the dialog.
    fn convert_item(&self) -> Option<Item> {
        // They are looked up on the first right click, which this may be.
        if self.tools.is_none() {
            return Some(self.item(Cmd::Convert));
        }
        let all = self.can_become();
        if all.is_empty() {
            return None;
        }
        let common = all.iter().any(|t| t.common);
        let mut items: Vec<Item> = Vec::new();
        for t in all.iter().filter(|t| !t.again && (t.common || !common)).take(10) {
            let ext = t.ext;
            items.push(Item::plain(ext.to_uppercase(), move |app| app.convert_now(ext)).keys(t.label));
        }
        let files = self.here().picked.count;
        let kinds = self.here().chosen().iter().map(|&c| self.here().entry(c).kind).collect::<Vec<_>>();
        if self.can_shrink(&all) {
            items.push(self.item(Cmd::Shrink).line());
        }
        if files > 1 {
            let pages = kinds.iter().all(|k| matches!(k, Kind::Image | Kind::Pdf));
            if pages {
                items.push(self.item(Cmd::ToPdf).line());
            }
            if kinds.iter().all(|k| *k == Kind::Image) {
                items.push(self.item(Cmd::ToGif));
            }
        } else if kinds == [Kind::Pdf] {
            items.push(self.item(Cmd::SplitPdf).line());
        }
        items.push(Item { label: "More options\u{2026}".into(), ..self.item(Cmd::Convert) }.line());
        Some(Item::sub("Convert to", glyph::CONVERT, items))
    }

    /// Things for files that aren't needed every day.
    fn more_items(&self) -> Vec<Item> {
        let p = self.here();
        let chosen = p.chosen();
        let all = |f: &dyn Fn(&crate::sys::list::Entry) -> bool| chosen.iter().all(|&c| f(p.entry(c)));
        let mut out = vec![self.item(Cmd::FolderFrom), self.item(Cmd::Shelve)];
        if p.on_disk() && matches!(chosen.len(), 1 | 2) {
            let mut item = self.item(Cmd::Compare);
            item.label = if self.compare_pair_ready() { "Compare" } else { "Compare with\u{2026}" }.into();
            out.push(item);
        }
        if p.on_disk() {
            out.push(self.item(Cmd::QuickShare));
        }
        if self.tabs[self.tab].panes.len() > 1 {
            out.push(self.item(Cmd::CopyOther));
            out.push(self.item(Cmd::MoveOther));
        }
        if all(&|e| e.kind == Kind::Image) {
            out.push(self.item(Cmd::RotateLeft).line());
            out.push(self.item(Cmd::RotateRight));
            if chosen.len() == 1 {
                out.push(self.item(Cmd::Wallpaper));
            }
        }
        if all(&|e| !e.is_dir()) {
            out.push(self.item(Cmd::Hash).line());
        }
        out.push(self.item(Cmd::WhoUses));
        out.push(self.item(Cmd::SelectSame));
        if p.on_disk() {
            out.push(Item::sub("Run a script", glyph::CODE, self.script_items()));
        }
        if chosen.len() == 1 && p.entry(chosen[0]).is_dir() {
            out.push(self.item(Cmd::Terminal).line());
            out.push(self.item(Cmd::Space));
            out.push(self.item(Cmd::Duplicates));
        }
        out.push(self.item(Cmd::InExplorer));
        out.push(Item { danger: true, ..self.item(Cmd::Erase) }.line());
        out
    }

    pub fn copy_as_items(&self) -> Vec<Item> {
        let join = |f: fn(PathBuf) -> String| {
            move |app: &mut App| {
                let s: Vec<String> = app.here().chosen_paths().into_iter().map(f).collect();
                app.copy_said(&s.join("\r\n"), if s.len() == 1 { "it" } else { "them" });
            }
        };
        vec![
            self.item(Cmd::CopyPath),
            self.item(Cmd::CopyName),
            Item::new("Path in quotes", glyph::LINK, join(|p| format!("\"{}\"", p.to_string_lossy()))),
            Item::new("Path with forward slashes", glyph::LINK, join(|p| p.to_string_lossy().replace('\\', "/"))),
            Item::new("Path for Linux (WSL)", glyph::LINUX, join(|p| wsl_path(&p.to_string_lossy()))),
            Item::new("Web address (file://)", glyph::GLOBE, join(|p| file_url(&p.to_string_lossy()))),
            Item::new("Folder path", glyph::FOLDER, join(|p| p.parent().map(|d| text_of(d.into())).unwrap_or_default())),
            Item::plain("Contents of the text file", |app| app.copy_contents()).off(!self.here().chosen().iter().all(|&c| self.here().entry(c).kind.is_text())),
        ]
    }

    /// The menu for empty space in a folder.
    pub fn blank_items(&self) -> Vec<Item> {
        let p = self.here();
        let folder = matches!(p.place, Place::Folder(_));
        let mut out = vec![Item::sub("View", glyph::GRID, self.view_items()), Item::sub("Sort and group", glyph::SORT, self.sort_items()), self.item(Cmd::Refresh)];
        if folder {
            out.push(Item::sub("New", glyph::ADD, self.new_items()).line());
            out.push(self.item(Cmd::Paste).off(!self.can_paste()));
            out.push(self.item(Cmd::PasteLink).off(!self.can_paste()));
            if let Some(what) = self.undo_label() {
                out.push(Item::new(format!("Undo {what}"), glyph::UNDO, App::undo).keys(self.keys.label(Cmd::Undo)));
            }
            out.push(self.item(Cmd::Terminal).line());
            out.push(Item { label: "Open folder in editor".into(), ..self.item(Cmd::EditFile) });
            out.push(self.item(if p.place.folder().is_some_and(|f| self.is_pinned(f)) { Cmd::Unpin } else { Cmd::Pin }));
            out.push(self.note_item(p.place.folder()));
            let receive = Item::new("Receive files over Wi-Fi\u{2026}", glyph::SHARE, |app| app.quick_share(true)).keys(self.keys.label(Cmd::QuickShare));
            let tools = vec![self.item(Cmd::Tidy), self.item(Cmd::Space), self.item(Cmd::Duplicates), self.item(Cmd::Filters), Item::sub("Run a script", glyph::CODE, self.script_items()).line(), receive];
            out.push(Item::sub("Tools", glyph::WRENCH, tools).line());
            out.push(self.item(Cmd::Properties).line());
        }
        if p.place == Place::Bin {
            out.push(Item { danger: true, ..self.item(Cmd::EmptyBin) }.off(p.list.is_empty()).line());
        }
        if matches!(p.place, Place::Search { .. }) {
            out.push(Item::sub("Filters", glyph::FILTER, self.sieve_items(p.id)).line());
            out.push(self.item(Cmd::SaveSearch));
        }
        if p.caps.make_dir && !folder {
            out.push(self.item(Cmd::NewFolder).line());
        }
        if matches!(p.place, Place::Archive { .. }) || p.caps.upload {
            out.push(self.item(Cmd::Paste).off(!self.can_paste()));
        }
        if let Place::Archive { .. } = p.place {
            out.push(Item { label: "Extract everything".into(), ..self.item(Cmd::Extract) });
        }
        out
    }

    pub fn tab_items(&self, i: usize) -> Vec<Item> {
        // Another program can open a folder in a tab while the menu is there. Then the others move.
        let id = self.tabs[i].pane().id;
        let act = |f: fn(&mut App, usize)| move |app: &mut App| if let Some(i) = app.tab_of(id) { f(app, i) };
        let mut out = vec![
            self.item(Cmd::NewTab),
            Item { run: Some(Rc::new(act(|app, i| app.duplicate_tab(i)))), ..self.item(Cmd::DuplicateTab) },
            Item::new("Move to a new window", glyph::NEW_WINDOW, act(|app, i| app.tab_to_window(i))).off(self.tabs.len() < 2),
            Item { run: Some(Rc::new(act(|app, i| app.close_tab(i)))), ..self.item(Cmd::CloseTab) }.line(),
            Item { run: Some(Rc::new(act(|app, i| app.close_others(i)))), ..self.item(Cmd::CloseOthers) }.off(self.tabs.len() < 2),
            self.item(Cmd::ReopenTab).off(self.closed.is_empty()),
        ];
        out.push(self.item(Cmd::SaveWorkspace).line());
        out
    }

    /// Every open tab, for when there are more than fit beside each other.
    pub fn open_tab_list(&mut self) {
        let button = Wid::Do(Cmd::TabList);
        let Some(from) = self.ui.rect_of(button).or_else(|| self.ui.rect_of(Wid::Tab(self.tab as u16))) else { return };
        let names = self.names();
        let title = |t: &super::Tab| t.panes.iter().map(|p| names.title(&p.place)).collect::<Vec<_>>().join("  |  ");
        let show = |t: &super::Tab| {
            let id = t.pane().id;
            move |app: &mut App| if let Some(i) = app.tab_of(id) { app.show_tab(i) }
        };
        let items = self.tabs.iter().enumerate().map(|(i, t)| Item::new(title(t), names.glyph(&t.pane().place), show(t)).on(i == self.tab)).collect();
        self.open_menu(items, from, button);
    }

    /// Subfolders of a crumb, or the crumbs that didn't fit.
    pub fn open_crumbs(&mut self, side: u8, i: u8, owner: Wid) {
        let Some(from) = self.ui.rect_of(owner) else { return };
        let trail = self.tabs[self.tab].panes[side as usize].place.trail();
        let id = self.tabs[self.tab].panes[side as usize].id;
        if i == MORE_CRUMBS {
            let items = trail.iter().rev().skip(1).map(|p| (p.clone(), self.names().title(p), self.names().glyph(p))).map(|(p, t, g)| Item::new(t, g, move |app| app.go_in(id, p.clone()))).collect();
            self.open_menu(items, from, owner);
            return;
        }
        let Some(Place::Folder(dir)) = trail.get(i as usize).cloned() else { return };
        let place = self.tabs[self.tab].panes[side as usize].place.clone();
        let next = trail.get(i as usize + 1).and_then(|p| p.folder().map(|f| f.to_path_buf()));
        let (hidden, system) = (self.cfg.show_hidden, self.cfg.show_system);
        self.work.run(
            move || {
                let l = crate::sys::list::read(&dir, &mut |_| true).unwrap_or_default();
                let view = crate::config::View::default();
                let q = index::Query::default();
                let rules = super::arrange::Rules { view: &view, show_hidden: hidden, show_system: system, folders_first: true, filter: &q, today: 0 };
                let (order, _): (Vec<u32>, Vec<Section>) = super::arrange::arrange(&l, &Default::default(), &rules);
                order.into_iter().map(|i| i as usize).filter(|&i| l.entries[i].is_dir()).take(300).map(|i| (l.name(i).into_owned(), l.path(i))).collect::<Vec<_>>()
            },
            move |app, dirs| {
                if app.menu.is_some() || app.palette.is_some() || !app.dialogs.is_empty()
                    || app.tabs[app.tab].panes.get(side as usize).is_none_or(|p| p.id != id || p.place != place) {
                    return;
                }
                let mut items: Vec<Item> = dirs.into_iter().map(|(n, p)| (Some(&p) == next.as_ref(), n, p)).map(|(on, n, p)| Item::new(n, glyph::FOLDER, move |app| app.go_in(id, Place::Folder(p.clone()))).on(on)).collect();
                if items.is_empty() {
                    items.push(Item::plain("No folders in here", |_| {}).off(true));
                }
                app.open_menu(items, from, owner);
            },
        );
    }

    /// Which tags every selected file has.
    pub fn tag_state(&self) -> Vec<bool> {
        let p = self.here();
        let chosen = p.chosen();
        (0..TAGS.len() as u8).map(|t| !chosen.is_empty() && chosen.iter().all(|&c| p.extra.tags.get(&(p.row(c) as u32)).is_some_and(|v| v.contains(&t)))).collect()
    }

    pub fn tag_items(&self) -> Vec<Item> {
        let on = self.tag_state();
        let mut out = vec![Item::heading("Tags")];
        for (t, &on) in on.iter().enumerate() {
            let t = t as u8;
            let mut i = Item::plain(self.names().tag(t), move |app| app.toggle_tag(t)).on(on);
            if !on {
                (i.glyph, i.tint) = (Some(glyph::DOT), Some(TAGS[t as usize].1));
            }
            out.push(i);
        }
        out.push(Item::new("Remove all tags", glyph::CLOSE, |app| app.clear_tags()).line());
        out.push(self.item(Cmd::TagNames));
        out
    }
}

/// The colours a folder can have, and none.
pub fn folder_colors() -> Item {
    let each = TAGS.iter().map(|t| t.0).chain(["None"]).map(|n| (n.to_string(), false)).collect();
    Item { swatches: Some(Swatches { each, run: Rc::new(|app, c| app.color_folders(c)) }), ..Default::default() }
}

fn text_of(p: PathBuf) -> String {
    p.to_string_lossy().into_owned()
}

/// `C:\a b` as `/mnt/c/a b`.
pub fn wsl_path(p: &str) -> String {
    let s = p.replace('\\', "/");
    match s.as_bytes() {
        [d, b':', ..] if d.is_ascii_alphabetic() => format!("/mnt/{}{}", d.to_ascii_lowercase() as char, &s[2..]),
        _ => s.strip_prefix("//wsl.localhost/").and_then(|r| r.find('/').map(|i| r[i..].to_string())).unwrap_or(s),
    }
}

/// `C:\a b` as `file:///C:/a%20b`.
pub fn file_url(p: &str) -> String {
    let mut out = String::from(if p.starts_with("\\\\") { "file:" } else { "file:///" });
    for b in p.replace('\\', "/").bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~/:".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Names for the actions in the floating bar, in the order they are shown.
impl App {
    pub fn actions(&self) -> Vec<Cmd> {
        let p: &Pane = self.here();
        let chosen = p.chosen();
        let files = !chosen.is_empty() && chosen.iter().all(|&c| !p.entry(c).is_dir());
        let archives = !chosen.is_empty() && chosen.iter().all(|&c| self.readable_archive(c));
        if p.place == Place::Bin {
            return vec![Cmd::Restore, Cmd::Erase];
        }
        if matches!(p.place, Place::Net(_)) {
            return vec![Cmd::Open, Cmd::OpenInTab, Cmd::CopyPath, Cmd::Pin];
        }
        if !p.on_disk() {
            let mut v = vec![Cmd::Open, Cmd::Copy, Cmd::CopyTo];
            if matches!(p.place, Place::Archive { .. }) {
                v.push(Cmd::Extract);
            }
            if p.caps.rename {
                v.push(if chosen.len() > 1 { Cmd::BulkRename } else { Cmd::Rename });
            }
            if p.caps.delete {
                v.push(Cmd::Delete);
            }
            return v;
        }
        let mut v = vec![Cmd::Cut, Cmd::Copy, Cmd::MoveTo, if chosen.len() > 1 { Cmd::BulkRename } else { Cmd::Rename }];
        v.push(if archives { Cmd::Extract } else { Cmd::Compress });
        if archives && chosen.len() == 1 && self.opener(&p.path(chosen[0])) != super::openers::By::Sift {
            v.push(Cmd::LookInside);
        }
        if files {
            v.push(Cmd::Convert);
        }
        v.extend([Cmd::TagMenu, Cmd::Shelve, Cmd::Delete, Cmd::MoreMenu]);
        v
    }

}

#[cfg(test)]
mod tests {
    use super::super::stage::Stage;
    use super::*;

    #[test]
    fn the_menu_of_a_tab_stays_with_it() {
        let mut s = Stage::new("tab-menu", &["a/x", "b/x", "c/x"]);
        let dir = s.1.clone();
        let place = |n: &str| super::super::place::Place::Folder(dir.join(n));
        ["a", "b"].into_iter().for_each(|n| s.0.add_tab(vec![place(n)], true));
        s.0.open_menu(s.0.tab_items(2), Rect::default(), Wid::None);
        // Another program opens a folder in front of it.
        s.0.show_tab(0);
        s.0.add_tab(vec![place("c")], true);
        let i = s.0.menu.as_ref().unwrap().levels[0].items.iter().position(|i| i.label == Cmd::CloseTab.title()).unwrap();
        let run = s.0.menu.as_ref().unwrap().levels[0].items[i].run.clone().unwrap();
        run(&mut s.0);
        let left: Vec<_> = s.0.tabs.iter().map(|t| t.pane().place.clone()).collect();
        assert_eq!(left, [super::super::place::Place::Folder(dir.clone()), place("c"), place("a")]);
        // And it doesn't do anything when the tab is gone.
        run(&mut s.0);
        assert_eq!(s.0.tabs.len(), 3);
    }

    #[test]
    fn new_menu_keeps_other_file_selected() {
        let mut s = Stage::new("menu-late", &[]);
        let owner = Wid::Do(Cmd::NewMenu);
        s.0.open_menu(s.0.new_items(), Rect::default(), owner);
        s.0.menu_key(Key::parse("End").unwrap());
        s.0.new_kinds = Some(vec![("Drawing".into(), "zqd".into())]);
        let items = s.0.new_items();
        let m = s.0.menu.as_mut().unwrap();
        m.renew(owner, items);
        let l = &m.levels[0];
        assert_eq!(l.picked, Some(l.items.len() - 1));
    }

    #[test]
    fn programs_add_to_the_new_menu() {
        let mut s = Stage::new("new-menu", &["a.txt"]);
        let before = s.0.new_items().len();
        s.0.new_kinds = Some(vec![("Drawing 1/2".into(), "zqd".into()), ("ZIP archive".into(), "zip".into())]);
        let items = s.0.new_items();
        assert_eq!(items.len(), before + 2);
        assert_eq!(items.iter().map(|i| &*i.label).skip(before - 1).collect::<Vec<_>>(), ["Drawing 1/2", "ZIP archive", "Other file\u{2026}"]);
        // The label of the first one can't be a name.
        for i in [before - 1, before] {
            (items[i].run.clone().unwrap())(&mut s.0);
            s.settle();
            s.0.finish_rename(false);
        }
        for f in ["New ZIP archive.zip", "New file.zqd"] {
            assert!(s.1.join(f).is_file(), "{f}");
        }
        let zip = std::fs::read(s.1.join("New ZIP archive.zip")).unwrap();
        assert_eq!(zip.len(), crate::sys::fresh::body("zip").map_or(0, |b| b.len()));
    }

    #[test]
    fn colours_with_the_arrow_keys() {
        let mut s = Stage::new("menu-colours", &["One\\a.txt"]);
        s.settle();
        s.0.here_mut().pick_only(0);
        let color = |s: &Stage| s.0.cfg.folder_colors.get(&super::super::run::path_key(&s.1.join("One"))).copied();
        let before = color(&s);
        s.0.run(Cmd::FolderColor);
        s.frame();
        // Every colour is inside the menu, also the one that takes it away again.
        let (menu, last) = (s.0.menu.as_ref().unwrap().levels[0].r, s.0.ui.rect_of(Wid::Swatch(1, TAGS.len() as u8)).unwrap());
        assert!(last.right() < menu.right(), "{last:?} {menu:?}");
        s.keys("Down Right Right Right Left Enter");
        assert!(s.0.menu.is_none());
        assert_eq!(color(&s), Some(2));
        s.0.run(Cmd::FolderColor);
        s.keys("Down End Right Right Right Right Right Right Right Right Right Right Enter");
        assert_eq!(color(&s), before);
    }

    #[test]
    fn archive_menu_respects_default_apps() {
        let mut s = Stage::new("archive-menu", &["a.iso", "b.img", "c.zip", "d.jar", "e.apk", "f.exe", "g.docx", "h.vhdx"]);
        for pos in 0..s.0.here().len() {
            s.0.here_mut().pick_only(pos);
            let path = s.0.here().path(pos);
            let ext = super::super::openers::ending(&path);
            let image = matches!(ext.as_str(), "iso" | "img");
            let archive = image || ext == "zip";
            let menu = s.0.file_items();
            let has = |cmd: Cmd| menu.iter().any(|i| i.label == cmd.title());
            assert_eq!(has(Cmd::Extract), archive, "{ext}");
            assert_eq!(has(Cmd::ExtractTo), archive);
            assert_eq!(has(Cmd::LookInside), image);
            assert_eq!(s.0.actions().contains(&Cmd::Extract), archive);
            if image { assert_eq!(menu[0].label, "Mount"); }
        }
    }

    #[test]
    fn only_letters_and_digits_jump() {
        let mut s = Stage::new("menu-letters", &["a"]);
        let items = || ["First", "Third", "Times", "0 of them"].into_iter().map(|n| Item::plain(n, |_| {})).collect::<Vec<_>>();
        s.0.open_menu(items(), Rect::new(300.0, 200.0, 0.0, 0.0), Wid::Do(Cmd::NewMenu));
        let hot = |s: &Stage| s.0.menu.as_ref().and_then(|m| m.levels[0].picked);
        let before = hot(&s);
        // Windows numbers F5 like a small t, and the 6 of the number pad like a small f.
        for k in [Key::new(0x74), Key::new(0x66), Key::parse("Ctrl+T").unwrap(), Key::parse("Alt+F").unwrap()] {
            s.0.key(k);
            assert_eq!(hot(&s), before, "{}", k.text());
        }
        s.0.key(Key::parse("T").unwrap());
        assert_eq!(hot(&s), Some(1));
        s.0.key(Key::parse("T").unwrap());
        assert_eq!(hot(&s), Some(2));
        // More that comes while it is open leaves it open, and somebody else's menu alone.
        s.0.menu.as_mut().unwrap().renew(Wid::Do(Cmd::NewMenu), items().into_iter().chain([Item::plain("Last", |_| {})]).collect());
        assert_eq!((s.0.menu.as_ref().unwrap().levels[0].items.len(), hot(&s)), (5, Some(2)));
        s.0.menu.as_mut().unwrap().renew(Wid::Do(Cmd::SortMenu), Vec::new());
        assert_eq!(s.0.menu.as_ref().unwrap().levels[0].items.len(), 5);
    }

    #[test]
    fn submenus_and_the_mouse() {
        let mut s = Stage::new("submenus", &["a"]);
        let below = || vec![Item::plain("First", |_| {}), Item::plain("Second", |_| {})];
        s.0.open_menu(vec![Item::plain("One", |_| {}), Item::sub("Two", glyph::MORE, below())], Rect::new(300.0, 200.0, 0.0, 0.0), Wid::None);
        let levels = |s: &Stage| s.0.menu.as_ref().map_or(0, |m| m.levels.len());
        let over = |s: &mut Stage, l: usize, i: usize| {
            s.frame();
            let r = item_rect(&s.0.menu.as_ref().unwrap().levels[l], i);
            s.0.mouse_move(r.cx(), r.cy());
            (0..6).for_each(|_| s.frame());
        };
        let left = Key::parse("Left").unwrap();
        over(&mut s, 0, 1);
        assert_eq!(levels(&s), 2);
        // Closing one with the mouse still on it is final, until the mouse has been elsewhere.
        s.0.key(left);
        (0..10).for_each(|_| s.frame());
        assert_eq!(levels(&s), 1);
        over(&mut s, 0, 0);
        over(&mut s, 0, 1);
        assert_eq!(levels(&s), 2);
        // The mouse can be on something that is gone in a moment.
        over(&mut s, 1, 1);
        s.0.key(left);
        (0..10).for_each(|_| s.frame());
        assert_eq!(levels(&s), 1);
        s.0.key(Key::parse("Escape").unwrap());
        assert_eq!(levels(&s), 0);
    }

    #[test]
    fn late_crumb_menu() {
        let mut s = super::super::stage::Stage::new("crumb-switch", &["child/a"]);
        let i = (s.0.here().place.trail().len() - 1) as u8;
        let owner = Wid::CrumbNext(0, i);
        s.0.ui.hit(owner, Rect::new(10.0, 10.0, 20.0, 20.0));
        s.0.open_crumbs(0, i, owner);
        s.0.add_tab(vec![Place::Folder(s.1.clone())], true);
        s.settle();
        assert!(s.0.menu.is_none());
    }

    #[test]
    fn paths_for_other_programs() {
        assert_eq!(wsl_path("C:\\Users\\a b"), "/mnt/c/Users/a b");
        assert_eq!(wsl_path("\\\\wsl.localhost\\Ubuntu\\home\\me"), "/home/me");
        assert_eq!(file_url("C:\\a b\\é.txt"), "file:///C:/a%20b/%C3%A9.txt");
        assert_eq!(file_url("\\\\nas\\x"), "file://nas/x");
    }
}
