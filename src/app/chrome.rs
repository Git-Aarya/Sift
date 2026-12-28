//! The title bar with its tabs, the address row and the status bar.

use gfx::{hash_of, Align, Color, Rect};

use super::menu::Item;
use super::pane::State;
use super::place::{Names, Place};
use super::{App, Focus, Grab};
use crate::cmd::Cmd;
use crate::config::Mode;
use crate::sys::fmt;
use crate::ui::{glyph, Button, Cursor, Wid};

/// The crumb that stands for the ones that didn't fit.
pub const MORE_CRUMBS: u8 = 250;

/// Something on the toolbar.
#[derive(Clone, Copy, PartialEq)]
pub enum Tool {
    Do(Cmd),
    Address,
    Filter,
}

/// How wide a button is, the one with a word on it, and the least the two fields need.
const SLOT: f32 = 34.0;
const NEW: f32 = 78.0;
const ADDRESS: f32 = 190.0;
const FILTER: f32 = 110.0;

impl Tool {
    /// Reads the name it has in the settings file.
    pub fn parse(s: &str) -> Option<Tool> {
        match s {
            "address" => Some(Tool::Address),
            "filter" => Some(Tool::Filter),
            _ => Cmd::by_id(s).map(Tool::Do),
        }
    }
    /// The higher, the sooner it goes when the window is narrow.
    fn rank(self, i: usize) -> usize {
        match self {
            Tool::Address => 0,
            Tool::Do(Cmd::Back) => 1,
            Tool::Do(Cmd::Up) => 2,
            Tool::Do(Cmd::Forward) => 3,
            Tool::Do(Cmd::NewMenu) => 4,
            Tool::Do(Cmd::ViewMenu) => 5,
            Tool::Do(Cmd::SortMenu) => 6,
            Tool::Filter => 7,
            Tool::Do(_) => 10 + i,
        }
    }
    fn is_plain(self) -> bool {
        !matches!(self, Tool::Address | Tool::Filter | Tool::Do(Cmd::NewMenu))
    }
}

/// Buttons touch each other. Everything else gets some air.
fn gap(a: Tool, b: Tool) -> f32 {
    if a.is_plain() && b.is_plain() { 0.0 } else { 7.0 }
}

/// How much width these need at the very least.
fn row_width(tools: &[Tool], roomy: bool, more: bool) -> f32 {
    let one = |t: &Tool| match t {
        Tool::Address => ADDRESS,
        Tool::Filter => FILTER,
        Tool::Do(Cmd::NewMenu) if roomy => NEW,
        Tool::Do(_) => SLOT,
    };
    tools.iter().map(one).sum::<f32>() + tools.windows(2).map(|w| gap(w[0], w[1])).sum::<f32>() + if more { SLOT } else { 0.0 }
}

impl App {
    /// "Back  Alt+Left", for tooltips.
    pub fn tip(&self, c: Cmd) -> String {
        let k = self.keys.label(c);
        if k.is_empty() {
            c.title().into()
        } else {
            format!("{}   {k}", c.title())
        }
    }

    pub fn cmd_button(&mut self, c: Cmd, r: Rect, size: f32, enabled: bool, on: bool) {
        let tip = self.tip(c);
        self.ui.icon_button(Wid::Do(c), r, c.icon(), size, &tip, enabled, on);
    }

    pub fn draw_top(&mut self, mut r: Rect, lead: bool) {
        self.ui.hit(Wid::Drag, r);
        if !self.full {
            let max = if self.maximized { glyph::RESTORE } else { glyph::MAXIMIZE };
            for (id, ch) in [(Wid::CloseWindow, glyph::CLOSE), (Wid::Maximize, max), (Wid::Minimize, glyph::MINIMIZE)] {
                let b = r.cut_right(46.0);
                let b = Rect::new(b.x, 0.0, b.w, 34.0);
                let ui = &mut self.ui;
                ui.hit(id, b);
                let g = ui.glow(id);
                let close = id == Wid::CloseWindow;
                let fill = if close { Color::hex(0xc42b1c) } else { ui.t.hover.a(1.3) };
                let ink = ui.t.text2.mix(if close { Color::WHITE } else { ui.t.text }, g);
                ui.c.fill(b, fill.a(g));
                ui.c.icon(ch, b, 10.0, ink);
            }
        }
        r.cut_left(8.0);
        if lead {
            let b = r.cut_left(36.0).center(32.0, 32.0);
            self.cmd_button(Cmd::ToggleSidebar, b, 15.0, true, false);
            r.cut_left(4.0);
        }
        self.draw_tabs(r);
    }

    fn draw_tabs(&mut self, r: Rect) {
        let n = self.tabs.len();
        let tw = ((r.w - 76.0) / n as f32).clamp(38.0, 212.0);
        // The tab being dragged goes last, so it is drawn on top of the others.
        let dragged = match self.grab {
            Grab::Tab { from, at, moved: true } => Some((from, at)),
            _ => None,
        };
        let order = (0..n).filter(|i| dragged.is_none_or(|d| d.0 != *i)).chain(dragged.map(|d| d.0));
        for i in order {
            let App { ui, tabs, cfg, world, tab, .. } = self;
            let names = Names { cfg, world };
            let t = &tabs[i];
            let on = i == *tab;
            let home = r.x + i as f32 * tw;
            let key = hash_of(&("tab", t.panes[0].id));
            let x = match dragged {
                Some((d, at)) if d == i => {
                    let x = (ui.mouse.map_or(home, |m| m.0) - at).clamp(r.x, (r.x + (n - 1) as f32 * tw).max(r.x));
                    // Keep the resting position in step, so letting go doesn't make it jump.
                    ui.ease(key, x, x, 0.001)
                }
                _ => ui.ease(key, home, home, 0.05),
            };
            let b = Rect::new(x, r.y + 6.0, tw - 4.0, 33.0);
            let id = Wid::Tab(i as u16);
            let title = t.panes.iter().map(|p| names.title(&p.place)).collect::<Vec<_>>().join("  |  ");
            let tip = t.panes.iter().map(|p| p.place.folder().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|| names.title(&p.place))).collect::<Vec<_>>().join("\n");
            ui.hit_with(id, b, Cursor::Arrow, Some(&tip));
            let close = Wid::TabClose(i as u16);
            let near = ui.hot == id || ui.hot == close;
            if on {
                let (fill, edge) = (ui.t.raised, ui.t.border);
                ui.c.round(b, 9.0, fill);
                ui.c.stroke(b, 9.0, edge);
            } else {
                ui.wash(id, b, 9.0);
            }
            let g = ui.glow(id);
            let ink = if on { ui.t.text } else { ui.t.text2.mix(ui.t.text, g) };
            let mark = if on { ui.t.link } else { ui.t.text3 };
            let mut inner = b.inset(10.0, 0.0);
            if tw < 70.0 {
                inner = b;
                ui.c.icon(names.glyph(&t.pane().place), inner, 14.0, mark);
            } else {
                let icon = inner.cut_left(16.0);
                ui.c.icon(names.glyph(&t.pane().place), icon, 14.0, mark);
                inner.cut_left(8.0);
                if (on || near) && (n > 1 || near) {
                    let c = Rect::new(b.right() - 27.0, b.cy() - 10.0, 20.0, 20.0);
                    ui.hit(close, c);
                    ui.wash(close, c, 5.0);
                    let g = ui.glow(close);
                    let ink = ui.t.text3.mix(ui.t.text, g);
                    ui.c.icon(glyph::CLOSE, c, 8.0, ink);
                    inner.w = c.x - 4.0 - inner.x;
                }
                ui.text(&title, inner, ink);
            }
        }
        let b = Rect::new(r.x + n as f32 * tw + 2.0, r.y + 8.0, 30.0, 30.0);
        self.cmd_button(Cmd::NewTab, b, 11.0, true, false);
    }

    /// The row above the files, put together from the list in the settings.
    pub fn draw_nav(&mut self, r: Rect) {
        let mut r = r.inset(8.0, 4.0);
        r.h = 34.0;
        let page = self.here().place.is_page();
        let mut tools: Vec<Tool> = self.cfg.toolbar.iter().filter_map(|t| Tool::parse(t)).filter(|t| !(page && *t == Tool::Filter)).collect();
        // Without an address nobody knows where they are.
        if !tools.contains(&Tool::Address) {
            tools.push(Tool::Address);
        }
        let roomy = r.w > 760.0;
        self.overflow.clear();
        // What matters least goes first when there isn't room for everything.
        while row_width(&tools, roomy, !self.overflow.is_empty()) > r.w {
            let Some(i) = (0..tools.len()).filter(|&i| tools[i] != Tool::Address).max_by_key(|&i| tools[i].rank(i)) else { break };
            if let Tool::Do(c) = tools.remove(i) {
                self.overflow.insert(0, c);
            }
        }
        let fixed = row_width(&tools, roomy, !self.overflow.is_empty()) - ADDRESS - if tools.contains(&Tool::Filter) { FILTER } else { 0.0 };
        let free = r.w - fixed;
        let filter = (free * 0.32).clamp(FILTER, 250.0);
        let address = if tools.contains(&Tool::Filter) { free - filter } else { free }.max(40.0);
        for i in 0..tools.len() {
            if i > 0 {
                r.cut_left(gap(tools[i - 1], tools[i]));
            }
            match tools[i] {
                Tool::Address => {
                    let b = r.cut_left(address);
                    self.draw_address(b);
                }
                Tool::Filter => {
                    let b = r.cut_left(filter);
                    self.draw_filter(b);
                }
                Tool::Do(Cmd::NewMenu) => {
                    let can = matches!(self.here().place, Place::Folder(_)) || self.here().caps.make_dir;
                    let b = r.cut_left(if roomy { NEW } else { SLOT });
                    self.ui.button(Wid::Do(Cmd::NewMenu), b, if roomy { "New" } else { "" }, Some(glyph::ADD), Button::Main, can);
                }
                Tool::Do(c) => {
                    let b = r.cut_left(SLOT).center(32.0, 32.0);
                    let (enabled, on) = self.tool_state(c);
                    let (size, tip) = (if matches!(c, Cmd::Back | Cmd::Forward | Cmd::Up) { 13.5 } else { 15.0 }, self.tip(c));
                    let icon = if c == Cmd::ViewMenu { self.here().view.mode.icon() } else { c.icon() };
                    self.ui.icon_button(Wid::Do(c), b, icon, size, &tip, enabled, on);
                }
            }
        }
        if !self.overflow.is_empty() {
            let b = r.cut_left(SLOT).center(32.0, 32.0);
            self.ui.icon_button(Wid::Overflow, b, glyph::MORE, 14.0, "More buttons", true, false);
        }
    }

    /// Whether a button can be used right now, and whether what it stands for is on.
    fn tool_state(&self, c: Cmd) -> (bool, bool) {
        let p = self.here();
        let page = p.place.is_page();
        match c {
            Cmd::Back => (!p.back.is_empty(), false),
            Cmd::Forward => (!p.next.is_empty(), false),
            Cmd::Up => (p.place.parent().is_some(), false),
            Cmd::Undo => (!self.undo.is_empty(), false),
            Cmd::Redo => (!self.redo.is_empty(), false),
            Cmd::Split => (true, self.tabs[self.tab].panes.len() > 1),
            Cmd::TogglePreview => (true, self.cfg.preview),
            Cmd::ToggleHidden => (true, self.cfg.show_hidden),
            Cmd::ToggleExt => (true, self.cfg.show_ext),
            Cmd::ToggleSidebar => (true, self.cfg.sidebar),
            Cmd::FullScreen => (true, self.full),
            Cmd::AsDetails | Cmd::AsTiles | Cmd::AsGrid => (!page, !page && p.view.mode.icon() == c.icon()),
            Cmd::SortMenu | Cmd::ViewMenu | Cmd::SelectAll | Cmd::Paste => (!page, false),
            c if super::palette::needs_files(c) => (p.picked.count > 0, false),
            _ => (true, false),
        }
    }

    /// The buttons that didn't fit, as a menu.
    pub fn overflow_items(&self) -> Vec<Item> {
        self.overflow.iter().map(|&c| self.item(c)).collect()
    }

    /// What can be done with the toolbar itself.
    pub fn toolbar_items(&self, c: Option<Cmd>) -> Vec<Item> {
        let mut out = Vec::new();
        if let Some(c) = c {
            out.push(Item::new(format!("Take \u{201c}{}\u{201d} off the toolbar", c.title().trim_end_matches('\u{2026}')), glyph::CLOSE, move |app| {
                app.cfg.toolbar.retain(|t| t != c.id());
                app.changed();
            }));
        }
        out.push(Item::sub("Add a button", glyph::ADD, self.tool_items()));
        out.push(Item::new("Change the toolbar\u{2026}", glyph::SETTINGS, |app| app.open_settings(2)).line());
        out
    }

    /// Everything that could still be put on the toolbar, in groups.
    pub fn tool_items(&self) -> Vec<Item> {
        let mut groups: Vec<Item> = Vec::new();
        for (title, icon, list) in super::keys::groups() {
            let items: Vec<Item> = list
                .iter()
                .copied()
                .filter(|c| !self.cfg.toolbar.iter().any(|t| t == c.id()) && !matches!(c, Cmd::ContextMenu | Cmd::MoreMenu | Cmd::Quit | Cmd::Open))
                .map(|c| {
                    Item::new(c.title(), c.icon(), move |app| {
                        // The colourful button stays at the end.
                        let at = app.cfg.toolbar.iter().position(|t| t == Cmd::NewMenu.id()).unwrap_or(app.cfg.toolbar.len());
                        app.cfg.toolbar.insert(at, c.id().into());
                        app.changed();
                    })
                })
                .collect();
            if !items.is_empty() {
                groups.push(Item::sub(title, icon, items));
            }
        }
        if !self.cfg.toolbar.iter().any(|t| t == "filter") {
            groups.insert(0, Item::new("Search in this folder", glyph::SEARCH, |app| {
                let at = app.cfg.toolbar.iter().position(|t| t == "address").map_or(0, |i| i + 1);
                app.cfg.toolbar.insert(at, "filter".into());
                app.changed();
            }));
        }
        groups
    }

    /// Narrows the list as you type. Enter looks in subfolders too.
    fn draw_filter(&mut self, r: Rect) {
        let App { ui, tabs, tab, cfg, world, focus, .. } = self;
        let side = tabs[*tab].active as u8;
        let p = tabs[*tab].pane_mut();
        let hint = format!("Search {}", Names { cfg, world }.title(&p.place));
        let on = *focus == Focus::Filter;
        ui.field_box(r, on);
        let mut r = r.inset(10.0, 0.0);
        let c = if on || !p.filter.text.is_empty() { ui.t.link } else { ui.t.text3 };
        let icon = r.cut_left(14.0);
        ui.c.icon(glyph::SEARCH, icon, 13.0, c);
        r.cut_left(8.0);
        if !p.filter.text.is_empty() {
            let b = r.cut_right(20.0).center(20.0, 20.0);
            ui.icon_button(Wid::FilterClear(side), b, glyph::CLOSE, 8.0, "", true, false);
            r.cut_right(4.0);
        }
        let style = ui.f.body;
        ui.field(Wid::SearchBox, &mut p.filter, r, &hint, on, style);
    }

    fn draw_address(&mut self, r: Rect) {
        let typing = self.focus == Focus::Path;
        self.ui.field_box(r, typing);
        if typing {
            let App { ui, path, .. } = self;
            let mut b = r.inset(10.0, 0.0);
            let icon = b.cut_left(16.0);
            let c = ui.t.link;
            ui.c.icon(glyph::FOLDER, icon, 14.0, c);
            b.cut_left(8.0);
            let style = ui.f.body;
            ui.field(Wid::PathField, &mut path.field, b, "Type a path, a program or a GitHub link", true, style);
            return;
        }
        let side = self.tabs[self.tab].active as u8;
        self.ui.hit_with(Wid::PathBlank(side), r, Cursor::Text, None);
        let mut b = r;
        let again = b.cut_right(34.0).center(28.0, 28.0);
        let loading = matches!(self.here().state, State::Loading) && self.ui.now - self.here().since > 0.3;
        self.cmd_button(Cmd::Refresh, again, 12.5, true, loading);
        self.draw_crumbs(side, b);
    }

    /// The path as buttons. Also used above each half of a split view.
    pub fn draw_crumbs(&mut self, side: u8, r: Rect) {
        let App { ui, tabs, tab, cfg, world, .. } = self;
        let names = Names { cfg, world };
        let place = &tabs[*tab].panes[side as usize].place;
        let trail = place.trail();
        let mut r = r.inset(10.0, 0.0);
        let icon = r.cut_left(16.0);
        let c = ui.t.link;
        ui.c.icon(names.glyph(trail.first().filter(|_| matches!(place, Place::Folder(_))).unwrap_or(place)), icon, 14.0, c);
        r.cut_left(4.0);
        let style = ui.f.body;
        let titles: Vec<String> = trail.iter().map(|p| names.title(p)).collect();
        let widths: Vec<f32> = titles.iter().map(|t| ui.c.measure(t, style).min(220.0) + 15.0).collect();
        const GAP: f32 = 13.0;
        // Drop crumbs from the left until the rest fits.
        let mut from = 0;
        let total = |from: usize| widths[from..].iter().map(|w| w + GAP).sum::<f32>() + if from > 0 { 24.0 + GAP } else { 0.0 };
        while from + 1 < widths.len() && total(from) > r.w {
            from += 1;
        }
        let mut x = r.x;
        let arrow = |ui: &mut crate::ui::Ui, x: f32, i: u8| {
            let id = Wid::CrumbNext(side, i);
            let b = Rect::new(x - 1.0, r.cy() - 13.0, GAP + 2.0, 26.0);
            ui.hit(id, b);
            ui.wash(id, b, 5.0);
            let c = ui.t.text3;
            ui.c.icon(glyph::RIGHT, b, 7.5, c);
        };
        if from > 0 {
            let b = Rect::new(x, r.cy() - 13.0, 24.0, 26.0);
            ui.icon_button(Wid::Crumb(side, MORE_CRUMBS), b, glyph::MORE, 13.0, "Folders above", true, false);
            x += 24.0;
            arrow(ui, x, from as u8 - 1);
            x += GAP;
        }
        for i in from..titles.len() {
            let last = i + 1 == titles.len();
            let w = widths[i].min((r.right() - x).max(20.0));
            let b = Rect::new(x, r.cy() - 13.0, w, 26.0);
            let id = Wid::Crumb(side, i as u8);
            ui.hit(id, b);
            ui.wash(id, b, 6.0);
            let g = ui.glow(id);
            let c = if last { ui.t.text } else { ui.t.text2.mix(ui.t.text, g) };
            ui.c.text(&titles[i], b.inset(7.0, 0.0), style, Align::Left, c);
            x += w;
            if x + GAP < r.right() && (!last || matches!(place, Place::Folder(_))) {
                arrow(ui, x, i as u8);
                x += GAP;
            }
        }
    }

    /// Suggestions under the address bar.
    pub fn draw_path_hints(&mut self) {
        if self.focus != Focus::Path || self.path.hints.is_empty() {
            return;
        }
        let App { ui, path, .. } = self;
        let Some(f) = ui.rect_of(Wid::PathField) else { return };
        let r = Rect::new(f.x - 34.0, f.bottom() + 4.0, f.w + 44.0, path.hints.len() as f32 * 30.0 + 10.0);
        ui.panel(r, 10.0);
        ui.hit(Wid::Solid, r);
        for (i, h) in path.hints.iter().enumerate() {
            let b = Rect::new(r.x + 5.0, r.y + 5.0 + i as f32 * 30.0, r.w - 10.0, 30.0);
            let id = Wid::PathHint(i as u8);
            ui.hit(id, b);
            if path.at == Some(i) {
                let c = ui.t.select;
                ui.c.round(b, 6.0, c);
            } else {
                ui.wash(id, b, 6.0);
            }
            let mut t = b.inset(10.0, 0.0);
            let icon = t.cut_left(16.0);
            let (c, ink) = (ui.t.text3, ui.t.text);
            ui.c.icon(glyph::FOLDER, icon, 13.0, c);
            t.cut_left(8.0);
            ui.text(&h.to_string_lossy(), t, ink);
        }
    }

    pub fn draw_status(&mut self, r: Rect) {
        let App { ui, tabs, tab, world, .. } = self;
        let p = tabs[*tab].pane();
        let mut r = r.inset(16.0, 0.0);
        if p.place.is_page() {
            return;
        }
        let (c2, c3) = (ui.t.text2, ui.t.text3);
        // How the list is shown, on the right.
        let mode = p.view.mode;
        for (m, cmd) in [(Mode::Columns, Cmd::AsColumns), (Mode::Grid, Cmd::AsGrid), (Mode::Tiles, Cmd::AsTiles), (Mode::Details, Cmd::AsDetails)] {
            let b = r.cut_right(28.0).center(26.0, 22.0);
            let (on, id) = (m == mode, Wid::Do(cmd));
            ui.hit_with(id, b, Cursor::Arrow, Some(cmd.title()));
            ui.wash(id, b, 5.0);
            let g = ui.glow(id);
            let c = if on { ui.t.link } else { c3.mix(c2, g) };
            ui.c.icon(m.icon(), b, 13.0, c);
        }
        if mode == Mode::Grid && r.w > 420.0 {
            r.cut_right(10.0);
            let b = r.cut_right(96.0);
            draw_slider(ui, Wid::Zoom, b, (p.view.icon - 48.0) / (256.0 - 48.0));
        }
        r.cut_right(16.0);
        if let Some(d) = p.place.folder().and_then(|f| world.drive_of(f)).filter(|d| d.total > 0 && r.w > 460.0) {
            let s = format!("{} free", fmt::size(d.free));
            let f = ui.f.small;
            let w = ui.c.measure(&s, f);
            let b = r.cut_right(w + 2.0);
            ui.small(&s, b, c3);
            r.cut_right(16.0);
        }
        let mut say = |s: &str, c: Color| {
            let w = ui.small(s, r, c);
            r.cut_left(w + 14.0);
        };
        let n = p.len() as u64;
        if p.picked.count > 0 {
            let (mut size, mut unknown) = (0u64, false);
            for i in p.picked.iter() {
                match p.list.entries[i].known_size() {
                    Some(s) => size += s,
                    None => unknown = true,
                }
            }
            say(&format!("{} of {} selected", fmt::count(p.picked.count as u64), fmt::count(n)), c2);
            if size > 0 || !unknown {
                say(&format!("{}{}", fmt::size(size), if unknown { " and folders" } else { "" }), c3);
            }
        } else if !matches!(p.state, State::Failed { .. }) {
            say(&fmt::plural(n, "item", "items"), c3);
        }
        if !p.note.is_empty() {
            say(&p.note, c3);
        }
        if let Some(branch) = p.extra.branch.clone().filter(|_| r.w >= 110.0) {
            self.draw_branch(r, branch);
        }
    }
}

/// A thin track with a round handle. `v` runs from 0 to 1.
pub fn draw_slider(ui: &mut crate::ui::Ui, id: Wid, r: Rect, v: f32) {
    let v = v.clamp(0.0, 1.0);
    ui.hit(id, r);
    let g = if ui.down == id { 1.0 } else { ui.glow(id) };
    let track = Rect::new(r.x + 7.0, r.cy() - 1.5, r.w - 14.0, 3.0);
    let (back, fill) = (ui.t.text3.a(0.35), ui.t.link);
    ui.c.round(track, 1.5, back);
    ui.c.round(Rect::new(track.x, track.y, track.w * v, 3.0), 1.5, fill);
    let d = 11.0 + 2.0 * g;
    ui.c.round(Rect::new(track.x + track.w * v - d * 0.5, r.cy() - d * 0.5, d, d), d * 0.5, fill);
}

/// Where on a slider the mouse is.
pub fn slider_at(r: Rect, x: f32) -> f32 {
    ((x - r.x - 7.0) / (r.w - 14.0).max(1.0)).clamp(0.0, 1.0)
}

impl Mode {
    pub fn icon(self) -> char {
        match self {
            Mode::Details => glyph::LIST,
            Mode::Tiles => glyph::TILES,
            Mode::Grid => glyph::GRID,
            Mode::Columns => glyph::BESIDE,
        }
    }
}
