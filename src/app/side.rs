//! The sidebar: pinned folders, drives, cloud accounts, tags and saved searches.

use connect::{Account, Service};
use gfx::{Color, Rect};

use super::home::service_name;
use super::input::Mods;
use super::place::{drive_glyph, service_glyph, Names, Place};
use super::{App, Focus, Grab};
use crate::cmd::{Cmd, Key};
use crate::config::Config;
use crate::sys::fmt;
use crate::ui::theme::TAGS;
use crate::ui::wid::Bar;
use crate::ui::{glyph, Cursor, Scroll, Ui, Wid};

/// Searches everyone gets: name, what it looks for, symbol.
pub const SMART: [(&str, &str, char); 4] = [
    ("New this week", "is:file date:week", glyph::CALENDAR),
    ("Large files", "is:file size:>500mb", glyph::CHART),
    ("Documents", "kind:documents", glyph::DOCUMENT),
    ("Screenshots", "kind:image screenshot", glyph::PICTURE),
];

/// Every section, with the name it has in the settings file.
pub const SECTIONS: [(&str, &str); 8] = [
    ("pinned", "Pinned"),
    ("drives", "This PC"),
    ("cloud", "Cloud"),
    ("mail", "Mail attachments"),
    ("code", "Code"),
    ("tags", "Tags"),
    ("smart", "Smart folders"),
    ("workspaces", "Workspaces"),
];

pub struct Row {
    pub what: What,
    pub title: String,
    pub glyph: char,
    pub tint: Option<Color>,
    /// How full a drive is.
    pub used: Option<f32>,
    pub note: String,
    /// More about it, for the mouse that rests there and for the search box.
    pub tip: String,
    pub section: &'static str,
    /// Its place in the list it comes from, if it can be moved there.
    pub own: Option<usize>,
}

pub enum What {
    Head { folded: bool },
    Go(Place),
    Do(Cmd),
    Workspace(usize),
}

impl Row {
    fn new(what: What, title: impl Into<String>, glyph: char, section: &'static str) -> Self {
        Self { what, title: title.into(), glyph, tint: None, used: None, note: String::new(), tip: String::new(), section, own: None }
    }
    fn own(mut self, i: usize) -> Self {
        self.own = Some(i);
        self
    }
    fn account(a: &Account, section: &'static str, i: usize) -> Self {
        let to = Place::Cloud { account: a.id.clone(), trail: Vec::new() };
        Self { tip: format!("{}, {}", service_name(a.service), a.label), ..Self::new(What::Go(to), a.title(), service_glyph(a.service), section).own(i) }
    }
    fn height(&self) -> f32 {
        match self.what {
            What::Head { .. } => 34.0,
            _ if self.used.is_some() => 42.0,
            _ => 31.0,
        }
    }
    pub fn place(&self) -> Option<&Place> {
        match &self.what {
            What::Go(p) => Some(p),
            _ => None,
        }
    }
}

fn section_of(s: Service) -> &'static str {
    match s {
        Service::GitHub => "code",
        s if s.is_mail() => "mail",
        _ => "cloud",
    }
}

pub struct Side {
    pub rows: Vec<Row>,
    /// Settings or drives changed, so the rows have to be made again.
    pub stale: bool,
    pub scroll: Scroll,
    pub area: Rect,
    /// The row the keyboard is on, and whether it has to be scrolled to.
    pub at: usize,
    see: bool,
}

impl Default for Side {
    fn default() -> Self {
        Self { rows: Vec::new(), stale: true, scroll: Scroll::default(), area: Rect::default(), at: 0, see: false }
    }
}

pub fn make(cfg: &Config, names: Names) -> Vec<Row> {
    let world = names.world;
    let go = |p: Place, section| {
        let (title, glyph) = (names.title(&p), names.glyph(&p));
        Row::new(What::Go(p), title, glyph, section)
    };
    let mut out = vec![go(Place::Home, ""), go(Place::Recent, "")];
    let accounts = |section: &'static str| {
        let here = cfg.accounts.iter().enumerate().filter(move |(_, a)| section_of(a.service) == section);
        here.clone().map(move |(i, a)| {
            let mut r = Row::account(a, section, i);
            // One address can be the name of several accounts.
            if here.clone().filter(|(_, b)| b.title().eq_ignore_ascii_case(a.title())).count() > 1 {
                r.note = service_name(a.service).trim_start_matches("Google ").into();
            }
            r
        })
    };
    for id in &cfg.sections {
        let Some(&(id, title)) = SECTIONS.iter().find(|s| s.0 == id) else { continue };
        let mut rows: Vec<Row> = Vec::new();
        match id {
            "pinned" => {
                for (i, pin) in cfg.pins.iter().enumerate() {
                    let mut r = go(Place::at(pin.path.clone()), id).own(i);
                    if !pin.name.is_empty() {
                        r.title = pin.name.clone();
                    }
                    r.tint = cfg.folder_colors.get(&pin.path.to_string_lossy().to_lowercase()).map(|&c| TAGS[c as usize % 8].1);
                    rows.push(r);
                }
            }
            "drives" => {
                for d in &world.drives {
                    let mut r = Row::new(What::Go(Place::Folder(d.root.clone())), d.title(), drive_glyph(d.kind), id);
                    if let Some(free) = d.room() {
                        r.used = Some(d.used_part());
                        r.note = format!("{} free", fmt::size(free));
                    }
                    rows.push(r);
                }
                rows.extend(world.phones.iter().map(|p| go(Place::phone(&p.id), id)));
                for (name, path) in &world.linux {
                    rows.push(Row::new(What::Go(Place::Folder(path.clone())), name.clone(), glyph::LINUX, id));
                }
                rows.push(go(Place::Net(String::new()), id));
            }
            "cloud" => {
                for s in &world.synced {
                    rows.push(Row::new(What::Go(Place::Folder(s.path.clone())), s.name.clone(), glyph::CLOUD, id));
                }
                rows.extend(accounts(id));
                rows.push(Row::new(What::Do(Cmd::Accounts), "Connect an account\u{2026}", glyph::ADD, id));
            }
            "mail" | "code" => rows.extend(accounts(id)),
            "tags" => {
                let used = |t: u8| cfg.tags.values().any(|v| v.contains(&t)) || cfg.tag_names.get(t as usize).is_some_and(|n| !n.is_empty());
                for t in (0..TAGS.len() as u8).filter(|&t| used(t)) {
                    let mut r = go(Place::Tag(t), id);
                    r.glyph = glyph::DOT;
                    r.tint = Some(TAGS[t as usize].1);
                    rows.push(r);
                }
            }
            "smart" => {
                for (name, text, glyph) in SMART {
                    rows.push(Row::new(What::Go(Place::Search { text: text.into(), within: None }), name, glyph, id));
                }
                for (i, s) in cfg.searches.iter().enumerate() {
                    rows.push(Row::new(What::Go(Place::Search { text: s.text.clone(), within: s.within.clone() }), s.name.clone(), glyph::SEARCH, id).own(i));
                }
            }
            _ => rows.extend(cfg.workspaces.iter().enumerate().map(|(i, w)| Row::new(What::Workspace(i), w.name.clone(), glyph::TILES, id).own(i))),
        }
        if rows.is_empty() {
            continue;
        }
        let folded = cfg.folded.iter().any(|f| f == id);
        out.push(Row::new(What::Head { folded }, title, ' ', id));
        if !folded {
            out.append(&mut rows);
        }
    }
    out.push(Row::new(What::Head { folded: false }, "", ' ', "end"));
    out.push(go(Place::Bin, "end"));
    out
}

/// Three lines growing shorter: what falls through a sieve.
pub fn draw_mark(ui: &mut Ui, r: Rect) {
    let k = r.w / 20.0;
    let (a, b) = (ui.t.accent.mix(Color::WHITE, 0.16), ui.t.accent.mix(Color::BLACK, 0.08));
    ui.c.shaded(r, 5.5 * k, gfx::Corners::ALL, a, b);
    let ink = ui.t.on_accent;
    for (i, w) in [10.5, 7.0, 3.5].into_iter().enumerate() {
        ui.c.round(Rect::new(r.cx() - w * 0.5 * k, r.y + (5.6 + i as f32 * 3.7) * k, w * k, 1.7 * k), 0.85 * k, ink);
    }
}

/// Whether two rows stand for the same thing, also when it was moved or has another name now.
fn same(a: &Row, b: &Row) -> bool {
    a.section == b.section && match (&a.what, &b.what) {
        (What::Head { .. }, What::Head { .. }) => true,
        (What::Go(p), What::Go(q)) => p == q,
        (What::Do(c), What::Do(d)) => c == d,
        (What::Workspace(_), What::Workspace(_)) => a.title == b.title,
        _ => false,
    }
}

impl App {
    /// Makes the rows again if something changed. The keyboard stays on its row, also when a
    /// drive appears above it.
    pub fn refresh_side(&mut self) {
        if !std::mem::take(&mut self.side.stale) { return }
        let rows = make(&self.cfg, self.names());
        if let Some(old) = self.side.rows.get(self.side.at) {
            let at = rows.iter().position(|r| same(r, old) && r.title == old.title).or_else(|| rows.iter().position(|r| same(r, old)));
            self.side.at = at.unwrap_or(self.side.at);
        }
        self.side.rows = rows;
    }

    /// Gives the keyboard to the sidebar.
    pub fn focus_side(&mut self) {
        if !self.cfg.sidebar {
            self.cfg.sidebar = true;
            self.changed();
        }
        self.leave_fields();
        self.refresh_side();
        let here = &self.here().place;
        // On the open place, or where the keyboard was the last time.
        if let Some(at) = self.side.rows.iter().position(|r| r.place() == Some(here)) {
            self.side.at = at;
        }
        self.side.see = true;
        self.focus = Focus::Side;
    }

    /// Moves the keyboard on: from the files to the other side of a split view, to the sidebar,
    /// and back again. The filters above search results come before the files.
    pub fn next_focus(&mut self, back: bool) {
        if self.focus == Focus::Filter && !back {
            self.focus = Focus::Files;
            return;
        }
        #[derive(PartialEq)]
        enum Stop {
            Filters(u8),
            Files(u8),
            Side,
        }
        let t = &self.tabs[self.tab];
        let first = |side: u8| self.pills.iter().find(|p| p.side == side).map(|p| p.id);
        let mut stops: Vec<Stop> = Vec::new();
        for side in 0..t.panes.len() as u8 {
            stops.extend(first(side).map(|_| Stop::Filters(side)));
            stops.push(Stop::Files(side));
        }
        if self.side.area.h > 0.0 {
            stops.push(Stop::Side);
        }
        let now = if self.focus == Focus::Side { Stop::Side } else { self.pill_at().map_or(Stop::Files(t.active as u8), |p| Stop::Filters(p.side)) };
        let at = stops.iter().position(|s| *s == now).unwrap_or(0);
        match stops[(at + if back { stops.len() - 1 } else { 1 }) % stops.len()] {
            Stop::Side => return self.focus_side(),
            Stop::Files(side) => {
                self.leave_fields();
                self.activate(side);
                self.focus = Focus::Files;
            }
            Stop::Filters(side) => {
                let id = first(side).unwrap_or_default();
                self.leave_fields();
                self.activate(side);
                (self.focus, self.ui.focus) = (Focus::Form, id);
            }
        }
        self.ui.show_focus = true;
    }

    /// A key while the sidebar has the keyboard. Returns whether it meant something there.
    pub fn side_key(&mut self, k: Key) -> bool {
        let n = self.side.rows.len();
        let named = |r: &Row| !r.title.is_empty();
        let at = self.side.at.min(n.max(1) - 1);
        let Some(row) = self.side.rows.get(at) else { return false };
        let folded = if let What::Head { folded } = row.what { Some(folded) } else { None };
        let rows = &self.side.rows;
        // The same keys move rows in the lists of the settings.
        if let (0x26 | 0x28, true, false, Some(from)) = (k.code, k.alt, k.ctrl || k.shift, row.own) {
            let (section, down) = (row.section, k.code == 0x28);
            let near = |i: &usize| rows[*i].section == section && rows[*i].own.is_some();
            if let Some(to) = if down { (at + 1..n).find(near) } else { (0..at).rev().find(near) } {
                let gap = rows[to].own.unwrap_or(from) + down as usize;
                self.move_in_side(section, from, gap);
                self.refresh_side();
            }
            self.side.see = true;
            return true;
        }
        let to = match k.code {
            // On a row that can't be moved they don't do something else either.
            0x26 | 0x28 if k.alt && !k.ctrl && !k.shift => return true,
            _ if k.alt => return false,
            0x26 => (0..at).rev().find(|&i| named(&rows[i])),
            0x28 => (at + 1..n).find(|&i| named(&rows[i])),
            0x24 | 0x21 => Some(0),
            0x23 | 0x22 => (0..n).rev().find(|&i| named(&rows[i])),
            0x25 if folded == Some(false) => {
                self.click_side(at, Mods::default());
                None
            }
            0x25 => (0..at).rev().find(|&i| rows[i].section == row.section && matches!(rows[i].what, What::Head { .. }) && named(&rows[i])),
            0x27 if folded == Some(true) => {
                self.click_side(at, Mods::default());
                None
            }
            0x27 if folded.is_some() => Some(at + 1),
            // Enter goes on in the files. With space, the keyboard stays here.
            0x0d | 0x20 => {
                if k.code == 0x0d && folded.is_none() {
                    self.focus = Focus::Files;
                }
                self.click_side(at, Mods { ctrl: k.ctrl, ..Default::default() });
                None
            }
            0x5d | 0x79 if k.code == 0x5d || k.shift => {
                let (id, items) = if folded.is_some() { (Wid::SideFold(at as u16), self.section_items()) } else { (Wid::Side(at as u16), self.side_items(at)) };
                let from = self.ui.rect_of(id).unwrap_or_default();
                self.open_menu(items, from, Wid::None);
                None
            }
            // What is on the right has nothing to do with this key while the keyboard is here.
            0x1b => {
                self.focus = Focus::Files;
                None
            }
            0x71 => {
                self.name_row(at);
                None
            }
            0x27 | 0x2e => None,
            _ => return false,
        };
        if let Some(to) = to.filter(|&t| t < n) {
            self.side.at = to;
        }
        self.side.see = true;
        true
    }

    fn click_side(&mut self, at: usize, m: Mods) {
        let head = matches!(self.side.rows.get(at).map(|r| &r.what), Some(What::Head { .. }));
        self.click(if head { Wid::SideFold(at as u16) } else { Wid::Side(at as u16) }, m);
    }

    /// Moves something in the sidebar to a gap in its section.
    pub fn move_in_side(&mut self, section: &str, from: usize, gap: usize) {
        fn shift<T>(list: &mut Vec<T>, from: usize, gap: usize) {
            if from < list.len() {
                let x = list.remove(from);
                list.insert(if gap > from { gap - 1 } else { gap }.min(list.len()), x);
            }
        }
        let c = &mut self.cfg;
        match section {
            "pinned" => shift(&mut c.pins, from, gap),
            "smart" => shift(&mut c.searches, from, gap),
            "workspaces" => shift(&mut c.workspaces, from, gap),
            _ => shift(&mut c.accounts, from, gap),
        }
        self.changed();
    }

    /// Gives something in the sidebar another name. The folder or account behind it keeps its own.
    pub fn name_row(&mut self, i: usize) {
        if let Some(rename) = self.row_rename(i) {
            rename(self);
        }
    }
    /// The menu can stay open while the rows move.
    pub fn row_rename(&self, i: usize) -> Option<impl Fn(&mut App) + 'static> {
        use std::rc::Rc;
        let row = self.side.rows.get(i)?;
        let title = row.title.clone();
        let put: Rc<dyn Fn(&mut Config, String)> = match (&row.what, row.section, row.own) {
            (What::Go(Place::Tag(t)), ..) => {
                let t = *t as usize;
                Rc::new(move |c, s| {
                    c.tag_names.resize(c.tag_names.len().max(TAGS.len()), String::new());
                    c.tag_names[t] = if s == TAGS[t].0 { String::new() } else { s };
                })
            }
            (_, "pinned", Some(n)) => {
                let path = self.cfg.pins.get(n)?.path.clone();
                let real = self.names().title(&Place::at(path.clone()));
                Rc::new(move |c, s| c.pins.iter_mut().filter(|p| p.path == path).for_each(|p| p.name = if s == real { String::new() } else { s.clone() }))
            }
            // What a phone is called is up to the phone.
            (What::Go(p), ..) if p.on_phone() => return None,
            (What::Go(Place::Cloud { account, .. }), ..) => {
                let id = account.clone();
                Rc::new(move |c, s| c.accounts.iter_mut().filter(|a| a.id == id).for_each(|a| a.name = if s == a.label { String::new() } else { s.clone() }))
            }
            (_, "smart", Some(n)) => {
                let old = self.cfg.searches.get(n)?.clone();
                Rc::new(move |c, s| {
                    if let Some(q) = c.searches.iter_mut().find(|q| **q == old) {
                        q.name = s;
                    }
                })
            }
            (What::Workspace(n), ..) => {
                let old = self.cfg.workspaces.get(*n)?.clone();
                Rc::new(move |c, s| {
                    if let Some(w) = c.workspaces.iter_mut().find(|w| **w == old) {
                        w.name = s;
                    }
                })
            }
            _ => return None,
        };
        Some(move |app: &mut App| {
            let put = put.clone();
            app.prompt("Rename in the sidebar", glyph::RENAME, "Name", &title, "Rename", move |app, s| {
                put(&mut app.cfg, s);
                app.changed();
            });
        })
    }

    /// Goes to the next row that starts with a letter.
    pub fn side_jump(&mut self, ch: char) {
        let (n, at) = (self.side.rows.len(), self.side.at);
        let starts = |r: &Row| r.title.chars().next().is_some_and(|c| c.to_lowercase().eq(ch.to_lowercase()));
        if let Some(to) = (1..=n).map(|d| (at + d) % n).find(|&i| starts(&self.side.rows[i])) {
            (self.side.at, self.side.see) = (to, true);
        }
    }

    pub fn draw_side(&mut self, mut r: Rect) {
        self.refresh_side();
        let right = self.cfg.sidebar_right;
        if right {
            // The gap to the files is on the other side.
            r.x -= 6.0;
        } else {
            let mut top = r.cut_top(44.0);
            self.ui.hit(Wid::Drag, top);
            top.cut_left(16.0);
            let mark = top.cut_left(20.0).center(20.0, 20.0);
            draw_mark(&mut self.ui, mark);
            top.cut_left(9.0);
            let (c, style) = (self.ui.t.text, gfx::Style::new(gfx::Family::Display, 14.5, 600));
            let toggle = top.cut_right(38.0).center(28.0, 28.0);
            self.ui.c.text("Sift", top, style, gfx::Align::Left, c);
            self.cmd_button(Cmd::ToggleSidebar, toggle, 14.0, true, false);
        }

        // The way in to everything: files, folders, accounts and commands.
        let find = r.cut_top(44.0).inset(10.0, 4.0);
        let find = Rect::new(find.x, find.y, find.w - 4.0, 34.0);
        let id = Wid::Do(Cmd::Search);
        self.ui.hit(id, find);
        self.ui.field_box(find, false);
        self.ui.wash(id, find, 8.0);
        let mut b = find.inset(11.0, 0.0);
        let icon = b.cut_left(14.0);
        let (c2, c3) = (self.ui.t.text2, self.ui.t.text3);
        self.ui.c.icon(glyph::SEARCH, icon, 13.0, c2);
        b.cut_left(9.0);
        let keys = self.keys.label(Cmd::Search).replace('+', " ");
        let f = self.ui.f.tiny;
        let kw = self.ui.c.measure(&keys, f);
        let label = "Search everything";
        let lw = self.ui.c.measure(label, self.ui.f.body);
        if !keys.is_empty() && lw + kw + 8.0 <= b.w {
            let key = b.cut_right(kw);
            b.cut_right(8.0);
            self.ui.c.text(&keys, key, f, gfx::Align::Left, c3);
        }
        self.ui.text(label, b, c3);

        let mut foot = r.cut_bottom(44.0).inset(12.0, 6.0);
        foot.w -= 4.0;
        for c in [Cmd::Settings, Cmd::NextTheme, Cmd::Keyboard] {
            let b = foot.cut_left(34.0).center(32.0, 32.0);
            self.cmd_button(c, b, 15.0, true, false);
        }

        r.cut_top(4.0);
        self.side.area = r;
        let App { ui, side, tabs, tab, grab, focus, .. } = self;
        let here = &tabs[*tab].pane().place;
        let total: f32 = side.rows.iter().map(Row::height).sum::<f32>() + 8.0;
        let keyed = (*focus == Focus::Side).then_some(side.at);
        if std::mem::take(&mut side.see) {
            let above = side.rows.iter().take(side.at).map(Row::height).sum();
            (side.scroll.content, side.scroll.view) = (total, r.h);
            side.scroll.reveal(above, side.rows.get(side.at).map_or(0.0, Row::height), 6.0);
        }
        side.scroll.step(ui, total, r.h);
        ui.c.push_clip(r);
        ui.hit(Wid::SideBlank, r);
        let mut y = r.y - side.scroll.at;
        for (i, row) in side.rows.iter().enumerate() {
            let h = row.height();
            let b = Rect::new(r.x + 10.0, y, r.w - 14.0, h);
            y += h;
            if b.bottom() < r.y || b.y > r.bottom() {
                continue;
            }
            if let What::Head { folded } = row.what {
                if row.title.is_empty() {
                    let c = ui.t.border;
                    ui.c.line_h(b.x + 8.0, b.cy() + 2.0, b.w - 16.0, c);
                    continue;
                }
                let id = Wid::SideFold(i as u16);
                let hit = Rect::new(b.x, b.y + 8.0, b.w, 24.0);
                ui.hit(id, hit);
                if keyed == Some(i) {
                    let c = ui.t.link;
                    ui.c.stroke(hit, 7.0, c);
                }
                let g = ui.glow(id);
                let f = ui.f.tiny;
                let c = c3.mix(c2, g);
                let w = ui.c.text(&row.title, Rect::new(b.x + 10.0, hit.y, b.w - 30.0, hit.h), f, gfx::Align::Left, c);
                if g > 0.02 || folded {
                    ui.c.icon(if folded { glyph::RIGHT } else { glyph::DOWN }, Rect::new(b.x + 14.0 + w, hit.y, 14.0, hit.h), 7.5, c.a(if folded { 1.0 } else { g }));
                }
                continue;
            }
            let id = Wid::Side(i as u16);
            let r = Rect::new(b.x, b.y + 0.5, b.w, h - 1.0);
            let path = row.place().and_then(|p| p.folder()).map(|p| p.to_string_lossy());
            ui.hit_with(id, r, Cursor::Arrow, path.as_deref().or(Some(row.tip.as_str()).filter(|t| !t.is_empty())));
            let on = row.place() == Some(here);
            let lifted = matches!(grab, Grab::Pin { section, from, moved: true, .. } if row.section == *section && row.own == Some(*from));
            if on {
                let c = ui.t.select;
                ui.c.round(r, 7.0, c);
            } else {
                ui.wash(id, r, 7.0);
            }
            if keyed == Some(i) {
                let c = ui.t.link;
                ui.c.stroke_w(r, 7.0, 1.5, gfx::Corners::ALL, c);
            }
            let alpha = if lifted { 0.35 } else { 1.0 };
            let quiet = matches!(row.what, What::Do(_));
            let g = ui.glow(id);
            let ink = if on { ui.t.text } else if quiet { c3.mix(c2, g) } else { ui.t.text.mix(ui.t.text2, 0.25 - 0.25 * g) };
            let mark = row.tint.unwrap_or(if on { ui.t.link } else if quiet { c3 } else { c2 });
            let line = Rect::new(r.x + 11.0, r.y, r.w - 20.0, 30.0);
            let mut line = line;
            let icon = line.cut_left(16.0);
            if row.glyph == glyph::DOT {
                ui.c.round(icon.center(10.0, 10.0), 5.0, mark.a(alpha));
            } else {
                ui.c.icon(row.glyph, icon, 14.5, mark.a(alpha));
            }
            line.cut_left(10.0);
            if !row.note.is_empty() {
                let f = ui.f.small;
                let w = ui.c.measure(&row.note, f);
                if line.w - w > 70.0 {
                    let n = line.cut_right(w + 1.0);
                    ui.small(&row.note, n, c3.a(alpha));
                    line.cut_right(8.0);
                }
            }
            ui.text(&row.title, line, ink.a(alpha));
            if let Some(used) = row.used {
                let track = Rect::new(r.x + 37.0, r.y + 30.0, r.w - 46.0, 3.0);
                let (back, fill) = (ui.t.text3.a(0.28), if used > 0.92 { ui.t.bad } else { ui.t.link });
                ui.c.round(track, 1.5, back);
                ui.c.round(Rect::new(track.x, track.y, (track.w * used).max(3.0), 3.0), 1.5, fill);
            }
        }
        // Where a dragged row would go.
        if let Grab::Pin { section, moved: true, .. } = grab {
            if let Some(y) = ui.mouse.and_then(|m| gap_at(side, section, m.1)).map(|g| g.1) {
                let c = ui.t.link;
                ui.c.round(Rect::new(r.x + 16.0, y - 1.0, r.w - 26.0, 2.0), 1.0, c);
            }
        }
        ui.c.pop_clip();
        let area = side.area;
        side.scroll.bar(ui, Wid::Bar(Bar::Side), Rect::new(area.x, area.y, area.w + 2.0, area.h));
        let edge = if right { area.x + 6.0 } else { area.right() - 3.0 };
        ui.hit_with(Wid::SideEdge, Rect::new(edge, 44.0, 6.0, area.bottom()), Cursor::SizeH, None);
    }
}

/// The gap between the rows of a section that is closest to a height: the position in the list they
/// come from, and where to draw a line.
pub fn gap_at(side: &Side, section: &str, y: f32) -> Option<(usize, f32)> {
    let mut top = side.area.y - side.scroll.at;
    let mut best: Option<(usize, f32)> = None;
    let mut consider = |i: usize, at: f32| {
        if best.is_none_or(|b| (b.1 - y).abs() > (at - y).abs()) {
            best = Some((i, at));
        }
    };
    for r in &side.rows {
        let h = r.height();
        if let Some(i) = r.own.filter(|_| r.section == section) {
            consider(i, top);
            consider(i + 1, top + h);
        }
        top += h;
    }
    best.filter(|b| (b.1 - y).abs() < 60.0)
}

#[cfg(test)]
mod tests {
    use super::super::stage::Stage;
    use super::*;
    use crate::config::{Pin, SavedSearch};

    #[test]
    fn rename_one_of_two_matching_titles() {
        use crate::config::Workspace;
        let mut s = Stage::new("side-matching-titles", &[]);
        s.0.cfg.sections = vec!["smart".into(), "workspaces".into()];
        for text in ["one", "two"] {
            s.0.cfg.searches.push(SavedSearch { name: "Files".into(), text: text.into(), within: None });
            s.0.cfg.workspaces.push(Workspace { name: "Work".into(), tabs: vec![vec![text.into()]] });
        }
        s.0.changed();
        for section in ["smart", "workspaces"] {
            s.frame();
            let i = s.0.side.rows.iter().position(|r| r.section == section && r.own == Some(1)).unwrap();
            s.0.name_row(i);
            s.0.form.set("text", "Second");
            s.0.accept_dialog();
        }
        let c = &s.0.cfg;
        assert_eq!([&*c.searches[0].name, &c.searches[1].name, &c.workspaces[0].name, &c.workspaces[1].name], ["Files", "Second", "Work", "Second"]);
    }
    #[test]
    fn own_rows_can_be_moved_and_named() {
        let mut s = Stage::new("side-rows", &["One/1", "Two/2"]);
        let account = |id: &str, service, label: &str| Account { id: id.into(), service, label: label.into(), name: String::new(), client_id: String::new(), host: String::new(), write: false };
        s.0.cfg.sections = SECTIONS.map(|s| s.0.to_string()).to_vec();
        s.0.cfg.pins = ["One", "Two"].map(|n| Pin { path: s.1.join(n), name: String::new() }).to_vec();
        s.0.cfg.accounts = vec![account("a", Service::Gmail, "a@x"), account("b", Service::GoogleDrive, "b@x"), account("c", Service::Gmail, "c@x")];
        s.0.cfg.searches = vec![SavedSearch { name: "Old".into(), text: "old".into(), within: None }];
        s.0.changed();
        s.frame();
        let titles = |s: &Stage, section: &str| s.0.side.rows.iter().filter(|r| r.section == section && r.own.is_some()).map(|r| r.title.clone()).collect::<Vec<_>>();
        let go = |s: &mut Stage, title: &str| {
            s.0.focus_side();
            s.0.side.at = s.0.side.rows.iter().position(|r| r.title == title).unwrap();
        };
        let press = |s: &mut Stage, key: &str| {
            s.0.key(Key::parse(key).unwrap());
            s.frame();
        };
        assert_eq!(titles(&s, "mail"), ["a@x", "c@x"]);

        // Up past the other one of its kind, whatever is between them in the settings.
        go(&mut s, "c@x");
        press(&mut s, "Alt+Up");
        assert_eq!((titles(&s, "mail"), titles(&s, "cloud")), (vec!["c@x".to_string(), "a@x".into()], vec!["b@x".to_string()]));
        press(&mut s, "Alt+Up");
        assert_eq!(s.0.side.rows[s.0.side.at].title, "c@x", "it stays in its section");
        // The keys that move rows don't open the folder above when a row can't be moved.
        let place = s.0.here().place.clone();
        go(&mut s, "Pinned");
        press(&mut s, "Alt+Up");
        assert!(s.0.focus == Focus::Side && s.0.here().place == place);
        go(&mut s, "c@x");
        press(&mut s, "Alt+Down");
        assert_eq!(titles(&s, "mail"), ["a@x", "c@x"]);
        go(&mut s, "One");
        press(&mut s, "Alt+Down");
        assert_eq!(titles(&s, "pinned"), ["Two", "One"]);

        let name = |s: &mut Stage, old: &str, new: &str| {
            go(s, old);
            press(s, "F2");
            assert_eq!(s.0.form.text("text"), old);
            s.0.form.set("text", new);
            s.0.accept_dialog();
            s.frame();
        };
        // What appears further up doesn't take the keyboard elsewhere.
        go(&mut s, "b@x");
        s.0.cfg.pins.insert(0, Pin { path: s.1.join("Zero"), name: String::new() });
        s.0.changed();
        s.frame();
        assert_eq!(s.0.side.rows[s.0.side.at].title, "b@x");
        s.0.cfg.pins.remove(0);
        s.0.changed();
        s.frame();
        assert_eq!(s.0.side.rows[s.0.side.at].title, "b@x");

        name(&mut s, "One", "First");
        name(&mut s, "c@x", "Work");
        name(&mut s, "Old", "New");
        assert_eq!((titles(&s, "pinned"), titles(&s, "mail"), titles(&s, "smart")), (vec!["Two".to_string(), "First".into()], vec!["a@x".to_string(), "Work".into()], vec!["New".to_string()]));
        let work = |s: &Stage| s.0.cfg.accounts.iter().find(|a| a.id == "c").map(|a| (a.name.clone(), a.label.clone())).unwrap();
        assert!(s.0.cfg.pins[1].path.ends_with("One"), "the folder keeps its name");
        assert_eq!(work(&s), ("Work".to_string(), "c@x".to_string()));
        // Their own name again is no name.
        name(&mut s, "First", "One");
        name(&mut s, "Work", "c@x");
        assert!(s.0.cfg.pins[1].name.is_empty() && work(&s).0.is_empty());
    }

    #[test]
    fn tags_have_names() {
        let mut s = Stage::new("tag-names", &["a"]);
        let shown = |s: &Stage| s.0.side.rows.iter().filter(|r| r.section == "tags" && !matches!(r.what, What::Head { .. })).map(|r| r.title.clone()).collect::<Vec<_>>();
        s.0.run(Cmd::TagNames);
        s.frame();
        s.0.form.set("tag 0", " Urgent ");
        s.0.accept_dialog();
        s.frame();
        assert_eq!(shown(&s), ["Urgent"]);
        s.0.run(Cmd::TagNames);
        s.frame();
        assert_eq!(s.0.form.text("tag 0"), "Urgent");
        s.0.form.set("tag 0", "");
        s.0.accept_dialog();
        s.frame();
        assert!(shown(&s).is_empty() && s.0.cfg.tag_names.is_empty());
    }
}
