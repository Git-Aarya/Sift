//! Undo and redo for everything that changes files.
//!
//! There are four kinds of change, and undoing one is always another of them. So redo is nothing
//! more than undoing the undo.

use std::path::{Path, PathBuf};

use fileops::bin::Binned;

use super::jobs::things;
use super::run::path_key;
use super::App;
use crate::helper::{Ask, Outcome};
use crate::ui::glyph;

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
}

#[derive(Clone, Debug)]
pub struct Past {
    /// "copying 3 items", to go after "Undo".
    pub what: String,
    pub change: Change,
}

const MOST: usize = 60;

impl App {
    /// Remembers a change so that it can be undone.
    pub fn did(&mut self, what: impl Into<String>, change: Change) {
        let empty = match &change {
            Change::New(v) => v.is_empty(),
            Change::Gone(v) => v.is_empty(),
            Change::Moved(v) | Change::Renamed(v) => v.is_empty(),
        };
        if empty {
            return;
        }
        if let Change::Moved(v) | Change::Renamed(v) = &change {
            let v = v.clone();
            self.follow(&v);
        }
        self.redo.clear();
        self.undo.push(Past { what: what.into(), change });
        if self.undo.len() > MOST {
            self.undo.remove(0);
        }
    }

    pub fn undo_label(&self) -> Option<String> {
        self.undo.last().map(|p| p.what.clone())
    }

    pub fn undo(&mut self) {
        self.toasts.retain(|t| !t.is_undo());
        match self.undo.pop() {
            Some(p) => self.revert(p, false),
            None => self.toast(glyph::UNDO, "Nothing to undo"),
        }
    }
    pub fn redo(&mut self) {
        match self.redo.pop() {
            Some(p) => self.revert(p, true),
            None => self.toast(glyph::REDO, "Nothing to redo"),
        }
    }

    fn reverted(&mut self, what: String, change: Change, redo: bool) {
        let empty = matches!(&change, Change::New(v) if v.is_empty()) || matches!(&change, Change::Gone(v) if v.is_empty()) || matches!(&change, Change::Moved(v) | Change::Renamed(v) if v.is_empty());
        if empty {
            return;
        }
        if let Change::Moved(v) | Change::Renamed(v) = &change {
            let v = v.clone();
            self.follow(&v);
        }
        let paths: Vec<PathBuf> = match &change {
            Change::New(v) => v.clone(),
            Change::Moved(v) | Change::Renamed(v) => v.iter().map(|p| p.1.clone()).collect(),
            Change::Gone(_) => Vec::new(),
        };
        self.want_paths(&paths);
        self.toast(if redo { glyph::REDO } else { glyph::UNDO }, format!("{} {what}", if redo { "Did again:" } else { "Undid" }));
        let past = Past { what, change };
        if redo {
            self.undo.push(past);
        } else {
            self.redo.push(past);
        }
    }

    fn revert(&mut self, p: Past, redo: bool) {
        let what = p.what;
        let say = if redo { "Doing it again" } else { "Undoing" };
        match p.change {
            Change::New(paths) => {
                self.start(say, glyph::UNDO, Ask::Bin(paths.clone()), move |app, o: Outcome| {
                    if o.no_bin && o.binned.is_empty() {
                        // It was put there a moment ago, but someone may have worked on it since.
                        let n = things(&paths);
                        app.confirm("There is no Recycle Bin here", &format!("Undoing this means deleting {n} for good, because this drive has no Recycle Bin."), "Delete for good", move |app| {
                            app.start("Deleting", glyph::DELETE, Ask::Erase(paths.clone()), |app, o| app.say_failures("Some files couldn't be deleted", &o));
                        });
                        return;
                    }
                    app.say_failures("Some of it couldn't be undone", &o);
                    app.reverted(what, Change::Gone(o.binned), redo);
                });
            }
            Change::Gone(items) => {
                self.start(say, glyph::UNDO, Ask::Restore(items), move |app, o: Outcome| {
                    app.say_failures("Some of it couldn't be brought back", &o);
                    app.reverted(what, Change::New(o.done.into_iter().map(|d| d.1).collect()), redo);
                });
            }
            Change::Moved(pairs) => {
                let back: Vec<(PathBuf, PathBuf)> = pairs.into_iter().map(|(a, b)| (b, a)).collect();
                self.start(say, glyph::UNDO, Ask::MovePairs(back), move |app, o: Outcome| {
                    app.say_failures("Some of it couldn't be moved back", &o);
                    app.reverted(what, Change::Moved(o.done.into_iter().chain(o.merged).collect()), redo);
                });
            }
            Change::Renamed(pairs) => {
                let back: Vec<(PathBuf, PathBuf)> = pairs.into_iter().map(|(a, b)| (b, a)).collect();
                self.work.run(
                    move || fileops::rename_all(&back).map(|_| back).map_err(|e| e.1.to_string()),
                    move |app, r| match r {
                        Ok(back) => app.reverted(what, Change::Renamed(back), redo),
                        Err(e) => app.warn(format!("Couldn't undo the new names. {e}")),
                    },
                );
            }
        }
    }

    /// Tags, colours, pins and views stay with the files they belong to.
    pub fn follow(&mut self, pairs: &[(PathBuf, PathBuf)]) {
        let moves: Vec<(String, String)> = pairs.iter().map(|(a, b)| (path_key(a), path_key(b))).filter(|(a, b)| a != b).collect();
        let mut any = false;
        for (from, to) in &moves {
            // Everything inside a folder moves along with it.
            let new = |k: &str| match k.strip_prefix(from.as_str()) {
                Some("") => Some(to.clone()),
                Some(rest) if rest.starts_with('\\') => Some(format!("{to}{rest}")),
                _ => None,
            };
            let c = &mut self.cfg;
            any |= rekey(&mut c.tags, &new) | rekey(&mut c.folder_colors, &new) | rekey(&mut c.views, &new) | rekey(&mut c.notes, &new);
        }
        for (from, to) in pairs {
            for pin in &mut self.cfg.pins {
                if let Some(rest) = within(&pin.path, from) {
                    pin.path = if rest.as_os_str().is_empty() { to.clone() } else { to.join(rest) };
                    any = true;
                }
            }
        }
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
    for (old, k) in hits {
        if let Some(v) = map.remove(&old) {
            map.insert(k, v);
        }
    }
    any
}

#[cfg(test)]
mod tests {
    use super::*;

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
