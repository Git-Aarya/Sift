//! A shelf at the bottom of the window. Files from different places are collected on it and then
//! moved, copied or packed together. They stay where they are until then.

use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use gfx::{hash_of, Align, FxMap, FxSet, Rect};

use super::jobs::{name_of, things};
use super::menu::Item;
use super::place::Place;
use super::run::path_key;
use super::{App, Grab};
use crate::cmd::Cmd;
use crate::sys::fmt;
use crate::ui::{glyph, Button, Cursor, Scroll, Wid};

/// Parts of the shelf in `Wid::Shelf`. Numbers below are files, and the ones from here on take the
/// file off it.
const OFF: u16 = 10_000;
const HEAD: u16 = 20_000;
const BODY: u16 = 20_001;
/// Where files can be dropped while the shelf is closed.
const HINT: u16 = 20_002;

const HIGH: f32 = 84.0;
const TILE: (f32, f32) = (164.0, 56.0);
const GAP: f32 = 6.0;
/// More than anyone collects by hand.
const MOST: usize = 1000;

/// What was found out about a file on the shelf.
#[derive(Clone, Copy)]
struct Fact {
    dir: bool,
    size: Option<u64>,
    modified: i64,
}

#[derive(Default)]
pub struct Shelf {
    /// The newest look at the files. What older ones found doesn't count any more.
    run: u32,
    facts: FxMap<PathBuf, Fact>,
    /// Goes sideways, so its heights are widths.
    scroll: Scroll,
    tiles: Rect,
    /// What was taken from it last. Once these were moved, they are done with.
    pub leaving: Vec<PathBuf>,
}

/// What is at a path: something, nothing any more, or a drive that isn't connected.
enum Found {
    Is(Fact),
    Gone,
    Away,
}

fn look(p: &Path, folder_size: impl Fn(&Path) -> Option<u64>) -> Found {
    match std::fs::symlink_metadata(p) {
        Ok(m) => Found::Is(Fact { dir: m.is_dir(), size: if m.is_dir() { folder_size(p) } else { Some(m.len()) }, modified: m.last_write_time() as i64 }),
        Err(_) if p.ancestors().last().is_some_and(Path::exists) => Found::Gone,
        Err(_) => Found::Away,
    }
}

impl App {
    /// The command: puts what is selected on the shelf.
    pub fn shelve(&mut self) {
        let p = self.here();
        if p.place.is_page() || p.picked.count == 0 {
            return self.toast(glyph::SHELF, "Select what should go on the shelf first");
        }
        if !p.on_disk() {
            return self.toast(glyph::SHELF, "Only files on this PC can go on the shelf. Copy these to a folder first.");
        }
        let files = p.chosen_paths();
        self.put_on_shelf(files);
    }

    pub fn put_on_shelf(&mut self, files: Vec<PathBuf>) {
        let mut keys: FxSet<String> = self.cfg.shelf.iter().map(|p| path_key(p)).collect();
        for f in files {
            if self.cfg.shelf.len() < MOST && keys.insert(path_key(&f)) {
                self.cfg.shelf.push(f);
            }
        }
        self.cfg.show_shelf = true;
        // The new ones are at the end.
        self.shelf.scroll.content = (self.cfg.shelf.len() as f32) * (TILE.0 + GAP);
        self.shelf.scroll.by(f32::MAX);
        self.look_at_shelf();
        self.changed();
    }

    fn take_off(&mut self, i: usize) {
        if i < self.cfg.shelf.len() {
            self.cfg.shelf.remove(i);
            self.changed();
        }
    }

    pub fn empty_shelf(&mut self) {
        let old = std::mem::take(&mut self.cfg.shelf);
        self.changed();
        if old.is_empty() {
            self.toast(glyph::SHELF, "There is nothing on the shelf");
        } else {
            self.toast_with(glyph::SHELF, "The shelf is empty. The files are still where they were.", "Undo", move |app| app.put_on_shelf(old.clone()));
        }
    }

    pub fn toggle_shelf(&mut self) {
        self.cfg.show_shelf = !self.cfg.show_shelf;
        self.look_at_shelf();
        self.changed();
    }

    /// Finds out what the files on the shelf are, and which are gone.
    pub fn look_at_shelf(&mut self) {
        let run = self.id();
        self.shelf.run = run;
        if !self.cfg.show_shelf || self.cfg.shelf.is_empty() {
            self.shelf.facts = FxMap::default();
            return;
        }
        let (all, index) = (self.cfg.shelf.clone(), self.index.open.clone());
        self.work.run(
            move || {
                let size = |p: &Path| {
                    let ix = index.get();
                    ix.find(p).and_then(|i| ix.info(i)).map(|i| i.size)
                };
                all.into_iter().map(|p| (look(&p, size), p)).collect::<Vec<_>>()
            },
            move |app, found| {
                if app.shelf.run != run || !app.cfg.show_shelf || app.cfg.shelf.is_empty() {
                    return;
                }
                let gone: Vec<PathBuf> = found.iter().filter(|f| matches!(f.0, Found::Gone)).map(|f| f.1.clone()).collect();
                app.shelf.facts = found.into_iter().filter_map(|(f, p)| if let Found::Is(f) = f { Some((p, f)) } else { None }).collect();
                if !gone.is_empty() {
                    app.cfg.shelf.retain(|p| !gone.contains(p));
                    app.changed();
                }
            },
        );
    }

    /// Something was moved or renamed. Files stay on the shelf under their new name, unless moving
    /// them was what they were on it for.
    pub fn shelf_follows(&mut self, new: &dyn Fn(&Path) -> Option<PathBuf>) -> bool {
        let leaving = std::mem::take(&mut self.shelf.leaving);
        let mut any = false;
        self.cfg.shelf.retain_mut(|p| match new(p) {
            Some(_) if leaving.contains(p) => {
                any = true;
                false
            }
            Some(to) => {
                any = true;
                *p = to;
                true
            }
            None => true,
        });
        // The others may still be on their way.
        self.shelf.leaving = leaving.into_iter().filter(|p| self.cfg.shelf.contains(p)).collect();
        if any {
            self.look_at_shelf();
        }
        any
    }

    /// Moves or copies everything on the shelf to the open folder, or asks where to.
    pub fn shelf_here(&mut self, moving: bool) {
        let files = self.cfg.shelf.clone();
        if files.is_empty() {
            return self.toast(glyph::SHELF, "There is nothing on the shelf");
        }
        self.shelf.leaving = if moving { files.clone() } else { Vec::new() };
        match &self.here().place {
            Place::Folder(to) => {
                let to = to.clone();
                // What is there already doesn't have to go anywhere.
                let (here, files): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| moving && f.parent().is_some_and(|d| path_key(d) == path_key(&to)));
                if !here.is_empty() {
                    self.cfg.shelf.retain(|p| !here.contains(p));
                    self.changed();
                }
                if !files.is_empty() {
                    self.transfer(files, to, moving);
                }
            }
            _ => self.send_files(files, moving),
        }
    }

    fn shelf_items(&self) -> Vec<Item> {
        let files = self.cfg.shelf.clone();
        let some = !files.is_empty();
        let with = |f: fn(&mut App, Vec<PathBuf>)| {
            let files = files.clone();
            move |app: &mut App| f(app, files.clone())
        };
        vec![
            Item::new("Move to\u{2026}", glyph::MOVE, with(|app, f| {
                app.shelf.leaving = f.clone();
                app.send_files(f, true);
            }))
            .off(!some),
            Item::new("Copy to\u{2026}", glyph::COPY, with(|app, f| app.send_files(f, false))).off(!some),
            self.item(Cmd::ShelfZip).off(!some),
            Item::new("Copy to the clipboard", glyph::PASTE, with(|app, f| app.take(f, false))).off(!some).line(),
            self.item(Cmd::ShelfClear).off(!some).line(),
        ]
    }

    /// The menu of a file on it.
    pub fn shelf_menu(&mut self, n: u16) {
        let Some(p) = self.cfg.shelf.get(n as usize).cloned() else {
            let items = self.shelf_items();
            return self.menu_at_mouse(items);
        };
        let (a, b, c) = (p.clone(), p.clone(), p);
        let remove = a.clone();
        let items = vec![
            Item::new("Open", glyph::OPEN, move |app| {
                let run = super::load::Run::current(app.here());
                let path = a.clone();
                app.work.run(move || (path.is_dir(), path), move |app, (dir, path)| {
                    if !run.is_of(app.here()) { return; }
                    if dir { app.go(Place::Folder(path)) } else { app.open_one(&path) }
                });
            }),
            Item::new("Show in its folder", glyph::FOLDER, move |app| app.reveal(&b)),
            Item::new("Copy path", glyph::LINK, move |app| app.copy_said(&c.to_string_lossy(), "the path")),
            Item::new("Take off the shelf", glyph::CLOSE, move |app| {
                if let Some(i) = app.cfg.shelf.iter().position(|p| *p == remove) {
                    app.take_off(i);
                }
            }).line(),
        ];
        self.menu_at_mouse(items);
    }

    pub fn shelf_click(&mut self, n: u16) {
        match n {
            HEAD => {
                let (from, items) = (self.ui.rect_of(Wid::Shelf(HEAD)).unwrap_or_default(), self.shelf_items());
                self.open_menu(items, from, Wid::Shelf(HEAD));
            }
            OFF..HEAD => self.take_off((n - OFF) as usize),
            n => {
                if let Some(p) = self.cfg.shelf.get(n as usize).cloned() {
                    self.reveal(&p);
                }
            }
        }
    }

    /// The press may be the start of dragging a file off the shelf, or all of them by its head.
    pub fn shelf_press(&mut self, n: u16, x: f32, y: f32) {
        if n < OFF || n == HEAD {
            self.grab = Grab::Shelf { n, at: (x, y) };
        }
    }
    /// What is dragged from a part of it.
    pub fn shelf_drag(&mut self, n: u16) -> Vec<PathBuf> {
        let files = if n == HEAD { self.cfg.shelf.clone() } else { self.cfg.shelf.get(n as usize).cloned().into_iter().collect() };
        self.shelf.leaving = files.clone();
        files
    }

    pub fn shelf_at(&mut self, x: f32, y: f32) -> Option<&mut Scroll> {
        self.shelf.tiles.contains(x, y).then_some(&mut self.shelf.scroll)
    }

    /// Whether files can be dropped on this. What comes from the shelf is on it already.
    pub fn is_shelf(&self, id: Wid, paths: &[PathBuf]) -> bool {
        matches!(id, Wid::Shelf(_)) && !(self.giving && !paths.is_empty() && paths.iter().all(|p| self.shelf.leaving.contains(p)))
    }

    /// Cuts the room for the shelf off the bottom: what is seen of it, and all of it.
    pub fn shelf_room(&mut self, all: &mut Rect) -> Option<(Rect, Rect)> {
        let on = (self.cfg.show_shelf && all.h > 260.0) as u8 as f32;
        let v = self.ui.ease(hash_of(&"shelf"), on, on, 0.045);
        if v < 0.01 {
            self.shelf.tiles = Rect::default();
            return None;
        }
        let seen = all.cut_bottom(((HIGH + 8.0) * v).round());
        Some((seen, Rect::new(seen.x, seen.y + 8.0, seen.w, HIGH)))
    }

    pub fn draw_shelf(&mut self, seen: Rect, card: Rect) {
        self.ui.c.push_clip(seen);
        let (fill, edge, radius) = (self.ui.t.surface, self.ui.t.border, self.ui.corner);
        self.ui.c.round(card, radius, fill);
        self.ui.c.stroke(card, radius, edge);
        self.ui.hit(Wid::Shelf(BODY), card);
        let mut r = card.inset(10.0, 0.0);
        let n = self.cfg.shelf.len();
        let wide = r.w > 760.0;

        let b = r.cut_right(26.0).center(26.0, 26.0);
        let tip = self.tip(Cmd::ShowShelf);
        self.ui.icon_button(Wid::Do(Cmd::ShowShelf), b, glyph::CLOSE, 9.5, &tip, true, false);
        r.cut_right(4.0);
        for (cmd, label) in [(Cmd::ShelfCopy, "Copy here"), (Cmd::ShelfMove, "Move here")] {
            if n == 0 {
                break;
            }
            if wide {
                let w = self.ui.button_width(label, true);
                let b = r.cut_right(w).center(w, 32.0);
                self.ui.button(Wid::Do(cmd), b, label, Some(cmd.icon()), Button::Plain, true);
            } else {
                let b = r.cut_right(32.0).center(32.0, 32.0);
                self.cmd_button(cmd, b, 15.0, true, false);
            }
            r.cut_right(6.0);
        }
        r.cut_right(6.0);

        // The head stands for all of it: it can be dragged, and has a menu.
        let (body, small) = (self.ui.f.strong, self.ui.f.small);
        let known: Vec<Fact> = self.cfg.shelf.iter().filter_map(|p| self.shelf.facts.get(p).copied()).collect();
        let size: u64 = known.iter().filter_map(|f| f.size).sum();
        let note = match n {
            0 => String::new(),
            _ if size > 0 => format!("{}, {}", fmt::plural(n as u64, "item", "items"), fmt::size(size)),
            _ => fmt::plural(n as u64, "item", "items"),
        };
        let head = r.cut_left(if wide { 150.0 } else { 44.0 }).center(if wide { 150.0 } else { 44.0 }, 56.0);
        let id = Wid::Shelf(HEAD);
        self.ui.hit_with(id, head, Cursor::Hand, Some(if n > 0 { "Drag this to take all of them, or click it for more" } else { "Shelf" }));
        self.ui.wash(id, head, 8.0);
        let (c1, c3, link) = (self.ui.t.text, self.ui.t.text3, self.ui.t.link);
        self.ui.c.icon(glyph::SHELF, Rect::new(head.x + 6.0, head.y, 32.0, head.h), 20.0, link);
        if wide {
            let t = Rect::new(head.x + 46.0, head.cy() - 18.0, head.w - 48.0, 18.0);
            self.ui.c.text("Shelf", if note.is_empty() { t.offset(0.0, 9.0) } else { t }, body, Align::Left, c1);
            self.ui.small(&note, t.offset(0.0, 18.0), c3);
        }
        r.cut_left(8.0);
        self.ui.c.line_v(r.x, r.y + 18.0, r.h - 36.0, edge);
        r.cut_left(10.0);

        self.shelf.tiles = r;
        if n == 0 {
            let say = format!("Drag files here, or press {} to collect them from any folder", self.keys.label(Cmd::Shelve));
            self.ui.c.text(&say, r, small, Align::Left, c3);
            self.ui.c.pop_clip();
            return;
        }
        let mut s = self.shelf.scroll;
        s.step(&mut self.ui, n as f32 * (TILE.0 + GAP) - GAP, r.w);
        self.shelf.scroll = s;
        self.ui.c.push_clip(r.inset(0.0, 2.0));
        let first = (s.at / (TILE.0 + GAP)).max(0.0) as usize;
        let last = (((s.at + r.w) / (TILE.0 + GAP)) as usize + 1).min(n);
        for i in first..last {
            let t = Rect::new(r.x + i as f32 * (TILE.0 + GAP) - s.at, r.cy() - TILE.1 * 0.5, TILE.0, TILE.1);
            self.shelf_tile(i, t);
        }
        self.ui.c.pop_clip();
        // Shows that there is more on either side.
        for (more, x, dir) in [(s.at > 1.0, r.x, 1.0), (s.at < s.max() - 1.0, r.right() - 14.0, -1.0)] {
            if more {
                for k in 0..14 {
                    let k = k as f32;
                    let x = if dir > 0.0 { x + k } else { x + 13.0 - k };
                    self.ui.c.fill(Rect::new(x, r.y + 4.0, 1.0, r.h - 8.0), fill.a(1.0 - k / 14.0));
                }
            }
        }
        self.ui.c.pop_clip();
    }

    fn shelf_tile(&mut self, i: usize, r: Rect) {
        let path = self.cfg.shelf[i].clone();
        let fact = self.shelf.facts.get(&path).copied();
        let id = Wid::Shelf(i as u16);
        self.ui.hit_with(id, r, Cursor::Arrow, Some(&path.to_string_lossy()));
        let (off, back) = (Wid::Shelf(OFF + i as u16), self.ui.t.raised);
        self.ui.c.round(r, 8.0, back);
        self.ui.wash(id, r, 8.0);
        let icon = Rect::new(r.x + 9.0, r.y, 30.0, r.h);
        let (dir, stamp) = fact.map_or((path.extension().is_none(), 0), |f| (f.dir, f.modified));
        self.file_art(&path, dir, stamp, icon, 28.0);
        let near = self.ui.hot == id || self.ui.hot == off;
        let text = Rect::new(r.x + 47.0, r.cy() - 17.0, r.w - 54.0 - if near { 16.0 } else { 0.0 }, 17.0);
        let (small, c1, c3) = (self.ui.f.small, self.ui.t.text, self.ui.t.text3);
        let name = name_of(&path);
        let ext = path.extension().filter(|_| !dir).map_or(0, |e| e.len() + 1);
        self.ui.c.text_keep_end(&name, if ext < 9 && ext < name.len() { ext } else { 0 }, text, small, c1);
        let up = path.parent().map(|d| self.names().title(&Place::Folder(d.into()))).unwrap_or_default();
        self.ui.small(&up, text.offset(0.0, 17.0), c3);
        if near {
            let b = Rect::new(r.right() - 22.0, r.y + 4.0, 18.0, 18.0);
            self.ui.icon_button(off, b, glyph::CLOSE, 7.5, "Take off the shelf", true, false);
        }
    }

    /// While files are dragged and the shelf is closed: a place to drop them on it.
    pub fn draw_shelf_hint(&mut self, all: Rect) {
        let dragging = self.over.as_ref().is_some_and(|o| !o.paths.is_empty());
        let on = (dragging && !self.cfg.show_shelf && self.cfg.shelf_hint && self.dialogs.is_empty()) as u8 as f32;
        let v = self.ui.ease(hash_of(&"shelf hint"), 0.0, on, 0.07);
        if v < 0.02 {
            return;
        }
        let small = self.ui.f.small;
        let say = "Collect on the shelf";
        let w = self.ui.c.measure(say, small) + 58.0;
        let r = Rect::new((all.cx() - w * 0.5).round(), all.bottom() - 48.0 + (1.0 - v) * 12.0, w, 38.0);
        let old = self.ui.c.set_fade(v);
        self.ui.panel(r, 19.0);
        self.ui.hit(Wid::Shelf(HINT), r);
        let (c1, link) = (self.ui.t.text, self.ui.t.link);
        self.ui.c.icon(glyph::SHELF, Rect::new(r.x + 14.0, r.y, 18.0, r.h), 15.0, link);
        self.ui.small(say, Rect::new(r.x + 41.0, r.y, r.w - 50.0, r.h), c1);
        self.ui.c.set_fade(old);
    }

    /// What lights up when files are dropped on any part of it.
    pub fn shelf_ring(&self) -> Option<(Rect, f32)> {
        match self.ui.rect_of(Wid::Shelf(BODY)) {
            Some(r) => Some((r.inset(2.0, 2.0), self.ui.corner - 2.0)),
            None => self.ui.rect_of(Wid::Shelf(HINT)).map(|r| (r, r.h * 0.5)),
        }
    }

    /// A few words for a drag that would end on the shelf.
    pub fn shelf_say(&self, paths: &[PathBuf]) -> String {
        format!("Put {} on the shelf", things(paths))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shifted_shelf() {
        let mut s = super::super::stage::Stage::new("shifted-shelf", &["a", "b", "c"]);
        s.0.cfg.shelf = ["a", "b", "c"].map(|n| s.1.join(n)).into();
        s.0.shelf_menu(1);
        s.0.take_off(0);
        s.0.menu_click(Wid::Menu(0, 3));
        assert_eq!(s.0.cfg.shelf, [s.1.join("c")]);
    }

    #[test]
    fn stale_shelf() {
        let mut s = super::super::stage::Stage::new("stale-shelf", &[]);
        s.settle();
        let p = s.1.join("back");
        s.0.put_on_shelf(vec![p.clone()]);
        let late = s.0.work.wait(std::time::Duration::from_secs(5)).unwrap();
        s.0.empty_shelf();
        std::fs::write(&p, "back").unwrap();
        s.0.put_on_shelf(vec![p.clone()]);
        late(&mut s.0);
        s.settle();
        assert_eq!(s.0.cfg.shelf, [p]);
    }

    #[test]
    fn late_open() {
        let mut s = super::super::stage::Stage::new("shelf-open", &["dir/file"]);
        s.0.cfg.shelf = vec![s.1.join("dir")];
        s.0.shelf_menu(0);
        s.0.menu_click(Wid::Menu(0, 0));
        assert_eq!(s.0.here().place, Place::Folder(s.1.clone()));
        s.0.go(Place::Home);
        s.settle();
        assert_eq!(s.0.here().place, Place::Home);
    }

    #[test]
    fn missing_files_are_told_from_missing_drives() {
        let dir = std::env::temp_dir().join(format!("shelf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "abc").unwrap();
        let none = |_: &Path| None;
        assert!(matches!(look(&dir.join("a.txt"), none), Found::Is(Fact { dir: false, size: Some(3), .. })));
        assert!(matches!(look(&dir, |_| Some(7)), Found::Is(Fact { dir: true, size: Some(7), .. })));
        assert!(matches!(look(&dir.join("b.txt"), none), Found::Gone));
        let free = (b'A'..=b'Z').rev().map(|c| PathBuf::from(format!("{}:\\", c as char))).find(|d| !d.exists());
        if let Some(d) = free {
            assert!(matches!(look(&d.join("b.txt"), none), Found::Away));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
