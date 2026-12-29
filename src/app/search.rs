//! Finding files: keeping the index of everything on this PC fresh, and looking through drives it
//! doesn't cover.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use connect::{Cancel, Item};
use gfx::FxMap;

use super::load::index_dir;
use super::place::Place;
use super::run::path_key;
use super::App;
use crate::helper::{Ask, Role, Tell};
use crate::sys::drives::DriveKind;
use crate::sys::fmt;
use crate::sys::list::{self, Listing, Meta, CLOUD_ONLY, DIRECTORY};

/// The state of the index, as far as the window needs to know.
#[derive(Default)]
pub struct Indexer {
    /// An update is running.
    busy: bool,
    /// Something changed while it was running, so it has to run once more.
    again: bool,
    /// When the last one ended, and when the next one is due, on the app's clock.
    ended: Option<f64>,
    pub next: Option<f64>,
    /// Why the last one didn't work.
    pub problem: Option<String>,
    /// How much the running one has read. Above zero only while everything is read for the first
    /// time or again.
    pub seen: u64,
    pub open: Opened,
    /// What the settings say about it, once somebody has looked there.
    pub facts: Option<super::settings::IndexFacts>,
    pub asked: bool,
}

/// The index, open for as long as it is being used. Opening checks all of it, which is too much for
/// every letter that is typed.
#[derive(Clone, Default)]
pub struct Opened(Arc<Mutex<Option<(Arc<index::Index>, Instant)>>>);
impl Opened {
    /// Not on the window's thread.
    pub fn get(&self) -> Arc<index::Index> {
        let mut open = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *open {
            Some((ix, used)) => {
                *used = Instant::now();
                ix.clone()
            }
            None => {
                let ix = Arc::new(index::Index::open(&index_dir()));
                if !ix.is_empty() {
                    *open = Some((ix.clone(), Instant::now()));
                }
                ix
            }
        }
    }
    /// Closes it when nobody asked for it lately. Returns how many seconds are left otherwise.
    pub fn rest(&self) -> Option<f64> {
        // Somebody who holds the lock is using it right now.
        let Ok(mut open) = self.0.try_lock() else { return Some(LINGER) };
        let left = LINGER - open.as_ref()?.1.elapsed().as_secs_f64();
        if left > 0.0 {
            return Some(left);
        }
        *open = None;
        None
    }
    /// Closes it right away, so that its files can be deleted.
    pub fn shut(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}
/// How many seconds the index stays open.
const LINGER: f64 = 20.0;

/// How long results count as up to date.
const FRESH: f64 = 12.0;
/// How long to wait between updates while nobody searches.
const EVERY: f64 = 1800.0;

impl Indexer {
    pub fn is_busy(&self) -> bool {
        self.busy
    }
    /// Something is known to have changed since the last update.
    pub fn is_old(&mut self) {
        self.ended = None;
        self.again = self.busy;
    }
    pub fn is_fresh(&self, now: f64) -> bool {
        self.is_fresh_for(now, FRESH)
    }
    pub fn is_fresh_for(&self, now: f64, secs: f64) -> bool {
        self.ended.is_some_and(|t| now - t < secs)
    }
}

impl App {
    /// Whether the index covers the drive a folder is on.
    pub fn is_indexed(&self, p: &Path) -> bool {
        let own = &self.cfg.index_drives;
        self.world.drive_of(p).is_some_and(|d| d.kind == DriveKind::Fixed && (own.is_empty() || own.iter().any(|o| d.root == Path::new(o))))
    }

    /// Brings the index up to date in the background. Lists that depend on it are read again
    /// once it is done.
    pub fn update_index(&mut self) {
        if self.index.busy {
            return;
        }
        // Without a window, only where a test has given it a folder of its own.
        let allowed = !self.headless || std::env::var_os("SIFT_HOME").is_some();
        let own = &self.cfg.index_drives;
        // One that isn't connected would only be in the way of the others.
        let drives: Vec<PathBuf> = self.world.drives.iter().map(|d| (d, &d.root)).filter(|(d, r)| if own.is_empty() { d.kind == DriveKind::Fixed } else { own.iter().any(|o| **r == Path::new(o)) }).map(|(_, r)| r.clone()).collect();
        if !allowed {
            return self.index_done(Some("Nothing is listed in here.".into()));
        }
        if self.world.drives.is_empty() {
            // It takes a moment to find out which ones there are.
            self.index.next = Some(self.ui.now + 1.0);
            return;
        }
        if drives.is_empty() {
            return self.index_done(None);
        }
        self.index.busy = true;
        self.index.seen = 0;
        let skip = self.cfg.index_skip.iter().map(PathBuf::from).collect();
        // Someone who is looking at a search is waiting for this.
        let fresh = self.palette.is_some() || self.tabs[self.tab].panes.iter().any(|p| matches!(p.place, Place::Search { .. }));
        self.ask(Role::Quiet, Ask::Index { dir: index_dir(), skip, drives, fresh }, |app, tell, _| {
            match tell {
                Tell::Progress { p, .. } => {
                    app.index.seen = p.files + p.bytes;
                    return true;
                }
                Tell::Done(o) => app.index_done(o.failed.into_iter().next().map(|f| f.text)),
                Tell::Gone => app.index_done(Some("It stopped before it was done.".into())),
                _ => return true,
            }
            false
        });
    }

    fn index_done(&mut self, problem: Option<String>) {
        let now = self.ui.now;
        if std::mem::take(&mut self.index.again) && problem.is_none() {
            self.index.busy = false;
            return self.update_index();
        }
        self.index = Indexer { ended: Some(now), next: Some(now + EVERY), problem, ..Default::default() };
        let waits = |p: &&super::pane::Pane| match p.place {
            Place::Search { .. } => matches!(p.state, super::pane::State::Loading),
            Place::Space(_) => p.space.as_ref().is_none_or(|s| s.seen.is_some()),
            _ => false,
        };
        let ids: Vec<u32> = self.tabs.iter().flat_map(|t| &t.panes).filter(waits).map(|p| p.id).collect();
        ids.into_iter().for_each(|id| self.reload(id));
        if self.index.problem.is_none() {
            self.measure_again();
        }
        self.palette_again();
    }
}

/// Rows for what the index found, best first.
pub fn listing(ix: &index::Index, found: &index::Found) -> Listing {
    let mut out = Listing::default();
    let mut dirs: FxMap<PathBuf, u32> = FxMap::default();
    for i in found.hits.iter().filter_map(|h| ix.info(h.id)) {
        let (Some(dir), Some(name)) = (i.path.parent(), i.path.file_name()) else { continue };
        let at = folder(&mut out, &mut dirs, dir);
        out.push_os(name, Meta { size: i.size, modified: i.modified as i64, attrs: i.attrs, dir: at, ..Default::default() });
    }
    out
}

fn folder(out: &mut Listing, seen: &mut FxMap<PathBuf, u32>, dir: &Path) -> u32 {
    if let Some(&i) = seen.get(dir) {
        return i;
    }
    let i = out.dirs.len() as u32;
    out.dirs.push(dir.to_path_buf());
    seen.insert(dir.to_path_buf(), i);
    i
}

/// Puts files that got another name back among the results, in the rows they had.
pub fn with_renamed(list: Listing, stay: &[(usize, PathBuf)]) -> Listing {
    if stay.is_empty() {
        return list;
    }
    let keys: gfx::FxSet<String> = stay.iter().map(|s| path_key(&s.1)).collect();
    let mut dirs: FxMap<PathBuf, u32> = list.dirs.iter().cloned().zip(0..).collect();
    let mut out = Listing::default();
    out.dirs.clone_from(&list.dirs);
    let mut rows = (0..list.len()).filter(|&i| !keys.contains(&path_key(&list.path(i))));
    let mut stay = stay.iter().peekable();
    loop {
        let next = rows.next();
        while let Some((_, p)) = stay.next_if(|s| next.is_none() || s.0 <= out.len()) {
            let (Some(dir), Some(name), Ok(m)) = (p.parent(), p.file_name(), list::stat(p)) else { continue };
            let at = folder(&mut out, &mut dirs, dir);
            out.push_os(name, Meta { dir: at, ..m });
        }
        let Some(i) = next else { return out };
        let e = &list.entries[i];
        out.push_os(crate::sys::wide::os(list.name_bytes(i)), Meta { size: e.known_size().unwrap_or(0), modified: e.modified, created: e.created, attrs: e.attrs, dir: e.dir, link: e.link });
    }
}

/// Rows for files whose contents matched, with the line that did.
pub fn matches(hits: &[(PathBuf, u32, String)]) -> Listing {
    let mut out = Listing::default();
    let mut dirs: FxMap<PathBuf, u32> = FxMap::default();
    for (p, line, text) in hits {
        let (Some(dir), Some(name), Ok(m)) = (p.parent(), p.file_name(), list::stat(p)) else { continue };
        let at = folder(&mut out, &mut dirs, dir);
        out.push_os(name, Meta { dir: at, ..m });
        let line = if *line > 0 { format!("{line}: ") } else { String::new() };
        out.remote.push(Item { note: line + text.trim(), ..Default::default() });
    }
    out
}

/// Looks through a folder and everything below it. Tells `part` what it has now and then.
pub fn walk(root: &Path, q: &index::Query, most: usize, cancel: &Cancel, part: &mut dyn FnMut(&Listing)) -> Listing {
    // More threads than a disk needs, because most of the time goes into waiting for an answer.
    const THREADS: usize = 6;
    let queue = Mutex::new(vec![root.to_path_buf()]);
    let busy = AtomicUsize::new(0);
    let left = AtomicUsize::new(THREADS);
    let hits: Mutex<(Listing, FxMap<PathBuf, u32>)> = Mutex::default();
    std::thread::scope(|s| {
        for _ in 0..THREADS {
            s.spawn(|| {
                while !cancel.is_cancelled() {
                    let next = {
                        let mut all = queue.lock().unwrap();
                        let next = all.pop();
                        if next.is_some() {
                            busy.fetch_add(1, Ordering::SeqCst);
                        }
                        next
                    };
                    let Some(dir) = next else {
                        if busy.load(Ordering::SeqCst) == 0 {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(3));
                        continue;
                    };
                    let l = list::read(&dir, &mut |_| !cancel.is_cancelled()).unwrap_or_default();
                    let below: Vec<PathBuf> = (0..l.len()).filter(|&i| l.entries[i].is_dir() && !l.entries[i].link && l.entries[i].attrs & CLOUD_ONLY == 0).map(|i| l.path(i)).collect();
                    queue.lock().unwrap().extend(below);
                    // `in:` looks at the part of the path that isn't the same for everything.
                    let tail = format!("\\{}", dir.strip_prefix(root).unwrap_or(&dir).to_string_lossy().to_lowercase());
                    if q.path.iter().all(|p| tail.contains(p.as_str())) {
                        let found: Vec<usize> = (0..l.len()).filter(|&i| q.matches(l.name_bytes(i), l.ext(i), l.entries[i].known_size().unwrap_or(0), l.entries[i].modified as u64, l.entries[i].attrs)).collect();
                        if !found.is_empty() {
                            let mut h = hits.lock().unwrap();
                            let (out, seen) = &mut *h;
                            let at = folder(out, seen, &dir);
                            for i in found.into_iter().take(most.saturating_sub(out.len())) {
                                let e = &l.entries[i];
                                out.push_os(crate::sys::wide::os(l.name_bytes(i)), Meta { size: e.known_size().unwrap_or(0), modified: e.modified, created: e.created, attrs: e.attrs, dir: at, link: e.link });
                            }
                            if out.len() >= most {
                                queue.lock().unwrap().clear();
                                cancel.cancel();
                            }
                        }
                    }
                    busy.fetch_sub(1, Ordering::SeqCst);
                }
                left.fetch_sub(1, Ordering::SeqCst);
            });
        }
        let mut next = Instant::now() + Duration::from_millis(200);
        while left.load(Ordering::SeqCst) > 0 {
            std::thread::sleep(Duration::from_millis(5));
            if Instant::now() > next {
                next = Instant::now() + Duration::from_millis(600);
                let now = hits.lock().unwrap().0.clone();
                if !now.is_empty() {
                    part(&now);
                }
            }
        }
    });
    hits.into_inner().unwrap().0
}

/// "12,345 so far", while everything is read for the first time, or again after a long break.
pub fn progress(seen: u64) -> String {
    format!("Getting to know your files: {} so far. It takes a while the first time, or after a long break.", fmt::count(seen))
}

/// Whether an entry stands for a folder, for rows that come from elsewhere.
pub fn is_folder(attrs: u32) -> bool {
    attrs & DIRECTORY != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_come_once_the_index_knows_them() {
        let mut s = crate::app::stage::Stage::new("late-sizes", &["in/a.txt", "in/deep/b.txt", "c.txt"]);
        s.0.cfg.folder_sizes = true;
        s.0.run(crate::cmd::Cmd::Refresh);
        s.settle();
        let size = |s: &crate::app::stage::Stage| s.0.here().list.entries.iter().find(|e| e.is_dir()).map(|e| e.size).unwrap();
        let before = size(&s);
        let dir = std::env::temp_dir().join(format!("late-sizes-index-{}", std::process::id()));
        let o = index::Options { dir: dir.clone(), drives: vec![s.1.clone()], skip: vec![] };
        index::update(&o, &std::sync::atomic::AtomicBool::new(false), &mut |_| {}).unwrap();
        *s.0.index.open.0.lock().unwrap() = Some((Arc::new(index::Index::open(&dir)), Instant::now()));
        s.0.measure_again();
        s.settle();
        let want: u64 = ["in/a.txt", "in/deep/b.txt"].iter().map(|f| std::fs::metadata(s.1.join(f)).unwrap().len()).sum();
        assert_eq!(size(&s), want);
        assert_ne!(before, want);
        s.0.index.open.shut();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn walk_limit() {
        let s = crate::app::stage::Stage::new("walk-limit", &["a.txt", "b.txt", "c.txt"]);
        let l = walk(&s.1, &crate::app::parse_query("*.txt"), 1, &Cancel::new(), &mut |_| {});
        assert_eq!(l.len(), 1);
    }

    #[test]
    fn folder_filter_after_case_change() {
        let s = crate::app::stage::Stage::new("walk-case", &["KK/box/a.txt"]);
        let l = walk(&s.1.join("KK"), &crate::app::parse_query("in:box"), 10, &Cancel::new(), &mut |_| {});
        assert_eq!(l.len(), 1);
    }

    #[test]
    fn walks_through_folders() {
        let root = std::env::temp_dir().join(format!("walk-test-{}", std::process::id()));
        std::fs::create_dir_all(root.join("a/b/c")).unwrap();
        for f in ["report.txt", "a/Report 2.txt", "a/b/c/old report.md", "a/b/other.txt"] {
            std::fs::write(root.join(f), b"x").unwrap();
        }
        let find = |text: &str| {
            let l = walk(&root, &crate::app::parse_query(text), 100, &Cancel::new(), &mut |_| {});
            let mut v: Vec<String> = (0..l.len()).map(|i| l.path(i).strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/")).collect();
            v.sort();
            v
        };
        assert_eq!(find("report"), ["a/Report 2.txt", "a/b/c/old report.md", "report.txt"]);
        assert_eq!(find("report ext:txt"), ["a/Report 2.txt", "report.txt"]);
        assert_eq!(find("in:b report"), ["a/b/c/old report.md"]);
        assert_eq!(find("is:folder"), ["a", "a/b", "a/b/c"]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn renamed_results_keep_their_rows() {
        let s = crate::app::stage::Stage::new("stay-rows", &["a 1.txt", "a 2.txt", "in/a 3.txt", "in/b.txt", "c.txt"]);
        let at = |n: &str| s.1.join(n);
        let names = |l: &Listing| (0..l.len()).map(|i| l.path(i).strip_prefix(&s.1).unwrap().to_string_lossy().replace('\\', "/")).collect::<Vec<_>>();
        let found = |v: &[&str]| list::from_paths(v.iter().map(|n| at(n)).collect::<Vec<_>>().iter().map(|p| p.as_path()));
        let all = found(&["a 1.txt", "a 2.txt", "in/a 3.txt"]);
        assert_eq!(names(&with_renamed(all.clone(), &[])), names(&all));
        assert_eq!(names(&with_renamed(found(&["a 1.txt", "in/a 3.txt"]), &[(1, at("c.txt"))])), ["a 1.txt", "c.txt", "in/a 3.txt"]);
        assert_eq!(names(&with_renamed(all.clone(), &[(2, at("A 1.txt"))])), ["a 2.txt", "in/a 3.txt", "A 1.txt"], "never twice");
        assert_eq!(names(&with_renamed(Listing::default(), &[(3, at("c.txt")), (9, at("gone.txt")), (12, at("in/b.txt"))])), ["c.txt", "in/b.txt"]);
    }

    #[test]
    fn rows_for_matching_lines() {
        let p = std::env::temp_dir().join(format!("match-test-{}.txt", std::process::id()));
        std::fs::write(&p, b"x").unwrap();
        let l = matches(&[(p.clone(), 3, "  hello ".into()), ("C:\\not\\there.txt".into(), 1, String::new())]);
        assert_eq!((l.len(), l.path(0), l.remote[0].note.as_str()), (1, p.clone(), "3: hello"));
        std::fs::remove_file(&p).unwrap();
    }
}
