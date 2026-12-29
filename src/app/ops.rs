//! Everything that changes files, opens them, or goes through the clipboard.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gfx::FxSet;

use super::jobs::{name_of, things};
use super::menu::Item;
use super::openers::By;
use super::place::Place;
use super::remote::Inner;
use super::run::path_key;
use super::undo::{Change, PUTTING};
use super::{thumbs, App, Focus, Rename};
use crate::cmd::Cmd;
use crate::helper::{Ask, Classic, Failure, Handler, Outcome, Role, Tell};
use crate::sys::data::{self, Data};
use crate::sys::loose::Loose;
use crate::sys::{list, reg};
use crate::ui::glyph;

/// Files with what they are called now and what they will be called.
pub type Pairs = Vec<(PathBuf, PathBuf)>;

/// The name that somebody typed. Windows drops dots and spaces from the end without saying so.
fn meant(typed: &str) -> &str {
    typed.trim_end_matches([' ', '.']).trim_start()
}

/// Only the name is marked when it is about to be changed. Someone who types the ending as well
/// doesn't want it twice.
fn once(new: &mut String, old: &str) {
    let Some(dot) = old.rfind('.').filter(|&d| d > 0) else { return };
    let ending = &old[dot..];
    let twice = |s: &str| s.len() > 2 * ending.len() && s.get(s.len() - 2 * ending.len()..).is_some_and(|t| t.eq_ignore_ascii_case(&ending.repeat(2)));
    if ending.len() > 1 && twice(new) && !twice(old) {
        new.truncate(new.len() - ending.len());
    }
}

/// Text files larger than this aren't put on the clipboard whole.
const MOST_TEXT: u64 = 8 << 20;

impl App {
    // The clipboard

    pub fn set_clip(&mut self, d: Data) -> bool {
        self.inner_clip = None;
        if self.headless {
            self.fake_clip = d;
            return true;
        }
        let ok = data::set(&d);
        self.clip_seen = data::sequence();
        if !ok {
            self.warn("Another program is using the clipboard. Try again in a moment.");
        }
        ok
    }
    pub fn clip(&self) -> Data {
        if self.headless {
            self.fake_clip.clone()
        } else {
            data::get()
        }
    }
    pub fn copy_text(&mut self, s: &str) {
        self.set_clip(Data::Text(s.into()));
    }
    /// Copies text and says so, for menus where nothing else shows that it worked.
    pub fn copy_said(&mut self, s: &str, what: &str) {
        if self.set_clip(Data::Text(s.into())) {
            self.toast(glyph::COPY, format!("Copied {what}"));
        }
    }
    pub fn clip_text(&self) -> Option<String> {
        if self.headless {
            return match &self.fake_clip {
                Data::Text(s) => Some(s.clone()),
                Data::Files { paths, .. } => Some(paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("\r\n")),
                _ => None,
            };
        }
        data::text()
    }
    pub fn can_paste(&self) -> bool {
        if self.headless {
            self.fake_clip != Data::Nothing
        } else {
            data::has_something()
        }
    }
    /// Another program copied something, so nothing here is waiting to be moved any more.
    pub fn clipboard_changed(&mut self) {
        if data::sequence() != self.clip_seen {
            self.cut.clear();
            self.inner_clip = None;
        }
    }

    pub fn cut_or_copy(&mut self, cut: bool) {
        let p = self.here();
        if p.picked.count == 0 {
            return;
        }
        if !p.on_disk() {
            if p.place == Place::Bin {
                return self.warn("Restore these first.");
            }
            // The real thing is inside an archive or online. Other programs get the names.
            let names: Vec<String> = p.chosen().into_iter().map(|c| p.list.name(p.row(c)).into_owned()).collect();
            if let Some(inner) = Inner::of(p) {
                self.take_inner(inner, names, cut && p.caps.delete);
            }
            return;
        }
        let paths = p.chosen_paths();
        self.take(paths, cut);
    }

    /// Puts something from an archive or an account on the clipboard.
    pub fn take_inner(&mut self, inner: Inner, names: Vec<String>, cut: bool) {
        let n = names.len();
        if self.set_clip(Data::Text(names.join("\r\n"))) {
            self.inner_clip = Some((inner, cut));
            let (icon, done) = if cut { (glyph::CUT, "Cut") } else { (glyph::COPY, "Copied") };
            self.toast(icon, format!("{done} {}. Paste {} in any folder.", crate::sys::fmt::plural(n as u64, "item", "items"), if n == 1 { "it" } else { "them" }));
        }
    }

    /// Puts files on the clipboard.
    pub fn take(&mut self, paths: Vec<PathBuf>, cut: bool) {
        let marks: FxSet<PathBuf> = if cut { paths.iter().cloned().collect() } else { FxSet::default() };
        if self.set_clip(Data::Files { paths, cut }) {
            self.cut = marks;
        }
    }

    pub fn paste(&mut self) {
        match self.here().place.clone() {
            Place::Folder(p) => self.paste_into(p),
            Place::Archive { file, inner } => {
                match self.clip() {
                    Data::Files { paths, .. } => self.add_to_zip(file, inner, paths),
                    Data::Nothing => self.toast(glyph::PASTE, "There is nothing to paste"),
                    _ => self.warn("Only files can be added to an archive."),
                }
            }
            Place::Cloud { .. } if self.here().caps.upload => {
                if let Data::Files { paths, .. } = self.clip() {
                    self.upload(paths);
                }
            }
            _ => self.warn("This isn\u{2019}t a folder things can be put in."),
        }
    }

    pub fn paste_into(&mut self, to: PathBuf) {
        if let Some((inner, cut)) = self.inner_clip.clone() {
            if cut {
                self.set_clip(Data::Nothing);
            }
            return self.bring_out(inner, to, cut);
        }
        match self.clip() {
            Data::Nothing => self.toast(glyph::PASTE, "There is nothing to paste"),
            Data::Files { paths, cut } => {
                if cut {
                    self.cut.clear();
                    // What was moved can't be moved again.
                    self.set_clip(Data::Nothing);
                }
                self.transfer(paths, to, cut);
            }
            other => self.save_data(other, to),
        }
    }

    /// Copies files out of another program, with the progress in sight.
    fn take_out(&mut self, files: Loose, to: PathBuf) {
        let what = things(&files.names());
        let cancel = connect::Cancel::new();
        let id = self.own_job(format!("Copying {what} to {}", self.names().title(&Place::Folder(to.clone()))), glyph::COPY, cancel.clone());
        self.work.slow(move |tx| {
            let r = files.save(&to, &|| cancel.is_cancelled(), &mut |p, now| {
                let now = name_of(now);
                tx.send(move |app| app.job_progress(id, p, now));
            });
            tx.send(move |app| {
                app.end_job(id);
                let failed = r.failed.into_iter().map(|(path, e)| Failure { path, text: e.to_string(), denied: false }).collect();
                let done = r.made.into_iter().map(|p| (p.clone(), p)).collect();
                app.transferred(format!("copying {what}"), false, to, Outcome { done, failed, files: r.files, bytes: r.bytes, stopped: r.stopped, ..Default::default() });
            });
        });
    }

    /// Makes files out of pasted or dropped text, pictures and links.
    pub fn save_data(&mut self, d: Data, to: PathBuf) {
        let d = match d {
            Data::Loose(files) => return self.take_out(files, to),
            d => d,
        };
        let named = matches!(d, Data::Link { .. });
        self.work.run(
            move || data::save(d, &to),
            move |app, r| match r {
                Ok(made) if !made.is_empty() => {
                    app.want_paths(&made);
                    // Something with a made-up name should get a better one.
                    let pane = app.here_mut();
                    if !named && !pane.want.is_empty() {
                        pane.want_rename = true;
                    }
                    app.did(format!("pasting {}", things(&made)), Change::New(made));
                }
                Ok(_) => app.toast(glyph::PASTE, "There is nothing to paste"),
                Err(e) => app.warn(fileops::Error::from(e).to_string()),
            },
        );
    }

    /// Shortcuts to the files on the clipboard.
    pub fn paste_links(&mut self) {
        let (Data::Files { paths, .. }, Some(to)) = (self.clip(), self.here().place.folder().map(Path::to_path_buf)) else {
            return self.toast(glyph::LINK, "Copy some files first");
        };
        self.make_links(paths, to);
    }
    pub fn make_links(&mut self, paths: Vec<PathBuf>, to: PathBuf) {
        // Two of them can have the same name, and none of them is there before all have one.
        let named = move || {
            let mut taken = std::collections::HashSet::new();
            let mut free = |p: &PathBuf| {
                let name = name_of(p).trim_end_matches(['\\', ':']).to_string();
                (1..).map(|n| fileops::free_name(&to.join(if n == 1 { format!("{name}.lnk") } else { format!("{name} ({n}).lnk") }))).find(|at| taken.insert(path_key(at)))
            };
            paths.into_iter().filter_map(|p| free(&p).map(|at| (p, at))).collect::<Vec<_>>()
        };
        self.work.run(named, |app, links| {
            // One step to undo, once the last one is there.
            let (left, made) = (Rc::new(Cell::new(links.len())), Rc::new(RefCell::new(Vec::new())));
            for (target, at) in links {
                let (left, made, new) = (left.clone(), made.clone(), at.clone());
                app.shell(Ask::Link { target, at }, move |app, o| {
                    if o.failed.is_empty() {
                        made.borrow_mut().push(new);
                    }
                    app.say_failures("The shortcut couldn\u{2019}t be created", &o);
                    left.set(left.get() - 1);
                    let made = if left.get() == 0 { made.take() } else { Vec::new() };
                    if !made.is_empty() {
                        app.want_paths(&made);
                        app.did(if made.len() == 1 { "creating a shortcut".into() } else { format!("creating {} shortcuts", made.len()) }, Change::New(made));
                    }
                });
            }
        });
    }

    // Copying and moving

    pub fn transfer(&mut self, from: Vec<PathBuf>, to: PathBuf, moving: bool) {
        self.transfer_then(from, to, moving, App::transferred);
    }

    fn transfer_then(&mut self, mut from: Vec<PathBuf>, to: PathBuf, moving: bool, then: impl FnOnce(&mut App, String, bool, PathBuf, Outcome) + 'static) {
        let key = path_key(&to);
        if moving {
            from.retain(|p| p.parent().is_none_or(|d| path_key(d) != key));
        }
        if from.is_empty() {
            return;
        }
        let what = things(&from);
        let title = format!("{} {what} to {}", if moving { "Moving" } else { "Copying" }, self.names().title(&Place::Folder(to.clone())));
        let done = format!("{} {what}", if moving { "moving" } else { "copying" });
        let pairs: Vec<(PathBuf, PathBuf)> = from.iter().filter_map(|f| Some((f.clone(), to.join(f.file_name()?)))).collect();
        let dirs: Vec<PathBuf> = from.iter().filter_map(|f| f.parent().map(Path::to_path_buf)).collect();
        let dest = to.clone();
        let (ask, ch) = if moving { (Ask::Move { from, to }, glyph::MOVE) } else { (Ask::Copy { from, to }, glyph::COPY) };
        let id = self.start(title, ch, ask, move |app, o| {
            if moving {
                app.touch(&dirs);
            }
            then(app, done, moving, dest, o);
        });
        self.job_classic(id, if moving { Classic::Move } else { Classic::Copy }, pairs);
    }

    fn transferred(&mut self, what: String, moving: bool, to: PathBuf, o: Outcome) {
        self.say_failures(if moving { "Some files couldn\u{2019}t be moved" } else { "Some files couldn\u{2019}t be copied" }, &o);
        let made: Vec<PathBuf> = o.done.iter().map(|d| d.1.clone()).collect();
        self.want_paths(&made);
        self.touch(std::slice::from_ref(&to));
        let n = o.done.len() + o.merged.len();
        let ch = if moving { glyph::MOVE } else { glyph::COPY };
        if (n > 0 || o.replaced > 0) && !o.stopped && !self.is_open(&to) {
            // Where it can be seen, it doesn't need saying.
            let text = transfer_text(&what, moving, &self.names().title(&Place::Folder(to.clone())), &o);
            let show = made.first().cloned().unwrap_or(to);
            self.toast_with(ch, text, "Show", move |app| app.reveal(&show));
        }
        let all: Vec<(PathBuf, PathBuf)> = o.done.into_iter().chain(o.merged).collect();
        self.did(what, if moving { Change::Moved(all) } else { Change::New(all.into_iter().map(|p| p.1).collect()) });
        if n > 0 && o.stopped {
            self.offer_undo(ch, if o.files > 0 { format!("Stopped after {}", crate::sys::fmt::plural(o.files, "file", "files")) } else { "Stopped halfway".into() });
        }
    }

    /// Whether a folder is on screen right now.
    pub fn is_open(&self, dir: &Path) -> bool {
        let k = path_key(dir);
        self.tabs[self.tab].panes.iter().any(|p| matches!(&p.place, Place::Folder(f) if path_key(f) == k))
    }

    /// Reads these folders again wherever they are open.
    pub fn touch(&mut self, dirs: &[PathBuf]) {
        let keys: FxSet<String> = dirs.iter().map(|d| path_key(d)).collect();
        let now = self.ui.now;
        let mut counted = false;
        for p in self.tabs.iter_mut().flat_map(super::Tab::lists_mut) {
            if let Place::Space(d) = &p.place {
                counted |= dirs.iter().any(|t| t.starts_with(d));
            }
            let hit = match &p.place {
                Place::Folder(f) => keys.contains(&path_key(f)),
                Place::Compare { left, right } => dirs.iter().any(|d| [left, right].iter().any(|s| d.starts_with(s) || s.parent() == Some(d))),
                Place::Bin | Place::Search { .. } | Place::Tag(_) | Place::Twins(_) => true,
                _ => false,
            };
            if hit {
                p.stale = Some(now);
            }
        }
        // The next search is about to miss what just changed, even if the last one was a moment ago.
        self.index.is_old();
        // This page shows what the index says, and is read again once that is up to date.
        if counted {
            self.update_index();
        }
    }

    pub fn duplicate(&mut self) {
        let mut by_dir: std::collections::BTreeMap<PathBuf, Vec<PathBuf>> = Default::default();
        for p in self.chosen_on_disk() {
            if let Some(d) = p.parent() {
                by_dir.entry(d.into()).or_default().push(p);
            }
        }
        for (dir, files) in by_dir {
            self.transfer(files, dir, false);
        }
    }

    /// Copies or moves the selection to the folder on the other side.
    pub fn to_other_side(&mut self, moving: bool) {
        let t = &self.tabs[self.tab];
        let Some(Place::Folder(to)) = t.panes.get(1 - t.active.min(1)).filter(|_| t.panes.len() > 1).map(|p| p.place.clone()) else {
            return self.toast_with(glyph::SPLIT, "Open a folder on the other side first", "Split", |app| app.run(Cmd::Split));
        };
        match Inner::of(self.here()) {
            Some(inner) => self.bring_out(inner, to, moving),
            None => {
                let files = self.chosen_on_disk();
                self.transfer(files, to, moving);
            }
        }
    }

    /// Selected files, as long as they are real ones.
    pub fn chosen_on_disk(&self) -> Vec<PathBuf> {
        let p = self.here();
        if p.on_disk() {
            p.chosen_paths()
        } else {
            Vec::new()
        }
    }

    // Deleting

    pub fn delete(&mut self, forever: bool) {
        let p = self.here();
        if p.place == Place::Bin {
            return self.purge_chosen();
        }
        if !p.on_disk() {
            return self.delete_remote();
        }
        let paths = p.chosen_paths();
        if paths.is_empty() {
            return;
        }
        let pane = p.id;
        if self.keeps_one(pane, &paths, forever) {
            return;
        }
        if forever {
            return self.ask_erase(paths, None);
        }
        if self.cfg.confirm_delete {
            let n = things(&paths);
            self.confirm("Move to the Recycle Bin?", &format!("{} will wait there until you empty it.", capital(&n)), "Delete", move |app| app.bin(paths.clone()));
        } else {
            self.bin(paths);
        }
    }

    /// Asks first if deleting what is selected in a pane would leave nothing of something. True
    /// when it did.
    pub fn keeps_one(&mut self, pane: u32, paths: &[PathBuf], forever: bool) -> bool {
        let Some(p) = self.pane_by_id(pane) else { return false };
        let whole = p.whole_sets();
        if whole.is_empty() {
            return false;
        }
        let first = p.chosen().into_iter().filter(|&c| whole.contains(&p.row(c))).map(|c| p.path(c)).collect();
        self.ask_keep_one(paths.to_vec(), first, forever);
        true
    }

    /// All copies of something are selected, so nothing of it would be left.
    fn ask_keep_one(&mut self, paths: Vec<PathBuf>, first: FxSet<PathBuf>, forever: bool) {
        let one = first.len() == 1;
        let of = if one { "a file".to_string() } else { crate::sys::fmt::plural(first.len() as u64, "file", "files") };
        let text = format!("Every copy of {of} is selected, so nothing of {} would be left.", if one { "it" } else { "them" });
        let rest: Vec<PathBuf> = paths.iter().filter(|p| !first.contains(*p)).cloned().collect();
        let go = |paths: Vec<PathBuf>| move |app: &mut App| if forever { app.ask_erase(paths.clone(), None) } else { app.bin(paths.clone()) };
        let d = super::dialog::Dialog::new("Delete every copy?", glyph::WARNING, move |app| {
            app.f_note(&text);
            app.f_gap(4.0);
        });
        self.open_dialog(d.other("Delete all", go(paths)).ok(if one { "Keep one" } else { "Keep one of each" }, go(rest)));
    }

    pub fn bin(&mut self, paths: Vec<PathBuf>) {
        let what = things(&paths);
        let dirs: Vec<PathBuf> = paths.iter().filter_map(|p| p.parent().map(Path::to_path_buf)).collect();
        self.start(format!("Deleting {what}"), glyph::DELETE, Ask::Bin(paths.clone()), move |app, mut o| {
            app.touch(&dirs);
            if !o.binned.is_empty() {
                let n = if o.failed.is_empty() && !o.stopped { what.clone() } else { crate::sys::fmt::plural(o.binned.len() as u64, "item", "items") };
                app.did(format!("deleting {n}"), Change::Gone(std::mem::take(&mut o.binned)));
                app.offer_undo(glyph::DELETE, format!("Deleted {n}"));
            }
            // Drives without a bin, and things too large for it.
            let text = fileops::Error::NoBin.to_string();
            let (no_bin, other): (Vec<_>, Vec<_>) = std::mem::take(&mut o.failed).into_iter().partition(|f| f.text == text);
            if !no_bin.is_empty() {
                app.ask_erase(no_bin.into_iter().map(|f| f.path).collect(), Some("The Recycle Bin can\u{2019}t take this, so it can only be deleted for good."));
            }
            let (denied, other): (Vec<_>, Vec<_>) = other.into_iter().partition(|f| f.denied);
            if !denied.is_empty() {
                let paths: Vec<PathBuf> = denied.into_iter().map(|f| f.path).collect();
                app.as_admin(&format!("Windows didn\u{2019}t let you delete {}.", things(&paths)), Classic::Delete, paths.into_iter().map(|p| (p.clone(), p)).collect());
            }
            o.failed = other;
            app.say_failures("Some files couldn\u{2019}t be deleted", &o);
        });
    }

    /// Offers to try again with administrator rights.
    fn as_admin(&mut self, text: &str, op: Classic, pairs: Vec<(PathBuf, PathBuf)>) {
        let text = format!("{text} An administrator can.");
        let d = super::dialog::Dialog::new("Permission needed", glyph::SHIELD, move |app| {
            app.f_note(&text);
            app.f_gap(4.0);
        })
        .ok("Continue as administrator", move |app| app.classic(op, pairs.clone()));
        self.queue_dialog(d);
    }

    fn ask_erase(&mut self, paths: Vec<PathBuf>, why: Option<&str>) {
        let n = things(&paths);
        let text = format!("{}{} can\u{2019}t be brought back afterwards.", why.map(|w| format!("{w} ")).unwrap_or_default(), capital(&n));
        self.confirm_next("Delete for good?", &text, "Delete for good", move |app| {
            let dirs: Vec<PathBuf> = paths.iter().filter_map(|p| p.parent().map(Path::to_path_buf)).collect();
            app.start(format!("Deleting {n}"), glyph::DELETE, Ask::Erase(paths.clone()), move |app, o| {
                app.touch(&dirs);
                app.say_failures("Some files couldn\u{2019}t be deleted", &o);
            });
        });
    }

    // New things

    /// Shows something new in the list it was made in, ready for a name of its own.
    fn name_new(&mut self, id: u32, p: &Path) {
        self.want_paths(&[p.to_path_buf()]);
        if let Some(pane) = self.pane_by_id(id).filter(|pane| pane.place.folder() == p.parent()) {
            pane.want_rename = true;
        }
    }

    /// Creates a folder in a pane's folder and starts naming it.
    pub fn new_folder(&mut self) {
        let id = self.here().id;
        self.make_folder(move |app, p| {
            app.name_new(id, &p);
            app.did("creating a folder", Change::New(vec![p]));
        });
    }

    fn make_folder(&mut self, then: impl FnOnce(&mut App, PathBuf) + Send + 'static) {
        let p = self.here();
        let Place::Folder(dir) = p.place.clone() else {
            return if p.caps.make_dir { self.make_remote_folder() } else { self.warn("New folders can\u{2019}t be made here.") };
        };
        self.work.run(
            move || {
                let p = fileops::free_name(&dir.join("New folder"));
                std::fs::create_dir(&p).map(|_| p).map_err(|e| (fileops::Error::from(e), dir))
            },
            move |app, r| match r {
                Ok(p) => then(app, p),
                Err((fileops::Error::Denied, dir)) => {
                    let p = fileops::free_name(&dir.join("New folder"));
                    app.as_admin("Windows doesn\u{2019}t let you create folders here.", Classic::NewFolder, vec![(p.clone(), p)]);
                }
                Err((e, _)) => app.warn(e.to_string()),
            },
        );
    }

    /// Puts the selection into a new folder. That gets its name once everything is in there, so that
    /// nothing is still on the way to a folder that is called something else by now.
    pub fn folder_from(&mut self) {
        let (files, id) = (self.chosen_on_disk(), self.here().id);
        self.make_folder(move |app, to| {
            app.transfer_then(files, to, true, move |app, _, _, to, o| {
                app.say_failures("Some files couldn\u{2019}t be moved", &o);
                app.name_new(id, &to);
                let all: Vec<(PathBuf, PathBuf)> = o.done.into_iter().chain(o.merged).collect();
                if all.is_empty() {
                    return app.did("creating a folder", Change::New(vec![to]));
                }
                // Undone in one go: the files go back, and the folder goes with them.
                let what = format!("{PUTTING}{} into a new folder", things(&all.iter().map(|p| p.0.clone()).collect::<Vec<_>>()));
                app.did_making(what, Change::Moved(all), vec![to]);
            });
        });
    }

    pub fn make_file(&mut self, name: &str) {
        let Place::Folder(dir) = self.here().place.clone() else { return self.warn("New files can\u{2019}t be made here.") };
        let id = self.here().id;
        let name = name.to_string();
        self.work.run(
            move || {
                let p = fileops::free_name(&dir.join(&name));
                // Programs can say what a new file of theirs starts with. Many begin with an empty
                // one, but Excel can't open that.
                let own = p.extension().and_then(|e| crate::sys::fresh::body(&e.to_string_lossy().to_lowercase())).filter(|b| !b.is_empty());
                let body = own.unwrap_or_else(|| if name.ends_with(".xlsx") { convert::blank_workbook() } else { Vec::new() });
                data::write_new(&p, &body).map_err(fileops::Error::from)
            },
            move |app, r| match r {
                Ok(p) => {
                    app.name_new(id, &p);
                    app.did("creating a file", Change::New(vec![p]));
                }
                Err(e) => app.warn(e.to_string()),
            },
        );
    }

    // Names

    /// Why a file can't get the name that is typed. Nothing at all means that it keeps the old one.
    pub fn name_trouble(&self, r: &Rename) -> Option<&'static str> {
        let new = meant(&r.field.text);
        if new.is_empty() {
            return None;
        }
        if let Some(problem) = fileops::name_problem(new) {
            return Some(problem);
        }
        let p = self.tabs.iter().flat_map(super::Tab::lists).find(|p| p.id == r.pane)?;
        if !matches!(p.place, Place::Folder(_) | Place::Archive { .. }) {
            return None;
        }
        let low = new.to_lowercase();
        let same = |i: usize| if new.is_ascii() { p.list.name_bytes(i).eq_ignore_ascii_case(new.as_bytes()) } else { p.list.name(i).to_lowercase() == low };
        (0..p.list.len()).any(|i| i != r.row && p.list.entries[i].dir == p.list.entries[r.row].dir && same(i)).then_some("There is something else with that name already.")
    }

    pub fn finish_rename(&mut self, save: bool) {
        let Some(r) = self.rename.take() else { return };
        if self.focus == Focus::Rename {
            self.focus = Focus::Files;
        }
        let mut new = meant(&r.field.text).to_string();
        let Some(p) = self.pane_by_id(r.pane) else { return };
        if r.row < p.list.len() && !p.list.entries[r.row].is_dir() {
            once(&mut new, &p.list.name(r.row));
        }
        if !save || r.row >= p.list.len() || p.list.name(r.row) == new.as_str() || new.is_empty() {
            return;
        }
        if let Some(problem) = r.problem {
            return self.warn(problem);
        }
        if !p.on_disk() {
            return self.rename_remote(r.pane, r.row, new);
        }
        let from = p.list.path(r.row);
        let to = from.with_file_name(&new);
        // The new name shows at once, and the folder is read again when it is done.
        self.rename_row(r.pane, r.row, &new);
        self.rename_paths(vec![(from, to)], Some(r.pane));
    }

    /// Shows another name for a file before it has it. What is known about its contents stays.
    pub fn rename_row(&mut self, pane: u32, row: usize, new: &str) {
        let looked = self.looked_file();
        let Some(p) = self.pane_by_id(pane).filter(|p| row < p.list.len()) else { return };
        let was = thumbs::contents(&p.list, row);
        p.list.rename(row, new);
        let is = thumbs::contents(&p.list, row);
        self.thumbs.renamed(&[(was, is)]);
        self.look_renamed(looked);
    }

    pub fn rename_paths(&mut self, pairs: Vec<(PathBuf, PathBuf)>, pane: Option<u32>) {
        let (olds, news): (Vec<PathBuf>, Vec<PathBuf>) = pairs.iter().cloned().unzip();
        let what = format!("renaming {}", things(&olds));
        self.names_to_come.extend(news.iter().cloned());
        self.work.run(
            move || fileops::rename_all(&pairs).map_err(|e| e.1).map(|_| pairs.clone()).map_err(|e| (e, pairs)),
            move |app, r| {
                app.names_to_come.retain(|n| !news.contains(n));
                match r {
                    Ok(pairs) => {
                        app.want_paths(&news);
                        app.did(what, Change::Renamed(pairs));
                    }
                    Err((e, pairs)) => {
                        if let Some(id) = pane {
                            app.reload(id);
                        }
                        app.rename_failed(e, pairs);
                    }
                }
            },
        );
    }

    /// Renames files in parts, each of them all at once, and then says which parts are done and what
    /// went wrong. When it takes a while, a card shows how far it is. Stopping it takes back the
    /// part that it was in.
    pub fn rename_job(&mut self, title: String, parts: Vec<Pairs>, then: impl FnOnce(&mut App, Vec<Pairs>, Option<(fileops::Error, Pairs)>) + Send + 'static) {
        let cancel = connect::Cancel::new();
        let id = self.own_job(title, glyph::RENAME, cancel.clone());
        self.work.slow(move |tx| {
            let total: usize = parts.iter().map(Vec::len).sum();
            let (mut done, mut count, mut wrong) = (Vec::new(), 0, None);
            let mut told = std::time::Instant::now();
            for part in parts {
                let r = fileops::rename_all_with(&part, &mut |n, of| {
                    if told.elapsed().as_millis() > 60 {
                        told = std::time::Instant::now();
                        let p = fileops::Progress { files: (count + part.len() * n / of.max(1)) as u64, total_files: total as u64, ..Default::default() };
                        tx.send(move |app| app.job_progress(id, p, String::new()));
                    }
                    !cancel.is_cancelled()
                });
                if let Err((_, e)) = r {
                    wrong = Some((e, part));
                    break;
                }
                count += part.len();
                done.push(part);
            }
            tx.send(move |app| {
                app.end_job(id);
                then(app, done, wrong);
            });
        });
    }

    /// Says why files kept their names, and what can be done about it.
    pub fn rename_failed(&mut self, e: fileops::Error, pairs: Vec<(PathBuf, PathBuf)>) {
        match e {
            fileops::Error::Denied => {
                let text = if pairs.len() == 1 { "Windows didn\u{2019}t let you change this name." } else { "Windows didn\u{2019}t let you change these names." };
                self.as_admin(text, Classic::Rename, pairs);
            }
            fileops::Error::Stopped => self.toast(glyph::RENAME, "Stopped. The old names are back"),
            fileops::Error::InUse => {
                let paths: Vec<PathBuf> = pairs.into_iter().map(|p| p.0).collect();
                self.toast_with(glyph::LOCK, e.to_string(), "What is it?", move |app| app.who_uses(paths.clone()));
            }
            e => self.warn(e.to_string()),
        }
    }

    // Opening

    pub fn open_files(&mut self, positions: Vec<usize>) {
        if positions.is_empty() {
            return;
        }
        let p = self.here();
        if p.place == Place::Bin {
            return self.toast_with(glyph::UNDO, "Restore it first, then it can be opened", "Restore", |app| app.run(Cmd::Restore));
        }
        if !p.on_disk() {
            if let Some(inner) = Inner::at(p, &positions) {
                self.open_inner(inner);
            }
            return;
        }
        let one = positions.len() == 1;
        let mut plain = Vec::new();
        let mut links = Vec::new();
        let mut inside = Vec::new();
        for pos in positions {
            let path = p.path(pos);
            if super::openers::ending(&path) == "lnk" {
                links.push(path);
            } else if self.opener(&path) == By::Sift {
                inside.push(Place::Archive { file: path, inner: String::new() });
            } else {
                plain.push(path);
            }
        }
        // One archive opens here, and several of them in tabs.
        if let Some(to) = inside.pop_if(|_| one) {
            return self.go(to);
        }
        for to in inside {
            self.add_tab(vec![to], false);
        }
        // A shortcut to a folder should open here, and not in another window.
        for l in links {
            let link = l.clone();
            self.work.run(
                move || crate::sys::lnk::target(&l).map(|t| (t.is_dir(), t.is_file(), t)),
                move |app, to| match to {
                    Some((true, _, d)) => app.go(Place::Folder(d)),
                    // Windows would open the file it leads to its own way.
                    Some((_, true, f)) if app.opener(&f) != By::Windows => app.open_one(&f),
                    _ => app.open_paths(vec![link]),
                },
            );
        }
        self.open_paths(plain);
    }

    /// Opens a file the way a double click in a list would.
    pub fn open_one(&mut self, p: &Path) {
        if self.opener(p) == By::Sift {
            self.go(Place::Archive { file: p.into(), inner: String::new() });
        } else {
            self.open_paths(vec![p.into()]);
        }
    }

    /// Opens files in the programs that somebody chose for them, or in the ones Windows has.
    pub fn open_paths(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        if paths.len() > 12 {
            let n = paths.len();
            return self.confirm(&format!("Open {n} files?"), "Each one opens in its own window, which can take a while.", "Open them all", move |app| app.open_now(paths.clone()));
        }
        self.open_now(paths);
    }
    fn open_now(&mut self, paths: Vec<PathBuf>) {
        for p in &paths {
            self.cfg.opened(p);
        }
        self.save_at = Some(self.ui.now + 2.0);
        let paths = self.open_by_choice(paths);
        if !paths.is_empty() {
            self.shell(Ask::Open { paths, verb: String::new(), args: String::new(), dir: None }, |app, o| app.say_failures("Some files couldn\u{2019}t be opened", &o));
        }
    }

    /// A program with something to pass to it, as typed in the address bar.
    pub fn run_program(&mut self, text: &str, dir: Option<PathBuf>) {
        let (program, args) = split_command(text);
        let name = program.to_string();
        self.launch(program, args, dir, move |app, o| {
            if !o.failed.is_empty() {
                app.warn(format!("\u{201c}{name}\u{201d} isn\u{2019}t a folder or a program that can be found."));
            }
        });
    }
    pub fn launch(&mut self, program: &str, args: &str, dir: Option<PathBuf>, done: impl FnOnce(&mut App, Outcome) + 'static) {
        self.shell(Ask::Open { paths: vec![program.into()], verb: String::new(), args: args.into(), dir }, done);
    }

    pub fn open_admin(&mut self) {
        let paths = self.chosen_on_disk();
        self.shell(Ask::Open { paths, verb: "runas".into(), args: String::new(), dir: None }, |app, o| app.say_failures("That didn\u{2019}t start", &o));
    }

    /// A menu with the programs that can open the selected file.
    pub fn open_with(&mut self) {
        let paths = self.chosen_on_disk();
        let Some(first) = paths.first().cloned() else { return };
        let ext = super::openers::ending(&first);
        self.ask(Role::Shell, Ask::Openers(vec![ext.clone()]), move |app, tell, _| {
            app.heard_openers(tell);
            let super::openers::Known { usual, mut list } = app.openers.known.get(&ext).cloned().unwrap_or_default();
            let now = app.opener(&first);
            // A program that was chosen for these belongs here, whether it offers itself or not.
            if let By::Program(o) = &now {
                if !list.iter().any(|h| o.is(&h.id, &h.name)) {
                    list.insert(0, Handler { id: o.id.clone(), name: o.name.clone() });
                }
            }
            let mut items = vec![Item::heading("Open with")];
            for h in list {
                let on = match &now {
                    By::Program(o) => o.is(&h.id, &h.name),
                    By::Windows => h.name == usual,
                    By::Sift => false,
                };
                let (id, files) = (h.id, paths.clone());
                items.push(Item::new(h.name, glyph::APPS, move |app| app.shell(Ask::OpenBy { paths: files.clone(), handler: id.clone() }, |app, o| app.say_failures("That program couldn\u{2019}t open it", &o))).on(on));
            }
            let f = first.clone();
            let other = Item::new("Choose another app\u{2026}", glyph::OPEN_WITH, move |app| app.shell(Ask::OpenWith(f.clone()), |app, o| app.say_failures("That didn\u{2019}t work", &o)));
            items.push(if items.len() > 1 { other.line() } else { other });
            let always = app.always_items(&first);
            if !always.is_empty() {
                items.push(Item::sub(format!("Always open .{ext} files with"), glyph::SETTINGS, always));
            }
            app.menu_by_cursor(items);
            false
        });
    }

    pub fn edit_file(&mut self) {
        let mut paths = self.chosen_on_disk();
        if paths.is_empty() {
            paths = self.here().place.folder().map(Path::to_path_buf).into_iter().collect();
        }
        if paths.is_empty() {
            return;
        }
        let chosen = self.cfg.editor.clone();
        self.work.slow(move |tx| {
            let (program, code) = editor(&chosen);
            if !code && paths[0].is_dir() {
                return tx.send(|app| app.warn("Notepad can\u{2019}t open folders. Choose another editor in Settings."));
            }
            let args = paths.iter().map(|p| integrate::jump::quoted(p)).collect::<Vec<_>>().join(" ");
            tx.send(move |app| app.launch(&program, &args, None, |app, o| {
                if !o.failed.is_empty() {
                    app.warn("The editor didn\u{2019}t start. You can choose another one in Settings.");
                }
            }));
        });
    }

    pub fn terminal(&mut self) {
        let Some(dir) = self.one_folder() else { return };
        let (program, args) = terminal(&self.cfg.terminal, &dir);
        self.launch(&program, &args, Some(dir), |app, o| {
            if !o.failed.is_empty() {
                app.warn("The terminal didn\u{2019}t start. You can choose another one in Settings.");
            }
        });
    }

    pub fn in_explorer(&mut self) {
        let p = self.here();
        let args = match (p.chosen_paths().first().filter(|_| p.on_disk()), p.place.folder()) {
            (Some(f), _) => format!("/select,\"{}\"", f.to_string_lossy()),
            (None, Some(d)) => format!("\"{}\"", d.to_string_lossy()),
            _ => String::new(),
        };
        self.launch("explorer.exe", &args, None, |_, _| {});
    }

    pub fn properties(&mut self) {
        let paths = self.paths_or_here();
        if !paths.is_empty() {
            self.shell(Ask::Properties(paths), |app, o| app.say_failures("Windows couldn\u{2019}t show the properties", &o));
        }
    }

    /// The menu Windows would show, with everything other programs have added to it.
    pub fn windows_menu(&mut self) {
        let paths = self.paths_or_here();
        if paths.is_empty() {
            return;
        }
        let at = self.ui.mouse.unwrap_or((60.0, 60.0));
        self.acts.push(super::Act::WindowsMenu { paths, at });
    }
    /// Called by the window, which knows where that is on the screen.
    pub fn windows_menu_at(&mut self, paths: Vec<PathBuf>, x: i32, y: i32, more: bool) {
        self.ask(Role::Shell, Ask::Menu { paths, x, y, more }, |app, tell, _| {
            match tell {
                Tell::Verb(v) => match v.as_str() {
                    "rename" => app.run(Cmd::Rename),
                    "cut" => app.run(Cmd::Cut),
                    "copy" => app.run(Cmd::Copy),
                    "paste" => app.run(Cmd::Paste),
                    "delete" => app.run(Cmd::Delete),
                    _ => {}
                },
                Tell::Done(o) => app.say_failures("That didn\u{2019}t work", &o),
                Tell::Gone => app.say_failures("", &Outcome::unanswered()),
                _ => {}
            }
            false
        });
        if let Some(pid) = self.helper_pid(Role::Shell) {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(pid);
            }
        }
    }

    pub fn copy_contents(&mut self) {
        let paths = self.chosen_on_disk();
        self.work.run(
            move || {
                let mut out = Vec::new();
                for p in &paths {
                    if list::stat(p).map(|m| m.size).unwrap_or(0) > MOST_TEXT {
                        return Err(format!("\u{201c}{}\u{201d} is too large to copy whole.", name_of(p)));
                    }
                    let b = std::fs::read(p).map_err(|e| fileops::Error::from(e).to_string())?;
                    out.push(convert::decode_text(&b));
                }
                Ok(out.join("\r\n"))
            },
            |app, r| match r {
                Ok(s) => app.copy_said(&s, "the text"),
                Err(e) => app.warn(e),
            },
        );
    }
}

/// Archives that open like folders.
pub fn can_browse(p: &Path) -> bool {
    archive::is_archive(p)
}

/// A command as people type it, as the program and what to pass to it. A program with spaces in
/// its path is in quotes, or ends at ".exe".
pub fn split_command(text: &str) -> (&str, &str) {
    let t = text.trim();
    if let Some((p, rest)) = t.strip_prefix('"').and_then(|r| r.split_once('"')) {
        return (p, rest.trim());
    }
    let lower = t.to_ascii_lowercase();
    match lower.find(".exe ") {
        None if lower.ends_with(".exe") && Path::new(t).is_absolute() => (t, ""),
        Some(i) => (&t[..i + 4], t[i + 4..].trim()),
        None => t.split_once(' ').map(|(p, a)| (p, a.trim())).unwrap_or((t, "")),
    }
}

fn transfer_text(what: &str, moving: bool, to: &str, o: &Outcome) -> String {
    use crate::sys::fmt::plural;
    if o.skipped == 0 && o.failed.is_empty() {
        return format!("{} to {to}", capital(&what.replacen("moving", "moved", 1).replacen("copying", "copied", 1)));
    }
    let n = (o.done.len() + o.merged.len()) as u64 + o.replaced;
    // A copied folder can be listed even if only some of its files got there.
    let mut text = if moving {
        format!("Moved {} to {to}", plural(n, "item", "items"))
    } else if o.files != n {
        format!("Copied {} to {to}", plural(o.files, "file", "files"))
    } else {
        format!("Copied {} to {to}", plural(n, "item", "items"))
    };
    if o.skipped > 0 {
        text.push_str(&format!(", skipped {}", o.skipped));
    }
    if !o.failed.is_empty() {
        text.push_str(&format!(", {} failed", o.failed.len()));
    }
    text
}

pub fn capital(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// The editor to use, and whether it can open folders.
pub fn editor(chosen: &str) -> (String, bool) {
    let c = chosen.trim();
    if !c.is_empty() {
        return (c.into(), !c.to_lowercase().contains("notepad"));
    }
    let known = |root: &str, rest: &str| std::env::var(root).ok().map(|r| format!("{r}\\{rest}")).filter(|p| Path::new(p).exists());
    let code = known("LOCALAPPDATA", "Programs\\Microsoft VS Code\\Code.exe").or_else(|| known("ProgramFiles", "Microsoft VS Code\\Code.exe")).or_else(|| known("LOCALAPPDATA", "Programs\\cursor\\Cursor.exe"));
    let plus = known("ProgramFiles", "Notepad++\\notepad++.exe").or_else(|| known("ProgramFiles", "Sublime Text\\sublime_text.exe"));
    match (code, plus) {
        (Some(c), _) => (c, true),
        (None, Some(p)) => (p, false),
        _ => ("notepad.exe".into(), false),
    }
}

/// The terminal to use, and what to pass to it so that it starts in `dir`.
pub fn terminal(chosen: &str, dir: &Path) -> (String, String) {
    let d = dir.to_string_lossy();
    let c = chosen.trim();
    let lower = d.to_ascii_lowercase();
    if lower.starts_with("\\\\wsl$\\") || lower.starts_with("\\\\wsl.localhost\\") {
        // "\\wsl.localhost\Ubuntu\home\me": the second part is the name of the system.
        let mut parts = d.trim_start_matches('\\').splitn(3, '\\').skip(1);
        let name = parts.next().unwrap_or_default().to_string();
        let path = format!("/{}", parts.next().unwrap_or_default().replace('\\', "/"));
        return ("wsl.exe".into(), format!("-d {name} --cd \"{path}\""));
    }
    // A backslash at the end would swallow the quote.
    let quoted = format!("\"{d}{}\"", if d.ends_with('\\') { "." } else { "" });
    if !c.is_empty() {
        let (program, args) = split_command(c);
        return (program.into(), args.replace("\"{dir}\"", "{dir}").replace("{dir}", &quoted));
    }
    let wt = std::env::var("LOCALAPPDATA").map(|l| format!("{l}\\Microsoft\\WindowsApps\\wt.exe")).unwrap_or_default();
    if std::fs::symlink_metadata(&wt).is_ok() {
        return (wt, format!("-d {quoted}"));
    }
    let shell = reg::text(reg::HKEY_LOCAL_MACHINE, "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\App Paths\\pwsh.exe", "").unwrap_or_else(|| "powershell.exe".into());
    (shell, "-NoExit".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_folder_gets_its_name_last() {
        let mut s = crate::app::stage::Stage::new("folder-from", &["a", "b", "c"]);
        s.keys("Home Shift+Down Ctrl+G");
        s.until(|a| a.rename.is_some());
        // Nothing is on its way there any more, and nothing leads to the name it has until now.
        assert_eq!(s.on_disk(), ["New folder\\a = a", "New folder\\b = b", "c = c"]);
        assert!(s.0.toasts.is_empty());
        "Trip".chars().for_each(|c| s.0.typed(c));
        s.keys("Enter");
        s.settle();
        assert_eq!(s.on_disk(), ["Trip\\a = a", "Trip\\b = b", "c = c"]);
        // Taken back and done again in one go.
        let before = ["a = a", "b = b", "c = c"];
        for _ in 0..2 {
            s.keys("Ctrl+Z");
            s.settle();
            assert_eq!((s.on_disk().iter().map(|f| &**f).collect::<Vec<_>>(), s.1.join("Trip").exists()), (before.to_vec(), false));
            s.keys("Ctrl+Y");
            s.settle();
            assert_eq!(s.on_disk(), ["Trip\\a = a", "Trip\\b = b", "c = c"]);
        }
        assert!(!s.1.join("New folder").exists());
    }

    #[test]
    fn editor_checks_folder_on_worker() {
        let mut s = crate::app::stage::Stage::new("editor-folder", &[]);
        s.0.cfg.editor = "notepad.exe".into();
        s.0.edit_file();
        let warned = |a: &App| a.toasts.iter().any(|t| t.text().starts_with("Notepad"));
        assert!(!warned(&s.0));
        s.until(warned);
    }

    #[test]
    fn files_out_of_other_programs_arrive_with_their_folders() {
        let mut s = crate::app::stage::Stage::new("take-out", &["mail.txt"]);
        let files = || Data::Loose(Loose::memory(&[("mail.txt", b"new"), ("Trip\\one.txt", b"1"), ("Trip\\Day 2\\two.txt", b"2")]));
        s.0.set_clip(files());
        s.0.paste();
        s.until(|a| a.jobs.is_empty() && !a.undo.is_empty());
        s.settle();
        assert_eq!(s.on_disk(), ["Trip\\Day 2\\two.txt = 2", "Trip\\one.txt = 1", "mail (2).txt = new", "mail.txt = mail.txt"]);
        assert_eq!(s.0.here().chosen_paths(), [s.1.join("Trip"), s.1.join("mail (2).txt")]);
        s.0.undo();
        s.settle();
        assert_eq!(s.on_disk(), ["mail.txt = mail.txt"]);
        // This also keeps the Recycle Bin of whoever runs the tests clean.
        s.0.redo();
        s.settle();
        assert_eq!(s.on_disk().len(), 4);
    }

    #[test]
    fn an_ending_after_an_accent() {
        let mut new = String::from("notes.txt.txt");
        once(&mut new, "caf\u{e9}.txt");
        assert_eq!(new, "notes.txt");
    }

    #[test]
    fn an_ending_is_not_doubled() {
        let said = |new: &str, old: &str| {
            let mut new = new.to_string();
            once(&mut new, old);
            new
        };
        assert_eq!(said("notes.txt.txt", "New text file.txt"), "notes.txt");
        assert_eq!(said("notes.TXT.txt", "New text file.txt"), "notes.TXT");
        for (new, old) in [("notes.md.txt", "a.txt"), ("a.txt", "b.txt"), ("b.txt.txt", "a.txt.txt"), (".txt.txt", "a.txt"), ("x.y", "folder"), ("a..", "a."), ("\u{e9}.txt", "a.txt")] {
            assert_eq!(said(new, old), new);
        }
    }

    #[test]
    fn one_of_the_copies_can_stay() {
        let mut s = crate::app::stage::Stage::new("keep-one", &["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"]);
        s.settle();
        let set = |start, title: &str| super::super::arrange::Section { start, title: title.into() };
        s.0.here_mut().sets = vec![set(0, "2 copies"), set(2, "3 copies")];
        // While one of them isn't selected there is nothing to ask.
        s.keys("Ctrl+A Ctrl+Space");
        assert_eq!(s.0.here().picked.count, 4);
        assert_eq!(s.0.here().whole_sets().len(), 1);
        s.keys("Ctrl+A");
        s.0.delete(true);
        assert!(s.0.dialogs.len() == 1 && s.dialog("Delete every copy?").is_empty());
        s.0.accept_dialog();
        s.0.accept_dialog();
        s.settle();
        assert_eq!(s.on_disk(), ["a.txt = a.txt", "c.txt = c.txt"]);
    }

    #[test]
    fn a_copy_that_is_gone_does_not_count() {
        let mut s = crate::app::stage::Stage::new("gone-copy", &["a.txt", "b.txt", "c.txt"]);
        s.settle();
        s.0.here_mut().sets = vec![super::super::arrange::Section { start: 0, title: "3 copies".into() }];
        // The list still has it, as it does right after deleting.
        std::fs::remove_file(s.1.join("a.txt")).unwrap();
        s.0.here_mut().pick_all();
        s.0.here_mut().picked.set(0, false);
        s.0.delete(true);
        assert_eq!(s.0.dialogs.last().unwrap().title, "Delete every copy?");
        // The one that stays is one that is there.
        s.0.accept_dialog();
        s.0.accept_dialog();
        s.settle();
        assert_eq!(s.on_disk(), ["b.txt = b.txt"]);
    }

    #[test]
    fn a_name_that_does_not_work_can_be_mended() {
        let mut s = crate::app::stage::Stage::new("mend-name", &["a.txt", "B.txt"]);
        let enter = crate::cmd::Key::parse("Enter").unwrap();
        s.0.here_mut().pick_only(0);
        s.0.run(Cmd::Rename);
        s.0.typed('b');
        s.0.key(enter);
        assert!(s.0.rename.is_some() && s.0.toasts[0].text().contains("already"));
        s.0.typed('?');
        s.0.key(enter);
        assert_eq!(s.0.rename.as_ref().unwrap().field.text, "b?.txt");
        s.0.key(crate::cmd::Key::parse("Backspace").unwrap());
        s.0.typed('c');
        s.0.key(enter);
        assert!(s.0.rename.is_none());
        s.settle();
        assert_eq!(s.on_disk(), ["B.txt = B.txt", "bc.txt = a.txt"]);
        // Only large letters instead of small ones is fine, and nothing at all changes nothing.
        s.0.run(Cmd::Rename);
        "BC".chars().for_each(|c| s.0.typed(c));
        s.0.key(enter);
        s.settle();
        assert_eq!(s.on_disk(), ["B.txt = B.txt", "BC.txt = a.txt"]);
        s.0.run(Cmd::Rename);
        s.0.rename.as_mut().unwrap().field.set(" .");
        s.0.field_changed(crate::ui::wid::Wid::RenameField);
        s.0.key(enter);
        s.settle();
        assert_eq!(s.on_disk().len(), 2);
    }

    #[test]
    fn absolute_program_without_arguments() {
        assert_eq!(split_command(r"C:\My Apps\edit.exe"), (r"C:\My Apps\edit.exe", ""));
    }

    #[test]
    fn network_name_is_not_a_distribution() {
        assert_eq!(terminal("cmd.exe", Path::new(r"\\wsl-files\share")).0, "cmd.exe");
    }

    #[test]
    fn terminals_start_in_the_right_place() {
        let (p, a) = terminal("", Path::new("\\\\wsl.localhost\\Ubuntu\\home\\me\\x y"));
        assert_eq!((p.as_str(), a.as_str()), ("wsl.exe", "-d Ubuntu --cd \"/home/me/x y\""));
        let (p, a) = terminal("alacritty --working-directory {dir}", Path::new("C:\\a b"));
        assert_eq!((p.as_str(), a.as_str()), ("alacritty", "--working-directory \"C:\\a b\""));
        assert_eq!(terminal("\"C:\\My Apps\\t.exe\" -d \"{dir}\"", Path::new("C:\\")), ("C:\\My Apps\\t.exe".into(), "-d \"C:\\.\"".into()));
        assert_eq!(terminal("cmd.exe", Path::new("C:\\")).0, "cmd.exe");
    }

    #[test]
    fn commands_are_split_after_the_program() {
        assert_eq!(split_command("notepad  a b.txt"), ("notepad", "a b.txt"));
        assert_eq!(split_command("\"C:\\a b\\c.exe\" /x"), ("C:\\a b\\c.exe", "/x"));
        assert_eq!(split_command("C:\\Program Files\\x.exe /q"), ("C:\\Program Files\\x.exe", "/q"));
        assert_eq!(split_command(" calc "), ("calc", ""));
    }

    #[test]
    fn partial_transfers_count_only_what_arrived() {
        let mut o = Outcome { skipped: 9, files: 1, done: vec![("a".into(), "Work/a".into())], ..Default::default() };
        assert_eq!(transfer_text("moving 10 items", true, "Work", &o), "Moved 1 item to Work, skipped 9");
        o.skipped = 0;
        o.failed = Outcome::unanswered().failed;
        o.files = 2;
        assert_eq!(transfer_text("copying Photos", false, "Work", &o), "Copied 2 files to Work, 1 failed");
    }

    #[test]
    fn capitals() {
        assert_eq!(capital("3 items"), "3 items");
        assert_eq!(capital("élan"), "Élan");
    }
}
