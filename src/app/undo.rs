//! Undo and redo for everything that changes files.
//!
//! Undoing a change is always another change. So redo is nothing more than undoing the undo.
//!
//! Hours can pass before somebody undoes something. So every file is looked at first: one that was
//! worked on since isn't put away without asking, and one that only has the same name is left alone.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fileops::bin::Binned;
use fileops::{touched_since, Mark};

use super::dialog::Dialog;
use super::jobs::{name_of, things};
use super::ops::capital;
use super::run::path_key;
use super::App;
use crate::helper::{Ask, Outcome};
use crate::ui::glyph;

fn move_back(mut pairs: Vec<(PathBuf, PathBuf)>, redo: bool) -> Vec<(PathBuf, PathBuf)> {
    // Empty a merged folder before moving it back. Redo puts the folder in place first.
    if redo {
        pairs.sort_by_cached_key(|(a, _)| a.components().count());
    } else {
        pairs.sort_by_cached_key(|(_, b)| std::cmp::Reverse(b.components().count()));
    }
    pairs.into_iter().map(|(a, b)| (b, a)).collect()
}

#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// Things that appeared. Undone by putting them in the Recycle Bin.
    New(Vec<PathBuf>),
    /// Things that went to the Recycle Bin. Undone by restoring them.
    Gone(Vec<Binned>),
    /// Things that went from one place to another. Undone by moving them back.
    Moved(Vec<(PathBuf, PathBuf)>),
    /// The same within one folder, which has to happen all at once: names may trade places.
    Renamed(Vec<(PathBuf, PathBuf)>),
    /// Pictures that were turned to the right, so many times. Undone by turning them on.
    Turned(Vec<PathBuf>, u8),
    /// Things inside a ZIP file that got other names. Undone by naming them back.
    Inside(PathBuf, Vec<(String, String)>),
    /// Things that came into a ZIP file. Undone by taking them out, and that's it.
    Added(PathBuf, Vec<String>),
}

impl Change {
    fn len(&self) -> usize {
        match self {
            Change::New(v) => v.len(),
            Change::Gone(v) => v.len(),
            Change::Moved(v) | Change::Renamed(v) => v.len(),
            Change::Turned(v, _) => v.len(),
            Change::Inside(_, v) => v.len(),
            Change::Added(_, v) => v.len(),
        }
    }
    /// Where its files are now, unless they are gone.
    fn files(&self) -> Vec<PathBuf> {
        match self {
            Change::New(v) => v.clone(),
            Change::Gone(_) => Vec::new(),
            Change::Moved(v) | Change::Renamed(v) => v.iter().map(|p| p.1.clone()).collect(),
            Change::Turned(v, _) => v.clone(),
            Change::Inside(zip, _) | Change::Added(zip, _) => vec![zip.clone()],
        }
    }
    /// Folders in which something came or went.
    pub fn dirs(&self) -> Vec<PathBuf> {
        let all: Vec<&PathBuf> = match self {
            Change::New(v) => v.iter().collect(),
            Change::Gone(v) => v.iter().map(|b| &b.original).collect(),
            Change::Moved(v) | Change::Renamed(v) => v.iter().flat_map(|p| [&p.0, &p.1]).collect(),
            Change::Turned(v, _) => v.iter().collect(),
            Change::Inside(zip, _) | Change::Added(zip, _) => vec![zip],
        };
        let mut dirs: Vec<PathBuf> = all.into_iter().filter_map(|p| p.parent().map(Path::to_path_buf)).collect();
        dirs.sort();
        dirs.dedup();
        dirs
    }
    /// The same change with only some of its files.
    fn only(&self, keep: impl Fn(usize) -> bool) -> Change {
        fn some<T: Clone>(v: &[T], keep: impl Fn(usize) -> bool) -> Vec<T> {
            v.iter().enumerate().filter(|(i, _)| keep(*i)).map(|(_, x)| x.clone()).collect()
        }
        match self {
            Change::New(v) => Change::New(some(v, keep)),
            Change::Gone(v) => Change::Gone(some(v, keep)),
            Change::Moved(v) => Change::Moved(some(v, keep)),
            Change::Renamed(v) => Change::Renamed(some(v, keep)),
            Change::Turned(v, n) => Change::Turned(some(v, keep), *n),
            // It is all in one file.
            Change::Inside(zip, v) => Change::Inside(zip.clone(), some(v, |_| keep(0))),
            Change::Added(zip, v) => Change::Added(zip.clone(), some(v, |_| keep(0))),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Past {
    /// "copying 3 items", to go after "Undo".
    pub what: String,
    pub change: Change,
    id: u32,
    /// Folders that were made for it, the outer ones first. They go again with an undo, as long as
    /// nothing else is in them.
    made: Vec<PathBuf>,
    /// When it was done, and what the files were like right after. Those come a moment later, and
    /// only for so many files.
    at: u64,
    marks: Vec<Option<Mark>>,
    /// The same for what came into a ZIP file, which changes with everything else in it.
    print: Option<u64>,
    /// While it is being undone.
    busy: Option<Arc<()>>,
}

/// One press of Ctrl+Z or Ctrl+Y.
#[derive(Clone, Copy)]
pub enum Step {
    Undo,
    Redo,
    /// A certain change, which a notice is about.
    One(u32),
}

/// What there is to do when a step is over. It isn't as long as this is around.
struct End {
    made: Vec<PathBuf>,
    redo: bool,
    busy: Option<Arc<()>>,
}

/// What became of the files of a change since then, by their position in it.
#[derive(Default, Debug, PartialEq)]
struct Since {
    /// Gone, or another file has that name now.
    strange: Vec<usize>,
    /// Somebody worked on these, with the file inside that shows it for a folder.
    changed: Vec<(usize, PathBuf)>,
}

const MOST: usize = 60;
/// How a step starts that made something which doesn't have a name of its own yet.
const CREATING: &str = "creating a ";
/// The same for a new folder that things went into right away.
pub const PUTTING: &str = "putting ";
/// Looking at more files than this again isn't worth the time and memory.
const MOST_MARKS: usize = 20_000;

/// One number for everything in a ZIP file that is at or below these paths.
fn print_of(zip: &Path, paths: &[String]) -> Option<u64> {
    let ctl = archive::Control { cancel: &Default::default(), progress: &|_, _, _| {} };
    let top: HashSet<&str> = paths.iter().map(String::as_str).collect();
    let below = |p: &str| top.contains(p) || p.match_indices('/').any(|(i, _)| top.contains(&p[..i]));
    let all = archive::list(zip, &ctl).ok()?;
    Some(all.iter().filter(|e| below(&e.path)).fold(0, |n: u64, e| {
        let mut h = DefaultHasher::new();
        (&e.path, e.is_dir, e.size, e.modified).hash(&mut h);
        n.wrapping_add(h.finish())
    }))
}

fn since(p: &Past) -> Since {
    let mut out = Since::default();
    let new = matches!(p.change, Change::New(_));
    for (i, f) in p.change.files().iter().enumerate() {
        let (was, is) = (p.marks.get(i).copied().flatten(), Mark::of(f));
        match (was, is) {
            (_, Err(fileops::Error::NotFound)) => out.strange.push(i),
            (Some(a), Ok(b)) if !a.is_same(&b) => out.strange.push(i),
            // Taking a folder out of a ZIP file also takes out what came into it since.
            _ if matches!(&p.change, Change::Added(_, paths) if p.print.is_none() || print_of(f, paths) != p.print) => out.changed.push((i, f.clone())),
            // Moving something back doesn't hurt what is in it.
            _ if !new => {}
            (Some(a), Ok(b)) if !f.is_dir() => {
                if !a.is_untouched(&b) {
                    out.changed.push((i, f.clone()));
                }
            }
            _ => out.changed.extend(touched_since(f, p.at, &Default::default()).map(|t| (i, t))),
        }
    }
    out
}

impl App {
    /// Remembers a change so that it can be undone.
    pub fn did(&mut self, what: impl Into<String>, change: Change) {
        if change.len() == 0 {
            return;
        }
        self.redo.clear();
        let past = self.past(what.into(), change);
        // A new folder gets its name right after it was made. That is one thing, not two.
        let named = match (&past.change, self.undo.last()) {
            (Change::Renamed(v), Some(last)) => match (&v[..], &last.change) {
                ([(from, to)], Change::New(n)) if last.what.starts_with(CREATING) && n[..] == [from.clone()] => Some((from.clone(), to.clone())),
                ([(from, to)], Change::Moved(_)) if last.what.starts_with(PUTTING) && last.made[..] == [from.clone()] => Some((from.clone(), to.clone())),
                _ => None,
            },
            _ => None,
        };
        if let (Some((from, to)), Some(last)) = (named, self.undo.last_mut()) {
            if let Change::Moved(v) = &mut last.change {
                v.iter_mut().for_each(|p| if let Ok(rest) = p.1.strip_prefix(&from) { p.1 = to.join(rest) });
                last.made = vec![to];
                return;
            }
            last.what = format!("creating {}", things(std::slice::from_ref(&to)));
            last.change = Change::New(vec![to]);
            // What it was like right after it was made is what counts, if that is known already.
            if !matches!(last.marks[..], [Some(_)]) {
                (last.id, last.at) = (past.id, past.at);
            }
            return;
        }
        self.undo.push(past);
        if self.undo.len() > MOST {
            self.undo.remove(0);
        }
    }

    /// The same for a change that needed new folders.
    pub fn did_making(&mut self, what: impl Into<String>, change: Change, made: Vec<PathBuf>) {
        if change.len() > 0 {
            self.did(what, change);
            if let Some(p) = self.undo.last_mut() {
                p.made = made;
            }
        }
    }

    /// Takes down a change, and what its files are like now.
    fn past(&mut self, what: String, change: Change) -> Past {
        if let Change::Moved(v) | Change::Renamed(v) = &change {
            let v = v.clone();
            self.follow(&v);
            if matches!(change, Change::Renamed(_)) {
                let same: Vec<(u64, u64)> = self.tabs.iter_mut().flat_map(super::Tab::lists_mut).flat_map(|p| p.rows_renamed(&v)).collect();
                self.thumbs.renamed(&same);
            }
        }
        let (id, mut files) = (self.id(), change.files());
        files.truncate(MOST_MARKS);
        let added = if let Change::Added(zip, paths) = &change { Some((zip.clone(), paths.clone())) } else { None };
        if !files.is_empty() {
            self.work.maybe(
                move || Some((files.iter().map(|f| Mark::of(f).ok()).collect::<Vec<_>>(), added.and_then(|(zip, paths)| print_of(&zip, &paths)))),
                move |app, (marks, print)| {
                    if let Some(p) = app.undo.iter_mut().chain(&mut app.redo).find(|p| p.id == id) {
                        (p.marks, p.print) = (marks, print);
                    }
                },
            );
        }
        Past { what, change, id, made: Vec::new(), at: fileops::now(), marks: Vec::new(), print: None, busy: None }
    }

    /// Takes back what was done last. That can also be something only a notice knows the way back
    /// from, such as other settings.
    pub fn undo_last(&mut self) {
        match self.undo_of_notice() {
            Some(id) => self.toast_action(id),
            None => self.undo(),
        }
    }

    /// The notice that offers to undo something newer than the last change of files.
    fn undo_of_notice(&self) -> Option<u32> {
        let last = self.undo.last().map_or(0, |p| p.id);
        self.toasts.iter().rfind(|t| t.is_undo()).map(|t| t.id).filter(|&id| id > last)
    }

    /// Says what was just done, with a way back. That is only about this one change, even if others
    /// came after it while the notice was still there.
    pub fn offer_undo(&mut self, ch: char, text: impl Into<String>) {
        let Some(id) = self.undo.last().map(|p| p.id) else { return };
        self.toast_with(ch, text, "Undo", move |app| app.step(Step::One(id)));
    }

    pub fn undo_label(&self) -> Option<String> {
        self.undo.last().map(|p| p.what.clone())
    }

    /// Takes back the last change of files.
    pub fn undo(&mut self) {
        self.step(Step::Undo);
    }
    pub fn redo(&mut self) {
        self.step(Step::Redo);
    }

    /// A step can need the files that the one before it is still putting back, so each waits for
    /// the last one to end.
    fn step(&mut self, s: Step) {
        if self.stepping.strong_count() > 0 {
            if self.steps.len() < MOST {
                self.steps.push_back(s);
            }
            return;
        }
        let last = self.undo.last().map_or(0, |p| p.id);
        if matches!(s, Step::Undo) || matches!(s, Step::One(id) if id == last) {
            self.toasts.retain(|t| !t.is_undo() || t.id < last);
        }
        let (p, none) = match s {
            Step::Undo => (self.undo.pop(), (glyph::UNDO, "Nothing to undo")),
            Step::Redo => (self.redo.pop(), (glyph::REDO, "Nothing to redo")),
            Step::One(id) => (self.undo.iter().position(|p| p.id == id).map(|i| self.undo.remove(i)), (glyph::UNDO, "That was undone already")),
        };
        match p {
            Some(p) => self.revert(p, matches!(s, Step::Redo)),
            None => {
                self.steps.clear();
                self.toast(none.0, none.1);
            }
        }
    }
    /// Goes on with what was asked for while the last step wasn't done.
    pub fn next_step(&mut self) {
        while self.stepping.strong_count() == 0 {
            let Some(s) = self.steps.pop_front() else { return };
            self.step(s);
        }
    }

    fn reverted(&mut self, what: String, change: Change, end: End) {
        let End { made, redo, .. } = end;
        if change.len() == 0 {
            return;
        }
        self.touch(&change.dirs());
        if !matches!(change, Change::Inside(..)) {
            self.want_paths(&change.files());
        }
        self.toast(if redo { glyph::REDO } else { glyph::UNDO }, format!("{} {what}", if redo { "Did again:" } else { "Undid" }));
        let past = Past { made, ..self.past(what, change) };
        self.put_back(past, !redo);
    }

    /// Removes folders that a change needed, unless there is something in them.
    pub fn take_folders(&mut self, made: &[PathBuf]) {
        if made.is_empty() {
            return;
        }
        let made = made.to_vec();
        self.work.run(
            move || made.iter().rev().filter(|d| std::fs::remove_dir(d).is_ok()).filter_map(|d| d.parent().map(Path::to_path_buf)).collect::<Vec<_>>(),
            |app, dirs| app.touch(&dirs),
        );
    }

    /// It didn't happen, so it can still be undone. What was to come after it has to wait for that.
    fn not_done(&mut self, p: Past, redo: bool) {
        self.steps.clear();
        self.put_back(p, redo);
    }

    /// Puts something on one of the two lists, so that it is what comes next there.
    fn put_back(&mut self, mut p: Past, redo: bool) {
        p.busy = None;
        if redo {
            self.redo.push(p);
        } else {
            self.undo.push(p);
        }
    }

    /// Looks at the files first.
    fn revert(&mut self, mut p: Past, redo: bool) {
        let busy = Arc::new(());
        self.stepping = Arc::downgrade(&busy);
        p.busy = Some(busy);
        if matches!(p.change, Change::Gone(_)) {
            return self.revert_now(p, redo);
        }
        self.work.run(
            move || {
                let s = since(&p);
                (p, s)
            },
            move |app, (p, s)| app.revert_after(p, s, redo),
        );
    }

    fn revert_after(&mut self, p: Past, s: Since, redo: bool) {
        let files = p.change.files();
        let all = |v: &[usize]| things(&v.iter().filter_map(|&i| files.get(i).cloned()).collect::<Vec<_>>());
        if !s.strange.is_empty() {
            let one = s.strange.len() == 1;
            self.warn(format!("{} {} there any more, so {} left alone", capital(&all(&s.strange)), if one { "isn\u{2019}t" } else { "aren\u{2019}t" }, if one { "it was" } else { "they were" }));
        }
        let left = p.change.only(|i| !s.strange.contains(&i));
        if left.len() == 0 {
            return;
        }
        let Some((first, inside)) = s.changed.first() else {
            let mut p = p;
            if !s.strange.is_empty() {
                p.change = left;
                p.marks = p.marks.into_iter().enumerate().filter(|(i, _)| !s.strange.contains(i)).map(|(_, m)| m).collect();
            }
            return self.revert_now(p, redo);
        };
        let place = files.get(*first).cloned().unwrap_or_default();
        let name = if *inside == place { format!("\u{201c}{}\u{201d}", name_of(&place)) } else { format!("\u{201c}{}\u{201d} in \u{201c}{}\u{201d}", name_of(inside), name_of(&place)) };
        if matches!(p.change, Change::Added(..)) {
            let text = format!("What was added to {name} has changed since then. Undoing takes it out for good, with everything that came into its folders.");
            let keep = p.clone();
            let d = Dialog::new(format!("Undo {}?", p.what), glyph::UNDO, move |app| app.f_note(&text))
                .dismissed(move |app| app.not_done(keep.clone(), redo))
                .ok("Remove for good", move |app| app.revert_now(p.clone(), redo))
                .danger();
            return self.queue_dialog(d);
        }
        let text = match s.changed.len() {
            1 => format!("{name} was changed or added since then. Undoing moves it to the Recycle Bin, with everything that was done to it."),
            n => format!("{n} of these were changed since then, for example {name}. Undoing moves them to the Recycle Bin, with everything that was done to them."),
        };
        let others = p.change.only(|i| !s.strange.contains(&i) && s.changed.iter().all(|c| c.0 != i));
        let mut d = Dialog::new(format!("Undo {}?", p.what), glyph::UNDO, move |app| {
            app.f_note(&text);
            app.f_gap(4.0);
        });
        let subset = Past { what: p.what.clone(), change: left, made: Vec::new(), marks: Vec::new(), busy: p.busy.clone(), ..p };
        if others.len() > 0 {
            let others = Past { change: others, what: subset.what.clone(), made: Vec::new(), marks: Vec::new(), busy: p.busy.clone(), ..subset };
            d = d.other("Only the others", move |app| app.revert_now(others.clone(), redo));
        }
        // Nothing has happened yet, so it is still there to be undone.
        d = d.dismissed(move |app| app.not_done(p.clone(), redo));
        self.queue_dialog(d.ok("Move to the Recycle Bin", move |app| app.revert_now(subset.clone(), redo)));
    }

    fn revert_now(&mut self, p: Past, redo: bool) {
        let Past { what, change, made, busy, .. } = p;
        let end = End { made, redo, busy };
        let say = if redo { "Doing it again" } else { "Undoing" };
        match change {
            Change::New(paths) => {
                self.start(say, glyph::UNDO, Ask::Bin(paths.clone()), move |app, mut o: Outcome| {
                    if o.no_bin && o.binned.is_empty() {
                        // Something else can be wrong with some of them.
                        let text = fileops::Error::NoBin.to_string();
                        let (no_bin, other): (Vec<_>, Vec<_>) = std::mem::take(&mut o.failed).into_iter().partition(|f| f.text == text);
                        o.failed = other;
                        app.say_failures("Some of it couldn\u{2019}t be undone", &o);
                        let gone: Vec<PathBuf> = no_bin.into_iter().map(|f| f.path).collect();
                        // It was put there a moment ago, but someone may have worked on it since.
                        let n = things(&gone);
                        let text = format!("Undoing this means deleting {n} for good, because this drive has no Recycle Bin.");
                        let keep = Past { made: end.made, busy: end.busy, ..app.past(what, Change::New(paths.clone())) };
                        let d = Dialog::new("There is no Recycle Bin here", glyph::WARNING, move |app| {
                            app.f_note(&text);
                            app.f_gap(4.0);
                        })
                        .dismissed(move |app| app.not_done(keep.clone(), redo))
                        .ok("Delete for good", move |app| {
                            let dirs: Vec<PathBuf> = gone.iter().filter_map(|p| p.parent().map(Path::to_path_buf)).collect();
                            app.start("Deleting", glyph::DELETE, Ask::Erase(gone.clone()), move |app, o| {
                                app.touch(&dirs);
                                app.say_failures("Some files couldn\u{2019}t be deleted", &o);
                            });
                        })
                        .danger();
                        return app.queue_dialog(d);
                    }
                    app.say_failures("Some of it couldn\u{2019}t be undone", &o);
                    app.reverted(what, Change::Gone(o.binned), end);
                });
            }
            Change::Gone(items) => {
                self.start(say, glyph::UNDO, Ask::Restore(items), move |app, o: Outcome| {
                    app.say_failures("Some of it couldn\u{2019}t be brought back", &o);
                    app.reverted(what, Change::New(o.done.into_iter().map(|d| d.1).collect()), end);
                });
            }
            Change::Moved(pairs) => {
                let back = move_back(pairs, redo);
                self.start(say, glyph::UNDO, Ask::MovePairs(back), move |app, o: Outcome| {
                    app.say_failures("Some of it couldn\u{2019}t be moved back", &o);
                    if !redo {
                        app.take_folders(&end.made);
                    }
                    app.reverted(what, Change::Moved(o.done.into_iter().chain(o.merged).collect()), end);
                });
            }
            Change::Turned(files, turns) => {
                let turns = 4 - turns % 4;
                self.start(say, glyph::ROTATE, Ask::Rotate { files, turns }, move |app, o: Outcome| {
                    app.say_failures("Some pictures couldn\u{2019}t be turned back", &o);
                    app.reverted(what, Change::Turned(o.done.into_iter().map(|d| d.1).collect(), turns), end);
                });
            }
            Change::Inside(zip, pairs) => {
                let back: Vec<(String, String)> = pairs.into_iter().map(|(a, b)| (b, a)).collect();
                let new = back.iter().map(|p| p.1.clone()).collect();
                self.change_zip(say.into(), zip.clone(), archive::Change::Rename(back.clone()), new, move |app| app.reverted(what, Change::Inside(zip, back), end));
            }
            Change::Added(zip, paths) => {
                self.change_zip(say.into(), zip, archive::Change::Remove(paths), Vec::new(), move |app| {
                    drop(end);
                    app.toast(glyph::UNDO, format!("Undid {what}"));
                });
            }
            Change::Renamed(pairs) => {
                let back: Vec<(PathBuf, PathBuf)> = pairs.into_iter().map(|(a, b)| (b, a)).collect();
                self.rename_job(say.into(), vec![back], move |app, mut done, wrong| match (done.pop(), wrong) {
                    (Some(back), _) => app.reverted(what, Change::Renamed(back), end),
                    (_, Some((e, pairs))) => {
                        // It can be tried again, for example when the program that has a file open is closed.
                        let change = Change::Renamed(pairs.into_iter().map(|(a, b)| (b, a)).collect());
                        app.not_done(Past { what, change, made: end.made, busy: None, ..p }, redo);
                        app.warn(format!("The names stay as they are. {e}"));
                    }
                    _ => {}
                });
            }
        }
    }

    /// Tags, colours, pins and views stay with the files they belong to.
    pub fn follow(&mut self, pairs: &[(PathBuf, PathBuf)]) {
        let moves: Vec<(String, String)> = pairs.iter().map(|(a, b)| (path_key(a), path_key(b))).filter(|(a, b)| a != b).collect();
        let mut any = false;
        self.notes.renamed();
        // Each of them goes one step only, as names may have traded places.
        let new = |k: &str| {
            moves.iter().find_map(|(from, to)| match k.strip_prefix(from.as_str()) {
                Some("") => Some(to.clone()),
                Some(rest) if rest.starts_with('\\') => Some(format!("{to}{rest}")),
                _ => None,
            })
        };
        let c = &mut self.cfg;
        any |= rekey(&mut c.tags, &new) | rekey(&mut c.folder_colors, &new) | rekey(&mut c.views, &new) | rekey(&mut c.notes, &new);
        let new = |p: &Path| {
            let (from, to) = pairs.iter().find(|(from, _)| within(p, from).is_some())?;
            let rest = within(p, from)?;
            Some(if rest.as_os_str().is_empty() { to.clone() } else { to.join(rest) })
        };
        for pin in &mut self.cfg.pins {
            if let Some(path) = new(&pin.path) {
                pin.path = path;
                any = true;
            }
        }
        any |= self.shelf_follows(&new);
        if any {
            self.changed();
        }
    }

    /// Selects files once they show up in a list that is open.
    pub fn want_paths(&mut self, paths: &[PathBuf]) {
        let now = self.ui.now;
        for p in self.tabs.iter_mut().flat_map(|t| &mut t.panes) {
            let Some(dir) = p.place.folder().map(path_key) else { continue };
            let names: Vec<_> = paths.iter().filter(|q| q.parent().is_some_and(|d| path_key(d) == dir)).filter_map(|q| q.file_name().map(|n| n.to_os_string())).collect();
            if !names.is_empty() {
                p.want = names;
                // Folders that can't be watched, and ones where the change is already on screen.
                p.stale = Some(now + 0.02);
            }
        }
    }
}

/// The part of `p` below `base`, ignoring case as Windows does.
fn within(p: &Path, base: &Path) -> Option<PathBuf> {
    let (a, b) = (path_key(p), path_key(base));
    if a == b {
        return Some(PathBuf::new());
    }
    a.strip_prefix(&b).filter(|r| r.starts_with('\\'))?;
    Some(p.components().skip(base.components().count()).collect())
}

fn rekey<V>(map: &mut std::collections::BTreeMap<String, V>, new: &dyn Fn(&str) -> Option<String>) -> bool {
    let hits: Vec<(String, String)> = map.keys().filter_map(|k| new(k).map(|n| (k.clone(), n))).collect();
    let any = !hits.is_empty();
    let moved: Vec<_> = hits.into_iter().filter_map(|(old, k)| map.remove(&old).map(|v| (k, v))).collect();
    map.extend(moved);
    any
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::stage::Stage;
    use crate::cmd::Cmd;

    #[test]
    fn swapped_notes() {
        let mut s = Stage::new("swap-notes", &["a/x", "b/x"]);
        let (a, b) = (s.1.join("a"), s.1.join("b"));
        s.0.set_note(&a.join("x"), "first");
        s.0.set_note(&b.join("x"), "second");
        s.0.cfg.pins.push(crate::config::Pin { path: a.join("x"), name: String::new() });
        let pairs = vec![(a.clone(), b.clone()), (b.clone(), a.clone())];
        fileops::rename_all(&pairs).unwrap();
        s.0.did("swapping", Change::Renamed(pairs));
        assert_eq!(s.0.note_of(&a.join("x")), Some("second"));
        assert_eq!(s.0.note_of(&b.join("x")), Some("first"));
        assert_eq!(s.0.cfg.pins.last().unwrap().path, b.join("x"));
        s.0.undo();
        s.until(|app| !app.redo.is_empty());
        assert_eq!(s.0.note_of(&a.join("x")), Some("first"));
        assert_eq!(s.0.note_of(&b.join("x")), Some("second"));
    }

    #[test]
    fn a_new_folder_and_its_name_are_one_step() {
        let mut s = Stage::new("new-and-named", &["a.txt"]);
        let enter = crate::cmd::Key::parse("Enter").unwrap();
        let name = |s: &mut Stage, cmd: Cmd, name: &str| {
            s.0.run(cmd);
            s.until(|a| a.rename.is_some());
            s.0.rename.as_mut().unwrap().field.set("");
            name.chars().for_each(|c| s.0.typed(c));
            s.0.key(enter);
            s.settle();
        };
        name(&mut s, Cmd::NewFolder, "Photos");
        name(&mut s, Cmd::NewFile, "list.txt");
        let steps = |s: &Stage| s.0.undo.iter().map(|p| (p.what.clone(), p.change.clone())).collect::<Vec<_>>();
        let (photos, list) = (s.1.join("Photos"), s.1.join("list.txt"));
        let made = |what: &str, p: &PathBuf| (format!("creating \u{201c}{what}\u{201d}"), Change::New(vec![p.clone()]));
        assert_eq!(steps(&s), [made("Photos", &photos), made("list.txt", &list)]);
        // Naming it once more is something else, and so is naming another file.
        name(&mut s, Cmd::Rename, "other.txt");
        assert_eq!(s.0.undo.len(), 3);
        // Written to before it got its name: undoing has to ask first.
        s.0.run(Cmd::NewFile);
        s.until(|a| a.rename.is_some());
        s.0.finish_rename(false);
        s.settle();
        let new = s.1.join("New text file.txt");
        std::fs::write(&new, "a lot of work").unwrap();
        s.0.rename_paths(vec![(new, s.1.join("work.txt"))], None);
        s.settle();
        assert_eq!(s.0.undo.len(), 4);
        s.0.undo();
        s.settle();
        assert!(!s.0.dialogs.is_empty() && s.1.join("work.txt").is_file());
    }

    #[test]
    fn a_notice_can_be_what_was_done_last() {
        let mut s = Stage::new("undo-notice", &["a.txt"]);
        let (a, b) = (s.1.join("a.txt"), s.1.join("b.txt"));
        std::fs::rename(&a, &b).unwrap();
        s.0.did("renaming \u{201c}a.txt\u{201d}", Change::Renamed(vec![(a.clone(), b.clone())]));
        s.0.cfg.zoom = 1.5;
        s.0.toast_with(glyph::SETTINGS, "Other settings", "Undo", |app| app.cfg.zoom = 1.0);
        s.0.run(Cmd::Undo);
        s.settle();
        assert_eq!((s.0.cfg.zoom, b.is_file(), s.0.toasts.is_empty()), (1.0, true, true), "first the settings");
        s.0.run(Cmd::Undo);
        s.until(|_| a.is_file());
        // The other way round, the older notice waits.
        s.settle();
        s.0.cfg.zoom = 1.5;
        s.0.toast_with(glyph::SETTINGS, "Other settings", "Undo", |app| app.cfg.zoom = 1.0);
        std::fs::rename(&a, &b).unwrap();
        s.0.did("renaming \u{201c}a.txt\u{201d}", Change::Renamed(vec![(a.clone(), b.clone())]));
        s.0.run(Cmd::Undo);
        s.until(|_| a.is_file());
        assert_eq!(s.0.cfg.zoom, 1.5);
    }

    #[test]
    fn quick_steps_wait_for_each_other() {
        let mut s = Stage::new("quick-undo", &["a.txt"]);
        for (from, to) in [("a.txt", "b.txt"), ("b.txt", "c.txt"), ("c.txt", "d.txt")] {
            let pairs = vec![(s.1.join(from), s.1.join(to))];
            fileops::rename_all(&pairs).unwrap();
            s.0.did("renaming", Change::Renamed(pairs));
        }
        (0..3).for_each(|_| s.0.undo());
        s.until(|a| a.redo.len() == 3);
        assert_eq!(s.on_disk(), ["a.txt = a.txt"]);
        (0..4).for_each(|_| s.0.redo());
        s.until(|a| a.undo.len() == 3 && a.steps.is_empty());
        assert_eq!(s.on_disk(), ["d.txt = a.txt"]);
        // The second one can't go on if the first one didn't work.
        std::fs::write(s.1.join("c.txt"), "someone else").unwrap();
        s.0.undo();
        s.0.undo();
        s.until(|a| a.undo.len() == 3 && a.steps.is_empty());
        s.settle();
        assert_eq!((s.0.undo.len(), s.0.redo.len()), (3, 0));
        assert_eq!(s.on_disk(), ["c.txt = someone else", "d.txt = a.txt"]);
    }

    #[test]
    fn merged_moves_go_back_and_forth() {
        use std::fs;
        struct Watch;
        impl fileops::Watcher for Watch {
            fn go_on(&self) -> bool { true }
            fn progress(&self, _: fileops::Progress, _: &Path) {}
            fn trouble(&self, _: &Path, _: &fileops::Error) -> fileops::Retry { fileops::Retry::Skip }
            fn clash(&self, _: &fileops::Clash) -> fileops::Answer { fileops::Answer::Stop }
        }
        let dir = std::env::temp_dir().join(format!("merged-move-{}", std::process::id()));
        let (a, b, out) = (dir.join("a/Reports"), dir.join("b/Reports"), dir.join("out"));
        for p in [&a, &b, &out] {
            fs::create_dir_all(p).unwrap();
        }
        fs::write(a.join("jan"), "a").unwrap();
        fs::write(b.join("feb"), "b").unwrap();
        let mut r = fileops::move_into(&[a.clone(), b.clone()], &out, &Watch);
        for undo in [true, false, true] {
            assert!(r.failed.is_empty(), "{r:?}");
            r = fileops::move_to(&move_back(r.done.into_iter().chain(r.merged).collect(), !undo), &Watch);
            assert!(r.failed.is_empty(), "{r:?}");
            if undo {
                assert!(!out.join("Reports").exists());
                assert_eq!(fs::read(a.join("jan")).unwrap(), b"a");
                assert_eq!(fs::read(b.join("feb")).unwrap(), b"b");
            } else {
                assert_eq!(fs::read(out.join("Reports/jan")).unwrap(), b"a");
                assert_eq!(fs::read(out.join("Reports/feb")).unwrap(), b"b");
            }
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_rename_undo() {
        let mut s = Stage::new("undo-blocked", &["old"]);
        let (a, b) = (s.1.join("old"), s.1.join("new"));
        s.0.set_note(&a, "original");
        std::fs::rename(&a, &b).unwrap();
        s.0.did("rename", Change::Renamed(vec![(a.clone(), b.clone())]));
        s.settle();
        let marks = s.0.undo[0].marks.clone();
        std::fs::write(&a, "someone else").unwrap();
        s.0.set_note(&a, "other");
        s.0.undo();
        s.until(|app| !app.undo.is_empty());
        assert_eq!(s.0.note_of(&a), Some("other"));
        assert_eq!(s.0.note_of(&b), Some("original"));
        assert_eq!(s.0.undo[0].marks, marks);
    }

    #[test]
    fn files_are_looked_at_before_undoing() {
        let dir = std::env::temp_dir().join(format!("undo-{}", std::process::id()));
        for d in ["a", "b", "c"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        let f = |n: &str| dir.join(n);
        for n in ["same.txt", "edited.txt", "replaced.txt", "deleted.txt", "a/x.txt", "b/x.txt"] {
            std::fs::write(f(n), n).unwrap();
        }
        let all: Vec<PathBuf> = ["same.txt", "edited.txt", "replaced.txt", "deleted.txt", "a", "b", "c"].iter().map(|n| f(n)).collect();
        let marks: Vec<Option<Mark>> = all.iter().map(|p| Mark::of(p).ok()).collect();
        let mut p = Past { what: "copying".into(), change: Change::New(all.clone()), id: 1, at: fileops::now(), marks, made: Vec::new(), print: None, busy: None };
        assert_eq!(since(&p), Since::default());

        std::thread::sleep(std::time::Duration::from_millis(40));
        std::fs::write(f("edited.txt"), "more in it").unwrap();
        // Another file that only has the name of the old one. For some seconds Windows would take it
        // for the same one, as programs save like this too.
        std::fs::rename(f("replaced.txt"), f("moved away.txt")).unwrap();
        std::fs::write(f("replaced.txt"), "another").unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        let open = std::fs::File::options().write(true).open(f("replaced.txt")).unwrap();
        open.set_times(std::os::windows::fs::FileTimesExt::set_created(std::fs::FileTimes::new(), later)).unwrap();
        drop(open);
        std::fs::remove_file(f("deleted.txt")).unwrap();
        std::fs::write(f("b/added.txt"), "added").unwrap();
        let s = since(&p);
        assert_eq!(s.strange, [2, 3]);
        assert_eq!(s.changed, [(1, f("edited.txt")), (5, f("b/added.txt"))]);

        // What was only moved can go back with its changes.
        p.change = Change::Moved(all.iter().map(|x| (f("elsewhere"), x.clone())).collect());
        assert_eq!(since(&p), Since { strange: vec![2, 3], changed: Vec::new() });
        assert_eq!(p.change.only(|i| i == 4).files(), [f("a")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_belongs_to_a_file_moves_with_it() {
        let mut m: std::collections::BTreeMap<String, u8> = [("c:\\a".into(), 1), ("c:\\a\\x.txt".into(), 2), ("c:\\ab".into(), 3)].into();
        let new = |k: &str| match k.strip_prefix("c:\\a") {
            Some("") => Some("d:\\b".to_string()),
            Some(r) if r.starts_with('\\') => Some(format!("d:\\b{r}")),
            _ => None,
        };
        assert!(rekey(&mut m, &new));
        assert_eq!(m.keys().collect::<Vec<_>>(), ["c:\\ab", "d:\\b", "d:\\b\\x.txt"]);
        assert_eq!(within(Path::new("C:\\A\\b\\c"), Path::new("c:\\a")), Some("b\\c".into()));
        assert_eq!(within(Path::new("C:\\Ab"), Path::new("c:\\a")), None);
    }
}
