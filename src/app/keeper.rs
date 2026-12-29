//! Keeps folders tidy by itself, with the rules people made for them.
//!
//! Only one window does this at a time, so nothing is moved twice. Another one steps in when it
//! closes. A folder is looked at whenever something in it changes, and every half hour, as some
//! rules wait until a file is old enough. Files that are still being written have to settle first.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;

use super::jobs::name_of;
use super::ops::Pairs;
use super::run::path_key;
use super::tidying::{look, still, work_out, How};
use super::undo::Change;
use super::App;
use crate::config::{Config, PutAway};
use crate::helper::Ask;
use crate::sys::drives;
use crate::sys::fmt::{self, Ticks, SECOND};
use crate::sys::list::{self, Entry, CLOUD_ONLY};
use crate::sys::turn::Turn;
use crate::sys::watch::Watch;
use crate::sys::wide::Wide;
use crate::ui::{glyph, Button};

/// How many files that were put away are remembered, and how many of those that were put back.
const KEPT: usize = 60;
const BACK: usize = 1000;
/// How often to look without being told about a change, in seconds.
const EVERY: f64 = 1800.0;
/// The same where nothing tells about changes.
const OFTEN: f64 = 300.0;

/// Only one window does the work.
fn turn() -> Option<Turn> {
    Turn::take("keeps folders tidy", &Config::dir(), 0)
}

struct Folder {
    dir: PathBuf,
    watch: Option<Watch>,
    /// It has been tried to watch it. Not every drive allows that.
    asked: bool,
    due: f64,
    /// How long to wait for files that are still being written.
    wait: f64,
    busy: bool,
}

#[derive(Default)]
pub struct Keeper {
    turn: Option<Turn>,
    folders: Vec<Folder>,
    /// When there is something to do, on the app's clock.
    pub next: Option<f64>,
    /// Files that couldn't be moved, the way they were then.
    failed: HashSet<(String, Ticks)>,
}

impl Keeper {
    /// Something about the rules or the folders changed.
    pub fn again(&mut self, now: f64) {
        self.folders.iter_mut().for_each(|f| f.due = f.due.min(now + 0.6));
        self.next = Some(self.next.map_or(now + 0.6, |n| n.min(now + 0.6)));
    }
    /// What the message loop waits on.
    pub fn events(&self) -> impl Iterator<Item = HANDLE> + '_ {
        self.folders.iter().filter_map(|f| f.watch.as_ref()?.event())
    }
    pub fn check_watches(&mut self, now: f64) {
        for f in &mut self.folders {
            if f.watch.as_mut().is_some_and(|w| w.changed()) {
                // Downloads change their folder several times in a row.
                f.due = f.due.min(now + 2.0);
                self.next = Some(self.next.map_or(f.due, |n| n.min(f.due)));
            }
        }
    }
    fn folder(&mut self, dir: &Path) -> Option<&mut Folder> {
        self.folders.iter_mut().find(|f| path_key(&f.dir) == path_key(dir))
    }
}

/// Whether nobody is writing to a file any more.
fn settled(p: &Path, e: &Entry) -> bool {
    let age = fmt::now() - e.modified.max(e.created);
    // An empty file is often one whose contents are about to come.
    let least = if e.is_dir() { 10 } else if e.size == 0 { 60 } else { 3 };
    if (0..least * SECOND).contains(&age) {
        return false;
    }
    if e.is_dir() || e.attrs & CLOUD_ONLY != 0 {
        return true;
    }
    unsafe {
        // Fails while somebody else has it open for writing.
        let h = CreateFileW(Wide::path(p).ptr(), FILE_READ_DATA.0, FILE_SHARE_READ | FILE_SHARE_DELETE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None);
        h.map(|h| CloseHandle(h)).is_ok()
    }
}

/// Files that the rules have nothing to do with any more.
#[derive(Default)]
struct Leave {
    /// Where they are, how large they are, and when they changed.
    same: HashSet<(String, u64, Ticks)>,
    /// Where those that somebody put back are, and when they were made.
    back: HashSet<(String, Ticks)>,
}

impl Leave {
    fn new(list: &[PutAway]) -> Self {
        let mut out = Leave::default();
        for p in list {
            let from = path_key(&p.from);
            if p.back != 0 {
                out.back.insert((from.clone(), p.back));
            }
            // What only got another name would get one again and again.
            if p.from.parent().map(path_key) == p.to.parent().map(path_key) {
                out.same.insert((path_key(&p.to), p.size, p.modified));
            }
            out.same.insert((from, p.size, p.modified));
        }
        out
    }
    fn has(&self, key: &str, e: &Entry) -> bool {
        self.back.contains(&(key.into(), e.created)) || self.same.contains(&(key.into(), e.size, e.modified))
    }
}

/// Forgets files that were put away long ago.
pub fn forget(list: &mut Vec<PutAway>, new: usize) {
    let (mut away, mut back) = (0, 0);
    list.retain(|p| {
        let (n, most) = if p.back == 0 { (&mut away, KEPT.max(new)) } else { (&mut back, BACK) };
        *n += 1;
        *n <= most
    });
}

/// What the rules want to put away right now.
#[derive(Default)]
struct Look {
    rules: Vec<tidy::Rule>,
    pairs: Pairs,
    made: Vec<PathBuf>,
    marks: HashMap<PathBuf, (u64, Ticks)>,
    /// Some files aren't complete yet.
    wait: bool,
    gone: bool,
}

fn look_over(dir: &Path, rules: Vec<tidy::Rule>, leave: &Leave, failed: &HashSet<(String, Ticks)>) -> Look {
    let Ok(seen) = look(dir) else { return Look { gone: true, ..Default::default() } };
    let how = How::by(rules);
    let plan = work_out(dir, &seen.files, &how, &HashSet::new());
    let mut out = Look { rules: how.rules, ..Default::default() };
    for s in plan.groups.iter().flat_map(|g| &g.steps) {
        let (e, from) = (&seen.entries[s.file], dir.join(&seen.files[s.file].name));
        let key = path_key(&from);
        // What somebody put back stays, and so does what can't be moved.
        if leave.has(&key, e) || failed.contains(&(key, e.modified)) {
            continue;
        }
        if !settled(&from, e) {
            out.wait = true;
            continue;
        }
        out.marks.insert(from.clone(), (e.size, e.modified));
        out.pairs.push((from, s.to.clone()));
    }
    (out.pairs, out.made) = still(out.pairs, plan.made);
    out
}

impl App {
    /// Looks at the folders that keep themselves tidy, as far as it is time for that.
    pub fn keep_tidy(&mut self) {
        let now = self.ui.now;
        let on: Vec<(PathBuf, Vec<tidy::Rule>)> = self.cfg.tidy.iter().filter(|t| t.auto && t.rules.iter().any(|r| r.on)).map(|t| (t.path.clone(), t.rules.clone())).collect();
        if on.is_empty() || self.gone {
            self.keeper = Keeper::default();
            return;
        }
        // Nothing moves while somebody looks at what would.
        if self.tidying.is_some() {
            self.keeper.next = Some(now + 2.0);
            return;
        }
        let k = &mut self.keeper;
        k.turn = k.turn.take().or_else(turn);
        if k.turn.is_none() {
            k.folders.clear();
            k.next = Some(now + 60.0);
            return;
        }
        k.folders.retain(|f| on.iter().any(|t| path_key(&t.0) == path_key(&f.dir)));
        for (dir, _) in &on {
            if k.folder(dir).is_none() {
                k.folders.push(Folder { dir: dir.clone(), watch: None, asked: false, due: now, wait: 2.0, busy: false });
            }
        }
        for (dir, rules) in on {
            let Some(f) = self.keeper.folder(&dir).filter(|f| !f.busy && f.due <= now) else { continue };
            f.busy = true;
            if !f.asked {
                // It has to be watched before it is read, or a change in between goes unnoticed.
                f.asked = true;
                let at = dir.clone();
                self.work.run(
                    // A drive that is being watched can't be ejected.
                    move || drives::stays(&at).then(|| Watch::new(&at)).flatten(),
                    move |app, w| {
                        let now = app.ui.now;
                        if let Some(f) = app.keeper.folder(&dir) {
                            f.watch = w.map(|mut w| {
                                w.start();
                                w
                            });
                            (f.busy, f.due) = (false, now);
                        }
                        app.keeper.next = Some(now);
                    },
                );
                continue;
            }
            let leave = Leave::new(&self.cfg.put_away);
            let (failed, at) = (self.keeper.failed.clone(), dir.clone());
            self.work.run(move || look_over(&at, rules, &leave, &failed), move |app, l| app.looked_over(dir, l));
        }
        self.plan_keeper();
    }

    /// Notes when there is something to do again.
    fn plan_keeper(&mut self) {
        let k = &mut self.keeper;
        k.next = k.folders.iter().filter(|f| !f.busy).map(|f| f.due).min_by(f64::total_cmp);
    }

    fn looked_over(&mut self, dir: PathBuf, l: Look) {
        let now = self.ui.now;
        let Some(f) = self.keeper.folder(&dir) else { return };
        f.busy = false;
        if l.gone {
            // The drive isn't there, for example.
            (f.due, f.asked, f.watch) = (now + 600.0, false, None);
        } else if l.wait {
            f.due = now + f.wait;
            f.wait = (f.wait * 1.6).min(60.0);
        } else {
            (f.due, f.wait) = (now + if f.watch.is_some() { EVERY } else { OFTEN }, 2.0);
        }
        // Rules can have changed in the meantime, or somebody is just looking at them.
        let still_on = self.cfg.tidy.iter().any(|t| t.auto && t.rules == l.rules && path_key(&t.path) == path_key(&dir)) && self.tidying.is_none();
        if !still_on && !l.gone {
            f.due = now + 0.6;
        }
        if !l.pairs.is_empty() && still_on {
            f.busy = true;
            self.start_putting_away(dir, l);
        }
        self.plan_keeper();
    }

    fn start_putting_away(&mut self, dir: PathBuf, l: Look) {
        let Look { pairs, made, marks, .. } = l;
        let id = self.start(format!("Tidying up \u{201c}{}\u{201d}", name_of(&dir)), glyph::BROOM, Ask::MovePairs(pairs), move |app, o| {
            let now = app.ui.now;
            let mut wait = 1.0;
            for f in &o.failed {
                // It can be something inside of a folder that was to be moved.
                match f.path.ancestors().find_map(|p| Some((p, marks.get(p)?))) {
                    Some((p, m)) => {
                        app.keeper.failed.insert((path_key(p), m.1));
                    }
                    // Trying again at once wouldn't change anything.
                    None => wait = 600.0,
                }
            }
            app.say_failures("Some files couldn\u{2019}t be put away", &o);
            if let Some(f) = app.keeper.folder(&dir) {
                (f.busy, f.due) = (false, now + wait);
            }
            app.plan_keeper();
            let at = fmt::now();
            // Folders can go into others that are there already.
            let gone: Pairs = o.done.into_iter().chain(o.merged).collect();
            let new: Vec<PutAway> = gone
                .iter()
                .map(|(from, to)| {
                    let (size, modified) = marks.get(from).copied().unwrap_or_default();
                    PutAway { from: from.clone(), to: to.clone(), size, modified, at, back: 0 }
                })
                .collect();
            if new.is_empty() {
                return;
            }
            app.follow(&gone);
            app.touch(&Change::Moved(gone).dirs());
            let text = match &new[..] {
                [one] => format!("\u{201c}{}\u{201d} went to {}", name_of(&one.to), folder_text(one)),
                all => format!("Put {} files from \u{201c}{}\u{201d} away", all.len(), name_of(&dir)),
            };
            app.cfg.put_away.splice(0..0, new.iter().cloned());
            forget(&mut app.cfg.put_away, new.len());
            app.changed();
            app.toast_with(glyph::BROOM, text, "Put back", move |app| app.bring_back(new.clone(), made.clone()));
        });
        // Nobody is there to answer questions.
        if let Some(j) = self.job(id) {
            j.quiet = true;
        }
    }

    /// Takes back what the rules did. They leave these files alone from now on.
    pub fn bring_back(&mut self, list: Vec<PutAway>, made: Vec<PathBuf>) {
        let pairs: Pairs = list.iter().map(|p| (p.to.clone(), p.from.clone())).collect();
        self.work.run(move || still(pairs, Vec::new()).0, move |app, pairs| {
            if pairs.is_empty() {
                return app.warn("That isn\u{2019}t there any more.");
            }
            app.start("Putting it back", glyph::UNDO, Ask::MovePairs(pairs), move |app, o| {
                app.say_failures("Some files couldn\u{2019}t be put back", &o);
                let there: Pairs = o.done.into_iter().chain(o.merged).collect();
                if there.is_empty() {
                    return;
                }
                app.follow(&there);
                let back: Vec<PathBuf> = there.iter().map(|d| d.1.clone()).collect();
                app.leave_alone(back.clone());
                app.touch(&Change::Moved(there).dirs());
                app.take_folders(&made);
                app.want_paths(&back);
                app.toast(glyph::UNDO, if back.len() == 1 { format!("\u{201c}{}\u{201d} is back and stays there", name_of(&back[0])) } else { format!("{} files are back and stay there", back.len()) });
            });
        });
    }

    /// Notes that somebody put these files back.
    fn leave_alone(&mut self, files: Vec<PathBuf>) {
        let made = move || files.iter().filter_map(|f| Some((path_key(f), list::stat(f).ok()?.created))).collect::<HashMap<String, Ticks>>();
        self.work.run(made, |app, made| {
            for p in &mut app.cfg.put_away {
                p.back = made.get(&path_key(&p.from)).copied().unwrap_or(p.back);
            }
            app.changed();
        });
    }

    /// The end of the page about rules: where files went lately.
    pub fn settings_put_away(&mut self) {
        let list: Vec<PutAway> = self.cfg.put_away.iter().filter(|p| p.back == 0).take(12).cloned().collect();
        if list.is_empty() {
            return;
        }
        self.f_head("Put away lately");
        let today = fmt::today();
        for p in list {
            let name = name_of(&p.to);
            let note = format!("{}  \u{2192}  {}  \u{b7}  {}", p.from.parent().map(name_of).unwrap_or_default(), folder_text(&p), fmt::friendly_date(p.at, today));
            if self.f_skip(&[&name, &note]) {
                continue;
            }
            let mut r = self.f_row(48.0);
            for (label, back) in [("Put back", true), ("Show", false)] {
                let w = self.ui.button_width(label, false);
                let b = r.cut_right(w).center(w, 32.0);
                r.cut_right(8.0);
                let p = p.clone();
                let id = self.on(move |app| if back { app.bring_back(vec![p.clone()], Vec::new()) } else { app.reveal(&p.to) });
                self.ui.button(id, b, label, None, Button::Plain, true);
            }
            self.f_label(&name, &note, r);
        }
    }
}

/// Where a file went, as short as it can be said.
fn folder_text(p: &PutAway) -> String {
    let to = p.to.parent().unwrap_or(&p.to);
    let near = p.from.parent().and_then(|d| to.strip_prefix(d).ok()).filter(|r| !r.as_os_str().is_empty());
    near.unwrap_or(to).to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::super::stage::Stage;
    use super::*;
    use crate::config::Tidied;
    use std::time::{Duration, SystemTime};

    /// Makes a file look as if it was last touched so many seconds ago.
    fn age(p: &Path, secs: u64) {
        let t = SystemTime::now() - Duration::from_secs(secs);
        let f = std::fs::File::options().write(true).open(p).unwrap();
        f.set_times(std::os::windows::fs::FileTimesExt::set_created(std::fs::FileTimes::new().set_modified(t), t)).unwrap();
    }

    // Only one keeper can work at a time.
    static KEEPER: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn what_was_put_back_is_remembered_for_longer() {
        let p = |n: i64, back| PutAway { at: n, back, ..Default::default() };
        let mut list: Vec<PutAway> = (0..200).map(|n| p(n, (n % 2) * 7)).collect();
        forget(&mut list, 1);
        assert_eq!((list.iter().filter(|p| p.back == 0).count(), list.iter().filter(|p| p.back != 0).count()), (KEPT, 100));
        assert_eq!(list[0].at, 0, "the newest ones come first");
        // All that were put away at once can be put back at once.
        let mut list: Vec<PutAway> = (0..200).map(|n| p(n, 0)).collect();
        forget(&mut list, 150);
        assert_eq!(list.len(), 150);
    }

    #[test]
    fn rename_once() {
        let _turn = KEEPER.lock().unwrap();
        let mut s = Stage::new("keeper-prefix", &["a.jpg"]);
        age(&s.1.join("a.jpg"), 100);
        let rule = tidy::Rule { when: vec![tidy::Test::Folder(false)], rename: "sorted-{name}".into(), ..Default::default() };
        s.0.cfg.tidy.push(Tidied { path: s.1.clone(), rules: vec![rule], auto: true });
        s.0.keeper.again(s.0.ui.now);
        s.until(|a| !a.cfg.put_away.is_empty());
        s.pass(5.0);
        s.pass(20.0);
        assert!(s.1.join("sorted-a.jpg").exists());
    }

    #[test]
    fn stale_rules() {
        let mut s = Stage::new("stale-rules", &["a.jpg"]);
        age(&s.1.join("a.jpg"), 100);
        let mut rule = tidy::examples().into_iter().find(|r| r.name == "Images").unwrap();
        rule.on = true;
        let old = look_over(&s.1, vec![rule.clone()], &Default::default(), &Default::default());
        assert_eq!(old.pairs.len(), 1);
        rule.to = "New".into();
        s.0.cfg.tidy.push(Tidied { path: s.1.clone(), rules: vec![rule], auto: true });
        s.0.keeper.folders.push(Folder { dir: s.1.clone(), watch: None, asked: true, busy: true, due: 0.0, wait: 2.0 });
        s.0.looked_over(s.1.clone(), old);
        assert!(s.0.jobs.is_empty());
    }

    #[test]
    fn folders_keep_themselves_tidy() {
        let _turn = KEEPER.lock().unwrap();
        let mut s = Stage::new("keeper", &["a.jpg", "b.jpg", "letter.txt"]);
        ["a.jpg", "letter.txt"].iter().for_each(|f| age(&s.1.join(f), 100));
        let images = tidy::examples().into_iter().find(|r| r.name == "Images").unwrap();
        s.0.cfg.tidy.push(Tidied { path: s.1.clone(), rules: vec![tidy::Rule { on: true, to: "Pictures\\{year}".into(), ..images }], auto: true });
        s.0.keeper.again(s.0.ui.now);
        s.until(|a| !a.cfg.put_away.is_empty());
        let year = fmt::local(fmt::now()).unwrap().wYear;
        // b.jpg was written a moment ago, so it has to wait.
        assert_eq!(s.on_disk(), [format!("Pictures\\{year}\\a.jpg = a.jpg"), "b.jpg = b.jpg".into(), "letter.txt = letter.txt".into()]);
        assert!(s.0.toasts.iter().any(|t| t.text() == format!("\u{201c}a.jpg\u{201d} went to Pictures\\{year}")), "{:?}", s.0.toasts.iter().map(|t| t.text()).collect::<Vec<_>>());
        assert!(s.0.undo.is_empty(), "Ctrl+Z is for what people did themselves");

        // Another window doesn't do the same work.
        assert!(std::thread::spawn(|| turn().is_none()).join().unwrap());

        // Somebody is still writing to it.
        age(&s.1.join("b.jpg"), 100);
        let open = std::fs::File::options().write(true).open(s.1.join("b.jpg")).unwrap();
        s.pass(5.0);
        s.pass(20.0);
        assert!(s.1.join("b.jpg").exists());
        drop(open);
        s.pass(70.0);
        s.until(|a| a.cfg.put_away.len() == 2);
        assert!(!s.1.join("b.jpg").exists());

        // What is put back stays there, until it is another file.
        let p = s.0.cfg.put_away.iter().find(|p| p.from.ends_with("a.jpg")).unwrap().clone();
        s.0.bring_back(vec![p], Vec::new());
        s.settle();
        s.until(|a| a.jobs.is_empty());
        s.pass(5.0);
        s.pass(4000.0);
        assert!(s.1.join("a.jpg").exists());
        // Also after it was worked on.
        let made = std::fs::metadata(s.1.join("a.jpg")).unwrap().created().unwrap();
        std::fs::write(s.1.join("a.jpg"), "longer than it was").unwrap();
        let f = std::fs::File::options().write(true).open(s.1.join("a.jpg")).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(60)).unwrap();
        drop(f);
        assert_eq!(std::fs::metadata(s.1.join("a.jpg")).unwrap().created().unwrap(), made);
        s.pass(5.0);
        s.pass(4000.0);
        assert!(s.1.join("a.jpg").exists());
        std::fs::write(s.1.join("a.jpg"), "a new one").unwrap();
        age(&s.1.join("a.jpg"), 50);
        s.pass(5.0);
        s.until(|a| a.cfg.put_away.len() == 3);
        assert_eq!(s.on_disk()[0], format!("Pictures\\{year}\\a.jpg = a new one"));

        // Turned off, it lets go of everything.
        s.0.cfg.tidy[0].auto = false;
        s.0.keeper.again(s.0.ui.now);
        s.pass(3.0);
        assert!(s.0.keeper.turn.is_none() && s.0.keeper.next.is_none());
        assert!(std::thread::spawn(|| turn().is_some()).join().unwrap());
    }

    #[test]
    fn where_things_went() {
        let p = |from: &str, to: &str| PutAway { from: from.into(), to: to.into(), ..Default::default() };
        assert_eq!(folder_text(&p("C:\\d\\a.txt", "C:\\d\\Text\\2026\\a.txt")), "Text\\2026");
        assert_eq!(folder_text(&p("C:\\d\\a.txt", "D:\\Text\\a.txt")), "D:\\Text");
        assert_eq!(folder_text(&p("C:\\d\\a.txt", "C:\\d\\b.txt")), "C:\\d");
    }
}
