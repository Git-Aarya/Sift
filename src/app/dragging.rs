//! What happens when something is dragged over the window, whether it comes from here or from
//! another program.

use std::path::{Component, Path, PathBuf, Prefix};

use gfx::Rect;

use super::jobs::{name_of, things};
use super::menu::Item;
use super::ops::capital;
use super::place::Place;
use super::remote::Inner;
use super::run::path_key;
use super::side::pin_gap;
use super::{App, Grab};
use crate::ui::{glyph, Wid};
use crate::config::Pin;
use crate::sys::data::Data;
use crate::sys::drag::{Effect, Held};
use crate::sys::kind::Kind;

/// Where something would go.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum Target {
    #[default]
    Nowhere,
    Folder(PathBuf),
    Zip { file: PathBuf, inner: String },
    /// The folder with this number in an account, and what it is called.
    Cloud { account: String, folder: String, name: String },
    Bin,
    /// A program, which opens the files.
    Program(PathBuf),
    /// A new pin at this position.
    Pins(usize),
    /// Where files are collected.
    Shelf,
}

/// Something that is being dragged over the window right now.
pub struct Over {
    /// Empty when it isn't made of files yet, such as text or a picture.
    pub paths: Vec<PathBuf>,
    pub target: Target,
    pub effect: Effect,
    pub wid: Wid,
    /// Since when the mouse has been over the same thing. Resting on a folder opens it.
    since: f64,
    /// The second mouse button asks what to do instead of just doing it.
    right: bool,
    /// Whether the target is on the drive the files are on.
    same: bool,
}

/// Whether going there takes no copying. The drive is only asked when the letter is the same, as
/// a folder can lead to another drive.
fn is_near(paths: &[PathBuf], to: &Path) -> bool {
    let drive = |p: &Path| match p.components().next() {
        Some(Component::Prefix(x)) => Some(x.as_os_str().to_ascii_lowercase()),
        _ => None,
    };
    let local = matches!(to.components().next(), Some(Component::Prefix(x)) if matches!(x.kind(), Prefix::Disk(_)));
    let mut last = None;
    paths.iter().all(|p| {
        let new = last != p.parent();
        last = p.parent();
        drive(p) == drive(to) && (!new || !local || fileops::same_drive(p, to))
    })
}

/// What to do with files at the end of a drag.
fn effect(paths: &[PathBuf], inner: bool, to: &Target, near: bool, held: Held) -> Effect {
    match to {
        Target::Nowhere => Effect::None,
        Target::Bin if inner || paths.is_empty() => Effect::None,
        Target::Bin => Effect::Move,
        Target::Pins(_) | Target::Program(_) | Target::Shelf if inner || paths.is_empty() => Effect::None,
        Target::Pins(_) | Target::Program(_) | Target::Shelf => Effect::Link,
        Target::Zip { file, .. } if inner || paths.is_empty() || paths.contains(file) => Effect::None,
        Target::Cloud { .. } if inner || paths.is_empty() => Effect::None,
        Target::Zip { .. } | Target::Cloud { .. } => Effect::Copy,
        Target::Folder(_) if inner || paths.is_empty() => Effect::Copy,
        Target::Folder(to) => {
            let key = path_key(to);
            // Nothing fits inside itself.
            if paths.iter().any(|p| key == path_key(p) || key.starts_with(&(path_key(p) + "\\"))) {
                return Effect::None;
            }
            let home = paths.iter().all(|p| p.parent().is_some_and(|d| path_key(d) == key));
            if held.alt || held.ctrl && held.shift {
                Effect::Link
            } else if held.ctrl {
                Effect::Copy
            } else if home {
                Effect::None
            } else if held.shift || near {
                Effect::Move
            } else {
                Effect::Copy
            }
        }
    }
}

impl App {
    /// Where something would go if it were dropped on a place.
    fn target_of(&self, p: &Place) -> Target {
        match p {
            Place::Folder(f) => Target::Folder(f.clone()),
            Place::Bin => Target::Bin,
            Place::Archive { file, inner } if file.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")) => Target::Zip { file: file.clone(), inner: inner.clone() },
            Place::Cloud { account, trail } if self.clouds.get(account).is_some_and(|c| c.caps().upload) => {
                Target::Cloud { account: account.clone(), folder: trail.last().map(|s| s.id.clone()).unwrap_or_default(), name: self.names().title(p) }
            }
            _ => Target::Nowhere,
        }
    }

    /// Finds what is under the mouse, and where in it things would go.
    fn target_at(&self, x: f32, y: f32, paths: &[PathBuf]) -> (Wid, Target) {
        let id = self.ui.at(x, y);
        let panes = &self.tabs[self.tab].panes;
        // Folders can be pinned by dropping them between two pins.
        if let (Wid::Side(_) | Wid::SideBlank | Wid::SideFold(_), Some((at, line))) = (id, pin_gap(&self.side, y)) {
            let on_pin = matches!(id, Wid::Side(i) if self.side.rows.get(i as usize).is_some_and(|r| r.section == "pinned"));
            let near = if on_pin { 5.0 } else { 14.0 };
            if (line - y).abs() < near && !paths.is_empty() && paths.iter().all(|p| !self.is_pinned(p)) {
                return (Wid::SideBlank, Target::Pins(at));
            }
        }
        let to = match id {
            Wid::Row(side, pos) | Wid::Strip(side, _, pos) => {
                let (p, blank) = match id {
                    Wid::Strip(_, n, _) => (self.strip(side, n), Wid::StripBlank(side, n)),
                    _ => (panes.get(side as usize), Wid::Blank(side)),
                };
                let Some(p) = p.filter(|p| (pos as usize) < p.len()) else { return (id, Target::Nowhere) };
                let pos = pos as usize;
                let e = p.entry(pos);
                let to = match &p.place {
                    _ if p.on_disk() && e.is_dir() => Target::Folder(p.path(pos)),
                    _ if p.on_disk() && e.kind == Kind::Archive && p.list.ext(p.row(pos)).eq_ignore_ascii_case(b"zip") => Target::Zip { file: p.path(pos), inner: String::new() },
                    _ if p.on_disk() && e.kind == Kind::App => Target::Program(p.path(pos)),
                    Place::Archive { file, inner } if e.is_dir() => {
                        let name = p.list.name(p.row(pos));
                        self.target_of(&Place::Archive { file: file.clone(), inner: if inner.is_empty() { name.into() } else { format!("{inner}/{name}") } })
                    }
                    Place::Cloud { account, .. } if e.is_dir() && p.caps.upload => match p.list.remote.get(p.row(pos)) {
                        Some(i) => Target::Cloud { account: account.clone(), folder: i.id.clone(), name: i.name.clone() },
                        None => Target::Nowhere,
                    },
                    _ => Target::Nowhere,
                };
                // A plain file is no place to put things, but the folder it is in is. Dropping
                // things on themselves means nothing.
                if to == Target::Nowhere || paths.contains(&p.path(pos)) {
                    return (blank, self.target_of(&p.place));
                }
                to
            }
            Wid::StripBlank(side, n) => self.strip(side, n).map(|p| self.target_of(&p.place)).unwrap_or_default(),
            Wid::Blank(s) | Wid::Group(s, _) | Wid::Head(s, _) | Wid::HeadEdge(s, _) => panes.get(s as usize).map(|p| self.target_of(&p.place)).unwrap_or_default(),
            Wid::Side(i) => self.side.rows.get(i as usize).and_then(|r| r.place()).map(|p| self.target_of(p)).unwrap_or_default(),
            Wid::Crumb(s, i) => panes.get(s as usize).and_then(|p| p.place.trail().get(i as usize).cloned()).map(|p| self.target_of(&p)).unwrap_or_default(),
            Wid::Tab(i) => self.tabs.get(i as usize).map(|t| self.target_of(&t.pane().place)).unwrap_or_default(),
            Wid::Act(_) => self.place_of(id).map(|p| self.target_of(p)).unwrap_or_default(),
            Wid::Shelf(_) if self.is_shelf(id, paths) => Target::Shelf,
            _ => Target::Nowhere,
        };
        let id = match id {
            Wid::Group(s, _) | Wid::Head(s, _) | Wid::HeadEdge(s, _) => Wid::Blank(s),
            id => id,
        };
        (id, to)
    }

    /// Something is over the window. `paths` is empty when it isn't made of files. Returns what
    /// would happen on letting go.
    pub fn drag_over(&mut self, paths: &[PathBuf], x: f32, y: f32, held: Held) -> Effect {
        self.ui.mouse = Some((x, y));
        self.menu = None;
        // A dialog wants an answer first.
        let (wid, target) = if self.dialogs.is_empty() { self.target_at(x, y, paths) } else { Default::default() };
        let known = self.over.as_ref().filter(|o| o.target == target).map(|o| o.same);
        let same = known.unwrap_or_else(|| matches!(&target, Target::Folder(to) if is_near(paths, to)));
        let e = effect(paths, self.carried.is_some(), &target, same, held);
        let since = self.over.as_ref().filter(|o| o.wid == wid).map_or(self.ui.now, |o| o.since);
        self.over = Some(Over { paths: paths.to_vec(), target, effect: e, wid, since, right: held.right, same });
        e
    }

    pub fn drag_left(&mut self) {
        self.over = None;
        self.ui.mouse = None;
    }

    /// Let go over the window. Returns what happened, as far as the other program is concerned.
    pub fn drag_dropped(&mut self, d: Data, x: f32, y: f32, held: Held) -> Effect {
        let paths = match &d {
            Data::Files { paths, .. } => paths.clone(),
            _ => Vec::new(),
        };
        // The buttons are up by now, so whether it was the second one is known from before.
        let right = held.right || self.over.as_ref().is_some_and(|o| o.right);
        let e = self.drag_over(&paths, x, y, held);
        let Some(o) = self.over.take() else { return Effect::None };
        if o.target == Target::Nowhere {
            return Effect::None;
        }
        if let (true, Target::Folder(to), false) = (right, &o.target, paths.is_empty()) {
            self.ask_drop(paths, to.clone());
            return Effect::None;
        }
        match (e, o.target) {
            (Effect::None, _) | (_, Target::Nowhere) => return Effect::None,
            (_, Target::Folder(to)) if paths.is_empty() => self.save_data(d, to),
            (Effect::Link, Target::Folder(to)) => self.make_links(paths, to),
            (e, Target::Folder(to)) => self.transfer(paths, to, e == Effect::Move),
            (_, Target::Zip { file, inner }) => self.add_to_zip(file, inner, paths),
            (_, Target::Cloud { account, folder, .. }) => self.upload_to(account, folder, paths),
            (_, Target::Bin) => self.bin(paths),
            (_, Target::Program(p)) => {
                let args = paths.iter().map(|p| format!("\"{}\"", p.to_string_lossy())).collect::<Vec<_>>().join(" ");
                let dir = paths[0].parent().map(Path::to_path_buf);
                self.launch(&p.to_string_lossy(), &args, dir, |app, o| app.say_failures("That program didn't start", &o));
            }
            (_, Target::Pins(at)) => self.pin_dropped(paths, at),
            (_, Target::Shelf) => self.put_on_shelf(paths),
        }
        e
    }

    /// Starts carrying things out of an archive or account. They aren't files yet, so the drag
    /// stays inside this window.
    pub fn carry(&mut self, inner: Inner) {
        self.carried = Some(inner);
        self.grab = Grab::Carry;
    }
    /// Lets go of them.
    pub fn drop_carried(&mut self) {
        let (inner, over) = (self.carried.take(), self.over.take());
        if let (Some(inner), Some(Over { effect: Effect::Copy, target: Target::Folder(to), .. })) = (inner, over) {
            self.bring_out(inner, to);
        }
    }

    /// Only folders can be pinned, and finding out what these are may take a moment.
    fn pin_dropped(&mut self, paths: Vec<PathBuf>, at: usize) {
        self.work.run(
            move || paths.into_iter().filter(|p| p.is_dir()).collect::<Vec<_>>(),
            move |app, dirs| {
                if dirs.is_empty() {
                    return app.toast(glyph::PIN, "Only folders can be pinned here");
                }
                let at = at.min(app.cfg.pins.len());
                app.cfg.pins.splice(at..at, dirs.into_iter().map(|path| Pin { path, name: String::new() }));
                app.changed();
            },
        );
    }

    /// What people expect after dragging with the second mouse button.
    fn ask_drop(&mut self, paths: Vec<PathBuf>, to: PathBuf) {
        let (a, b, c) = ((paths.clone(), to.clone()), (paths.clone(), to.clone()), (paths, to));
        let items = vec![
            Item::new("Copy here", glyph::COPY, move |app| app.transfer(a.0.clone(), a.1.clone(), false)),
            Item::new("Move here", glyph::MOVE, move |app| app.transfer(b.0.clone(), b.1.clone(), true)),
            Item::new("Create shortcuts here", glyph::LINK, move |app| app.make_links(c.0.clone(), c.1.clone())),
            Item::new("Cancel", glyph::CLOSE, |_| {}).line(),
        ];
        self.menu_at_mouse(items);
    }

    /// Scrolls at the edges of a list, and opens what the mouse rests on.
    pub fn drag_tick(&mut self) {
        let Some(o) = &self.over else { return };
        let (wid, waited) = (o.wid, self.ui.now - o.since);
        let Some((x, y)) = self.ui.mouse else { return };
        for side in 0..self.tabs[self.tab].panes.len() as u8 {
            if self.tabs[self.tab].panes[side as usize].area.contains(x, y) {
                self.edge_scroll(side, y);
            }
        }
        if self.side.area.contains(x, y) {
            let a = self.side.area;
            let d = if y < a.y + 20.0 { -1.0 } else if y > a.bottom() - 20.0 { 1.0 } else { 0.0 };
            let to = self.side.scroll.to + d * 420.0 * self.ui.dt;
            if d != 0.0 {
                self.side.scroll.jump(to);
                self.ui.moving = true;
            }
        }
        let wait = match wid {
            Wid::Tab(i) if i as usize != self.tab => 0.6,
            Wid::Row(..) | Wid::Strip(..) | Wid::Crumb(..) => 1.0,
            Wid::Side(_) | Wid::Act(_) => 1.2,
            _ => return,
        };
        if waited < wait {
            return self.ui.wake_in(wait - waited);
        }
        if let Some(o) = &mut self.over {
            o.since = f64::INFINITY;
        }
        let (tab, target) = (self.tab, self.over.as_ref().map(|o| o.target.clone()).unwrap_or_default());
        match wid {
            Wid::Tab(i) => self.show_tab(i as usize),
            Wid::Row(side, _) | Wid::Strip(side, ..) | Wid::Crumb(side, _) => {
                if let Target::Folder(to) = target {
                    let id = self.tabs[tab].panes[side as usize].id;
                    self.go_in(id, Place::Folder(to));
                }
            }
            _ => {
                if let Target::Folder(to) = target {
                    self.go(Place::Folder(to));
                }
            }
        }
    }

    /// Shows where things would go, and a few words about it next to the mouse.
    pub fn draw_drop(&mut self) {
        let Some(o) = &self.over else { return };
        let Some((mx, my)) = self.ui.mouse else { return };
        let names = self.names();
        let what = match &self.carried {
            Some(i) => i.what(),
            None if o.paths.is_empty() => "it".into(),
            None => things(&o.paths),
        };
        let folder = |p: &Path| names.title(&Place::Folder(p.into()));
        let (ch, say) = match (&o.target, o.effect) {
            (_, Effect::None) => (glyph::CLOSE, String::new()),
            (Target::Folder(_), _) if o.right && !o.paths.is_empty() => (glyph::MORE, "Let go to choose what happens".to_string()),
            (Target::Folder(p), _) if o.paths.is_empty() && self.carried.is_none() => (glyph::SAVE, format!("Save in {}", folder(p))),
            (Target::Folder(p), Effect::Move) => (glyph::MOVE, format!("Move {what} to {}", folder(p))),
            (Target::Folder(p), Effect::Link) => (glyph::LINK, format!("Create a shortcut in {}", folder(p))),
            (Target::Folder(p), _) => (glyph::COPY, format!("Copy {what} to {}", folder(p))),
            (Target::Zip { file, .. }, _) => (glyph::ZIP, format!("Add {what} to {}", name_of(file))),
            (Target::Cloud { name, .. }, _) => (glyph::UPLOAD, format!("Upload {what} to {name}")),
            (Target::Bin, _) => (glyph::DELETE, format!("Delete {what}")),
            (Target::Program(p), _) => (glyph::OPEN, format!("Open {what} with {}", p.file_stem().unwrap_or_default().to_string_lossy())),
            (Target::Pins(_), _) => (glyph::PIN, "Pin to the sidebar".to_string()),
            (Target::Shelf, _) => (glyph::SHELF, self.shelf_say(&o.paths)),
            (Target::Nowhere, _) => (glyph::CLOSE, String::new()),
        };
        // From here, there is nothing else that shows what is being dragged.
        let own = self.carried.is_some() || self.giving;
        if say.is_empty() && !own {
            return;
        }
        let ring = match o.wid {
            _ if o.effect == Effect::None => None,
            Wid::SideBlank => None,
            Wid::Shelf(_) => self.shelf_ring(),
            Wid::Blank(s) => self.tabs[self.tab].panes.get(s as usize).map(|p| (p.area.inset(2.0, 2.0), self.ui.corner - 2.0)),
            id => self.ui.rect_of(id).map(|r| (r.inset(1.0, 1.0), 7.0)),
        };
        let gap = matches!(o.target, Target::Pins(_)).then(|| pin_gap(&self.side, my)).flatten();
        let text = if say.is_empty() { capital(&what) } else { say };
        let muted = o.effect == Effect::None;
        let ui = &mut self.ui;
        let (link, wash) = (ui.t.link, ui.t.link.a(0.07));
        if let Some((r, radius)) = ring {
            ui.c.round(r, radius, wash);
            ui.c.stroke_w(r, radius, 2.0, gfx::Corners::ALL, link);
        }
        if let Some((_, y)) = gap {
            let a = self.side.area;
            ui.c.round(Rect::new(a.x + 16.0, y - 1.0, a.w - 26.0, 2.0), 1.0, link);
        }
        let (sw, sh) = ui.c.size();
        let small = ui.f.small;
        let w = (ui.c.measure(&text, small) + 42.0).min(360.0);
        let r = Rect::new((mx + 18.0).min(sw - w - 6.0), (my + 20.0).min(sh - 36.0), w, 30.0);
        ui.panel(r, 8.0);
        let (ink, mark) = if muted { (ui.t.text3, ui.t.text3) } else { (ui.t.text, link) };
        ui.c.icon(if muted { glyph::MOVE } else { ch }, Rect::new(r.x + 10.0, r.y, 14.0, r.h), 13.0, mark);
        ui.small(&text, Rect::new(r.x + 31.0, r.y, r.w - 40.0, r.h), ink);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dragging_does_what_people_expect() {
        let p = |s: &str| vec![PathBuf::from(s)];
        let to = |s: &str| Target::Folder(s.into());
        let plain = Held::default();
        let e = |from: &str, dest: &str, h: Held| effect(&p(from), false, &to(dest), from[..1] == dest[..1], h);
        assert_eq!(e("C:\\a\\x.txt", "C:\\b", plain), Effect::Move);
        assert_eq!(e("C:\\a\\x.txt", "D:\\b", plain), Effect::Copy);
        assert_eq!(e("C:\\a\\x.txt", "D:\\b", Held { shift: true, ..plain }), Effect::Move);
        assert_eq!(e("C:\\a\\x.txt", "C:\\b", Held { ctrl: true, ..plain }), Effect::Copy);
        assert_eq!(e("C:\\a\\x.txt", "C:\\b", Held { alt: true, ..plain }), Effect::Link);
        assert_eq!(e("C:\\a\\x.txt", "C:\\A", plain), Effect::None, "it is there already");
        assert_eq!(e("C:\\a\\x.txt", "C:\\A", Held { ctrl: true, ..plain }), Effect::Copy, "a second copy");
        assert_eq!(e("C:\\a", "C:\\a\\b", plain), Effect::None, "not into itself");
        assert_eq!(e("C:\\a", "C:\\ab", plain), Effect::Move);
        assert_eq!(e("C:\\a\\x.txt", "C:\\b", plain), Effect::Move);
        assert_eq!(effect(&p("C:\\a\\x.txt"), false, &to("C:\\stick"), false, plain), Effect::Copy, "a folder that leads to another drive");
        assert_eq!(effect(&[], false, &to("C:\\a"), false, plain), Effect::Copy, "text and pictures become files");
        assert_eq!(effect(&p("C:\\z.zip"), false, &Target::Zip { file: "C:\\z.zip".into(), inner: String::new() }, false, plain), Effect::None);
        assert_eq!(effect(&p("C:\\x"), false, &Target::Bin, false, plain), Effect::Move);
        let here = std::env::temp_dir();
        assert!(is_near(&[here.join("a.txt"), here.join("b.txt")], &here));
        assert!(!is_near(&p("C:\\a.txt"), Path::new("D:\\")));
    }
}
