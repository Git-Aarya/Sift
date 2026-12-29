//! Folders beside each other: the ones above the open one at its left, and what is in the selected
//! folder at its right.
//!
//! The open one is an ordinary list. Every other column is a list of its own that trades places
//! with it as soon as someone clicks into it, so nothing has to be read again and nothing flickers.

use std::ffi::OsString;

use gfx::{hash_of, Align, Rect};

use super::files::{cell, Pen};
use super::flow::{Flow, Make};
use super::pane::{Pane, State};
use super::place::Place;
use super::App;
use crate::config::{Column, Config, Mode};
use crate::sys::{fmt, kind};
use crate::ui::{Cursor, Scroll, Wid};

/// After a click the columns stay for this long, because the second half of a double click has to
/// land on the same file.
const HOLD: f64 = 0.35;
/// So long a folder has to stay selected before its contents are read, and so long when they are
/// far away.
const SETTLE: (f64, f64) = (0.09, 0.4);

/// Where the columns of a pane are.
#[derive(Default)]
pub struct Across {
    pub scroll: Scroll,
    pub area: Rect,
    /// What they were moved for last, and when they have to move for something new.
    key: u64,
    due: Option<f64>,
    held: f64,
    /// How far to the right it goes at least, so that it can begin with a whole column.
    room: f32,
    /// The folder that is selected, since when, and whether it was the first after a rest.
    next: u64,
    since: f64,
    calm: bool,
    /// For a column: the folder in it that leads to the next one.
    child: Option<OsString>,
}

impl Across {
    /// Keeps the columns where they are for a moment.
    pub fn hold(&mut self, now: f64) {
        self.held = now + HOLD;
    }
}

impl Pane {
    /// Puts a column in the place of the open list, which becomes a column itself. Returns whether
    /// that column was there already, with everything in it.
    pub fn swap_column(&mut self, strips: &mut Vec<Pane>, spare: u32, place: &Place, cfg: &Config) -> bool {
        let at = strips.iter().position(|s| s.owner == self.id && s.place == *place && matches!(s.state, State::Ready));
        let mut other = match at {
            Some(i) => strips.swap_remove(i),
            None => Pane::new(spare, place.clone(), cfg),
        };
        let filtered = !self.query.is_empty();
        self.trade(&mut other);
        other.owner = self.id;
        // What wasn't there yet is read again when it is needed as a column.
        if matches!(other.state, State::Ready) {
            if filtered {
                other.arrange(cfg);
            }
            other.across.child = None;
            strips.push(other);
        }
        at.is_some()
    }
}

impl App {
    /// A column beside the open list of a pane.
    pub fn strip(&self, side: u8, n: u8) -> Option<&Pane> {
        let t = &self.tabs[self.tab];
        let id = t.panes.get(side as usize)?.id;
        t.strips.iter().find(|s| s.owner == id && s.column == n)
    }

    /// Makes a column the open folder because someone pressed a mouse button on it. Returns what is
    /// below the mouse then.
    pub fn into_column(&mut self, id: Wid) -> Wid {
        let (Wid::Strip(side, n, _) | Wid::StripBlank(side, n)) = id else { return id };
        let Some(place) = self.strip(side, n).map(|s| s.place.clone()) else { return id };
        // Whatever is being typed belongs to the list that was open.
        self.leave_fields();
        self.activate(side);
        let now = self.ui.now;
        let p = self.here_mut();
        p.across.hold(now);
        let id_of = p.id;
        self.go_in(id_of, place);
        match id {
            Wid::Strip(_, _, pos) => Wid::Row(side, pos),
            _ => Wid::Blank(side),
        }
    }

    /// Selects where someone was in this folder before, or its first item.
    pub fn into_first(&mut self) {
        let p = self.here_mut();
        if p.picked.count > 0 {
            return;
        }
        if p.len() == 0 {
            p.want_first = true;
            return;
        }
        p.pick_only(p.cursor.unwrap_or(0).min(p.len() - 1));
        p.see = Some(false);
    }

    /// Lets go of columns whose pane shows its files in another way now.
    pub fn drop_columns(&mut self) {
        let mut gone = Vec::new();
        for t in &mut self.tabs {
            let mut i = 0;
            while i < t.strips.len() {
                let owner = t.strips[i].owner;
                if t.panes.iter().any(|p| p.id == owner && p.view.mode == Mode::Columns) {
                    i += 1;
                } else {
                    gone.push(t.strips.swap_remove(i));
                }
            }
        }
        self.let_go(gone);
    }

    pub fn draw_columns(&mut self, side: u8, r: Rect) {
        let now = self.ui.now;
        let w = self.cfg.column_width.min(r.w).round();
        let active = self.tabs[self.tab].active == side as usize;
        let App { ui, tabs, tab, world, .. } = self;
        let p = &mut tabs[*tab].panes[side as usize];
        let (id, trail) = (p.id, p.place.trail());
        let at = trail.len() - 1;
        let one = p.only();
        let next = one.and_then(|c| p.inside(c));

        // Moves just far enough to show the open folder and what is selected in it.
        let a = &mut p.across;
        a.area = r;
        let content = (at + 2) as f32 * w;
        let key = hash_of(&(trail[at].to_text(), w.to_bits(), r.w.to_bits()));
        if a.key != key {
            a.due = Some(if a.key == 0 { now } else { a.held.max(now) });
        }
        if let Some(due) = a.due {
            if due <= now {
                let first = a.key == 0;
                (a.key, a.due) = (key, None);
                (a.scroll.content, a.scroll.view) = (content, r.w);
                a.scroll.reveal(at as f32 * w, (w * 2.0).min(r.w), 0.0);
                // A whole column is better at the left than the end of one.
                let whole = (a.scroll.to / w - 0.01).ceil() * w;
                if whole > a.scroll.to && whole <= at as f32 * w {
                    a.scroll.to = whole;
                }
                a.room = a.scroll.to + r.w;
                if first {
                    a.scroll.at = a.scroll.to;
                }
            } else {
                ui.wake_in(due - now);
            }
        }
        // While it waits, there may be more to its right than there is room for.
        let content = if a.due.is_some() { content.max(a.scroll.to + r.w) } else { content.max(a.room) };
        a.scroll.step(ui, content, r.w);
        let left = a.scroll.at;

        // The contents of the selected folder follow once it stays selected.
        let chosen = next.as_ref().map_or(0, |n| hash_of(&n.to_text()));
        if a.next != chosen {
            a.calm = now - a.since > 0.25;
            (a.next, a.since) = (chosen, now);
        }
        let far = match &next {
            Some(Place::Folder(f)) => world.is_slow(f),
            Some(Place::Cloud { .. }) => true,
            _ => false,
        };
        let wait = a.since + if far { SETTLE.1 } else if a.calm { 0.0 } else { SETTLE.0 } - now;
        let next = next.filter(|_| {
            if wait > 0.0 {
                ui.wake_in(wait);
            }
            wait <= 0.0
        });

        let x = |n: usize| (r.x + n as f32 * w - left).round();
        let shown = |n: usize| x(n) + w > r.x && x(n) < r.right();
        let mut wanted: Vec<(usize, Place, Option<OsString>)> = (0..at).map(|i| (i, trail[i].clone(), trail[i + 1].leaf())).collect();
        wanted.extend(next.map(|n| (at + 1, n, None)));
        let t = &mut tabs[*tab];
        t.strips.retain(|s| s.owner != id || wanted.iter().any(|(_, p, _)| *p == s.place));
        t.strips.iter_mut().filter(|s| s.owner == id).for_each(|s| s.area = Rect::default());

        self.ui.c.push_clip(r);
        for (n, place, child) in wanted.iter().filter(|w| shown(w.0)) {
            self.draw_strip(side, *n as u8, place, child.as_ref(), Rect::new(x(*n), r.y, w, r.h));
        }
        if shown(at) {
            self.draw_list(side, Rect::new(x(at), r.y, w, r.h));
        }
        if let Some(pos) = one.filter(|_| !self.cfg.preview && shown(at + 1)) {
            self.draw_card(side, pos, Rect::new(x(at + 1), r.y, w, r.h));
        }
        for n in (0..=at + 1).filter(|&n| x(n + 1) > r.x && x(n + 1) < r.right() - 2.0) {
            let e = Rect::new(x(n + 1) - 4.0, r.y, 8.0, r.h);
            let id = Wid::StripEdge(side, n as u8);
            let ui = &mut self.ui;
            ui.hit_with(id, e, Cursor::SizeH, None);
            let g = if ui.down == id { 1.0 } else { ui.glow(id) };
            let c = ui.t.border.mix(ui.t.link, g);
            ui.c.line_v(x(n + 1) - 1.0, r.y, r.h, c);
        }
        self.ui.c.pop_clip();
        if active {
            self.draw_actions(r);
        }
    }

    fn draw_strip(&mut self, side: u8, n: u8, place: &Place, child: Option<&OsString>, r: Rect) {
        let owner = self.tabs[self.tab].panes[side as usize].id;
        if !self.tabs[self.tab].strips.iter().any(|s| s.owner == owner && s.place == *place) {
            let id = self.id();
            let mut s = Pane::new(id, place.clone(), &self.cfg);
            s.owner = owner;
            s.columns = true;
            s.use_view(&self.cfg);
            self.tabs[self.tab].strips.push(s);
            self.load(id, false);
            if matches!(place, Place::Cloud { .. }) {
                // Nothing has to wait for the network.
                self.hold = None;
            }
        }
        let App { ui, icons, thumbs, tabs, tab, cfg, world, cut, .. } = self;
        let Some(p) = tabs[*tab].strips.iter_mut().find(|s| s.owner == owner && s.place == *place) else { return };
        (p.column, p.area) = (n, r);
        ui.hit(Wid::StripBlank(side, n), r);
        match child {
            // Nothing is selected in it, but it remembers where someone was.
            None if p.picked.count > 0 => p.pick_none(),
            Some(c) if p.across.child.as_ref() != Some(c) && !p.list.is_empty() => {
                p.across.child = Some(c.clone());
                p.want = vec![c.clone()];
                if p.find_wanted(cfg) {
                    p.see = Some(true);
                } else {
                    // The open folder isn't in it (any more), and what was open before isn't open.
                    p.pick_none();
                }
            }
            _ => {}
        }
        if p.order.is_empty() {
            p.flow = Flow::default();
            let say = match &p.state {
                State::Failed { title, .. } => title.as_str(),
                State::Loading if ui.now - p.since < 0.6 => "",
                State::Loading => "Loading\u{2026}",
                State::Ready => "Nothing in here",
            };
            let (f, c) = (ui.f.small, ui.t.text3);
            ui.c.text(say, Rect::new(r.x + 8.0, r.y + 14.0, r.w - 16.0, 20.0), f, Align::Center, c);
            return;
        }
        let starts: Vec<usize> = p.groups.iter().map(|g| g.start).collect();
        p.flow = Flow::new(Make { mode: Mode::Columns, width: r.w - 8.0, row: cfg.density.row(), icon: 0.0, n: p.order.len(), groups: &starts });
        let content = p.flow.height;
        if let Some(at_once) = p.see.take() {
            (p.scroll.content, p.scroll.view) = (content, r.h);
            p.bring_up();
            if at_once {
                p.scroll.at = p.scroll.to;
            }
        }
        p.scroll.step(ui, content, r.h);
        let top = p.scroll.at;
        ui.c.push_clip(r);
        let mut pen = Pen { ui, icons, thumbs, cfg, world, cut, rename: None, today: 0, active: false, side, strip: Some(n) };
        for pos in p.flow.range(top, top + r.h) {
            let q = p.flow.rect(pos).offset(r.x, r.y - top);
            pen.details(p, pos, q, &[]);
        }
        let ui = pen.ui;
        for (g, y) in p.flow.heads(top, top + r.h) {
            let (f, c) = (ui.f.strong, ui.t.text2);
            ui.c.text(&p.groups[g].title, Rect::new(r.x + 16.0, r.y + y - top + 2.0, r.w - 30.0, p.flow.head - 6.0), f, Align::Left, c);
        }
        ui.c.pop_clip();
        p.scroll.bar(ui, Wid::Bar(crate::ui::wid::Bar::Strip(side, n)), r);
    }

    /// What is known about the selected file, where the contents of a folder would be.
    fn draw_card(&mut self, side: u8, pos: usize, r: Rect) {
        let App { ui, icons, thumbs, tabs, tab, cfg, world, cut, .. } = self;
        let p = &tabs[*tab].panes[side as usize];
        let i = p.row(pos);
        let e = p.list.entries[i];
        if e.is_dir() {
            return;
        }
        let today = fmt::today();
        let s = (r.w * 0.62).clamp(72.0, 190.0).round();
        let b = r.inset(16.0, 0.0);
        let mut pen = Pen { ui, icons, thumbs, cfg, world, cut, rename: None, today, active: false, side, strip: Some(0) };
        let art = Rect::new(b.x, b.y + 26.0, b.w, s);
        pen.art(p, i, art, s.min(96.0), true);
        let ui = pen.ui;
        let (c1, c2, c3) = (ui.t.text, ui.t.text2, ui.t.text3);
        let (strong, small) = (ui.f.strong, ui.f.small);
        let mut y = art.bottom() + 16.0;
        y += ui.para(&p.list.name(i), Rect::new(b.x, y, b.w, 60.0), strong, 19.0, 3, Align::Center, c1) + 5.0;
        let about = [kind::type_name(e.kind, p.list.ext(i)).to_string(), e.known_size().map(fmt::size).unwrap_or_default()];
        let about = about.iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join("  \u{b7}  ");
        ui.c.text(&about, Rect::new(b.x, y, b.w, 18.0), small, Align::Center, c2);
        y += 32.0;
        for c in [Column::Modified, Column::Created] {
            let say = if matches!((c, e.modified, e.created), (Column::Modified, 0, _) | (Column::Created, _, 0)) { continue } else { cell(c, p, i, cfg, today) };
            ui.c.text(c.title(), Rect::new(b.x, y, 64.0, 18.0), small, Align::Left, c3);
            ui.c.text(&say, Rect::new(b.x + 68.0, y, b.w - 68.0, 18.0), small, Align::Left, c2);
            y += 23.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::pane::Loaded;
    use crate::config::View;
    use crate::sys::list::{Listing, Meta, DIRECTORY};

    fn pane(id: u32, dir: &str, names: &[&str], cfg: &Config) -> Pane {
        let mut p = Pane::new(id, Place::Folder(dir.into()), cfg);
        let mut list = Listing::of(dir.into());
        names.iter().for_each(|n| list.push(n, Meta { attrs: DIRECTORY, ..Default::default() }));
        p.show(Loaded { list, ..Default::default() }, cfg, false);
        p
    }

    #[test]
    fn columns_trade_places_with_the_open_folder() {
        let cfg = Config { in_columns: true, ..Default::default() };
        let mut p = pane(1, "C:\\a", &["x", "b", "y"], &cfg);
        assert_eq!(p.view.mode, Mode::Columns);
        p.filter.set("b");
        p.set_filter(&cfg);
        p.pick_only(0);
        let mut inner = pane(2, "C:\\a\\b", &["one", "two"], &cfg);
        inner.owner = 1;
        let mut strips = vec![inner];

        // The next column is taken over with everything in it.
        assert!(p.swap_column(&mut strips, 9, &Place::Folder("C:\\a\\b".into()), &cfg));
        assert_eq!((p.id, p.len(), p.name_at(1)), (1, 2, "two".into()));
        // The one that was open shows all of its items again, and the way that was taken.
        let old = &strips[0];
        assert_eq!((old.id, old.owner, old.len()), (2, 1, 3));
        assert!(old.place == Place::Folder("C:\\a".into()) && old.only().map(|c| old.name_at(c)) == Some("b".into()));

        // Somewhere new there is nothing to take over.
        assert!(!p.swap_column(&mut strips, 9, &Place::Folder("D:\\".into()), &cfg));
        assert_eq!((p.len(), strips.len()), (0, 2));
    }

    #[test]
    fn a_folder_that_is_not_there() {
        let mut s = crate::app::stage::Stage::new("missing-column", &["One/a", "Two/b"]);
        s.0.run(crate::cmd::Cmd::AsColumns);
        let picked = |s: &crate::app::stage::Stage| s.0.strip(0, s.0.here().place.trail().len() as u8 - 2).map(|c| c.picked.iter().map(|i| c.list.name(i).into_owned()).collect::<Vec<_>>());
        s.0.go(Place::Folder(s.1.join("One")));
        s.settle();
        assert_eq!(picked(&s), Some(vec!["One".to_string()]));
        s.0.go(Place::Folder(s.1.join("Three")));
        s.settle();
        assert_eq!(picked(&s), Some(vec![]));
        s.0.go(Place::Folder(s.1.join("Two")));
        s.settle();
        assert_eq!(picked(&s), Some(vec!["Two".to_string()]));
    }

    #[test]
    fn columns_are_not_a_view_of_one_folder() {
        let mut cfg = Config { in_columns: true, ..Default::default() };
        let mut p = pane(1, "C:\\a", &["x"], &cfg);
        p.view.down = true;
        p.keep_view(&mut cfg, false);
        assert_eq!(cfg.views["c:\\a"], View { down: true, ..Default::default() });
        // Going back to a plain list doesn't make this folder special.
        let mut q = pane(1, "C:\\b", &["x"], &cfg);
        q.view.mode = Mode::Details;
        q.keep_view(&mut cfg, true);
        assert!(!q.own_view && !cfg.views.contains_key("c:\\b"));
        // Choosing a list where pictures would be shown as a grid does.
        q.keep_view(&mut cfg, false);
        assert!(q.own_view && cfg.views.contains_key("c:\\b"));
    }

    #[test]
    fn mail_and_searches_have_no_columns() {
        let cfg = Config { in_columns: true, ..Default::default() };
        let mode = |p: Place| Pane::new(1, p, &cfg).view.mode;
        assert_eq!(mode(Place::Recent), Mode::Details);
        assert_eq!(mode(Place::Search { text: "x".into(), within: None }), Mode::Details);
        assert_eq!(mode(Place::Archive { file: "C:\\a.zip".into(), inner: String::new() }), Mode::Columns);
    }
}
