//! The box that finds everything: files, folders, programs, places, accounts and commands. It also
//! picks folders, for copying and moving files somewhere else.
//!
//! Commands and places are matched while typing. Files come from the index a moment later, on
//! another thread, and accounts are only asked once typing pauses.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use connect::{Cancel, Item as Remote};
use gfx::{hash_of, Align, Color, Rect, Style};

use super::input::Mods;
use super::jobs::{name_of, things};
use super::menu::Item;
use super::place::{service_glyph, Place};
use super::remote::Inner;
use super::run::path_key;
use super::side::What as SideWhat;
use super::thumbs;
use super::{App, Focus};
use crate::cmd::{Cmd, Key};
use crate::config::Opened;
use crate::helper::{Ask, Role, Tell};
use crate::sys::fmt;
use crate::sys::kind::{self, Kind};
use crate::sys::list;
use crate::ui::wid::Bar;
use crate::ui::{glyph, Cursor, Field, Scroll, Wid};

/// What to look for. Tab goes from one to the next.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Only {
    All,
    Files,
    Folders,
    Images,
    Documents,
    Media,
    Commands,
}

/// With the name on its button, and the filter that does the same in a search.
const CHIPS: [(Only, &str, &str); 7] = [
    (Only::All, "All", ""),
    (Only::Files, "Files", "is:file "),
    (Only::Folders, "Folders", "is:folder "),
    (Only::Images, "Images", "kind:image "),
    (Only::Documents, "Documents", "kind:documents "),
    (Only::Media, "Music and video", "kind:audio kind:video "),
    (Only::Commands, "Commands", ""),
];

/// Choosing a folder in place of opening something, or a file with one of a few endings.
struct Pick {
    title: String,
    glyph: char,
    ends: Ends,
    then: Rc<dyn Fn(&mut App, PathBuf)>,
}

/// Endings in lower case. Empty when a folder is wanted.
type Ends = &'static [&'static str];

fn ends_with(p: &Path, ends: Ends) -> bool {
    p.extension().is_some_and(|e| ends.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

pub struct Palette {
    pub field: Field,
    only: Only,
    pick: Option<Pick>,
    /// Commands and places, files, and what the accounts have.
    near: Vec<Row>,
    far: Vec<Row>,
    clouds: Vec<Row>,
    /// All of them in the order they are shown.
    rows: Vec<Row>,
    at: usize,
    /// How many files there are in all.
    total: usize,
    /// The search that is running, so that late answers to an earlier one are ignored.
    run: u32,
    stop: Arc<AtomicBool>,
    cancel: Cancel,
    waiting: bool,
    /// There is no index to search yet.
    blind: bool,
    /// When to ask the accounts.
    ask_at: Option<f64>,
    /// Enter was pressed before the answer was there.
    hurry: Option<Mods>,
    pub scroll: Scroll,
    pub area: Rect,
    born: f64,
}

/// The programs on this PC, once somebody searched.
#[derive(Default)]
pub struct Programs {
    /// (name, where Windows starts it from)
    list: Vec<(String, PathBuf)>,
    /// When they were asked for.
    since: Option<f64>,
}

#[derive(Clone)]
enum What {
    Run(Cmd),
    Program(PathBuf),
    Go(Place),
    Workspace(usize),
    Tab(usize),
    File(PathBuf),
    Folder(PathBuf),
    /// A folder that isn't there yet.
    Make(PathBuf),
    Remote(String, Box<Remote>),
    /// Every result, as a list in the window.
    All,
}

#[derive(Clone)]
struct Row {
    what: What,
    title: String,
    /// Where it is.
    note: String,
    /// The shortcut, or when it was changed.
    keys: String,
    /// Shown above the first row of a group.
    head: String,
    glyph: char,
    tint: Option<Color>,
    marks: Vec<(usize, usize)>,
    stamp: i64,
    score: i32,
}

impl Row {
    fn new(what: What, title: impl Into<String>, glyph: char, head: &str) -> Self {
        Row { what, title: title.into(), note: String::new(), keys: String::new(), head: head.into(), glyph, tint: None, marks: Vec::new(), stamp: 0, score: 0 }
    }
    fn height(&self) -> f32 {
        if self.note.is_empty() { 36.0 } else { 46.0 }
    }
}

const HEAD: f32 = 27.0;
/// Results that are fetched. More are a key press away, in a list with columns and sorting.
const MOST: usize = 60;
/// How long the index counts as fresh enough to start with. It is brought up to date meanwhile.
const FRESH: f64 = 60.0;
/// A match this good goes above the files.
const STRONG: i32 = 40;

/// How well a name fits what was typed, and which parts of it do. Every word has to be in there,
/// and the start of a word counts most.
fn fit(title: &str, more: &str, typed: &[String]) -> Option<(i32, Vec<(usize, usize)>)> {
    let low = title.to_lowercase();
    let same = low.len() == title.len();
    let mut marks = Vec::new();
    let mut score = 0;
    for w in typed {
        let start = low.match_indices(w.as_str()).map(|m| m.0).find(|&i| !low[..i].chars().next_back().is_some_and(char::is_alphanumeric));
        let whole = start.is_some_and(|i| !low[i + w.len()..].chars().next().is_some_and(char::is_alphanumeric));
        let points = match (start, low.find(w.as_str())) {
            (Some(0), _) => 12,
            (Some(_), _) if whole => 11,
            (Some(_), _) => 9,
            _ if more.split_whitespace().any(|m| m.starts_with(w.as_str())) => 6,
            (_, Some(_)) if w.chars().count() >= 3 => 3,
            // "nf" for "New folder".
            _ if typed.len() == 1 && (2..=4).contains(&w.len()) && low.split_whitespace().filter_map(|t| t.chars().next()).collect::<String>().starts_with(w.as_str()) => 8,
            _ => return None,
        };
        score += points;
        if let (true, Some(i)) = (same, start.or(low.find(w.as_str()).filter(|_| points == 3))) {
            marks.push((i, i + w.len()));
        }
    }
    marks.sort_unstable();
    // Of two names that match equally well, the shorter one is meant more often.
    let part = score * 4 / typed.len().max(1) as i32 - (title.chars().count() as i32 / 6).min(8);
    Some((part + if typed.join(" ") == low { 20 } else { 0 }, marks))
}

/// Whether something typed is meant as an address and not as words to look for.
fn is_path(t: &str) -> bool {
    let b = t.trim_start_matches('"').as_bytes();
    t.starts_with(['~', '%', '\\', '/']) || b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' || t.contains("github.com/")
}

/// What a worker thread needs to find files.
struct Look {
    text: String,
    only: Only,
    typed: Option<PathBuf>,
    recent: Vec<Opened>,
    visits: std::collections::BTreeMap<String, u32>,
    picking: Option<Ends>,
    /// The app knows the programs, so their links in the start menu aren't needed.
    programs: bool,
    index: super::search::Opened,
    stop: Arc<AtomicBool>,
}

#[derive(Default)]
struct Got {
    rows: Vec<Row>,
    total: usize,
    blind: bool,
}

fn file_row(path: PathBuf, dir: bool, stamp: i64, head: &str) -> Row {
    let note = path.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let title = name_of(&path);
    let mut r = Row::new(if dir { What::Folder(path) } else { What::File(path) }, title, ' ', head);
    r.note = note;
    r.stamp = stamp;
    r
}

impl Look {
    fn find(self) -> Got {
        let mut got = Got::default();
        if self.text.is_empty() && self.typed.is_none() {
            self.habits(&mut got);
            return got;
        }
        if let Some(p) = &self.typed {
            self.address(p, &mut got);
            return got;
        }
        let filter = match self.picking {
            Some(ends) if !ends.is_empty() => format!("ext:{} ", ends.join(",")),
            _ => CHIPS.iter().find(|c| c.0 == self.only).map_or("", |c| c.2).to_string(),
        };
        let q = super::parse_query(&format!("{filter}{}", self.text));
        if q.words.is_empty() && q.exts.is_empty() && q.path.is_empty() && q.text.is_none() && self.text.trim().is_empty() {
            return got;
        }
        if let Some(t) = &q.text {
            let mut r = Row::new(What::All, format!("Look inside files for \u{201c}{t}\u{201d}"), glyph::SEARCH, "Files");
            r.score = 99;
            got.rows.push(r);
            return got;
        }
        let ix = self.index.get();
        if ix.is_empty() {
            got.blind = true;
            return got;
        }
        let found = ix.search(&q, MOST, &self.stop);
        got.total = found.total;
        let mut programs = Vec::new();
        let mut files = Vec::new();
        let head = if self.only == Only::Folders { "Folders" } else { "Files" };
        for (n, h) in found.hits.iter().enumerate() {
            let Some(i) = ix.info(h.id) else { continue };
            let low = i.path.to_string_lossy().to_lowercase();
            // Windows keeps a link here for everything that was opened. The files themselves are
            // in the list already.
            if low.contains("\\microsoft\\windows\\recent\\") {
                continue;
            }
            let mut r = file_row(i.path, super::search::is_folder(i.attrs), i.modified as i64, head);
            r.marks = q.marks(&r.title);
            r.keys = fmt::friendly_date(i.modified as i64, fmt::today());
            let often = self.visits.get(low.trim_end_matches('\\')).copied().unwrap_or(0).min(8) as i32;
            r.score = -(n as i32) + often * 4;
            if low.contains("\\start menu\\programs\\") && self.programs {
                got.total -= 1;
                continue;
            }
            if self.only == Only::All && low.contains("\\start menu\\programs\\") && low.ends_with(".lnk") {
                r.title.truncate(r.title.len() - 4);
                r.marks.retain(|m| m.1 <= r.title.len());
                (r.head, r.note, r.keys) = ("Programs".into(), String::new(), String::new());
                programs.push(r);
            } else {
                files.push(r);
            }
        }
        files.sort_by_key(|r| -r.score);
        programs.dedup_by(|a, b| a.title == b.title);
        programs.truncate(4);
        got.rows = programs;
        got.rows.append(&mut files);
        got
    }

    /// Whether something can be chosen, or leads to what can be.
    fn wanted(&self, p: &Path, dir: bool) -> bool {
        self.picking.is_none_or(|e| dir || ends_with(p, e))
    }

    /// Before anything is typed: what was opened last, and where someone goes the most.
    fn habits(&self, got: &mut Got) {
        let near = |p: &Path| !p.as_os_str().as_encoded_bytes().starts_with(b"\\\\");
        if matches!(self.only, Only::All | Only::Files) && self.picking.is_none_or(|e| !e.is_empty()) {
            for o in self.recent.iter().filter(|o| near(&o.path) && self.picking.is_none_or(|e| ends_with(&o.path, e))) {
                if got.rows.len() >= if self.only == Only::All { 6 } else { 30 } {
                    break;
                }
                if list::stat(&o.path).is_ok() {
                    let mut r = file_row(o.path.clone(), false, o.at, "Opened recently");
                    r.keys = fmt::friendly_date(o.at, fmt::today());
                    got.rows.push(r);
                }
            }
        }
        if matches!(self.only, Only::All | Only::Folders) || self.picking.is_some() {
            let mut often: Vec<(&String, &u32)> = self.visits.iter().filter(|v| near(Path::new(v.0))).collect();
            often.sort_by_key(|v| std::cmp::Reverse(v.1));
            let most = if self.only == Only::All && self.picking.is_none() { 6 } else { 20 };
            let folders = often.into_iter().take(most * 2).filter(|v| Path::new(v.0).is_dir()).take(most);
            got.rows.extend(folders.map(|v| file_row(list::real_name(Path::new(v.0)), true, 0, "Folders you use a lot")));
        }
    }

    /// A path being typed: what it leads to, and what it could become.
    fn address(&self, p: &Path, got: &mut Got) {
        let text = p.to_string_lossy();
        let ends = self.text.ends_with(['\\', '/']);
        let there = list::stat(p).ok();
        if let Some(m) = &there {
            let mut r = file_row(p.to_path_buf(), super::search::is_folder(m.attrs), m.modified, "Go to");
            r.title = text.to_string();
            r.note.clear();
            if self.wanted(p, matches!(r.what, What::Folder(_))) {
                got.rows.push(r);
            }
        }
        let (dir, start) = match (ends || p.parent().is_none(), p.parent(), p.file_name()) {
            (false, Some(d), Some(n)) => (d, n.to_string_lossy().to_lowercase()),
            _ => (p, String::new()),
        };
        let l = list::read(dir, &mut |_| !self.stop.load(Ordering::Relaxed)).unwrap_or_default();
        let mut below: Vec<Row> = (0..l.len())
            .filter(|&i| !l.entries[i].is_hidden() && self.wanted(&l.path(i), l.entries[i].is_dir()) && l.name(i).to_lowercase().starts_with(&start))
            .map(|i| file_row(l.path(i), l.entries[i].is_dir(), l.entries[i].modified, "In this folder"))
            .collect();
        below.sort_by_cached_key(|r| (matches!(r.what, What::File(_)), r.title.to_lowercase()));
        below.retain(|r| !matches!(&r.what, What::Folder(q) | What::File(q) if q == p));
        below.truncate(MOST);
        if there.is_none() && self.picking.is_some_and(|e| e.is_empty()) && below.is_empty() && dir.is_dir() {
            got.rows.push(Row::new(What::Make(p.to_path_buf()), format!("Create {text}"), glyph::NEW_FOLDER, "New folder"));
        }
        got.rows.append(&mut below);
    }
}

impl App {
    pub fn open_palette(&mut self) {
        if self.palette.take().is_some_and(|p| p.pick.is_none()) {
            // The same shortcut puts it away again.
            self.focus = Focus::Files;
            return;
        }
        self.show_palette(None);
    }

    /// Lets the person choose a folder.
    pub fn pick_folder(&mut self, title: impl Into<String>, glyph: char, then: impl Fn(&mut App, PathBuf) + 'static) {
        self.show_palette(Some(Pick { title: title.into(), glyph, ends: &[], then: Rc::new(then) }));
    }
    /// Lets the person choose a file with one of these endings.
    pub fn pick_file(&mut self, title: impl Into<String>, glyph: char, ends: Ends, then: impl Fn(&mut App, PathBuf) + 'static) {
        self.show_palette(Some(Pick { title: title.into(), glyph, ends, then: Rc::new(then) }));
    }

    fn show_palette(&mut self, pick: Option<Pick>) {
        self.menu = None;
        self.palette = Some(Box::new(Palette {
            field: Field::new(""),
            only: match &pick {
                Some(p) if p.ends.is_empty() => Only::Folders,
                Some(_) => Only::Files,
                None => Only::All,
            },
            pick,
            near: Vec::new(),
            far: Vec::new(),
            clouds: Vec::new(),
            rows: Vec::new(),
            at: 0,
            total: 0,
            run: 0,
            stop: Default::default(),
            cancel: Default::default(),
            waiting: false,
            blind: false,
            ask_at: None,
            hurry: None,
            scroll: Scroll::default(),
            area: Rect::default(),
            born: self.ui.now,
        }));
        self.focus = Focus::Palette;
        self.list_programs();
        self.palette_changed();
        if !self.index.is_fresh_for(self.ui.now, FRESH) {
            self.update_index();
        }
    }

    /// Asks Windows what there is to start, now and then.
    fn list_programs(&mut self) {
        let now = self.ui.now;
        if self.programs.since.is_some_and(|t| now - t < 900.0) {
            return;
        }
        self.programs.since = Some(now);
        self.ask(Role::Shell, Ask::Programs, |app, tell, _| {
            if let Tell::Handlers(all) = tell {
                app.programs.list = all.into_iter().map(|h| (h.name, h.id.into())).collect();
                app.palette_again();
            }
            false
        });
    }

    pub fn close_palette(&mut self) {
        if let Some(p) = self.palette.take() {
            p.stop.store(true, Ordering::Relaxed);
            p.cancel.cancel();
            self.focus = Focus::Files;
        }
    }

    /// Copies or moves what is selected to a folder that is chosen first.
    pub fn send_to(&mut self, moving: bool) {
        let ch = if moving { glyph::MOVE } else { glyph::COPY };
        let verb = if moving { "Move" } else { "Copy" };
        match Inner::of(self.here()) {
            Some(inner) => {
                let title = format!("{verb} {} to\u{2026}", inner.what());
                self.pick_folder(title, ch, move |app, to| app.bring_out(inner.clone(), to));
            }
            None => {
                let files = self.chosen_on_disk();
                if files.is_empty() {
                    return self.toast(ch, "Select some files first");
                }
                self.pick_folder(format!("{verb} {} to\u{2026}", things(&files)), ch, move |app, to| app.transfer(files.clone(), to, moving));
            }
        }
    }

    /// Something else was typed, or another kind chosen.
    pub fn palette_changed(&mut self) {
        let near = self.nearby();
        let here = self.here().place.folder().map(Path::to_path_buf);
        let (now, recent, visits) = (self.ui.now, self.cfg.recent.clone(), self.cfg.visits.clone());
        let ask = !self.cfg.accounts.is_empty();
        let index = self.index.open.clone();
        let programs = !self.programs.list.is_empty();
        let Some(p) = &mut self.palette else { return };
        p.stop.store(true, Ordering::Relaxed);
        p.cancel.cancel();
        (p.stop, p.cancel) = Default::default();
        p.run += 1;
        p.near = near;
        p.hurry = None;
        p.clouds.clear();
        p.at = 0;
        p.scroll.jump(0.0);
        let text = p.field.text.trim().to_string();
        let commands = p.only == Only::Commands || text.starts_with('>');
        p.ask_at = (ask && !commands && p.pick.is_none() && matches!(p.only, Only::All | Only::Files) && text.chars().count() >= 3).then_some(now + 0.4);
        if commands {
            p.far.clear();
            p.waiting = false;
            return self.merge();
        }
        let typed = if is_path(&text) { Place::typed(&text, here.as_deref()) } else { None };
        let typed = typed.and_then(|t| if let Place::Folder(f) = t { Some(f) } else { None });
        let look = Look { text, only: p.only, typed, recent, visits, picking: p.pick.as_ref().map(|p| p.ends), programs, index, stop: p.stop.clone() };
        let run = p.run;
        p.waiting = true;
        self.merge();
        self.work.run(
            move || look.find(),
            move |app, got| {
                let Some(p) = app.palette.as_mut().filter(|p| p.run == run) else { return };
                (p.far, p.total, p.blind, p.waiting) = (got.rows, got.total, got.blind, false);
                app.merge();
                if let Some(m) = app.palette.as_mut().and_then(|p| p.hurry.take()) {
                    app.palette_enter(m);
                }
            },
        );
    }

    /// The index was brought up to date, so the results may be out of date.
    pub fn palette_again(&mut self) {
        let Some(at) = self.palette.as_ref().map(|p| p.at) else { return };
        self.palette_changed();
        if let Some(p) = &mut self.palette {
            p.at = at;
        }
    }

    /// Puts the groups in order.
    fn merge(&mut self) {
        let Some(p) = &mut self.palette else { return };
        // What is chosen stays chosen while more comes in below it.
        let near = p.near.first().map_or(i32::MIN, |r| r.score);
        // A place in the sidebar is a folder that the index knows as well.
        let folder = |r: &Row| if let What::Folder(f) = &r.what { Some(path_key(f)) } else { None };
        let known: gfx::FxSet<String> = p.near.iter().filter_map(folder).collect();
        let far: Vec<Row> = p.far.iter().filter(|r| !folder(r).is_some_and(|f| known.contains(&f))).cloned().collect();
        let mut rows: Vec<Row> = Vec::with_capacity(p.near.len() + far.len() + 1);
        let programs = far.iter().take_while(|r| r.head == "Programs").count();
        let (first, rest) = far.split_at(programs);
        if p.field.text.trim().is_empty() && p.pick.is_none() {
            rows.extend(far.iter().chain(&p.near).cloned());
        } else if near >= STRONG || far.is_empty() {
            rows.extend(p.near.iter().cloned());
            rows.extend(far.iter().cloned());
        } else {
            rows.extend(first.iter().cloned());
            // Weaker matches come after the first few files.
            let few = rest.len().min(5);
            rows.extend(rest[..few].iter().cloned());
            rows.extend(p.near.iter().cloned());
            rows.extend(rest[few..].iter().cloned().map(|mut r| {
                if !p.near.is_empty() && matches!(&*r.head, "Files" | "Folders") {
                    r.head = format!("More {}", r.head.to_lowercase());
                }
                r
            }));
        }
        if p.total > p.far.len() && p.pick.is_none() {
            rows.push(Row::new(What::All, format!("Show all {} results", fmt::count(p.total as u64)), glyph::LIST, "Everything"));
        }
        rows.extend(p.clouds.iter().cloned());
        p.rows = rows;
        p.at = p.at.min(p.rows.len().saturating_sub(1));
    }

    /// Commands and places that match, the best group first.
    fn nearby(&mut self) -> Vec<Row> {
        if std::mem::take(&mut self.side.stale) {
            self.side.rows = super::side::make(&self.cfg, self.names());
        }
        let Some(p) = &self.palette else { return Vec::new() };
        let text = p.field.text.trim().to_lowercase();
        let commands = p.only == Only::Commands || text.starts_with('>');
        let typed: Vec<String> = text.trim_start_matches('>').split_whitespace().map(String::from).collect();
        if typed.is_empty() && !commands && p.pick.is_none() {
            return self.starters(p.only);
        }
        let good = |mut r: Row, more: &str| {
            let (score, marks) = fit(&r.title, more, &typed)?;
            (r.score, r.marks) = (score, marks);
            Some(r)
        };

        let mut places: Vec<Row> = Vec::new();
        if !commands && (p.pick.is_some() || matches!(p.only, Only::All | Only::Folders)) {
            for s in &self.side.rows {
                let what = match &s.what {
                    SideWhat::Go(Place::Folder(f)) => What::Folder(f.clone()),
                    SideWhat::Go(to) if p.pick.is_none() && p.only == Only::All => What::Go(to.clone()),
                    SideWhat::Workspace(i) if p.pick.is_none() && p.only == Only::All => What::Workspace(*i),
                    _ => continue,
                };
                let mut r = Row::new(what, s.title.clone(), s.glyph, "Places");
                r.tint = s.tint;
                r.keys = if s.used.is_some() { s.note.clone() } else { String::new() };
                let more = if s.title == "Recycle Bin" { "trash deleted" } else { "" };
                places.extend(good(r, more));
            }
            // Folders that are open are where things go most often.
            for (i, t) in self.tabs.iter().enumerate() {
                for (n, q) in t.panes.iter().enumerate() {
                    if (i, n) == (self.tab, t.active) {
                        continue;
                    }
                    let (title, ch) = (self.names().title(&q.place), self.names().glyph(&q.place));
                    let what = match (&p.pick, &q.place) {
                        (Some(_), Place::Folder(f)) => What::Folder(f.clone()),
                        (None, _) if p.only == Only::All => What::Tab(i),
                        _ => continue,
                    };
                    let mut r = Row::new(what, title, ch, if p.pick.is_some() { "Open right now" } else { "Open tabs" });
                    r.note = q.place.folder().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
                    places.extend(good(r, ""));
                }
            }
            let mut seen = gfx::FxSet::default();
            places.retain(|r| match &r.what {
                What::Folder(f) => seen.insert(path_key(f)),
                _ => true,
            });
            if let Some(Place::Cloud { account, trail }) = is_path(&text).then(|| Place::typed(&p.field.text, None)).flatten() {
                let mut r = Row::new(What::Go(Place::Cloud { account, trail: trail.clone() }), trail.last().map_or(text.clone(), |s| s.name.clone()), glyph::CODE, "GitHub");
                (r.score, r.keys) = (99, "Browse without downloading".into());
                places.push(r);
            }
        }
        places.sort_by_key(|r| (r.head != "GitHub" && r.head != "Open right now" && p.pick.is_some(), -r.score));
        if p.pick.is_none() {
            places.truncate(if p.only == Only::All { 4 } else { 8 });
            // Groups have to stay together.
            places.sort_by_key(|r| (r.head == "Open tabs", -r.score));
        }

        let mut orders: Vec<Row> = Vec::new();
        if p.pick.is_none() && matches!(p.only, Only::All | Only::Commands) {
            for &c in Cmd::ALL {
                if matches!(c, Cmd::Search | Cmd::NewMenu | Cmd::SortMenu | Cmd::ViewMenu | Cmd::MoreMenu | Cmd::ContextMenu) {
                    continue;
                }
                let usable = !needs_files(c) || self.here().picked.count > 0;
                if !usable && !commands {
                    continue;
                }
                let mut r = Row::new(What::Run(c), c.title(), c.icon(), "Commands");
                r.keys = if usable { self.keys.label(c) } else { "Select a file first".into() };
                orders.extend(good(r, c.words()));
            }
            // Without anything typed this is a list of everything the app can do.
            if !typed.is_empty() {
                orders.sort_by_key(|r| -r.score);
            }
            if !commands {
                orders.truncate(4);
            }
        }
        let mut programs: Vec<Row> = Vec::new();
        if p.pick.is_none() && p.only == Only::All && !commands && !text.contains(':') {
            for (name, path) in &self.programs.list {
                let row = Row::new(What::Program(path.clone()), name.clone(), glyph::APPS, "Programs");
                if let Some(mut r) = good(row, "") {
                    r.score += self.cfg.launches.get(name).map_or(0, |n| 2 + (*n).min(10) as i32);
                    programs.push(r);
                }
            }
            programs.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.len().cmp(&b.title.len())));
            programs.dedup_by(|a, b| a.title == b.title);
            // "word" is a part of "Password Manager" too, but hardly what was meant.
            let best = programs.first().map_or(0, |r| r.score);
            programs.retain(|r| r.score * 2 >= best);
            programs.truncate(4);
        }

        // The app's own commands go first when something else has the same name.
        let mut groups = [orders, places, programs];
        groups.sort_by_key(|g| std::cmp::Reverse(g.first().map_or(i32::MIN, |r| r.score)));
        groups.into_iter().flatten().collect()
    }

    /// Something to begin with while nothing is typed.
    fn starters(&self, only: Only) -> Vec<Row> {
        let mut rows = Vec::new();
        if only == Only::Folders {
            for s in &self.side.rows {
                if let SideWhat::Go(Place::Folder(f)) = &s.what {
                    let mut r = Row::new(What::Folder(f.clone()), s.title.clone(), s.glyph, "Places");
                    r.keys = if s.used.is_some() { s.note.clone() } else { String::new() };
                    rows.push(r);
                }
            }
        }
        if only == Only::All {
            let few: &[Cmd] = if self.here().picked.count > 0 { &[Cmd::Convert, Cmd::Compress, Cmd::MoveTo, Cmd::CopyPath] } else { &[Cmd::NewFolder, Cmd::Split, Cmd::NextTheme, Cmd::Keyboard] };
            for &c in few {
                let mut r = Row::new(What::Run(c), c.title(), c.icon(), "Commands");
                r.keys = self.keys.label(c);
                rows.push(r);
            }
        }
        rows
    }

    /// Asks the connected accounts, once typing has paused.
    fn ask_accounts(&mut self) {
        let Some(p) = &mut self.palette else { return };
        p.ask_at = None;
        let (text, run, cancel) = (p.field.text.trim().to_string(), p.run, p.cancel.clone());
        if !super::parse_query(&text).is_plain() {
            return;
        }
        for a in self.cfg.accounts.clone() {
            let (source, text, cancel) = (self.source(&a.id), text.clone(), cancel.clone());
            self.work.slow(move |tx| {
                const FEW: usize = 6;
                let Ok(provider) = source.open(&tx) else { return };
                let mut all: Vec<Remote> = Vec::new();
                // Stops only this account once it has enough.
                let own = Cancel::new();
                let _ = provider.search(&text, &own, &mut |batch| {
                    all.extend(batch);
                    if all.len() >= FEW || cancel.is_cancelled() {
                        own.cancel();
                    }
                });
                if cancel.is_cancelled() || all.is_empty() {
                    return;
                }
                all.truncate(FEW);
                tx.send(move |app| {
                    let Some(p) = app.palette.as_mut().filter(|p| p.run == run) else { return };
                    let q = super::parse_query(&text);
                    p.clouds.extend(all.into_iter().map(|i| {
                        let mut r = Row::new(What::Remote(a.id.clone(), Box::new(i.clone())), i.name.clone(), service_glyph(a.service), &a.label);
                        (r.marks, r.note, r.keys) = (q.marks(&i.name), i.note.clone(), fmt::friendly_date(fmt::from_unix(i.modified), fmt::today()));
                        r
                    }));
                    app.merge();
                });
            });
        }
    }

    /// Does what the chosen row stands for. Ctrl shows where it is, Shift opens a new tab, and Alt
    /// shows all results.
    pub fn palette_enter(&mut self, m: Mods) {
        let Some(p) = &mut self.palette else { return };
        if p.waiting && p.rows.get(p.at).is_none_or(|r| r.score < STRONG) {
            p.hurry = Some(m);
            return;
        }
        let at = p.at;
        if m.alt && p.pick.is_none() {
            return self.palette_all();
        }
        self.palette_open(at, m);
    }

    fn palette_all(&mut self) {
        let Some(p) = &self.palette else { return };
        let text = format!("{}{}", CHIPS.iter().find(|c| c.0 == p.only).map_or("", |c| c.2), p.field.text.trim());
        if text.trim().is_empty() {
            return;
        }
        self.close_palette();
        self.go(Place::Search { text, within: None });
    }

    pub fn palette_open(&mut self, i: usize, m: Mods) {
        let Some(p) = &self.palette else { return };
        let Some(what) = p.rows.get(i).map(|r| r.what.clone()) else { return };
        if let Some(pick) = &p.pick {
            let (then, ends) = (pick.then.clone(), pick.ends);
            match what {
                // The file is somewhere in here.
                What::Folder(f) if !ends.is_empty() => {
                    if let Some(p) = &mut self.palette {
                        p.field.set(&format!("{}\\", f.to_string_lossy().trim_end_matches('\\')));
                    }
                    self.palette_changed();
                }
                What::File(f) | What::Folder(f) => {
                    self.close_palette();
                    then(self, f);
                }
                What::Make(f) => {
                    self.close_palette();
                    match std::fs::create_dir_all(&f) {
                        Ok(()) => then(self, f),
                        Err(e) => self.warn(fileops::Error::from(e).to_string()),
                    }
                }
                _ => {}
            }
            return;
        }
        if let What::All = what {
            return self.palette_all();
        }
        self.close_palette();
        let to = |app: &mut App, p: Place| if m.shift { app.add_tab(vec![p], true) } else { app.go(p) };
        match what {
            What::Run(c) if needs_files(c) && self.here().picked.count == 0 => self.toast(c.icon(), "Select a file first"),
            What::Run(c) => self.run(c),
            What::Program(p) => {
                if let Some(name) = self.programs.list.iter().find(|q| q.1 == p).map(|q| q.0.clone()) {
                    self.cfg.launched(&name);
                    self.save_at = Some(self.ui.now + 2.0);
                }
                let verb = if m.ctrl && m.shift { "runas" } else { "" };
                let dir = std::env::var_os("USERPROFILE").map(PathBuf::from);
                self.shell(Ask::Open { paths: vec![p], verb: verb.into(), args: String::new(), dir }, |app, o| app.say_failures("That program didn\u{2019}t start", &o));
            }
            What::Go(p) => to(self, p),
            What::Workspace(i) => self.open_workspace(i),
            What::Tab(i) => self.show_tab(i.min(self.tabs.len() - 1)),
            What::Folder(f) | What::File(f) if m.ctrl => self.reveal(&f),
            What::Folder(f) => to(self, Place::Folder(f)),
            What::File(f) if super::ops::can_browse(&f) => to(self, Place::Archive { file: f, inner: String::new() }),
            What::File(f) => self.open_paths(vec![f]),
            What::Remote(account, item) if item.is_dir => {
                let trail = vec![super::place::Step { id: item.id.clone(), name: item.name.clone() }];
                to(self, Place::Cloud { account, trail });
            }
            What::Remote(account, item) => self.open_inner(Inner::Cloud { account, items: vec![*item] }),
            What::Make(_) | What::All => {}
        }
    }

    pub fn palette_menu(&mut self, i: usize) {
        let Some(p) = &mut self.palette else { return };
        if p.pick.is_some() || i >= p.rows.len() {
            return;
        }
        p.at = i;
        let with = |m: Mods| move |app: &mut App| app.palette_open(i, m);
        let none = Mods::default();
        let mut items = vec![Item::new("Open", glyph::OPEN, with(none)).keys("Enter")];
        if let What::Program(_) = &p.rows[i].what {
            items.push(Item::new("Run as administrator", glyph::SHIELD, with(Mods { ctrl: true, shift: true, ..none })).keys("Ctrl+Shift+Enter"));
        }
        if let What::File(f) | What::Folder(f) = &p.rows[i].what {
            let path = f.to_string_lossy().into_owned();
            items.push(Item::new("Show in its folder", glyph::FOLDER, with(Mods { ctrl: true, ..none })).keys("Ctrl+Enter"));
            if matches!(p.rows[i].what, What::Folder(_)) {
                items.push(Item::new("Open in new tab", glyph::NEW_WINDOW, with(Mods { shift: true, ..none })).keys("Shift+Enter"));
            }
            items.push(Item::new("Copy path", glyph::LINK, move |app| app.copy_said(&path, "the path")).line());
        }
        self.menu_at_mouse(items);
    }

    /// Returns whether the key was used. Everything else goes to the text.
    pub fn palette_key(&mut self, k: Key) -> bool {
        let Some(p) = &mut self.palette else { return false };
        let n = p.rows.len();
        let page = 8;
        match k.code {
            0x1b => self.close_palette(),
            0x0d => self.palette_enter(Mods { ctrl: k.ctrl, shift: k.shift, alt: k.alt }),
            0x09 => self.palette_only(k.shift),
            0x26 | 0x28 | 0x21 | 0x22 if n > 0 => {
                p.at = match k.code {
                    0x26 if p.at == 0 => n - 1,
                    0x26 => p.at - 1,
                    0x28 => (p.at + 1) % n,
                    0x21 => p.at.saturating_sub(page),
                    _ => (p.at + page).min(n - 1),
                };
                let (y, h) = row_top(&p.rows, p.at);
                p.scroll.reveal(y, h, 8.0);
            }
            _ if self.keys.find(k) == Some(Cmd::Search) => self.close_palette(),
            _ => return false,
        }
        true
    }

    /// The next kind of result, or the one before it.
    fn palette_only(&mut self, back: bool) {
        let Some(p) = self.palette.as_mut().filter(|p| p.pick.is_none()) else { return };
        let i = CHIPS.iter().position(|c| c.0 == p.only).unwrap_or(0);
        p.only = CHIPS[(i + if back { CHIPS.len() - 1 } else { 1 }) % CHIPS.len()].0;
        self.palette_changed();
    }
    pub fn palette_chip(&mut self, i: usize) {
        if let (Some(p), Some(c)) = (&mut self.palette, CHIPS.get(i)) {
            p.only = c.0;
            self.palette_changed();
        }
    }

    pub fn draw_palette(&mut self) {
        let now = self.ui.now;
        if let Some(t) = self.palette.as_ref().and_then(|p| p.ask_at) {
            if t <= now {
                self.ask_accounts();
            } else {
                self.ui.wake_in(t - now);
            }
        }
        let Some(mut p) = self.palette.take() else { return };
        self.draw_open_palette(&mut p);
        self.palette = Some(p);
    }

    fn draw_open_palette(&mut self, p: &mut Palette) {
        let (sw, sh) = self.ui.c.size();
        let ui = &mut self.ui;
        let v = ui.ease(hash_of(&("palette", p.born.to_bits())), 0.0, 1.0, 0.03);
        let scrim = ui.t.scrim;
        let all = Rect::new(0.0, 0.0, sw, sh);
        ui.c.fill(all, scrim.a(0.62 * v));
        ui.hit(Wid::Scrim, all);
        ui.stops.clear();

        let w = (sw - 32.0).min(700.0);
        let chips = if p.pick.is_some() { 36.0 } else { 42.0 };
        let (field, foot) = (56.0, 34.0);
        let rows: f32 = (0..p.rows.len()).map(|i| tall(&p.rows, i)).sum::<f32>() + if p.rows.is_empty() { 96.0 } else { 14.0 };
        let y = (sh * 0.09).clamp(12.0, 80.0).round();
        let most = (sh - y - 16.0 - field - chips - foot).clamp(80.0, 520.0);
        let list = ui.ease(hash_of(&("palette rows", p.born.to_bits())), rows.min(most), rows.min(most), 0.03).round();
        let r = Rect::new(((sw - w) * 0.5).round(), y - (1.0 - v) * 8.0, w, field + chips + list + foot);
        let old = ui.c.set_fade(v);
        ui.panel(r, 14.0);
        ui.hit(Wid::Solid, r);
        let (c1, c2, c3, link, line) = (ui.t.text, ui.t.text2, ui.t.text3, ui.t.link, ui.t.border);

        let mut b = r;
        let mut top = b.cut_top(field).inset(18.0, 0.0);
        let icon = top.cut_left(20.0);
        ui.c.icon(p.pick.as_ref().map_or(glyph::SEARCH, |k| k.glyph), icon, 17.0, if p.waiting { link } else { c2 });
        top.cut_left(12.0);
        let hint = match &p.pick {
            Some(k) => k.title.clone(),
            None if p.only == Only::Commands => "Search commands".into(),
            None => "Search files, folders, programs and commands".into(),
        };
        let style = Style::new(gfx::Family::Ui, 16.0, 400);
        ui.field(Wid::PaletteField, &mut p.field, top.inset(0.0, 14.0), &hint, self.focus == Focus::Palette, style);

        // What to look for.
        let mut row = b.cut_top(chips).inset(16.0, 0.0);
        if p.pick.is_none() {
            let small = ui.f.small;
            for (i, (only, label, _)) in CHIPS.iter().enumerate() {
                let cw = ui.c.measure(label, small) + 22.0;
                if cw > row.w {
                    break;
                }
                let c = Rect::new(row.x, row.y, cw, 28.0);
                row.cut_left(cw + 6.0);
                let id = Wid::PaletteChip(i as u8);
                ui.hit(id, c);
                let on = *only == p.only;
                if on {
                    let fill = ui.t.select;
                    ui.c.round(c, 14.0, fill);
                } else {
                    let edge = ui.t.border;
                    ui.wash(id, c, 14.0);
                    ui.c.stroke(c, 14.0, edge);
                }
                ui.c.text(label, c, small, Align::Center, if on { c1 } else { c2 });
            }
        } else {
            // What this is for has to stay in sight once something is typed.
            let file = p.pick.as_ref().is_some_and(|k| !k.ends.is_empty());
            let hint = if file { "Type part of the file\u{2019}s name, or a path." } else { "Type part of a folder\u{2019}s name, or a path. A folder that isn\u{2019}t there yet can be made." };
            let text = p.pick.as_ref().filter(|_| !p.field.text.is_empty()).map_or(hint, |k| &k.title);
            ui.small(text, Rect::new(row.x + 2.0, row.y, row.w, 24.0), if text == hint { c3 } else { c2 });
        }
        ui.c.line_h(r.x, b.y, r.w, line);

        let foot = b.cut_bottom(foot);
        p.area = b;
        p.scroll.step(ui, rows, b.h);
        ui.c.push_clip(b);
        if p.rows.is_empty() {
            let (title, text) = if p.waiting {
                ("", String::new())
            } else if p.blind {
                ("Your files aren\u{2019}t listed yet", if self.index.seen > 0 { super::search::progress(self.index.seen) } else { "This takes about a minute, and only happens once.".into() })
            } else {
                match (p.field.text.trim().is_empty(), p.only) {
                    (true, Only::Files) => ("Nothing opened yet", "Files show up here once they were opened.".into()),
                    (true, _) => ("What are you looking for?", "Type part of its name.".into()),
                    _ => ("Nothing found", "Try fewer letters, or another kind of file.".into()),
                }
            };
            let f = ui.f.strong;
            ui.c.text(title, Rect::new(b.x, b.y + 24.0, b.w, 22.0), f, Align::Center, c1);
            let small = ui.f.small;
            ui.c.text(&text, Rect::new(b.x, b.y + 46.0, b.w, 20.0), small, Align::Center, c3);
        }
        let mut y = b.y + 6.0 - p.scroll.at;
        for i in 0..p.rows.len() {
            let h = tall(&p.rows, i);
            let full = Rect::new(b.x, y, b.w, h);
            y += h;
            if full.bottom() < b.y || full.y > b.bottom() {
                continue;
            }
            self.palette_row(p, i, full);
        }
        let ui = &mut self.ui;
        ui.c.pop_clip();
        p.scroll.bar(ui, Wid::Bar(Bar::Palette), b);

        // The keys that do something with the chosen row.
        ui.c.line_h(r.x, foot.y, r.w, line);
        let what = p.rows.get(p.at).map(|r| &r.what);
        let hints: &[(&str, &str)] = match (&p.pick, what) {
            (Some(k), Some(What::Folder(_))) if !k.ends.is_empty() => &[("Enter", "Look in here"), ("Esc", "Cancel")],
            (Some(k), _) if !k.ends.is_empty() => &[("Enter", "Choose this file"), ("Esc", "Cancel")],
            (Some(_), _) => &[("Enter", "Choose this folder"), ("Esc", "Cancel")],
            (None, Some(What::Program(_))) => &[("Enter", "Open"), ("Ctrl+Shift+Enter", "Run as administrator"), ("Alt+Enter", "All results"), ("Tab", "Filter")],
            (None, Some(What::File(_) | What::Folder(_))) => &[("Enter", "Open"), ("Ctrl+Enter", "Show in its folder"), ("Alt+Enter", "All results"), ("Tab", "Filter")],
            _ => &[("Enter", "Open"), ("Alt+Enter", "All results"), ("Tab", "Filter")],
        };
        let tiny = ui.f.tiny;
        let mut x = foot.x + 18.0;
        for (key, what) in hints {
            let kw = ui.c.measure(key, tiny);
            if x + kw + ui.c.measure(what, tiny) > foot.right() - 12.0 {
                break;
            }
            ui.c.text(key, Rect::new(x, foot.y, kw + 1.0, foot.h), tiny, Align::Left, c2);
            x += kw + 6.0;
            x += ui.c.text(what, Rect::new(x, foot.y, 200.0, foot.h), tiny, Align::Left, c3) + 18.0;
        }
        ui.c.set_fade(old);
    }

    fn palette_row(&mut self, p: &Palette, i: usize, mut full: Rect) {
        let row = &p.rows[i];
        let ui = &mut self.ui;
        let (c1, c2, c3) = (ui.t.text, ui.t.text2, ui.t.text3);
        if starts_group(&p.rows, i) {
            let h = full.cut_top(HEAD);
            let f = ui.f.tiny;
            ui.c.text(&row.head, Rect::new(h.x + 19.0, h.y + 4.0, h.w - 40.0, h.h - 4.0), f, Align::Left, c3);
        }
        let r = full.inset(8.0, 1.0);
        let id = Wid::PaletteRow(i as u16);
        ui.hit_with(id, r, Cursor::Arrow, None);
        if p.at == i {
            let c = ui.t.select;
            ui.c.round(r, 8.0, c);
        } else {
            ui.wash(id, r, 8.0);
        }
        let mut b = r.inset(11.0, 0.0);
        let s = if row.note.is_empty() { 20.0 } else { 28.0 };
        let icon = b.cut_left(28.0);
        match &row.what {
            What::Program(f) => match self.thumbs.of(f, 0, thumbs::Want::Icon, 20.0 * ui.c.scale, ui.now) {
                Some((art, v)) => {
                    let scale = ui.c.scale;
                    let (w, h) = art.img.fit(20.0 * scale, 20.0 * scale);
                    ui.moving |= v < 1.0;
                    ui.c.image(&art.img, icon.center(w.round() / scale, h.round() / scale), 0.0, v);
                }
                None => ui.c.icon(row.glyph, icon, 16.0, c3),
            },
            What::File(f) | What::Folder(f) if row.glyph == ' ' || matches!(row.what, What::Folder(_)) && !row.note.is_empty() => self.file_art(f, matches!(row.what, What::Folder(_)), row.stamp, icon, s),
            _ => {
                let c = row.tint.unwrap_or(c2);
                if row.glyph == glyph::DOT {
                    ui.c.round(icon.center(10.0, 10.0), 5.0, c);
                } else {
                    ui.c.icon(row.glyph, icon, 16.0, c);
                }
            }
        }
        b.cut_left(11.0);
        let ui = &mut self.ui;
        let (body, small) = (ui.f.body, ui.f.small);
        if !row.keys.is_empty() {
            let kw = ui.c.measure(&row.keys, small);
            let k = b.cut_right(kw + 1.0);
            ui.c.text(&row.keys, k, small, Align::Left, c3);
            b.cut_right(12.0);
        }
        if row.note.is_empty() {
            ui.marked(&row.title, &row.marks, b, body, c1);
        } else {
            ui.marked(&row.title, &row.marks, Rect::new(b.x, r.cy() - 18.5, b.w, 19.0), body, c1);
            ui.c.text_keep_end(&row.note, row.note.rfind('\\').map_or(0, |a| row.note.len() - a), Rect::new(b.x, r.cy() + 0.5, b.w, 17.0), small, c3);
        }
    }

    /// The picture or icon of any file, not only one in a list.
    pub fn file_art(&mut self, path: &Path, dir: bool, stamp: i64, r: Rect, s: f32) {
        let App { ui, icons, thumbs, cfg, world, .. } = self;
        if dir {
            let color = cfg.folder_colors.get(&path_key(path)).map_or(ui.t.folder, |&c| crate::ui::theme::TAGS[c as usize % 8].1);
            let symbol = world.known.iter().find(|(_, k)| k == path).map(|(k, _)| super::place::known_glyph(*k));
            return icons.folder(ui, r, s, color, symbol.filter(|_| s >= 20.0), 1.0);
        }
        let ext = path.extension().map(|e| e.as_encoded_bytes()).unwrap_or_default();
        let k = kind::of(ext);
        let large = s >= 26.0 && k == Kind::Image;
        if let Some(want) = thumbs::want(k, ext, large, cfg.system_icons) {
            if let Some((art, v)) = thumbs.of(path, stamp, want, s * ui.c.scale, ui.now) {
                let scale = ui.c.scale;
                let (w, h) = art.img.fit(s * scale, s * scale);
                ui.moving |= v < 1.0;
                return ui.c.image(&art.img, r.center(w.round() / scale, h.round() / scale), if art.solid { 3.0 } else { 0.0 }, v);
            }
        }
        icons.file(ui, r, s, k, ext, 1.0);
    }
}

/// Commands that do something with the files that are selected.
pub fn needs_files(c: Cmd) -> bool {
    use Cmd::*;
    matches!(
        c,
        Open | OpenInTab
            | OpenBeside
            | OpenWith
            | OpenAdmin
            | Reveal
            | Cut
            | Copy
            | CopyName
            | CopyOther
            | MoveOther
            | CopyTo
            | MoveTo
            | Duplicate
            | Rename
            | BulkRename
            | Delete
            | Erase
            | FolderFrom
            | SelectSame
            | Hash
            | Compress
            | CompressAs
            | Extract
            | ExtractTo
            | Convert
            | ToPdf
            | ToGif
            | RotateLeft
            | RotateRight
            | Wallpaper
            | TagMenu
            | FolderColor
            | Shelve
            | Restore
            | WindowsMenu
    )
}

fn starts_group(rows: &[Row], i: usize) -> bool {
    !rows[i].head.is_empty() && (i == 0 || rows[i - 1].head != rows[i].head)
}
fn tall(rows: &[Row], i: usize) -> f32 {
    rows[i].height() + if starts_group(rows, i) { HEAD } else { 0.0 }
}
/// Where a row is in the list, and how high.
fn row_top(rows: &[Row], i: usize) -> (f32, f32) {
    ((0..i).map(|k| tall(rows, k)).sum::<f32>() + if i == 0 { 0.0 } else { 6.0 }, tall(rows, i))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn score(title: &str, more: &str, typed: &str) -> Option<i32> {
        fit(title, more, &typed.split_whitespace().map(String::from).collect::<Vec<_>>()).map(|f| f.0)
    }

    #[test]
    fn better_matches_come_first() {
        assert!(score("Rename", "", "rename") > score("Rename many\u{2026}", "", "rename"));
        assert!(score("New folder", "create directory", "folder") > score("New folder", "create directory", "directory"));
        assert!(score("New folder", "", "nf").is_some(), "first letters");
        assert_eq!(score("Paste", "", "copy"), None);
        assert_eq!(score("Extract here", "unzip", "unzip now"), None, "every word counts");
        assert!(score("Settings", "", "settings").unwrap() >= STRONG);
        assert!(score("Downloads", "", "down").unwrap() >= STRONG);
        assert!(score("Visual Studio Code", "", "code").unwrap() >= STRONG, "a whole word");
        assert!(score("EA Error Reporter", "", "report").unwrap() < STRONG, "a part of one");
        assert!(score("Zip and encrypt", "", "crypt").unwrap() < STRONG);
        let (_, marks) = fit("Open in new tab", "", &["tab".into(), "new".into()]).unwrap();
        assert_eq!(marks, [(8, 11), (12, 15)]);
    }

    #[test]
    fn addresses_are_told_from_words() {
        for p in ["C:\\Users", "d:", "~", "\\\\nas\\share", "%TEMP%\\x", "\"C:\\a b\"", "https://github.com/a/b"] {
            assert!(is_path(p), "{p}");
        }
        for p in ["report 2024", "a: b", "size:>10mb", "ext:pdf"] {
            assert!(!is_path(p) || p == "a: b", "{p}");
        }
    }

    #[test]
    fn a_path_offers_what_is_below_it() {
        let dir = std::env::temp_dir().join(format!("palette-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Reports")).unwrap();
        std::fs::create_dir_all(dir.join("Recipes")).unwrap();
        std::fs::write(dir.join("Readme.txt"), "x").unwrap();
        let find = |text: &str, picking: Option<Ends>| {
            let p = dir.join(text);
            let text = p.to_string_lossy().into_owned();
            let look = Look { text, only: Only::All, typed: Some(p), recent: Vec::new(), visits: Default::default(), picking, programs: false, index: Default::default(), stop: Default::default() };
            look.find().rows.into_iter().map(|r| r.title.trim_start_matches(&*dir.to_string_lossy()).to_string()).collect::<Vec<_>>()
        };
        assert_eq!(find("re", None), ["Recipes", "Reports", "Readme.txt"]);
        assert_eq!(find("re", Some(&[])), ["Recipes", "Reports"]);
        assert_eq!(find("re", Some(&["md"])), ["Recipes", "Reports"]);
        assert_eq!(find("re", Some(&["md", "txt"])), ["Recipes", "Reports", "Readme.txt"]);
        assert_eq!(find("Reports", None), ["\\Reports"]);
        let new = find("New one", Some(&[]));
        assert!(new.len() == 1 && new[0].starts_with("Create ") && new[0].ends_with("New one"), "{new:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
