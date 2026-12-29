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
use super::side::gap_at;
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
    ReadOnly(&'static str),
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
    /// Which keys are held. The second mouse button asks what to do instead of just doing it.
    held: Held,
    fit: Fit,
    drive: Drive,
}

/// Whether the drive has said something about `Fit::near`, which is only a guess before.
#[derive(Clone, Copy, PartialEq)]
enum Drive {
    New,
    Asked,
    Known,
}

/// How files and the place under the mouse go together. This is worked out once for each place, as
/// there can be thousands of files and the mouse moves all the time.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Fit {
    /// There are files, not text or things that only become files.
    files: bool,
    /// The place is one of them, or inside of one.
    itself: bool,
    /// They are in it already.
    home: bool,
    /// Going there takes no copying.
    near: bool,
}

impl Fit {
    fn new(paths: &[PathBuf], to: &Target) -> Self {
        let mut f = Self { files: !paths.is_empty(), ..Default::default() };
        match to {
            Target::Zip { file, .. } => f.itself = paths.contains(file),
            Target::Folder(to) => {
                let key = path_key(to);
                f.itself = paths.iter().any(|p| key.strip_prefix(&path_key(p)).is_some_and(|rest| rest.is_empty() || rest.starts_with('\\')));
                let mut last = (None, false);
                f.home = f.files && paths.iter().all(|p| {
                    if last.0 != p.parent() {
                        last = (p.parent(), p.parent().is_some_and(|d| path_key(d) == key));
                    }
                    last.1
                });
                let drive = drive(to);
                f.near = f.files && paths.iter().all(|p| self::drive(p) == drive);
            }
            _ => {}
        }
        f
    }
}

fn drive(p: &Path) -> Option<std::ffi::OsString> {
    match p.components().next() {
        Some(Component::Prefix(x)) => Some(x.as_os_str().to_ascii_lowercase()),
        _ => None,
    }
}
/// A folder can lead to another drive than its letter says. Asking takes a moment when the drive
/// is busy.
fn is_near(paths: &[PathBuf], to: &Path) -> bool {
    let local = matches!(to.components().next(), Some(Component::Prefix(x)) if matches!(x.kind(), Prefix::Disk(_)));
    let mut last = None;
    !local || paths.iter().all(|p| {
        let new = last != p.parent();
        last = p.parent();
        !new || fileops::same_drive(p, to)
    })
}

/// What to do with files at the end of a drag.
fn effect(fit: Fit, inner: bool, to: &Target, held: Held) -> Effect {
    let files = fit.files && !inner;
    match to {
        Target::Nowhere | Target::ReadOnly(_) => Effect::None,
        Target::Folder(_) if !files => Effect::Copy,
        _ if !files => Effect::None,
        Target::Bin if !held.allows(Effect::Move) => Effect::None,
        Target::Bin => Effect::Move,
        Target::Pins(_) | Target::Program(_) | Target::Shelf => Effect::Link,
        // Nothing fits inside itself.
        Target::Zip { .. } | Target::Folder(_) if fit.itself => Effect::None,
        Target::Zip { .. } | Target::Cloud { .. } => Effect::Copy,
        Target::Folder(_) if held.alt || held.ctrl && held.shift => Effect::Link,
        Target::Folder(_) if held.ctrl => Effect::Copy,
        Target::Folder(_) if fit.home => Effect::None,
        Target::Folder(_) if (held.shift || fit.near) && held.allows(Effect::Move) => Effect::Move,
        // Some programs only allow one thing. That is what happens in File Explorer then, too.
        Target::Folder(_) => [Effect::Copy, Effect::Move, Effect::Link].into_iter().find(|&e| held.allows(e)).unwrap_or(Effect::None),
    }
}

/// Where things go that are dragged out of an archive or account into another program.
pub struct Outside {
    dir: PathBuf,
    /// What is there now, or nothing if it didn't work.
    made: Option<Vec<PathBuf>>,
    /// The jobs that were there already.
    before: Vec<u32>,
    idle: Option<f64>,
}

impl App {
    /// Where something would go if it were dropped on a place.
    fn target_of(&self, p: &Place) -> Target {
        match p {
            Place::Folder(f) => Target::Folder(f.clone()),
            Place::Bin => Target::Bin,
            Place::Archive { file, inner } => match self.archive_limit(file) {
                Some(reason) => Target::ReadOnly(reason),
                None => Target::Zip { file: file.clone(), inner: super::place::archive_parts(inner).0.into() },
            },
            // What was found somewhere is no folder.
            Place::Cloud { trail, .. } if trail.last().is_some_and(|s| s.id.starts_with(super::remote::FIND)) => Target::Nowhere,
            Place::Cloud { account, trail } if self.clouds.get(account).is_some_and(|c| c.caps().upload) => {
                Target::Cloud { account: account.clone(), folder: trail.last().map(|s| s.id.clone()).unwrap_or_default(), name: self.names().title(p) }
            }
            _ => Target::Nowhere,
        }
    }

    /// Finds what is under the mouse, and where in it things would go.
    fn target_at(&self, x: f32, y: f32, paths: &[PathBuf]) -> (Wid, Target) {
        let id = self.under(x, y);
        let panes = &self.tabs[self.tab].panes;
        // Folders can be pinned by dropping them between two pins.
        if let (Wid::Side(_) | Wid::SideBlank | Wid::SideFold(_), Some((at, line))) = (id, gap_at(&self.side, "pinned", y)) {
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
                    Place::Archive { .. } if e.is_dir() && !p.place.archive_results() => p.inside(pos).map(|d| self.target_of(&d)).unwrap_or_default(),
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
        // What is carried comes from here and isn't on the disk yet.
        let paths = if self.carried.is_some() { &[] } else { paths };
        self.ui.mouse = Some((x, y));
        self.menu = None;
        // A dialog wants an answer first.
        let (wid, target) = if self.dialogs.is_empty() { self.target_at(x, y, paths) } else { Default::default() };
        // The same files as a moment ago, unless it is a new drag.
        let old = self.over.take().filter(|o| o.paths.len() == paths.len() && o.paths.first() == paths.first());
        let since = old.as_ref().filter(|o| o.wid == wid).map_or(self.ui.now, |o| o.since);
        let inner = self.carried.is_some();
        if let Some(o) = old {
            let (fit, drive) = if o.target == target { (o.fit, o.drive) } else { (Fit::new(paths, &target), Drive::New) };
            self.over = Some(Over { effect: effect(fit, inner, &target, held), target, wid, since, held, fit, drive, ..o });
        } else {
            let fit = Fit::new(paths, &target);
            self.over = Some(Over { paths: paths.to_vec(), effect: effect(fit, inner, &target, held), target, wid, since, held, fit, drive: Drive::New });
        }
        self.ask_drive(false);
        self.over.as_ref().map_or(Effect::None, |o| o.effect)
    }

    /// Finds out whether the drive under the mouse is the one the files are on, if that isn't clear.
    fn ask_drive(&mut self, now: bool) {
        let Some(o) = self.over.as_mut().filter(|o| o.drive == Drive::New || now && o.drive == Drive::Asked) else { return };
        let Target::Folder(to) = o.target.clone() else { return };
        if !o.fit.near || o.fit.home || o.fit.itself {
            o.drive = Drive::Known;
            return;
        }
        o.drive = Drive::Asked;
        let paths = o.paths.clone();
        let then = move |app: &mut App, near: bool, to: PathBuf| {
            let inner = app.carried.is_some();
            if let Some(o) = app.over.as_mut().filter(|o| o.target == Target::Folder(to)) {
                o.fit.near = near;
                o.drive = Drive::Known;
                o.effect = effect(o.fit, inner, &o.target, o.held);
            }
        };
        if now {
            return then(self, is_near(&paths, &to), to);
        }
        self.work.run(move || (is_near(&paths, &to), to), move |app, (near, to)| then(app, near, to));
    }

    pub fn drag_left(&mut self) {
        self.over = None;
        self.ui.mouse = None;
    }

    /// Let go over the window. Returns what happened, as far as the other program is concerned.
    pub fn drag_dropped(&mut self, d: Data, x: f32, y: f32, held: Held) -> Effect {
        if self.carried.is_some() {
            let e = self.drag_over(&[], x, y, held);
            self.drop_carried();
            return e;
        }
        let paths = match &d {
            Data::Files { paths, .. } => paths.clone(),
            _ => Vec::new(),
        };
        // The buttons are up by now, so whether it was the second one is known from before.
        let right = held.right || self.over.as_ref().is_some_and(|o| o.held.right);
        self.drag_over(&paths, x, y, held);
        self.ask_drive(true);
        let Some(o) = self.over.take() else { return Effect::None };
        let e = o.effect;
        if o.target == Target::Nowhere {
            return Effect::None;
        }
        if let (true, Target::Folder(to), false) = (right, &o.target, paths.is_empty()) {
            self.ask_drop(paths, to.clone(), held);
            return Effect::None;
        }
        match (e, o.target) {
            (_, Target::ReadOnly(reason)) => {
                self.warn(reason);
                return Effect::None;
            }
            (Effect::None, _) | (_, Target::Nowhere) => return Effect::None,
            (_, Target::Folder(to)) if paths.is_empty() => self.save_data(d, to),
            (Effect::Link, Target::Folder(to)) => self.make_links(paths, to),
            (e, Target::Folder(to)) => self.transfer(paths, to, e == Effect::Move),
            (_, Target::Zip { file, inner }) => self.add_to_zip(file, inner, paths),
            (_, Target::Cloud { account, folder, .. }) => self.upload_to(account, folder, paths),
            (_, Target::Bin) => self.bin_dropped(paths),
            (_, Target::Program(p)) => {
                let args = paths.iter().map(|p| format!("\"{}\"", p.to_string_lossy())).collect::<Vec<_>>().join(" ");
                let dir = paths[0].parent().map(Path::to_path_buf);
                self.launch(&p.to_string_lossy(), &args, dir, |app, o| app.say_failures("That program didn\u{2019}t start", &o));
            }
            (_, Target::Pins(at)) => self.pin_dropped(paths, at),
            (_, Target::Shelf) => self.put_on_shelf(paths),
        }
        e
    }

    /// Selected copies from the page of duplicates get the same question as with the Delete key.
    fn bin_dropped(&mut self, paths: Vec<PathBuf>) {
        let dragged = |p: &&super::pane::Pane| self.giving && matches!(p.place, Place::Twins(_)) && p.chosen_paths() == paths;
        let twins = self.tabs.iter().flat_map(super::Tab::lists).find(dragged).map(|p| p.id);
        if !twins.is_some_and(|pane| self.keeps_one(pane, &paths, false)) {
            self.bin(paths);
        }
    }

    /// Starts carrying things out of an archive or account. They aren't files yet, so other programs
    /// only get the names that they are going to have.
    pub fn carry(&mut self, inner: Inner) {
        let dir = super::copies::given_dir().join(format!("{}-{}", std::process::id(), self.id()));
        self.acts.push(super::Act::Carry(inner.names().iter().map(|n| dir.join(n)).collect()));
        self.outside = Some(Outside { dir, made: None, before: Vec::new(), idle: None });
        self.carried = Some(inner);
        self.grab = Grab::Carry;
    }

    /// Makes the files that are being carried, as another program is about to take them.
    pub fn fetch_carried(&mut self) {
        let before = self.jobs.iter().map(|j| j.id).collect();
        let (Some(inner), Some(o)) = (self.carried.clone(), &mut self.outside) else { return };
        (o.before, o.made, o.idle) = (before, None, None);
        let dir = o.dir.clone();
        let _ = std::fs::create_dir_all(&dir);
        let mine = dir.clone();
        let then = move |app: &mut App, made: Vec<PathBuf>, whole: bool| {
            // Something else may be on its way to another program by now.
            if let Some(o) = app.outside.as_mut().filter(|o| o.dir == mine) {
                o.made = Some(if whole { made } else { Vec::new() });
            }
        };
        self.fetch(inner, dir, std::rc::Rc::new(then));
    }

    /// What came of that so far: nothing yet, that it didn't work, or the files.
    pub fn carried_so_far(&mut self) -> Option<Option<Vec<PathBuf>>> {
        let now = self.ui.now;
        let Some(o) = &mut self.outside else { return Some(None) };
        if let Some(made) = o.made.take() {
            return Some((!made.is_empty()).then_some(made));
        }
        if !self.dialogs.is_empty() {
            // Nobody can answer while the other program waits.
            while !self.dialogs.is_empty() {
                self.close_dialog();
            }
            self.warn("This archive has a password. Open something in it first, then drag again.");
            return Some(None);
        }
        // A moment without a job means that it ended without anything to show for it.
        let working = self.jobs.iter().any(|j| !o.before.contains(&j.id));
        o.idle = if working { None } else { o.idle.or(Some(now)) };
        o.idle.is_some_and(|t| now - t > 2.0).then_some(None)
    }

    /// Stops making them.
    pub fn stop_carried(&mut self) {
        let Some(o) = &self.outside else { return };
        let new: Vec<u32> = self.jobs.iter().map(|j| j.id).filter(|id| !o.before.contains(id)).collect();
        new.into_iter().for_each(|id| self.stop_job(id));
    }
    /// Lets go of them.
    pub fn drop_carried(&mut self) {
        let (inner, over) = (self.carried.take(), self.over.take());
        if let Some(Over { target: Target::ReadOnly(reason), .. }) = &over {
            return self.warn(*reason);
        }
        if let (Some(inner), Some(Over { effect: Effect::Copy, target: Target::Folder(to), .. })) = (inner, over) {
            self.bring_out(inner, to, false);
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
    fn ask_drop(&mut self, paths: Vec<PathBuf>, to: PathBuf, held: Held) {
        let (a, b, c) = ((paths.clone(), to.clone()), (paths.clone(), to.clone()), (paths, to));
        let items = vec![
            Item::new("Copy here", glyph::COPY, move |app| app.transfer(a.0.clone(), a.1.clone(), false)).off(!held.allows(Effect::Copy)),
            Item::new("Move here", glyph::MOVE, move |app| app.transfer(b.0.clone(), b.1.clone(), true)).off(!held.allows(Effect::Move)),
            Item::new("Create shortcuts here", glyph::LINK, move |app| app.make_links(c.0.clone(), c.1.clone())).off(!held.allows(Effect::Link)),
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
            (Target::ReadOnly(reason), _) => (glyph::CLOSE, reason.to_string()),
            (_, Effect::None) => (glyph::CLOSE, String::new()),
            (Target::Folder(_), _) if o.held.right && !o.paths.is_empty() => (glyph::MORE, "Let go to choose what happens".to_string()),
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
        let gap = matches!(o.target, Target::Pins(_)).then(|| gap_at(&self.side, "pinned", my)).flatten();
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
    fn open_read_only_archives_explain_drops() {
        let mut s = super::super::stage::Stage::new("drop-archive", &["a.tar"]);
        s.frame();
        let r = s.0.ui.rect_of(Wid::Row(0, 0)).unwrap();
        let paths = vec![s.1.join("new.txt")];
        assert_eq!(s.0.target_at(r.cx(), r.cy(), &paths).1, Target::Folder(s.1.clone()));
        for name in ["a.tar", "a.7z", "a.iso", "a.rar", "a.cab"] {
            let place = Place::Archive { file: s.1.join(name), inner: String::new() };
            assert_eq!(s.0.target_of(&place), Target::ReadOnly(super::super::remote::ZIP_ONLY));
            s.0.here_mut().place = place;
            let data = Data::Files { paths: paths.clone(), cut: false };
            assert_eq!(s.0.drag_dropped(data, r.cx(), r.cy(), Held::default()), Effect::None);
            assert_eq!(s.0.toasts.last().unwrap().text(), super::super::remote::ZIP_ONLY);
        }
    }

    #[test]
    fn all_copies_dropped_on_the_bin_are_asked_about() {
        let mut s = super::super::stage::Stage::new("drop-copies", &["a.txt", "b.txt"]);
        s.settle();
        s.0.here_mut().sets = vec![super::super::arrange::Section { start: 0, title: "2 copies".into() }];
        s.0.here_mut().place = Place::Twins(s.1.clone());
        s.0.here_mut().pick_all();
        // The bin is at the end of the sidebar, which can be longer than the window.
        s.0.side.scroll.jump(1e5);
        s.settle();
        let row = s.0.side.rows.iter().position(|r| r.place() == Some(&Place::Bin)).unwrap();
        let r = s.0.ui.rect_of(Wid::Side(row as u16)).unwrap();
        let data = Data::Files { paths: s.0.here().chosen_paths(), cut: false };
        s.0.giving = true;
        s.0.drag_dropped(data, r.cx(), r.cy(), Held::default());
        assert_eq!(s.0.dialogs.last().unwrap().title, "Delete every copy?");
        assert!(s.0.jobs.is_empty());
    }

    #[test]
    fn dragging_does_what_people_expect() {
        let p = |s: &str| vec![PathBuf::from(s)];
        let to = |s: &str| Target::Folder(s.into());
        let plain = Held::default();
        let at = |from: &[PathBuf], to: &Target, held: Held| effect(Fit::new(from, to), false, to, held);
        let e = |from: &str, dest: &str, h: Held| at(&p(from), &to(dest), h);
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
        assert_eq!(e("C:\\", "C:\\a", plain), Effect::None, "a drive doesn't fit into its folders");
        let far = Fit { near: false, ..Fit::new(&p("C:\\a\\x.txt"), &to("C:\\stick")) };
        assert_eq!(effect(far, false, &to("C:\\stick"), plain), Effect::Copy, "a folder that leads to another drive");
        assert_eq!(at(&[], &to("C:\\a"), plain), Effect::Copy, "text and pictures become files");
        assert_eq!(at(&p("C:\\z.zip"), &Target::Zip { file: "C:\\z.zip".into(), inner: String::new() }, plain), Effect::None);
        assert_eq!(at(&p("C:\\x"), &Target::Bin, plain), Effect::Move);
        assert_eq!(at(&[], &Target::Bin, plain), Effect::None);
        let only = |may: u32| Held { may: Some(may), ..plain };
        assert_eq!(e("C:\\a\\x.txt", "C:\\b", only(1)), Effect::Copy, "the other program needs it");
        assert_eq!(e("C:\\a\\x.txt", "D:\\b", only(2)), Effect::Move, "it allows nothing else");
        assert_eq!(e("C:\\a\\x.txt", "C:\\b", only(4)), Effect::Link);
        assert_eq!(at(&p("C:\\x"), &Target::Bin, only(1)), Effect::None);
        let here = std::env::temp_dir();
        assert!(is_near(&[here.join("a.txt"), here.join("b.txt")], &here));
    }
}
