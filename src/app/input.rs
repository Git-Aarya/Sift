//! What the mouse and keyboard do.

use gfx::Rect;

use super::chrome::slider_at;
use super::files::marquee;
use super::form::Press;
use super::place::Place;
use super::remote::Inner;
use super::side::{gap_at, What};
use super::{Act, App, Focus, Grab};
use crate::cmd::{Cmd, Key};
use crate::config::{Column, Mode, Typing};
use crate::sys::data::Data;
use crate::sys::drag::Held;
use crate::ui::field::Move;
use crate::ui::wid::Bar;
use crate::ui::{Field, Scroll, Wid};

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mouse {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

/// How far the mouse moves before a press becomes a drag.
const SLOP: f32 = 5.0;
/// After so many seconds without a letter, the next one starts another name to jump to.
const PAUSE: f64 = 0.9;

impl App {
    /// A point in the window as a point in a list's content.
    fn in_list(&self, side: u8, x: f32, y: f32) -> (f32, f32) {
        match self.tabs[self.tab].panes.get(side as usize) {
            Some(p) => (x, y - p.area.y + p.scroll.at),
            None => (x, y),
        }
    }

    pub fn activate(&mut self, side: u8) {
        let t = &mut self.tabs[self.tab];
        if t.active != side as usize && (side as usize) < t.panes.len() {
            t.active = side as usize;
            self.focus = Focus::Files;
        }
    }

    /// What is under the mouse. The picture may still show a side that was just closed.
    pub fn under(&self, x: f32, y: f32) -> Wid {
        let id = self.ui.at(x, y);
        if self.is_there(id) { id } else { Wid::None }
    }
    fn is_there(&self, id: Wid) -> bool {
        id.side().is_none_or(|s| (s as usize) < self.tabs[self.tab].panes.len())
    }

    /// Finishes whatever was being typed when attention moves elsewhere.
    pub fn leave_fields(&mut self) {
        // A dialog keeps the keyboard until it is closed.
        if !self.dialogs.is_empty() || self.palette.is_some() {
            return;
        }
        match self.focus {
            Focus::Rename => self.finish_rename(true),
            Focus::Path | Focus::Filter | Focus::Form | Focus::Palette | Focus::Side => self.focus = Focus::Files,
            Focus::Files => {}
        }
    }

    pub fn mouse_move(&mut self, x: f32, y: f32) {
        self.ui.mouse = Some((x, y));
        match self.grab.clone() {
            Grab::None => {}
            Grab::Rows { at, side, right, .. } => {
                if (x - at.0).hypot(y - at.1) > SLOP {
                    self.grab = Grab::None;
                    self.ui.down = Wid::None;
                    let Some(p) = self.tabs[self.tab].panes.get(side as usize) else { return };
                    if p.on_disk() {
                        let files = p.chosen_paths();
                        if !files.is_empty() {
                            self.acts.push(Act::Drag(files, right));
                        }
                    } else if let Some(inner) = Inner::of(p) {
                        self.carry(inner);
                    }
                }
            }
            Grab::Carry => {
                self.drag_over(&[], x, y, Held::default());
            }
            Grab::Shelf { n, at } => {
                if (x - at.0).hypot(y - at.1) > SLOP {
                    self.grab = Grab::None;
                    self.ui.down = Wid::None;
                    let files = self.shelf_drag(n);
                    if !files.is_empty() {
                        self.acts.push(Act::Drag(files, false));
                    }
                }
            }
            Grab::Marquee { side, from, keep } => {
                self.edge_scroll(side, y);
                let at = self.in_list(side, x, y);
                let Some(p) = self.side_pane(side) else { return };
                let mut r = marquee(from, at);
                r.x -= p.area.x;
                p.picked.clear();
                keep.iter().filter(|&&i| i < p.list.len()).for_each(|&i| p.picked.set(i, true));
                // The list may have become shorter since it was drawn.
                for pos in p.flow.touched(r).into_iter().filter(|&pos| pos < p.order.len()) {
                    let i = p.order[pos] as usize;
                    p.picked.set(i, true);
                }
                self.picked_at = self.ui.now;
            }
            Grab::Bar { bar, grab } => {
                if let Some((s, r)) = self.scroll_of(bar) {
                    s.drag(r, y, grab);
                }
            }
            Grab::SideEdge => {
                let w = self.ui.c.size().0;
                self.cfg.sidebar_width = if self.cfg.sidebar_right { w - x } else { x }.clamp(170.0, 420.0);
                self.save_at = Some(self.ui.now + 0.8);
            }
            Grab::PreviewEdge => {
                let ((w, h), r) = (self.ui.c.size(), self.look.pane);
                if self.cfg.preview_below {
                    self.cfg.preview_height = (r.bottom() - y - 4.0).clamp(140.0, (h * 0.65).max(140.0));
                } else {
                    self.cfg.preview_width = (r.right() - x - 4.0).clamp(220.0, (w * 0.65).max(220.0));
                }
                self.save_at = Some(self.ui.now + 0.8);
            }
            Grab::Look { at, pan } => self.look_drag(at, pan, x, y),
            Grab::StripEdge { side, n } => {
                if let Some(a) = self.side_pane(side).map(|p| &p.across) {
                    // All of them are equally wide, so the one that is dragged moves by all before it.
                    let w = (x - a.area.x + a.scroll.at) / (n as f32 + 1.0);
                    self.cfg.column_width = w.clamp(150.0, 520.0).round();
                    self.save_at = Some(self.ui.now + 0.8);
                }
            }
            Grab::PaneEdge => {
                let t = &mut self.tabs[self.tab];
                let (a, b) = (t.panes[0].area, t.panes[t.panes.len() - 1].area);
                t.share = ((x - a.x) / (b.right() - a.x).max(1.0)).clamp(0.2, 0.8);
            }
            Grab::Column { side, col, from, width } => {
                let Some(p) = self.tabs[self.tab].panes.get(side as usize) else { return };
                let cols = super::files::columns(p, &self.cfg, p.area.w - 12.0);
                if let Some(c) = cols.get(col as usize - 1) {
                    self.cfg.widths.insert(c.id.title().into(), (width + from - x).clamp(48.0, 900.0));
                    self.save_at = Some(self.ui.now + 0.8);
                }
            }
            Grab::Head { side, id, at, moved } => {
                if moved || (x - at).abs() > SLOP {
                    self.grab = Grab::Head { side, id, at, moved: true };
                    self.move_column(side, id, x);
                }
            }
            Grab::Tab { from, at, moved } => {
                if !moved && (x - at - self.strip.x(from)).abs() < SLOP {
                    return;
                }
                // Swap with a neighbour once the middle of the dragged tab passes it.
                let to = self.strip.place_at(x - at);
                if to != from && to.max(from) < self.tabs.len() {
                    let t = self.tabs.remove(from);
                    self.tabs.insert(to, t);
                    self.tab = to;
                    self.strip.on = to;
                    self.ui.down = Wid::Tab(to as u16);
                }
                self.grab = Grab::Tab { from: to, at, moved: true };
            }
            Grab::Pin { section, from, at, moved } => {
                if moved || (y - at).abs() > SLOP {
                    self.grab = Grab::Pin { section, from, at, moved: true };
                }
            }
            Grab::Slide(i) => self.slide_to(i, x, y),
            Grab::Order { list, row, at, moved } => {
                if moved || (y - at).abs() > SLOP {
                    self.drag_row(list, row, at, y);
                }
            }
            Grab::Text(id) => {
                if let Some((f, c)) = self.field_of(id) {
                    f.caret = f.index_at(c, x, y);
                }
            }
            Grab::Zoom => self.zoom_to(x),
        }
    }

    pub fn mouse_leave(&mut self) {
        if self.grab == Grab::None {
            self.ui.mouse = None;
        }
    }

    /// Lets a column change places with the one next to it, once the mouse is past the middle of that.
    fn move_column(&mut self, side: u8, id: Column, x: f32) {
        let Some(p) = self.tabs[self.tab].panes.get(side as usize) else { return };
        let cols = super::files::columns(p, &self.cfg, p.area.w - 12.0);
        let Some(i) = cols.iter().position(|c| c.id == id) else { return };
        let middle = |i: usize| Some(self.ui.rect_of(Wid::Head(side, i as u8 + 1))?.cx());
        let to = if i > 0 && middle(i - 1).is_some_and(|m| x < m) {
            i - 1
        } else if i + 1 < cols.len() && middle(i + 1).is_some_and(|m| x > m) {
            i + 1
        } else {
            return;
        };
        // Some that are chosen may not fit right now, so places are counted among all of them.
        let all = &mut self.cfg.columns;
        let place = |all: &[Column], id| all.iter().position(|c| *c == id);
        if let (Some(from), Some(to)) = (place(all, id), place(all, cols[to].id)) {
            all.remove(from);
            all.insert(to, id);
        }
    }

    fn zoom_to(&mut self, x: f32) {
        if let Some(r) = self.ui.rect_of(Wid::Zoom) {
            let v = slider_at(r, x);
            self.set_view(|w| w.icon = (48.0 + v * (256.0 - 48.0)).round());
        }
    }

    /// Scrolls when a drag reaches the top or bottom of a list.
    pub fn edge_scroll(&mut self, side: u8, y: f32) {
        let dt = self.ui.dt;
        if let Some(p) = self.side_pane(side) {
            let d = if y < p.area.y + 24.0 { y - p.area.y - 24.0 } else { (y - p.area.bottom() + 24.0).max(0.0) };
            if d != 0.0 {
                let to = p.scroll.to + d.clamp(-80.0, 80.0) * 12.0 * dt;
                p.scroll.jump(to);
                self.ui.moving = true;
            }
        }
    }

    /// A scrolling area and where its bar is.
    fn scroll_of(&mut self, bar: Bar) -> Option<(&mut Scroll, Rect)> {
        match bar {
            Bar::Side => Some((&mut self.side.scroll, self.side.area)),
            Bar::Pane(s) => self.side_pane(s).map(|p| (&mut p.scroll, p.compare.as_ref().map_or(p.area, |c| c.body))),
            Bar::Strip(s, n) => {
                let t = &mut self.tabs[self.tab];
                let id = t.panes.get(s as usize)?.id;
                t.strips.iter_mut().find(|p| p.owner == id && p.column == n).map(|p| (&mut p.scroll, p.area))
            }
            Bar::Menu(l) => self.menu_scroll(l),
            Bar::Dialog => self.dialog_scroll(),
            Bar::Palette => self.palette.as_mut().map(|p| (&mut p.scroll, p.area)),
            Bar::Preview => self.look.now.as_mut().map(|v| (&mut v.scroll, v.area)),
            Bar::Note(n) => self.notes.scroll(n),
            Bar::Field(name) => self.form.fields.get_mut(name).and_then(|f| f.lines.as_mut().map(|l| (&mut l.scroll, f.area))),
        }
    }

    pub(super) fn field_of(&mut self, id: Wid) -> Option<(&mut Field, &mut gfx::Canvas)> {
        let f = match id {
            Wid::SearchBox => &mut self.tabs[self.tab].pane_mut().filter,
            Wid::PathField => &mut self.path.field,
            Wid::RenameField => &mut self.rename.as_mut()?.field,
            Wid::PaletteField => &mut self.palette.as_mut()?.field,
            Wid::Field(name) => self.form.fields.get_mut(name)?,
            _ => return None,
        };
        Some((f, &mut self.ui.c))
    }

    /// The field that is being typed in.
    fn typing_in(&self) -> Option<Wid> {
        if self.palette.is_some() {
            return Some(Wid::PaletteField);
        }
        if self.in_form() {
            return Some(self.ui.focus).filter(|f| matches!(f, Wid::Field(_)));
        }
        match self.focus {
            Focus::Files | Focus::Form | Focus::Palette | Focus::Side => None,
            Focus::Filter => Some(Wid::SearchBox),
            Focus::Path => Some(Wid::PathField),
            Focus::Rename => Some(Wid::RenameField),
        }
    }

    pub fn mouse_down(&mut self, b: Mouse, x: f32, y: f32, clicks: u8, m: Mods) {
        self.letters = None;
        self.ui.mouse = Some((x, y));
        (self.ui.show_focus, self.ui.by_key) = (false, false);
        let mut id = self.under(x, y);
        if self.menu.is_some() && !matches!(id, Wid::Menu(..) | Wid::Swatch(..) | Wid::Solid | Wid::Bar(Bar::Menu(_))) {
            // Clicking outside closes the menu, and then acts on whatever is there. Clicking the
            // button that opened it only closes it.
            let owner = self.menu.as_ref().map(|m| m.owner).unwrap_or_default();
            self.menu = None;
            // A dialog below the menu has one of these too.
            let cut = self.ui.hits.iter().rposition(|h| h.id == Wid::Scrim).unwrap_or(self.ui.hits.len());
            self.ui.hits.truncate(cut);
            id = self.under(x, y);
            if owner != Wid::None && id == owner {
                return;
            }
        }
        if matches!(b, Mouse::Left | Mouse::Right) {
            id = self.into_column(id);
        }
        self.ui.hot = id;
        // A page in the other half of a split view.
        if self.dialogs.is_empty() && matches!(id, Wid::Act(_) | Wid::Slide(_) | Wid::Grip(..) | Wid::Field(_)) {
            if let Some(side) = super::page::side_of(&self.tabs[self.tab].panes, x, y) {
                self.activate(side);
            }
        }
        match b {
            Mouse::Back | Mouse::Forward => {
                if self.look.open {
                    self.look_step(if b == Mouse::Forward { 1 } else { -1 });
                } else if self.dialogs.is_empty() && self.palette.is_none() {
                    self.go_back(b == Mouse::Forward);
                }
                return;
            }
            _ => self.ui.down = id,
        }
        if b == Mouse::Middle {
            return;
        }
        if !matches!(id, Wid::SearchBox | Wid::PathField | Wid::RenameField | Wid::PathHint(_) | Wid::Menu(..) | Wid::Solid | Wid::FilterClear(_)) {
            let filter = self.focus == Focus::Filter && matches!(id, Wid::Row(..));
            if !filter {
                self.leave_fields();
            }
            // Typing still goes to the filter, but shortcuts are for the files now.
            self.on_rows = true;
        }
        // Text stays marked while a menu or a button does something with it.
        if !matches!(id, Wid::Look(_) | Wid::Menu(..) | Wid::Solid | Wid::Bar(Bar::Preview)) {
            self.look_unmark();
        }
        if b == Mouse::Left && self.dialogs.is_empty() && self.palette.is_none() && self.compare_press(id, clicks, m) {
            self.ui.down = Wid::None;
            return;
        }
        if b == Mouse::Right {
            match id {
                Wid::Row(side, pos) => {
                    self.activate(side);
                    let p = self.here_mut();
                    if (pos as usize) < p.len() && !p.is_picked(pos as usize) {
                        p.pick_only(pos as usize);
                    }
                    // Dragging with this button asks at the end what to do.
                    if p.on_disk() {
                        self.find_tools();
                        self.grab = Grab::Rows { side, pos: pos as usize, at: (x, y), was_picked: false, right: true };
                    }
                }
                Wid::Blank(side) => {
                    self.activate(side);
                    self.here_mut().pick_none();
                    // The menu opens when the button goes up.
                    self.find_new_kinds();
                }
                _ => {}
            }
            return;
        }
        match id {
            Wid::Tab(i) => {
                self.show_tab(i as usize);
                // It may be wider now, and somewhere else.
                self.strip.on = self.tab;
                self.strip.reveal();
                self.grab = Grab::Tab { from: self.tab, at: x - self.strip.x(self.tab), moved: false };
            }
            Wid::Side(i) => {
                if let Some((section, from)) = self.side.rows.get(i as usize).and_then(|r| Some((r.section, r.own?))) {
                    self.grab = Grab::Pin { section, from, at: y, moved: false };
                }
            }
            Wid::Row(side, pos) => self.press_row(side, pos as usize, x, y, clicks, m),
            Wid::Blank(side) => {
                self.activate(side);
                let from = self.in_list(side, x, y);
                let p = self.here_mut();
                let list = p.area.contains(x, y);
                let keep: Vec<usize> = if m.ctrl || m.shift { p.picked.iter().collect() } else { Vec::new() };
                if keep.is_empty() {
                    p.pick_none();
                }
                if clicks == 2 && list && !m.ctrl {
                    self.ui.down = Wid::None;
                    self.go_up();
                } else if list && !p.order.is_empty() {
                    self.grab = Grab::Marquee { side, from, keep };
                }
            }
            Wid::Bar(bar) => {
                if let Some((s, r)) = self.scroll_of(bar) {
                    let grab = s.grab(r, y);
                    self.grab = Grab::Bar { bar, grab };
                }
            }
            // Its menu opens when the button goes up, and this takes a moment.
            Wid::Do(Cmd::NewMenu) => self.find_new_kinds(),
            // Only folders have columns that people choose, and names always come first.
            Wid::Head(side, c) if c > 0 => {
                let p = &self.tabs[self.tab].panes[side as usize];
                if let (Place::Folder(_), Some(col)) = (&p.place, super::files::columns(p, &self.cfg, p.area.w - 12.0).get(c as usize - 1)) {
                    self.grab = Grab::Head { side, id: col.id, at: x, moved: false };
                }
            }
            Wid::SideEdge => self.grab = Grab::SideEdge,
            Wid::PreviewEdge => self.grab = Grab::PreviewEdge,
            Wid::Look(0) => self.look_press(x, y, clicks, m),
            Wid::Shelf(n) => self.shelf_press(n, x, y),
            Wid::PaneEdge => self.grab = Grab::PaneEdge,
            Wid::StripEdge(side, n) => self.grab = Grab::StripEdge { side, n },
            Wid::HeadEdge(side, c) => {
                let p = &self.tabs[self.tab].panes[side as usize];
                if let Some(col) = super::files::columns(p, &self.cfg, p.area.w - 12.0).get(c as usize - 1) {
                    if clicks == 2 {
                        self.cfg.widths.remove(col.id.title());
                        self.changed();
                    } else {
                        self.grab = Grab::Column { side, col: c, from: x, width: col.w };
                    }
                }
            }
            Wid::Act(_) | Wid::Line(_) | Wid::DialogOk | Wid::DialogCancel | Wid::DialogOther => {
                self.focus = Focus::Form;
                self.ui.focus = id;
            }
            Wid::Slide(i) => {
                self.focus = Focus::Form;
                self.ui.focus = id;
                self.grab = Grab::Slide(i);
                self.slide_to(i, x, y);
            }
            Wid::Grip(list, row) => self.grip(list, row, y),
            Wid::SearchBox | Wid::PathField | Wid::RenameField | Wid::PaletteField | Wid::Field(_) => {
                match id {
                    Wid::SearchBox => {
                        self.focus = Focus::Filter;
                        self.on_rows = false;
                    }
                    Wid::Field(_) => {
                        self.focus = Focus::Form;
                        self.ui.focus = id;
                    }
                    _ => {}
                }
                let now = self.ui.now;
                if let Some((f, c)) = self.field_of(id) {
                    let i = f.index_at(c, x, y);
                    f.touched = now;
                    match clicks {
                        2 => {
                            let (a, b) = f.word_at(i);
                            f.select(a, b);
                        }
                        3 => f.select_all(),
                        _ => {
                            f.caret = i;
                            if !m.shift {
                                f.anchor = i;
                            }
                        }
                    }
                }
                self.grab = Grab::Text(id);
            }
            Wid::Zoom => {
                self.grab = Grab::Zoom;
                self.zoom_to(x);
            }
            _ => {}
        }
    }

    fn press_row(&mut self, side: u8, pos: usize, x: f32, y: f32, clicks: u8, m: Mods) {
        self.activate(side);
        self.picked_at = self.ui.now;
        let at = self.ui.now;
        let p = self.here_mut();
        p.across.hold(at);
        if pos >= p.len() {
            return;
        }
        let was_picked = p.is_picked(pos);
        if m.shift {
            p.pick_to(pos, m.ctrl);
        } else if m.ctrl {
            p.pick_toggle(pos);
        } else {
            // Keep a larger selection for now: this may be the start of dragging all of it.
            if !was_picked {
                p.pick_only(pos);
            }
            p.cursor = Some(pos);
            p.anchor = pos;
            if clicks == 2 && !self.cfg.single_click {
                self.ui.down = Wid::None;
                self.here_mut().pick_only(pos);
                self.run(Cmd::Open);
                return;
            }
        }
        self.grab = Grab::Rows { side, pos, at: (x, y), was_picked: was_picked && !m.ctrl && !m.shift, right: false };
    }

    pub fn mouse_up(&mut self, b: Mouse, x: f32, y: f32, m: Mods) {
        self.ui.mouse = Some((x, y));
        let id = self.under(x, y);
        let down = std::mem::take(&mut self.ui.down);
        let grab = std::mem::take(&mut self.grab);
        self.ui.hot = id;
        if b == Mouse::Left {
            match grab {
                Grab::Rows { side, pos, was_picked, .. } => {
                    if self.tabs[self.tab].active != side as usize || self.here().cursor != Some(pos) {
                        return;
                    }
                    let p = self.here_mut();
                    // The press was a click after all, so it selects just this one.
                    if was_picked && p.picked.count > 1 && pos < p.len() {
                        p.pick_only(pos);
                    }
                    if self.cfg.single_click && !m.ctrl && !m.shift && id == Wid::Row(side, pos as u32) {
                        self.run(Cmd::Open);
                    }
                    return;
                }
                Grab::Pin { section, from, moved: true, .. } => {
                    if let Some((to, _)) = gap_at(&self.side, section, y) {
                        self.move_in_side(section, from, to);
                    }
                    return;
                }
                Grab::Head { moved: true, .. } => return self.changed(),
                Grab::Carry => return self.drop_carried(),
                Grab::Order { list, row, moved: false, .. } => return self.open_row(list, row),
                Grab::Tab { moved: true, .. } | Grab::Marquee { .. } | Grab::Bar { .. } | Grab::SideEdge | Grab::PreviewEdge | Grab::PaneEdge | Grab::StripEdge { .. } | Grab::Column { .. } | Grab::Text(_) | Grab::Slide(_) | Grab::Order { .. } | Grab::Look { .. } | Grab::Zoom => return,
                _ => {}
            }
        }
        if down != id || id == Wid::None {
            return;
        }
        match b {
            Mouse::Left => self.click(id, m),
            Mouse::Middle => match id {
                Wid::Tab(i) => self.close_tab(i as usize),
                Wid::Side(i) => {
                    if let Some(p) = self.side.rows.get(i as usize).and_then(|r| r.place()).cloned() {
                        self.add_tab(vec![p], false);
                    }
                }
                Wid::Crumb(side, i) => {
                    if let Some(p) = self.tabs[self.tab].panes[side as usize].place.trail().get(i as usize).cloned() {
                        self.add_tab(vec![p], false);
                    }
                }
                Wid::Row(side, pos) => {
                    self.activate(side);
                    if let Some(p) = self.enter(pos as usize) {
                        self.add_tab(vec![p], false);
                    }
                }
                Wid::Strip(side, n, pos) => {
                    if let Some(p) = self.strip(side, n).and_then(|s| s.inside(pos as usize)) {
                        self.add_tab(vec![p], false);
                    }
                }
                Wid::PaletteRow(i) => self.palette_open(i as usize, Mods { shift: true, ..m }),
                Wid::Act(_) => {
                    if let Some(p) = self.place_of(id).cloned() {
                        self.add_tab(vec![p], false);
                    }
                }
                _ => {}
            },
            Mouse::Right => self.right_click(id),
            _ => {}
        }
    }

    fn right_click(&mut self, id: Wid) {
        match id {
            Wid::PaletteRow(i) => self.palette_menu(i as usize, true),
            Wid::Look(0) | Wid::LookRow(_) | Wid::Link(_) => self.look_menu(),
            Wid::Act(_) => self.form_menu(id),
            Wid::Shelf(n) => self.shelf_menu(n),
            Wid::Do(c) if self.cfg.toolbar.iter().any(|t| t == c.id()) => {
                let items = self.toolbar_items(Some(c));
                self.menu_at_mouse(items);
            }
            Wid::Overflow => {
                let items = self.toolbar_items(None);
                self.menu_at_mouse(items);
            }
            Wid::Row(..) => {
                let items = self.file_items();
                self.menu_at_mouse(items);
            }
            Wid::Blank(_) if !self.here().place.is_page() => {
                let items = self.blank_items();
                self.menu_at_mouse(items);
            }
            Wid::Head(..) => {
                let items = self.column_items();
                self.menu_at_mouse(items);
            }
            Wid::Tab(i) => {
                let items = self.tab_items(i as usize);
                self.menu_at_mouse(items);
            }
            Wid::Side(i) => {
                let items = self.side_items(i as usize);
                self.menu_at_mouse(items);
            }
            Wid::SideFold(_) | Wid::SideBlank => {
                let items = self.section_items();
                self.menu_at_mouse(items);
            }
            _ => {}
        }
    }

    pub fn click(&mut self, id: Wid, m: Mods) {
        if !self.is_there(id) {
            return;
        }
        match id {
            Wid::Do(c) => self.run_from(c, id),
            Wid::Overflow => {
                let (items, from) = (self.overflow_items(), self.ui.rect_of(id).unwrap_or_default());
                self.open_menu(items, from, id);
            }
            Wid::Minimize => self.acts.push(Act::Minimize),
            Wid::Maximize => self.acts.push(Act::Maximize),
            Wid::CloseWindow => self.acts.push(Act::Close),
            Wid::TabClose(i) => self.close_tab(i as usize),
            Wid::Side(i) => {
                let Some(r) = self.side.rows.get(i as usize) else { return };
                match &r.what {
                    What::Go(p) => {
                        let p = p.clone();
                        if m.ctrl {
                            self.add_tab(vec![p], true);
                        } else {
                            self.go(p);
                        }
                    }
                    What::Do(c) => self.run_from(*c, id),
                    What::Workspace(i) => self.open_workspace(*i),
                    What::Head { .. } => {}
                }
            }
            Wid::SideFold(i) => {
                let Some(r) = self.side.rows.get(i as usize) else { return };
                let id = r.section;
                if self.cfg.folded.iter().any(|f| f == id) {
                    self.cfg.folded.retain(|f| f != id);
                } else {
                    self.cfg.folded.push(id.into());
                }
                self.changed();
            }
            Wid::Crumb(side, super::chrome::MORE_CRUMBS) => self.open_crumbs(side, super::chrome::MORE_CRUMBS, id),
            Wid::Crumb(side, i) => {
                self.activate(side);
                match self.here().place.trail().get(i as usize).cloned() {
                    // There is only one, and it is what was typed.
                    Some(Place::Search { .. }) => self.run(Cmd::EditPath),
                    Some(p) => self.go(p),
                    None => {}
                }
            }
            Wid::CrumbNext(side, i) => self.open_crumbs(side, i, id),
            Wid::PathBlank(_) => self.run(Cmd::EditPath),
            Wid::PathHint(i) => {
                if let Some(p) = self.path.hints.get(i as usize).cloned() {
                    self.focus = Focus::Files;
                    self.go(Place::Folder(p));
                }
            }
            Wid::FilterClear(_) => {
                let App { tabs, tab, cfg, .. } = self;
                let p = tabs[*tab].pane_mut();
                p.filter.set("");
                p.set_filter(cfg);
                self.focus = Focus::Files;
            }
            Wid::RowCheck(side, pos) => {
                if self.tabs[self.tab].panes.get(side as usize).is_none_or(|p| pos as usize >= p.len()) {
                    return;
                }
                self.activate(side);
                self.picked_at = self.ui.now;
                self.here_mut().pick_toggle(pos as usize);
            }
            Wid::Group(side, g) => {
                self.activate(side);
                let p = self.here_mut();
                let Some(start) = p.groups.get(g as usize).map(|s| s.start) else { return };
                let end = p.groups.get(g as usize + 1).map(|s| s.start).unwrap_or(p.len());
                if !m.ctrl {
                    p.pick_none();
                }
                for pos in start..end {
                    let i = p.row(pos);
                    p.picked.set(i, true);
                }
                p.cursor = Some(start);
                p.anchor = start;
            }
            Wid::Head(side, c) => {
                self.activate(side);
                let p = self.here();
                let cols = super::files::columns(p, &self.cfg, p.area.w - 12.0);
                let id = if c == 0 { crate::config::Column::Name } else { cols.get(c as usize - 1).map(|c| c.id).unwrap_or_default() };
                self.sort_by(id, None);
            }
            Wid::PageButton(side, n) => self.page_button(side, n),
            Wid::Menu(..) | Wid::Swatch(..) => self.menu_click(id),
            Wid::PaletteRow(i) => self.palette_open(i as usize, m),
            Wid::PaletteInto(i) => self.palette_into(i as usize),
            Wid::PaletteUp => self.palette_up(),
            Wid::PaletteChip(i) => self.palette_chip(i as usize),
            Wid::PaletteNext => self.palette_only(false),
            Wid::Scrim if self.palette.is_some() => self.close_palette(),
            Wid::Act(_) => match self.place_of(id).filter(|_| m.ctrl).cloned() {
                Some(p) => self.add_tab(vec![p], true),
                None => self.form_click(id),
            },
            Wid::Line(i) => self.form_line(i, Press::Open),
            Wid::LineCheck(i) => self.form_line(i, Press::Tick),
            Wid::DialogOk => self.accept_dialog(),
            Wid::DialogCancel => self.dismiss_dialog(),
            Wid::DialogOther => self.dialog_other(),
            Wid::Scrim if self.dialogs.last().is_some_and(|d| d.light) => self.dismiss_dialog(),
            Wid::Scrim if self.dialogs.is_empty() => self.look.open = false,
            Wid::Look(n) => self.look_click(n),
            Wid::LookRow(i) => self.look_row(i as usize),
            Wid::Link(i) => self.look_link(i),
            Wid::Shelf(n) => self.shelf_click(n),
            Wid::Tick(n) => self.note_tick(n),
            Wid::Note(card, part) => self.note_click(card, part),
            Wid::ToastAction(i) => self.toast_action(i),
            Wid::ToastClose(i) => self.close_toast(i),
            Wid::JobStop(i) => self.stop_job(i),
            Wid::JobPause(i) => self.pause_job(i),
            _ => {}
        }
    }

    /// `dy` is in wheel notches, positive for down. Touchpads send small fractions of one.
    pub fn wheel(&mut self, x: f32, y: f32, dy: f32, m: Mods) {
        self.letters = None;
        self.ui.mouse = Some((x, y));
        if self.menu.is_some() {
            return self.menu_wheel(dy * 60.0);
        }
        if self.dialogs.is_empty() && self.palette.is_none() && !self.look.open {
            if let Some(s) = self.notes.at(x, y) {
                return s.by(dy * 60.0);
            }
            if let Some(s) = self.shelf_at(x, y) {
                return s.by(dy * 170.0);
            }
        }
        if self.dialogs.is_empty() && self.palette.is_none() && (self.look.open || self.look.pane.contains(x, y)) {
            return self.look_wheel(x, y, dy, m);
        }
        if m.ctrl && self.dialogs.is_empty() && self.palette.is_none() {
            return self.run(if dy < 0.0 { Cmd::Bigger } else { Cmd::Smaller });
        }
        let smooth = dy.fract() == 0.0;
        let push = |s: &mut Scroll, step: f32| {
            if smooth {
                s.by(dy * step);
            } else {
                let to = s.to + dy * step;
                s.jump(to);
            }
        };
        if let Some(p) = &mut self.palette {
            return push(&mut p.scroll, 92.0);
        }
        // A long text scrolls by itself, and what is around it once that has come to its end.
        if let Wid::Field(name) = self.ui.at(x, y) {
            if let Some((s, _)) = self.scroll_of(Bar::Field(name)).filter(|(s, _)| if dy < 0.0 { s.to > 0.5 } else { s.to < s.max() - 0.5 }) {
                return push(s, 60.0);
            }
        }
        if let Some((s, _)) = self.dialog_scroll() {
            return push(s, 60.0);
        }
        if self.strip.holds(x, y) {
            return self.strip.by(dy * 90.0);
        }
        if self.side.area.contains(x, y) {
            return push(&mut self.side.scroll, 90.0);
        }
        if m.shift {
            if let Some(p) = self.tabs[self.tab].panes.iter_mut().find(|p| p.view.mode == Mode::Columns && p.across.area.contains(x, y)) {
                return push(&mut p.across.scroll, 90.0);
            }
        }
        for p in self.tabs[self.tab].lists_mut() {
            if p.area.contains(x, y) {
                if let Some(c) = p.compare.as_mut().filter(|_| m.shift) {
                    c.sideways(dy * 75.0);
                    return;
                }
                let step = if p.view.mode == Mode::Grid { p.flow.step.1.min(170.0) } else { 105.0 };
                push(&mut p.scroll, step);
                return;
            }
        }
    }

    /// Returns whether the key was used.
    pub fn key(&mut self, k: Key) -> bool {
        self.ui.by_key = true;
        if self.letters.is_some() && self.letters_key(k) {
            return true;
        }
        if self.menu.is_some() {
            self.menu_key(k);
            return true;
        }
        if self.palette.is_some() {
            // Everything else has to wait, but plain letters still have to arrive as text.
            return self.palette_key(k) || self.field_key(Wid::PaletteField, k) || k.ctrl || k.alt;
        }
        if k.code == 0x1b && self.grab == Grab::Carry {
            self.drop_grab();
            return true;
        }
        if self.look.open && self.dialogs.is_empty() {
            return self.look_key(k);
        }
        // Text that was marked in the preview is what someone wants to copy.
        if k.code == 0x43 && k.ctrl && !k.alt && !k.shift && self.dialogs.is_empty() && self.look_copy(false) {
            return true;
        }
        // In the middle of a name that is typed to jump to it, a space is part of the name.
        if k == Key::new(0x20) && self.focus == Focus::Files && self.jumping() {
            return false;
        }
        // It takes back a letter of that name, too, and right after the last one it does nothing.
        if k == Key::new(0x08) && self.focus == Focus::Files && self.dialogs.is_empty() && self.cfg.typing == Typing::Jump && self.ui.now - self.jump.1 < PAUSE && self.jump.1 > 0.0 {
            self.jump.0.pop();
            self.jump.1 = self.ui.now;
            return true;
        }
        let pill = self.pill_at().is_some();
        if self.dialogs.is_empty() && !k.ctrl && !k.alt && k.code == 0x09 && (matches!(self.focus, Focus::Files | Focus::Filter) && !self.here().place.is_page() || self.focus == Focus::Side || pill) {
            self.next_focus(k.shift);
            return true;
        }
        if self.pill_key(k) {
            return true;
        }
        let side = self.focus == Focus::Side && self.dialogs.is_empty();
        if side && self.side_key(k) {
            return true;
        }
        let files = self.for_files(k);
        self.on_rows |= files;
        if let Some(id) = self.typing_in().filter(|_| !files) {
            if self.field_key(id, k) {
                return true;
            }
        }
        if !self.dialogs.is_empty() {
            return self.record(k) || self.dialog_key(k);
        }
        if matches!(self.focus, Focus::Files | Focus::Form) && self.compare_key(k) {
            return true;
        }
        if !side && (self.focus == Focus::Form || self.here().place.is_page()) && self.form_key(k) {
            return true;
        }
        if k.code == 0x1b {
            return self.escape();
        }
        if let Some(c) = self.keys.find(k) {
            // Plain keys belong to the text while something is being typed.
            if files || self.typing_in().is_none() || k.ctrl || k.alt || (0x70..=0x87).contains(&k.code) {
                // The selected files aren't what someone in the sidebar is looking at, or who is
                // typing a name or an address. What a text can't do again isn't done to files.
                let typing = matches!(self.focus, Focus::Rename | Focus::Path);
                if (side || pill || typing) && super::palette::needs_files(c) || !files && self.typing_in().is_some() && matches!(c, Cmd::Undo | Cmd::Redo) {
                    return true;
                }
                self.run(c);
                return true;
            }
        }
        if self.focus == Focus::Files || self.focus == Focus::Filter {
            return self.list_key(k);
        }
        false
    }

    /// Whether a key is meant for the files, although the text that narrows them down has the
    /// keyboard. Once a file was clicked or reached with the arrow keys it always is, until more is
    /// typed. Before that, the files get what the text has no use for.
    fn for_files(&self, k: Key) -> bool {
        if self.typing_in() != Some(Wid::SearchBox) {
            return false;
        }
        let p = self.here();
        let (f, on) = (&p.filter, self.on_rows);
        let marked = !f.selected().is_empty();
        let ctrl = k.ctrl && !k.alt && !k.shift;
        match k.code {
            // Copy and cut.
            0x43 | 0x58 if ctrl => on || !marked,
            // All of them, once all of the text is marked.
            0x41 if ctrl => on || f.selected() == f.text,
            0x5a | 0x59 if ctrl => on,
            0x5a if k.ctrl && !k.alt => on,
            // A text can only be pasted there, and files only in the folder.
            0x56 if ctrl => !matches!(self.clip(), Data::Text(_)),
            // Selecting one by one.
            0x20 if ctrl => true,
            0x2d if !k.ctrl && !k.alt && !k.shift => true,
            0x2e if !k.ctrl && !k.alt => on || f.at_end(),
            0x20 | 0x23 | 0x24 if !k.ctrl && !k.alt => on,
            // Sideways there is only something in a grid.
            0x25 | 0x27 if !k.ctrl && !k.alt => on && p.flow.cols > 1,
            _ => false,
        }
    }

    fn escape(&mut self) -> bool {
        match self.focus {
            Focus::Rename => self.finish_rename(false),
            Focus::Path | Focus::Form | Focus::Palette | Focus::Side => self.focus = Focus::Files,
            _ if !self.here().filter.text.is_empty() => {
                let App { tabs, tab, cfg, .. } = self;
                let p = tabs[*tab].pane_mut();
                p.filter.set("");
                p.set_filter(cfg);
                self.focus = Focus::Files;
            }
            Focus::Filter => self.focus = Focus::Files,
            // Something that was opened for a look.
            Focus::Files if matches!(self.here().place, Place::Compare { .. } | Place::Space(_) | Place::Settings(_)) => self.go_back(false),
            Focus::Files => {
                if !self.cut.is_empty() {
                    self.cut.clear();
                } else {
                    self.here_mut().pick_none();
                }
            }
        }
        true
    }

    fn list_key(&mut self, k: Key) -> bool {
        let p = self.here_mut();
        if p.len() == 0 || p.place.is_page() {
            return false;
        }
        let page = (p.area.h / p.flow.step.1.max(1.0)).floor().max(1.0) as i32 - 1;
        let at = p.cursor.unwrap_or(0).min(p.len() - 1);
        let fresh = p.cursor.is_none();
        // Ctrl keeps what is selected, so files can be picked one by one: Ctrl and the arrow keys go
        // to one, and with Space it is in or out. Insert does that, too, and goes on to the next.
        if matches!((k.code, k.ctrl, k.shift, k.alt), (0x20, true, false, false) | (0x2d, false, false, false)) {
            p.pick_toggle(at);
            if k.code == 0x2d {
                p.cursor = Some((at + 1).min(p.len() - 1));
            }
            p.reveal();
            (self.ui.show_focus, self.picked_at, self.on_rows) = (true, self.ui.now, true);
            return true;
        }
        let to = match k.code {
            0x25 if p.flow.cols > 1 => p.flow.step(at, -1, 0),
            0x27 if p.flow.cols > 1 => p.flow.step(at, 1, 0),
            0x26 if !k.alt => p.flow.step(at, 0, -1),
            0x28 if !k.alt => p.flow.step(at, 0, 1),
            0x21 => p.flow.step(at, 0, -page.max(1)),
            0x22 => p.flow.step(at, 0, page.max(1)),
            0x24 => 0,
            0x23 => p.len() - 1,
            // In a plain list, left and right go out of and into folders.
            0x25 if !k.ctrl && !k.alt => {
                // The first column is as far as it goes.
                if p.view.mode != Mode::Columns || p.place.parent().is_some_and(|q| !q.is_page()) {
                    self.go_up();
                }
                return true;
            }
            0x27 if !k.ctrl && !k.alt => {
                if p.picked.count == 1 && p.cursor.is_some_and(|c| p.entry(c).is_dir()) {
                    let columns = p.view.mode == Mode::Columns;
                    self.run(Cmd::Open);
                    if columns {
                        self.into_first();
                    }
                }
                return true;
            }
            _ => return false,
        };
        // It may have been drawn when there were more of them.
        let to = if fresh && matches!(k.code, 0x25..=0x28) { 0 } else { to.min(p.len() - 1) };
        if k.shift {
            p.pick_to(to, k.ctrl);
        } else if k.ctrl {
            p.cursor = Some(to);
        } else {
            p.pick_only(to);
        }
        p.reveal();
        self.ui.show_focus = k.ctrl;
        self.picked_at = self.ui.now;
        self.on_rows = true;
        true
    }

    /// Editing keys for the field with the keyboard.
    fn field_key(&mut self, id: Wid, k: Key) -> bool {
        let now = self.ui.now;
        match (id, k.code) {
            (Wid::PathField, 0x0d) => {
                self.path_enter(k);
                return true;
            }
            (Wid::PathField, 0x26 | 0x28) if !self.path.hints.is_empty() => {
                let n = self.path.hints.len();
                self.path.at = match (self.path.at, k.code) {
                    (None, 0x28) => Some(0),
                    (None, _) => Some(n - 1),
                    (Some(i), 0x28) => (i + 1 < n).then_some(i + 1),
                    (Some(i), _) => i.checked_sub(1),
                };
                if let Some(h) = self.path.at.and_then(|i| self.path.hints.get(i)) {
                    let s = h.to_string_lossy().into_owned();
                    self.path.field.set(&s);
                }
                return true;
            }
            (Wid::PathField, 0x09) => {
                if let Some(h) = self.path.hints.get(self.path.at.unwrap_or(0)) {
                    let s = format!("{}\\", h.to_string_lossy().trim_end_matches('\\'));
                    self.path.field.set(&s);
                    self.path_changed();
                }
                return true;
            }
            // What was typed stays there until it is a name that works.
            (Wid::RenameField, 0x0d | 0x09) if self.rename.as_ref().is_some_and(|r| r.problem.is_some()) => {
                if let Some(problem) = self.rename.as_ref().and_then(|r| r.problem) {
                    self.warn(problem);
                }
                return true;
            }
            (Wid::RenameField, 0x0d) => {
                self.finish_rename(true);
                return true;
            }
            (Wid::RenameField, 0x09) => {
                self.rename_next(k.shift);
                return true;
            }
            (Wid::SearchBox, 0x0d) => {
                self.filter_enter(k);
                return true;
            }
            // The list stays under control of the arrow keys while filtering it.
            (Wid::SearchBox, 0x26 | 0x28 | 0x21 | 0x22) => return self.list_key(k),
            _ => {}
        }
        let clip = match (k.ctrl && !k.alt, k.code) {
            (true, 0x43) | (true, 0x58) => {
                let Some((f, _)) = self.field_of(id) else { return true };
                let s = f.selected().to_string();
                if !s.is_empty() {
                    if k.code == 0x58 {
                        f.insert("");
                    }
                    self.copy_text(&s);
                    self.field_changed(id);
                }
                return true;
            }
            (true, 0x56) => Some(self.clip_text().unwrap_or_default()),
            _ => None,
        };
        // Whatever changes in the text, shortcuts are for it again.
        let on_rows = std::mem::take(&mut self.on_rows);
        let Some((f, _)) = self.field_of(id) else { return false };
        f.touched = now;
        let before = f.text.clone();
        let Some((f, c)) = self.field_of(id) else { return false };
        if f.lines_key(c, k) {
            if f.text != before {
                self.field_changed(id);
            }
            return true;
        }
        match (k.code, k.ctrl) {
            (0x25, w) => f.go(if w { Move::WordLeft } else { Move::Left }, k.shift),
            (0x27, w) => f.go(if w { Move::WordRight } else { Move::Right }, k.shift),
            (0x24, _) => f.go(Move::Start, k.shift),
            (0x23, _) => f.go(Move::End, k.shift),
            (0x08, w) if !k.alt => {
                f.erase(false, w);
            }
            (0x2e, w) if !k.shift => {
                f.erase(true, w);
            }
            (0x41, true) if !k.shift => f.select_all(),
            (0x5a, true) if !k.shift => {
                f.undo();
            }
            _ => match clip {
                Some(s) => f.insert(&s),
                None => {
                    self.on_rows = on_rows;
                    return false;
                }
            },
        }
        if self.field_of(id).is_some_and(|(f, _)| f.text != before) {
            self.field_changed(id);
        }
        true
    }

    pub(super) fn field_changed(&mut self, id: Wid) {
        match id {
            Wid::SearchBox => {
                let App { tabs, tab, cfg, .. } = self;
                let p = tabs[*tab].pane_mut();
                p.set_filter(cfg);
                // So that Enter, Delete and the like always have something to work on.
                if p.picked.count == 0 && !p.order.is_empty() {
                    p.pick_only(0);
                }
                if self.here().filter.text.is_empty() {
                    self.focus = Focus::Files;
                }
            }
            Wid::PathField => self.path_changed(),
            Wid::PaletteField => self.palette_changed(),
            Wid::RenameField => {
                let problem = self.rename.as_ref().and_then(|r| self.name_trouble(r));
                if let Some(r) = &mut self.rename {
                    r.problem = problem;
                }
            }
            Wid::Field(name) => self.field_edited(name),
            _ => {}
        }
    }

    /// A character from the keyboard, after layouts and dead keys.
    pub fn typed(&mut self, ch: char) {
        if ch.is_control() || self.menu.is_some() {
            return;
        }
        let now = self.ui.now;
        if self.focus == Focus::Side && self.dialogs.is_empty() {
            return self.side_jump(ch);
        }
        if let Some(id) = self.typing_in() {
            self.on_rows = false;
            if let Some((f, _)) = self.field_of(id) {
                f.insert(ch.encode_utf8(&mut [0; 4]));
                if ch == ' ' {
                    f.one_sign();
                }
                f.touched = now;
                self.field_changed(id);
            }
            return;
        }
        if ch == ' ' && !self.jumping() || !self.dialogs.is_empty() || self.look.open {
            return;
        }
        match self.here().place {
            // On the settings this looks for a setting, and on other pages for anything.
            Place::Settings(_) => {
                self.focus_field("find");
                self.typed(ch);
                return;
            }
            Place::Compare { .. } => return,
            Place::Home | Place::Space(_) => {
                self.open_palette();
                self.typed(ch);
                return;
            }
            _ => {}
        }
        match self.cfg.typing {
            Typing::Filter => {
                self.focus = Focus::Filter;
                self.on_rows = false;
                let App { tabs, tab, cfg, .. } = self;
                let p = tabs[*tab].pane_mut();
                p.filter.set("");
                p.filter.insert(ch.encode_utf8(&mut [0; 4]));
                p.filter.touched = now;
                p.set_filter(cfg);
                if !p.order.is_empty() {
                    p.pick_only(0);
                }
            }
            Typing::Jump => self.jump_to(ch),
        }
    }

    /// Whether someone is typing a name to jump to it.
    fn jumping(&self) -> bool {
        self.cfg.typing == Typing::Jump && !self.jump.0.is_empty() && self.ui.now - self.jump.1 < PAUSE
    }

    /// Moves to the next name that starts with what was typed in quick succession.
    fn jump_to(&mut self, ch: char) {
        let now = self.ui.now;
        if now - self.jump.1 > PAUSE {
            self.jump.0.clear();
        }
        self.jump.0.extend(ch.to_lowercase());
        self.jump.1 = now;
        let want = self.jump.0.clone();
        let p = self.here_mut();
        let n = p.len();
        if n == 0 {
            return;
        }
        // The same letter again moves on to the next match.
        let same = want.chars().all(|c| want.starts_with(c));
        let want = if same { want[..want.chars().next().map_or(0, char::len_utf8)].to_string() } else { want };
        let from = p.cursor.map_or(0, |c| c + (same || want.chars().count() == 1) as usize);
        let hit = (0..n).map(|k| (from + k) % n).find(|&pos| p.list.name(p.row(pos)).to_lowercase().starts_with(&want));
        if let Some(pos) = hit {
            p.pick_only(pos);
            p.reveal();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key and a click can come so quickly that nothing is drawn in between.
    #[test]
    fn clicks_on_a_side_that_was_just_closed() {
        let mut s = super::super::stage::Stage::new("closed-side", &["a", "b", "Inner/c"]);
        let two = |s: &mut super::super::stage::Stage| {
            s.0.run(Cmd::Split);
            s.0.tabs[0].panes[1].view.mode = Mode::Details;
            s.until(|a| a.tabs[0].panes[1].len() == 3);
            s.frame();
        };
        two(&mut s);
        let mut ids: Vec<(Wid, Rect)> = Vec::new();
        for h in s.0.ui.hits.iter().filter(|h| h.id.side() == Some(1)) {
            if !ids.iter().any(|(id, _)| std::mem::discriminant(id) == std::mem::discriminant(&h.id)) {
                ids.push((h.id, h.r));
            }
        }
        assert!(ids.iter().any(|h| matches!(h.0, Wid::HeadEdge(..))) && ids.len() > 5, "{ids:?}");
        s.0.run(Cmd::Split);
        for (id, r) in ids {
            for b in [Mouse::Left, Mouse::Right, Mouse::Middle] {
                two(&mut s);
                s.0.run(Cmd::Split);
                s.0.mouse_down(b, r.cx(), r.cy(), 1, Mods::default());
                s.0.mouse_up(b, r.cx(), r.cy(), Mods::default());
                s.0.click(id, Mods::default());
                s.frame();
                assert_eq!((s.0.tabs.len(), s.0.tabs[0].panes.len()), (1, 1), "{id:?}");
            }
        }
    }

    #[test]
    fn release_after_sort() {
        let mut s = super::super::stage::Stage::new("release-sort", &["a", "b", "c"]);
        let a = &mut s.0;
        a.here_mut().pick_all();
        a.press_row(0, 0, 0.0, 0.0, 1, Mods::default());
        a.sort_by(crate::config::Column::Name, Some(true));
        a.mouse_up(Mouse::Left, 0.0, 0.0, Mods::default());
        assert!(a.here().is_picked(2));
    }

    #[test]
    fn columns_are_put_in_order_by_dragging() {
        let mut s = super::super::stage::Stage::new("drag-column", &["a", "b"]);
        s.0.cfg.columns = vec![Column::Modified, Column::Type, Column::Size];
        s.frame();
        let at = |s: &super::super::stage::Stage, i: u8| s.0.ui.rect_of(Wid::Head(0, i)).unwrap();
        let (size, first) = (at(&s, 3), at(&s, 1));
        let sort = (s.0.here().view.sort, s.0.here().view.down);
        s.0.mouse_down(Mouse::Left, size.cx(), size.cy(), 1, Mods::default());
        s.0.mouse_move(size.cx() - 3.0, size.cy());
        s.frame();
        assert_eq!(s.0.cfg.columns, [Column::Modified, Column::Type, Column::Size], "that could still be a click");
        let mut x = size.cx();
        while x > first.x + 4.0 {
            x -= 7.0;
            s.0.mouse_move(x, size.cy());
            s.frame();
        }
        assert_eq!(s.0.cfg.columns, [Column::Size, Column::Modified, Column::Type]);
        s.0.mouse_up(Mouse::Left, x, size.cy(), Mods::default());
        assert_eq!((s.0.here().view.sort, s.0.here().view.down), sort, "a drag doesn't sort");
        // A click still does.
        s.frame();
        let r = at(&s, 1);
        s.0.mouse_down(Mouse::Left, r.cx(), r.cy(), 1, Mods::default());
        s.0.mouse_up(Mouse::Left, r.cx(), r.cy(), Mods::default());
        assert_eq!(s.0.here().view.sort, Column::Size);
    }

    #[test]
    fn files_are_picked_one_by_one_with_keys() {
        let mut s = super::super::stage::Stage::new("pick-keys", &["a", "b", "c", "d"]);
        let picked = |s: &super::super::stage::Stage| s.0.here().chosen();
        s.keys("Home Ctrl+Down Ctrl+Down Ctrl+Space");
        assert_eq!(picked(&s), [0, 2]);
        s.keys("Ctrl+Up Ctrl+Up Ctrl+Space");
        assert_eq!(picked(&s), [2]);
        s.keys("Insert Insert");
        assert_eq!((picked(&s), s.0.here().cursor), (vec![0, 1, 2], Some(2)));
        // While a name is being typed to narrow the list down, too.
        s.0.typed('d');
        assert_eq!(s.0.focus, Focus::Filter);
        s.keys("Ctrl+Space");
        assert_eq!((picked(&s).len(), &*s.0.here().filter.text), (0, "d"));
    }

    #[test]
    fn a_typed_name_can_be_shortened() {
        let mut s = super::super::stage::Stage::new("jump-back", &["alpha", "beta", "bus"]);
        s.0.cfg.typing = Typing::Jump;
        let here = s.0.here().place.clone();
        s.0.go(Place::Home);
        s.0.go(here.clone());
        s.settle();
        "bu".chars().for_each(|c| s.0.typed(c));
        assert_eq!(s.0.here().chosen(), [2]);
        s.keys("Backspace");
        assert_eq!(s.0.jump.0, "b");
        // One more than there are letters doesn't leave the folder.
        s.keys("Backspace Backspace");
        assert_eq!(s.0.here().place, here);
        s.pass(2.0);
        s.keys("Backspace");
        assert_eq!(s.0.here().place, Place::Home);
    }

    #[test]
    fn keys_for_files_leave_names_alone() {
        let mut s = super::super::stage::Stage::new("typing-keys", &["alpha", "beta"]);
        s.0.here_mut().pick_only(0);
        s.keys("Ctrl+D");
        s.until(|a| a.jobs.is_empty() && a.undo.len() == 1);
        let all = s.on_disk().len();
        s.keys("Ctrl+Z");
        s.until(|a| a.jobs.is_empty() && a.redo.len() == 1);
        s.settle();
        assert_eq!(s.on_disk().len(), 2);
        // The name has nothing to do again, and the files stay as they are.
        s.0.here_mut().pick_only(0);
        s.keys("F2");
        assert!(matches!(s.0.focus, Focus::Rename));
        s.keys("Ctrl+Y Ctrl+Shift+Z Ctrl+D");
        s.settle();
        assert_eq!((s.on_disk().len(), s.0.redo.len(), matches!(s.0.focus, Focus::Rename)), (2, 1, true));
        s.keys("Escape Ctrl+Y");
        s.until(|a| a.jobs.is_empty() && a.redo.is_empty());
        assert_eq!(s.on_disk().len(), all);
    }

    #[test]
    fn a_list_can_get_shorter_at_any_time() {
        let mut s = super::super::stage::Stage::new("shorter", &["a", "b", "c", "d"]);
        s.0.here_mut().pick_only(3);
        s.frame();
        // What is drawn is older than what is there.
        let p = s.0.here_mut();
        (p.order.truncate(2), p.cursor = Some(1)).0;
        assert!(s.0.key(Key::parse("Down").unwrap()));
        assert!(s.0.here().cursor.unwrap() < 2);
        s.0.key(Key::parse("End").unwrap());
        assert!(s.0.here().cursor.unwrap() < 2);
        // Dragging goes on in a pane that was closed, and among tabs that are gone.
        for g in [Grab::Column { side: 1, col: 1, from: 0.0, width: 9.0 }, Grab::Rows { side: 1, pos: 0, at: (0.0, 0.0), was_picked: true, right: false }, Grab::Tab { from: 7, at: 0.0, moved: true }] {
            s.0.grab = g;
            s.0.mouse_move(400.0, 300.0);
        }
        s.0.drop_grab();
    }

    #[test]
    fn stale_checkbox() {
        let mut s = super::super::stage::Stage::new("gone-checkbox", &[]);
        s.0.click(Wid::RowCheck(0, 0), Mods::default());
        assert_eq!(s.0.here().picked.count, 0);
    }
}
