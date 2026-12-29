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
use super::openers::By;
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
    /// What Enter does, in a few words.
    does: &'static str,
    /// Folders that make no sense here, and so aren't suggested.
    skip: Vec<PathBuf>,
    /// The folder may be a new one.
    make: bool,
    then: Rc<dyn Fn(&mut App, PathBuf)>,
}

/// Endings in lower case. Empty when a folder is wanted.
type Ends = &'static [&'static str];
/// Any file will do.
pub const ANY: Ends = &["*"];
/// Programs, also by their names in the start menu.
const PROGRAMS: Ends = &["exe"];

fn ends_with(p: &Path, ends: Ends) -> bool {
    ends == ANY || p.extension().is_some_and(|e| ends.iter().any(|x| e.eq_ignore_ascii_case(x)))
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
    /// What someone went to with the arrow keys. It stays chosen while more comes in.
    chosen: Option<What>,
    /// How many files there are in all.
    total: usize,
    /// The search that is running, so that late answers to an earlier one are ignored.
    run: u32,
    stop: Arc<AtomicBool>,
    cancel: Cancel,
    waiting: bool,
    /// There is no index to search yet.
    blind: bool,
    /// Every setting, once something was typed.
    settings: Option<Vec<super::settings::Setting>>,
    /// When to ask the accounts.
    ask_at: Option<f64>,
    /// Enter was pressed before the answer was there.
    hurry: Option<Mods>,
    pub scroll: Scroll,
    pub area: Rect,
    born: f64,
}

impl Palette {
    pub(super) fn spoken_count(&self) -> Option<usize> {
        (!self.waiting && self.ask_at.is_none() && !self.field.text.is_empty()).then_some(self.total.max(self.rows.len()))
    }
    pub(super) fn focus_result(&mut self, i: usize) {
        if let Some(row) = self.rows.get(i) {
            self.at = i;
            self.chosen = Some(row.what.clone());
        }
    }
}

/// The programs on this PC, once somebody searched.
#[derive(Default)]
pub struct Programs {
    /// (name, where Windows starts it from)
    list: Vec<(String, PathBuf)>,
    /// When they were asked for.
    since: Option<f64>,
    /// The answer isn't there yet.
    busy: bool,
}

#[derive(Clone)]
enum What {
    Run(Cmd),
    Script(usize),
    /// A page of the settings, and what to look for there.
    Setting(u8, String),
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

impl What {
    fn same(&self, other: &What) -> bool {
        match (self, other) {
            (What::Folder(a) | What::File(a) | What::Make(a), What::Folder(b) | What::File(b) | What::Make(b)) => a == b,
            (What::Program(a), What::Program(b)) => a == b,
            (What::Run(a), What::Run(b)) => a == b,
            (What::Script(a), What::Script(b)) => a == b,
            (What::Setting(a, x), What::Setting(b, y)) => a == b && x == y,
            (What::Go(a), What::Go(b)) => a == b,
            (What::Tab(a), What::Tab(b)) | (What::Workspace(a), What::Workspace(b)) => a == b,
            (What::Remote(a, x), What::Remote(b, y)) => a == b && x.id == y.id,
            (What::All, What::All) => true,
            _ => false,
        }
    }
}

/// Orders the places to choose from: groups with a good match first, then the likeliest group.
/// Each folder is there only once.
fn in_order(mut rows: Vec<Row>, typed: bool) -> Vec<Row> {
    const GROUPS: [&str; 10] = ["Programs", "Go to", "Used last", "In this folder", "Nearby", "Open right now", "Places", "Folders you use a lot", "Folders", "New folder"];
    let rank = |r: &Row| GROUPS.iter().position(|g| *g == r.head).unwrap_or(GROUPS.len() - 2);
    let mut good = [!typed; GROUPS.len()];
    for r in rows.iter().filter(|r| r.score >= STRONG) {
        good[rank(r)] = true;
    }
    // Making a new one comes last, however well it fits.
    rows.sort_by_key(|r| (rank(r) == GROUPS.len() - 1, !good[rank(r)], rank(r)));
    let mut seen = gfx::FxSet::default();
    rows.retain(|r| match &r.what {
        What::Folder(f) => seen.insert(path_key(f)),
        _ => true,
    });
    rows
}

/// The first line of a note with one of these words, when all of them are somewhere in the note.
fn line_with(note: &str, typed: &[String]) -> Option<String> {
    let low = fmt::plain(note);
    if typed.is_empty() || typed.iter().any(|w| !fmt::has_word(&low, w)) {
        return None;
    }
    let line = note.lines().find(|l| typed.iter().any(|w| fmt::has_word(&fmt::plain(l), w)))?;
    let line = line.trim_start_matches(|c: char| c.is_whitespace() || "#-*>+".contains(c));
    Some(line.trim_start_matches("[ ]").trim_start_matches("[x]").trim().chars().take(160).collect())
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
    let low = fmt::plain(title);
    let mut original = None;
    let mut folded = None;
    let mut marks = Vec::new();
    let mut score = 0;
    for w in typed {
        let (low, map) = if !low.is_ascii() && !low.contains(w.as_str()) {
            let (text, offsets) = folded.get_or_insert_with(|| index::query::mapped(title, true));
            (text.as_str(), Some(offsets))
        } else {
            (low.as_str(), None)
        };
        let start = low.match_indices(w.as_str()).map(|m| m.0).find(|&i| !low[..i].chars().next_back().is_some_and(char::is_alphanumeric));
        let whole = start.is_some_and(|i| !low[i + w.len()..].chars().next().is_some_and(char::is_alphanumeric));
        let points = match (start, low.find(w.as_str())) {
            (Some(0), _) => 12,
            (Some(_), _) if whole => 11,
            (Some(_), _) => 9,
            _ if more.split_whitespace().any(|m| m.starts_with(w.as_str())
                || !m.is_ascii() && index::query::without_accents(m).starts_with(w.as_str())) => 6,
            (_, Some(_)) if w.chars().count() >= 3 => 3,
            // "nf" for "New folder".
            _ if typed.len() == 1 && (2..=4).contains(&w.len()) && low.split_whitespace().filter_map(|t| t.chars().next()).collect::<String>().starts_with(w.as_str()) => 8,
            _ => return None,
        };
        score += points;
        if let Some(i) = start.or(low.find(w.as_str()).filter(|_| points == 3)) {
            let end = i + w.len();
            if title.is_ascii() {
                marks.push((i, end));
            } else {
                let offsets = map.unwrap_or_else(|| original.get_or_insert_with(|| index::query::mapped(title, false).1));
                if let (Some(a), Some(b)) = (offsets.get(i), offsets.get(end - 1)) {
                    marks.push((a.0, b.1));
                }
            }
        }
    }
    marks.sort_unstable();
    // Of two names that match equally well, the shorter one is meant more often.
    let part = score * 4 / typed.len().max(1) as i32 - (title.chars().count() as i32 / 6).min(8);
    Some((part + if typed.join(" ") == low { 20 } else { 0 }, marks))
}

/// Whether a folder is another one or somewhere in it. The one on screen only counts itself, since
/// moving things from there to a folder in it is common.
fn same_or_below(p: &Path, other: &Path, here: Option<&Path>) -> bool {
    let mut parts = p.components();
    if !other.components().all(|c| parts.next().is_some_and(|a| a.as_os_str().eq_ignore_ascii_case(c.as_os_str()))) {
        return false;
    }
    parts.next().is_none() || here != Some(other)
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
    make: bool,
    /// Where a new folder would go, and the folders to leave out.
    here: Option<PathBuf>,
    skip: Vec<PathBuf>,
    /// Files with a note that has the words in it, and the line they are in.
    notes: Vec<(PathBuf, String)>,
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
        if self.picking.is_some_and(|e| e.is_empty()) {
            self.nearby(&mut got);
        }
        self.known(&mut got);
        for (path, line) in &self.notes {
            if let Ok(m) = list::stat(path) {
                let mut r = file_row(list::real_name(path), super::search::is_folder(m.attrs), m.modified, "Notes");
                r.note.clone_from(line);
                got.rows.push(r);
            }
        }
        if self.make {
            // Where things go may not exist yet.
            if let Some(to) = self.here.as_ref().map(|h| h.join(&self.text)).filter(|to| fileops::name_problem(&self.text).is_none() && list::stat(to).is_err()) {
                let mut r = Row::new(What::Make(to), format!("New folder \u{201c}{}\u{201d}", self.text), glyph::NEW_FOLDER, "New folder");
                r.keys = self.here.as_ref().map(|h| format!("in {}", name_of(h))).unwrap_or_default();
                got.rows.push(r);
            }
        }
        got
    }

    /// Folders in the one on screen, and next to it. Things go there most of the time, and nobody
    /// has to wait until all of the PC is listed.
    fn nearby(&self, got: &mut Got) {
        let Some(here) = &self.here else { return };
        let typed: Vec<String> = fmt::plain(&self.text).split_whitespace().map(String::from).collect();
        let mut rows = Vec::new();
        for dir in [Some(here.as_path()), here.parent().filter(|_| !typed.is_empty())].into_iter().flatten() {
            let l = list::read(dir, &mut |_| !self.stop.load(Ordering::Relaxed)).unwrap_or_default();
            for i in (0..l.len()).filter(|&i| l.entries[i].is_dir() && !l.entries[i].is_hidden()) {
                let path = l.path(i);
                if self.skipped(&path) {
                    continue;
                }
                let Some((score, marks)) = fit(&l.name(i), "", &typed) else { continue };
                let mut r = file_row(path, true, l.entries[i].modified, if typed.is_empty() { "In this folder" } else { "Nearby" });
                (r.score, r.marks) = (score, marks);
                rows.push(r);
            }
        }
        rows.sort_by_cached_key(|r| (if typed.is_empty() { 0 } else { -r.score }, r.title.to_lowercase()));
        rows.truncate(if typed.is_empty() { 6 } else { 8 });
        got.rows.append(&mut rows);
    }

    /// Whether a folder is one of those that make no sense.
    fn skipped(&self, p: &Path) -> bool {
        self.skip.iter().any(|s| same_or_below(p, s, self.here.as_deref()))
    }

    /// What the index knows by this name.
    fn known(&self, got: &mut Got) {
        let filter = match self.picking {
            Some(ends) if !ends.is_empty() && ends != ANY => format!("ext:{} ", ends.join(",")),
            _ => CHIPS.iter().find(|c| c.0 == self.only).map_or("", |c| c.2).to_string(),
        };
        let q = super::parse_query(&format!("{filter}{}", self.text));
        if q.words.is_empty() && q.exts.is_empty() && q.path.is_empty() && q.text.is_none() && self.text.trim().is_empty() {
            return;
        }
        if let Some(t) = &q.text {
            let mut r = Row::new(What::All, format!("Look inside files for \u{201c}{t}\u{201d}"), glyph::SEARCH, "Files");
            r.score = 99;
            got.rows.push(r);
            return;
        }
        let ix = self.index.get();
        if ix.is_empty() {
            got.blind = true;
            return;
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
            if low.contains("\\microsoft\\windows\\recent\\") || self.skipped(&i.path) {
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
        got.rows.append(&mut programs);
        got.rows.append(&mut files);
    }

    /// Whether something can be chosen, or leads to what can be.
    fn wanted(&self, p: &Path, dir: bool) -> bool {
        !self.skipped(p) && self.picking.is_none_or(|e| dir || ends_with(p, e))
    }

    /// Before anything is typed: what was opened last, and where someone goes the most.
    fn habits(&self, got: &mut Got) {
        if self.picking.is_some_and(|e| e.is_empty()) {
            self.nearby(got);
        }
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
            let folders = often.into_iter().take(most * 2).filter(|v| Path::new(v.0).is_dir()).map(|v| list::real_name(Path::new(v.0)));
            got.rows.extend(folders.filter(|f| !self.skipped(f)).take(most).map(|f| file_row(f, true, 0, "Folders you use a lot")));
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
        below.truncate(if self.picking.is_some() { 400 } else { MOST });
        got.rows.append(&mut below);
        let new = there.is_none() && self.make && !self.skipped(p) && dir.is_dir();
        if new && p.file_name().is_some_and(|n| fileops::name_problem(&n.to_string_lossy()).is_none()) {
            got.rows.push(Row::new(What::Make(p.to_path_buf()), format!("Create {text}"), glyph::NEW_FOLDER, "New folder"));
        }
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
        self.show_palette(Some(Pick { title: title.into(), glyph, ends: &[], does: "Choose this folder", skip: Vec::new(), make: true, then: Rc::new(then) }));
    }
    /// The same, for a folder that has to be there already.
    pub fn pick_old_folder(&mut self, title: impl Into<String>, glyph: char, then: impl Fn(&mut App, PathBuf) + 'static) {
        self.pick_folder(title, glyph, then);
        if let Some(k) = self.palette.as_mut().and_then(|p| p.pick.as_mut()) {
            k.make = false;
        }
    }
    /// Lets the person choose a file with one of these endings, or [`ANY`].
    pub fn pick_file(&mut self, title: impl Into<String>, glyph: char, ends: Ends, then: impl Fn(&mut App, PathBuf) + 'static) {
        self.show_palette(Some(Pick { title: title.into(), glyph, ends, does: "Choose this file", skip: Vec::new(), make: false, then: Rc::new(then) }));
    }

    /// Lets the person choose a program. Hands over its name in the start menu, when it has one,
    /// and what Windows starts it by.
    pub fn pick_program(&mut self, title: impl Into<String>, then: impl Fn(&mut App, Option<String>, String) + 'static) {
        self.pick_file(title, glyph::APPS, PROGRAMS, move |app, p| {
            let name = app.programs.list.iter().find(|q| q.1 == p).map(|q| q.0.clone());
            then(app, name, p.to_string_lossy().into_owned());
        });
        if let Some(k) = self.palette.as_mut().and_then(|p| p.pick.as_mut()) {
            k.does = "Use this program";
        }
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
            chosen: None,
            total: 0,
            run: 0,
            stop: Default::default(),
            cancel: Default::default(),
            waiting: false,
            blind: false,
            settings: None,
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
    pub fn list_programs(&mut self) {
        let now = self.ui.now;
        if self.programs.since.is_some_and(|t| now - t < 900.0) {
            return;
        }
        (self.programs.since, self.programs.busy) = (Some(now), true);
        self.ask(Role::Shell, Ask::Programs, |app, tell, _| {
            app.programs.busy = false;
            match tell {
                Tell::Handlers(all) => app.programs.list = all.into_iter().map(|h| (h.name, h.id.into())).collect(),
                _ => app.programs.since = None,
            }
            app.palette_again();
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
        let files = self.chosen_on_disk();
        self.send(Inner::of(self.here()), files, moving);
    }

    /// The same for files that don't have to be on screen.
    pub fn send_files(&mut self, files: Vec<PathBuf>, moving: bool) {
        self.send(None, files, moving);
    }

    fn send(&mut self, inner: Option<Inner>, files: Vec<PathBuf>, moving: bool) {
        let ch = if moving { glyph::MOVE } else { glyph::COPY };
        let verb = if moving { "Move" } else { "Copy" };
        let does = if moving { "Move here" } else { "Copy here" };
        let noted = |app: &mut App, to: &Path| {
            app.cfg.sent_to(to);
            app.save_at = Some(app.ui.now + 2.0);
        };
        let (title, skip, then): (String, Vec<PathBuf>, Rc<dyn Fn(&mut App, PathBuf)>) = match inner {
            Some(inner) => (
                inner.what(),
                Vec::new(),
                Rc::new(move |app, to| {
                    noted(app, &to);
                    app.bring_out(inner.clone(), to, moving);
                }),
            ),
            None => {
                if files.is_empty() {
                    return self.toast(ch, "Select some files first");
                }
                // Not where they are already, and not into themselves.
                let mut skip = files.clone();
                skip.extend(files[0].parent().filter(|d| files.iter().all(|f| f.parent() == Some(d))).map(Path::to_path_buf));
                (
                    things(&files),
                    skip,
                    Rc::new(move |app, to| {
                        if moving && files.iter().all(|f| f.parent() == Some(&to)) {
                            return app.toast(glyph::MOVE, "That is where they are already");
                        }
                        noted(app, &to);
                        app.transfer(files.clone(), to, moving);
                    }),
                )
            }
        };
        self.show_palette(Some(Pick { title: format!("{verb} {title} to\u{2026}"), glyph: ch, ends: &[], does, skip, make: true, then }));
    }

    /// Shows what is in the folder of a row, without choosing it.
    pub fn palette_into(&mut self, i: usize) {
        let Some(p) = self.palette.as_mut().filter(|p| p.pick.is_some()) else { return };
        if let Some(What::Folder(f)) = p.rows.get(i).map(|r| &r.what) {
            let text = format!("{}\\", f.to_string_lossy().trim_end_matches('\\'));
            p.field.set(&text);
            self.palette_changed();
        }
    }

    /// Shows what is in the folder above the one that is looked at.
    pub fn palette_up(&mut self) {
        let here = self.here().place.folder().map(Path::to_path_buf);
        let Some(p) = self.palette.as_mut().filter(|p| p.pick.is_some()) else { return };
        let text = p.field.text.trim();
        let at = if is_path(text) { Place::typed(text, here.as_deref()).and_then(|t| t.folder().map(Path::to_path_buf)) } else { here };
        let to = match at.as_deref().and_then(Path::parent) {
            Some(up) => format!("{}\\", up.to_string_lossy().trim_end_matches('\\')),
            // Above a drive is the list of all of them.
            None => String::new(),
        };
        p.field.set(&to);
        self.palette_changed();
    }

    /// Something else was typed, or another kind chosen.
    pub fn palette_changed(&mut self) {
        let near = self.nearby();
        let here = self.here().place.folder().map(Path::to_path_buf);
        let (now, recent, visits) = (self.ui.now, self.cfg.recent.clone(), self.cfg.visits.clone());
        let ask = !self.cfg.accounts.is_empty();
        let index = self.index.open.clone();
        let programs = !self.programs.list.is_empty();
        let run = self.id();
        let Some(p) = &mut self.palette else { return };
        p.stop.store(true, Ordering::Relaxed);
        p.cancel.cancel();
        (p.stop, p.cancel) = Default::default();
        p.run = run;
        p.near = near;
        p.hurry = None;
        p.clouds.clear();
        p.at = 0;
        p.chosen = None;
        p.scroll.jump(0.0);
        let text = p.field.text.trim().to_string();
        let commands = p.only == Only::Commands || text.starts_with('>');
        p.ask_at = (ask && !commands && p.pick.is_none() && matches!(p.only, Only::All | Only::Files) && text.chars().count() >= 3).then_some(now + 0.4);
        // Until there is something new, what was found for the letters before stays on screen.
        if commands {
            p.far.clear();
            (p.total, p.blind, p.waiting) = (0, false, false);
            return self.merge();
        }
        let typed = if is_path(&text) { Place::typed(&text, here.as_deref()) } else { None };
        let typed = typed.and_then(|t| if let Place::Folder(f) = t { Some(f) } else { None });
        let skip = p.pick.as_ref().map(|p| p.skip.clone()).unwrap_or_default();
        let words: Vec<String> = fmt::plain(&text).split_whitespace().map(String::from).collect();
        let noted = p.pick.is_none() && matches!(p.only, Only::All | Only::Files) && text.chars().count() >= 3;
        let notes = self.cfg.notes.iter().filter(|_| noted).filter_map(|(p, t)| Some((p.into(), line_with(t, &words)?))).take(3).collect();
        let look = Look { text, notes, only: p.only, typed, recent, visits, picking: p.pick.as_ref().map(|p| p.ends), make: p.pick.as_ref().is_some_and(|p| p.make), here, skip, programs, index, stop: p.stop.clone() };
        p.waiting = true;
        self.merge();
        self.work.run(
            move || look.find(),
            move |app, got| {
                let Some(p) = app.palette.as_mut().filter(|p| p.run == run) else { return };
                (p.far, p.total, p.blind, p.waiting) = (got.rows, got.total, got.blind, false);
                app.merge();
                // Nothing opens in place of a row that was chosen and is gone now.
                let still = |p: &Palette| p.chosen.as_ref().is_none_or(|c| p.rows.iter().any(|r| r.what.same(c)));
                if let Some(m) = app.palette.as_mut().and_then(|p| p.hurry.take().filter(|_| still(p))) {
                    app.palette_enter(m);
                }
            },
        );
    }

    /// The index was brought up to date, so the results may be out of date.
    pub fn palette_again(&mut self) {
        let Some((at, chosen)) = self.palette.as_mut().map(|p| (p.scroll.to, p.chosen.take())) else { return };
        self.palette_changed();
        if let Some(p) = &mut self.palette {
            p.chosen = chosen;
            p.scroll.jump(at);
        }
        self.merge();
    }

    /// Puts the groups in order.
    fn merge(&mut self) {
        let Some(p) = &mut self.palette else { return };
        if p.pick.is_some() {
            p.rows = in_order(p.near.iter().chain(&p.far).cloned().collect(), !p.field.text.trim().is_empty());
            p.at = p.chosen.as_ref().and_then(|c| p.rows.iter().position(|r| r.what.same(c))).unwrap_or(0);
            return;
        }
        // What is chosen stays chosen while more comes in below it.
        let near = p.near.first().map_or(i32::MIN, |r| r.score);
        // A place in the sidebar is a folder that the index knows as well.
        let folder = |r: &Row| if let What::Folder(f) = &r.what { Some(path_key(f)) } else { None };
        let known: gfx::FxSet<String> = p.near.iter().filter_map(folder).collect();
        let far: Vec<Row> = p.far.iter().filter(|r| !folder(r).is_some_and(|f| known.contains(&f))).cloned().collect();
        let mut rows: Vec<Row> = Vec::with_capacity(p.near.len() + far.len() + 1);
        let (notes, far): (Vec<Row>, Vec<Row>) = far.into_iter().partition(|r| r.head == "Notes");
        let programs = far.iter().take_while(|r| r.head == "Programs").count();
        let (first, rest) = far.split_at(programs);
        if p.field.text.trim().is_empty() && p.pick.is_none() {
            rows.extend(far.iter().chain(&p.near).cloned());
        } else if near >= STRONG || far.is_empty() {
            rows.extend(p.near.iter().cloned());
            rows.extend(notes);
            rows.extend(far.iter().cloned());
        } else {
            rows.extend(first.iter().cloned());
            // Weaker matches come after the first few files.
            let few = rest.len().min(5);
            rows.extend(rest[..few].iter().cloned());
            rows.extend(notes);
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
        p.at = p.chosen.as_ref().and_then(|c| p.rows.iter().position(|r| r.what.same(c))).unwrap_or(0);
    }

    /// Commands and places that match, the best group first.
    fn nearby(&mut self) -> Vec<Row> {
        self.refresh_side();
        if self.palette.as_ref().is_some_and(|p| p.settings.is_none() && p.pick.is_none() && !p.field.text.trim().is_empty()) {
            let all = self.list_settings();
            if let Some(p) = &mut self.palette {
                p.settings = Some(all);
            }
        }
        let Some(p) = &self.palette else { return Vec::new() };
        let text = fmt::plain(p.field.text.trim());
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

        // A path is looked up on the disk.
        let path = p.pick.is_some() && is_path(&text);
        if p.pick.as_ref().is_some_and(|k| k.ends == PROGRAMS) {
            let all = self.programs.list.iter().filter(|_| !path).map(|(name, id)| Row::new(What::Program(id.clone()), name.clone(), glyph::APPS, "Programs"));
            let mut rows: Vec<Row> = all.filter_map(|r| good(r, "")).collect();
            rows.sort_by_cached_key(|r| (if typed.is_empty() { 0 } else { -r.score }, r.title.to_lowercase()));
            rows.dedup_by(|a, b| a.title == b.title);
            return rows;
        }

        let mut places: Vec<Row> = Vec::new();
        if !commands && !path && (p.pick.is_some() || matches!(p.only, Only::All | Only::Folders)) {
            if p.pick.as_ref().is_some_and(|k| k.ends.is_empty()) {
                for f in &self.cfg.sent {
                    let place = Place::Folder(f.clone());
                    let mut r = Row::new(What::Folder(f.clone()), self.names().title(&place), self.names().glyph(&place), "Used last");
                    r.note = f.to_string_lossy().into_owned();
                    places.extend(good(r, ""));
                }
            }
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
                r.note = s.tip.clone();
                let more = if s.title == "Recycle Bin" { "trash deleted".into() } else { fmt::plain(&s.tip) };
                places.extend(good(r, &more));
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
            let here = self.here().place.folder();
            let skip = p.pick.as_ref().map(|k| &k.skip[..]).unwrap_or_default();
            let rank = |r: &Row| ["GitHub", "Used last", "Open right now"].iter().position(|h| *h == r.head).unwrap_or(3);
            if p.pick.is_some() {
                places.sort_by_key(|r| (rank(r), -r.score));
            }
            let mut seen = gfx::FxSet::default();
            places.retain(|r| match &r.what {
                What::Folder(f) => !skip.iter().any(|s| same_or_below(f, s, here)) && seen.insert(path_key(f)),
                _ => true,
            });
            match is_path(&text).then(|| Place::typed(&p.field.text, None)).flatten() {
                Some(Place::Cloud { account, trail }) => {
                    let mut r = Row::new(What::Go(Place::Cloud { account, trail: trail.clone() }), trail.last().map_or(text.clone(), |s| s.name.clone()), glyph::CODE, "GitHub");
                    (r.score, r.keys) = (99, "Browse without downloading".into());
                    places.push(r);
                }
                Some(to @ Place::Net(_)) if p.pick.is_none() => {
                    let mut r = Row::new(What::Go(to.clone()), self.names().title(&to), glyph::NETWORK, "Go to");
                    (r.score, r.keys) = (99, "Show what it shares".into());
                    places.push(r);
                }
                _ => {}
            }
        }
        if p.pick.is_none() {
            places.sort_by_key(|r| -r.score);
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
                let why = self.missing(c);
                let usable = why.is_none();
                if !usable && !commands {
                    continue;
                }
                let mut r = Row::new(What::Run(c), c.title(), c.icon(), "Commands");
                r.keys = why.map_or_else(|| self.keys.label(c), |w| w.split(". ").next().unwrap_or_default().into());
                orders.extend(good(r, c.words()));
            }
            for (i, script) in self.cfg.scripts.iter().enumerate() {
                orders.extend(good(Row::new(What::Script(i), script.name.clone(), glyph::CODE, "Scripts"), "script"));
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

        let mut settings: Vec<Row> = Vec::new();
        if p.pick.is_none() && !typed.is_empty() && !text.contains(':') && matches!(p.only, Only::All | Only::Commands) {
            for s in p.settings.iter().flatten() {
                let mut r = Row::new(What::Setting(s.page, s.find.clone()), s.title.clone(), s.glyph, "Settings");
                r.keys = s.part.into();
                settings.extend(good(r, &s.words));
            }
            settings.sort_by_key(|r| -r.score);
            if !commands {
                // Among everything else, only those that are called like that.
                settings.retain(|r| !r.marks.is_empty());
                settings.truncate(3);
            }
        }

        // The app's own commands go first when something else has the same name.
        let mut groups = [orders, places, settings, programs];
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
                        let mut r = Row::new(What::Remote(a.id.clone(), Box::new(i.clone())), i.name.clone(), service_glyph(a.service), a.title());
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
        // Files must never go to a folder that only matched what was typed a moment ago.
        if p.waiting && (p.pick.is_some() || p.rows.get(p.at).is_none_or(|r| r.score < STRONG)) {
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
                What::File(f) | What::Folder(f) | What::Program(f) => {
                    self.close_palette();
                    then(self, f);
                }
                What::Make(f) => {
                    self.close_palette();
                    let id = self.id();
                    self.after.insert(id, Rc::new(move |app, mut paths, _| {
                        if let Some(path) = paths.pop() { then(app, path); }
                    }));
                    self.work.run(
                        move || std::fs::create_dir_all(&f).map(|_| f),
                        move |app, made| {
                            let then = app.after.remove(&id);
                            match made {
                                Ok(f) => if let Some(then) = then { then(app, vec![f], true); },
                                Err(e) => app.warn(fileops::Error::from(e).to_string()),
                            }
                        },
                    );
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
            What::Run(c) => self.run(c),
            What::Script(i) => self.run_saved_script(i),
            What::Setting(n, find) => {
                self.open_settings(n);
                self.form.set("find", &find);
                // Straight to where it can be changed.
                self.form.land = !find.is_empty();
            }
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
            What::File(f) if self.opener(&f) == By::Sift => to(self, Place::Archive { file: f, inner: String::new() }),
            What::File(f) => self.open_paths(vec![f]),
            What::Remote(account, item) if item.is_dir => {
                let trail = vec![super::place::Step { id: item.id.clone(), name: item.name.clone() }];
                to(self, Place::Cloud { account, trail });
            }
            What::Remote(account, item) => self.open_inner(Inner::Cloud { account, items: vec![*item] }),
            What::Make(_) | What::All => {}
        }
    }

    /// What can be done with a result, at the mouse or below the result.
    pub fn palette_menu(&mut self, i: usize, mouse: bool) {
        let Some(p) = &mut self.palette else { return };
        if p.pick.is_some() || i >= p.rows.len() {
            return;
        }
        p.at = i;
        p.chosen = Some(p.rows[i].what.clone());
        // More results can move the row while the menu is open.
        let target = p.rows[i].what.clone();
        let locate = move |app: &App| {
            let p = app.palette.as_ref().filter(|p| p.pick.is_none())?;
            p.rows.iter().position(|r| std::mem::discriminant(&r.what) == std::mem::discriminant(&target) && r.what.same(&target))
        };
        let with = |m: Mods| {
            let locate = locate.clone();
            move |app: &mut App| if let Some(at) = locate(app) { app.palette_open(at, m); }
        };
        let none = Mods::default();
        let mut items = vec![Item::new("Open", glyph::OPEN, with(none)).keys("Enter")];
        if let What::Program(_) = &p.rows[i].what {
            items.push(Item::new("Run as administrator", glyph::SHIELD, with(Mods { ctrl: true, shift: true, ..none })).keys("Ctrl+Shift+Enter"));
        }
        let does = |c: Cmd| {
            let locate = locate.clone();
            move |app: &mut App| if let Some(at) = locate(app) { app.palette_run(at, c); }
        };
        if let What::File(f) | What::Folder(f) = &p.rows[i].what {
            items.push(Item::new("Show in its folder", glyph::FOLDER, with(Mods { ctrl: true, ..none })).keys("Ctrl+Enter"));
            if matches!(p.rows[i].what, What::Folder(_)) {
                items.push(Item::new("Open in new tab", glyph::NEW_WINDOW, with(Mods { shift: true, ..none })).keys("Shift+Enter"));
            }
            let drive = f.parent().is_none();
            for c in [Cmd::Cut, Cmd::Copy, Cmd::MoveTo, Cmd::CopyTo, Cmd::CopyPath] {
                if !drive || c == Cmd::CopyPath {
                    let item = Item::new(c.title(), c.icon(), does(c)).keys(self.keys.label(c));
                    items.push(if c == Cmd::Cut || drive { item.line() } else { item });
                }
            }
        } else if let What::Remote(..) = &p.rows[i].what {
            for c in [Cmd::Copy, Cmd::CopyTo] {
                let item = Item::new(c.title(), c.icon(), does(c)).keys(self.keys.label(c));
                items.push(if c == Cmd::Copy { item.line() } else { item });
            }
        }
        if mouse {
            return self.menu_at_mouse(items);
        }
        let r = self.ui.rect_of(Wid::PaletteRow(i as u16)).unwrap_or_default();
        self.open_menu(items, Rect::new(r.x + 40.0, r.y, 0.0, r.h), Wid::None);
        self.pick_first_item();
    }

    /// Does something with a result other than opening it.
    fn palette_run(&mut self, i: usize, c: Cmd) {
        let Some(what) = self.palette.as_ref().and_then(|p| p.rows.get(i)).map(|r| r.what.clone()) else { return };
        let moving = c == Cmd::MoveTo;
        match (what, c) {
            (What::File(f) | What::Folder(f), Cmd::CopyPath) => {
                self.close_palette();
                self.copy_said(&f.to_string_lossy(), "the path");
            }
            (What::File(f) | What::Folder(f), Cmd::Copy | Cmd::Cut) => {
                self.close_palette();
                let name = name_of(&f);
                self.take(vec![f], c == Cmd::Cut);
                let done = if c == Cmd::Cut { "Cut" } else { "Copied" };
                self.toast(c.icon(), format!("{done} \u{201c}{name}\u{201d}. Paste it in any folder."));
            }
            (What::File(f) | What::Folder(f), Cmd::MoveTo | Cmd::CopyTo) => self.send(None, vec![f], moving),
            (What::Remote(account, item), Cmd::Copy) => {
                self.close_palette();
                self.take_inner(Inner::Cloud { account, items: vec![*item.clone()] }, vec![item.name], false);
            }
            (What::Remote(account, item), Cmd::CopyTo) => self.send(Some(Inner::Cloud { account, items: vec![*item] }), Vec::new(), false),
            _ => {}
        }
    }

    /// Returns whether the key was used. Everything else goes to the text.
    pub fn palette_key(&mut self, k: Key) -> bool {
        // The usual shortcuts work on the result that is chosen, unless they are for the text.
        let c = self.keys.find(k).filter(|c| matches!(c, Cmd::Copy | Cmd::Cut | Cmd::CopyPath | Cmd::MoveTo | Cmd::CopyTo));
        if let (Some(c), Some(p)) = (c, &self.palette) {
            if p.pick.is_none() && p.field.selected().is_empty() && matches!(p.rows.get(p.at).map(|r| &r.what), Some(What::File(_) | What::Folder(_) | What::Remote(..))) {
                let at = p.at;
                self.palette_run(at, c);
                return true;
            }
        }
        let Some(p) = &mut self.palette else { return false };
        let n = p.rows.len();
        let page = 8;
        match k.code {
            0x1b => self.close_palette(),
            0x0d => self.palette_enter(Mods { ctrl: k.ctrl, shift: k.shift, alt: k.alt }),
            0x09 if p.pick.is_some() && k.shift => self.palette_up(),
            0x09 if p.pick.is_some() => {
                let at = p.at;
                self.palette_into(at);
            }
            // At the end of the text there is nowhere else to go.
            0x27 if p.pick.is_some() && !k.shift && !k.ctrl && p.field.at_end() => {
                let at = p.at;
                self.palette_into(at);
            }
            0x09 => self.palette_only(k.shift),
            0x26 | 0x28 | 0x21 | 0x22 if n > 0 => {
                p.at = match k.code {
                    0x26 if p.at == 0 => n - 1,
                    0x26 => p.at - 1,
                    0x28 => (p.at + 1) % n,
                    0x21 => p.at.saturating_sub(page),
                    _ => (p.at + page).min(n - 1),
                };
                p.chosen = p.rows.get(p.at).map(|r| r.what.clone());
                let (y, h) = row_top(&p.rows, p.at);
                p.scroll.reveal(y, h, 8.0);
            }
            _ if self.keys.find(k) == Some(Cmd::Search) => self.close_palette(),
            _ if self.keys.find(k) == Some(Cmd::ContextMenu) => {
                let at = p.at;
                self.palette_menu(at, false);
            }
            _ => return false,
        }
        true
    }

    /// The next kind of result, or the one before it.
    pub(super) fn palette_only(&mut self, back: bool) {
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
            let widths = CHIPS.map(|(_, label, _)| ui.c.measure(label, small) + 22.0);
            let mut start = 0;
            if widths.iter().sum::<f32>() + 6.0 * (CHIPS.len() - 1) as f32 > row.w {
                let next = row.cut_right(28.0).cut_top(28.0);
                ui.icon_button(Wid::PaletteNext, next, glyph::RIGHT, 12.0, "Next filter (Tab)", true, false);
                let active = CHIPS.iter().position(|c| c.0 == p.only).unwrap_or(0);
                start = active;
                let mut room = row.w - widths[active];
                while start > 0 && room >= widths[start - 1] + 6.0 {
                    start -= 1;
                    room -= widths[start] + 6.0;
                }
            }
            for (i, (only, label, _)) in CHIPS.iter().enumerate().skip(start) {
                if widths[i] > row.w && i != start {
                    break;
                }
                let c = row.cut_left(widths[i]).cut_top(28.0);
                row.cut_left(6.0);
                let id = Wid::PaletteChip(i as u8);
                ui.hit(id, c);
                let on = *only == p.only;
                ui.describe(id, |n| { n.name = label.to_string(); n.selected = Some(on); });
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
            let hint = match p.pick.as_ref().map(|k| k.ends) {
                Some(PROGRAMS) => "Type part of the program\u{2019}s name, or the path of any other program.",
                Some([_, ..]) => "Type part of the file\u{2019}s name, or a path.",
                _ => "Type part of a folder\u{2019}s name to find it anywhere on this PC, or the name of a new one.",
            };
            let up = row.cut_right(28.0);
            ui.icon_button(Wid::PaletteUp, Rect::new(up.x, up.y - 2.0, 28.0, 28.0), glyph::UP, 14.0, "One folder up (Shift+Tab)", true, false);
            let text = p.pick.as_ref().filter(|_| !p.field.text.is_empty()).map_or(hint, |k| &k.title);
            ui.small(text, Rect::new(row.x + 2.0, row.y, row.w, 24.0), if text == hint { c3 } else { c2 });
        }
        ui.c.line_h(r.x, b.y, r.w, line);

        let foot = b.cut_bottom(foot);
        p.area = b;
        p.scroll.step(ui, rows, b.h);
        ui.c.push_clip(b);
        if p.rows.is_empty() {
            let programs = p.pick.as_ref().is_some_and(|k| k.ends == PROGRAMS);
            let (title, text) = if programs && self.programs.busy && !is_path(&p.field.text) {
                ("Looking for your programs\u{2026}", String::new())
            } else if p.waiting {
                ("", String::new())
            } else if let Some(why) = self.index.problem.as_ref().filter(|_| p.blind && !self.index.is_busy()) {
                ("Your files couldn\u{2019}t be listed", why.clone())
            } else if p.blind {
                ("Your files aren\u{2019}t listed yet", if self.index.seen > 0 { super::search::progress(self.index.seen) } else { "This takes about a minute the first time.".into() })
            } else {
                match (p.field.text.trim().is_empty(), p.only) {
                    (true, _) if programs => ("No programs found", "Paste the path of one instead.".into()),
                    (true, Only::Files) => ("Nothing opened yet", "Files show up here once they were opened.".into()),
                    (true, _) => ("What are you looking for?", "Type part of its name.".into()),
                    // After a long break, everything has to be read again, and what is new isn't known before.
                    _ if self.index.is_busy() && self.index.seen > 0 => ("Nothing found so far", super::search::progress(self.index.seen)),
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
            (Some(k), Some(What::Folder(_))) if !k.ends.is_empty() => &[("Enter", "Look in here"), ("Shift+Tab", "One folder up"), ("Esc", "Cancel")],
            (Some(k), Some(What::Folder(_))) => &[("Enter", k.does), ("Tab", "Look inside"), ("Shift+Tab", "One folder up"), ("Esc", "Cancel")],
            (Some(k), Some(What::Make(_))) => &[("Enter", if k.does == "Move here" { "Make it and move" } else if k.does == "Copy here" { "Make it and copy" } else { "Make it" }), ("Esc", "Cancel")],
            (Some(k), _) => &[("Enter", k.does), ("Esc", "Cancel")],
            (None, Some(What::Program(_))) => &[("Enter", "Open"), ("Ctrl+Shift+Enter", "Run as administrator"), ("Alt+Enter", "All results"), ("Tab", "Filter")],
            (None, Some(What::File(_) | What::Folder(_))) => &[("Enter", "Open"), ("Ctrl+Enter", "Show in its folder"), ("Alt+Enter", "All results"), ("Tab", "Filter")],
            _ => &[("Enter", "Open"), ("Alt+Enter", "All results"), ("Tab", "Filter")],
        };
        let tiny = ui.f.tiny;
        let mut x = foot.x + 18.0;
        let mut end = foot.right() - 12.0;
        // Programs and commands are there right away. Whoever looks for a file should know why it isn't.
        if p.pick.is_none() && !p.rows.is_empty() && !p.field.text.trim().is_empty() && self.index.is_busy() && self.index.seen > 0 {
            let text = format!("Still listing your files: {}", fmt::count(self.index.seen));
            let w = ui.c.measure(&text, tiny).ceil() + 1.0;
            ui.c.text(&text, Rect::new(end - w - 6.0, foot.y, w, foot.h), tiny, Align::Left, link);
            end -= w + 24.0;
        }
        for (key, what) in hints {
            let kw = ui.c.measure(key, tiny);
            if x + kw + ui.c.measure(what, tiny) > end {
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
        ui.describe(id, |n| {
            n.name = row.title.clone();
            n.value = row.note.clone();
            n.help = row.keys.clone();
            n.role = access::Role::Item;
            n.selected = Some(p.at == i);
            n.place = Some((i as u32 + 1, p.rows.len() as u32));
        });
        if p.at == i { ui.spoken_focus(id); }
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
        if p.pick.is_some() && matches!(row.what, What::Folder(_)) {
            let into = Rect::new(b.right() - 22.0, r.cy() - 14.0, 28.0, 28.0);
            ui.icon_button(Wid::PaletteInto(i as u16), into, glyph::RIGHT, 12.0, "Look inside (Tab)", true, false);
            b.cut_right(28.0);
        }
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
            | Shrink
            | ToPdf
            | SplitPdf
            | ToGif
            | RotateLeft
            | RotateRight
            | KeepHere
            | FreeUp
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

    #[test]
    fn small_palette_follows_the_active_filter() {
        let mut s = crate::app::stage::Stage::new("palette-small", &[]);
        let a = &mut s.0;
        a.programs.since = Some(a.ui.now);
        a.open_palette();
        for (w, h, scale, zoom) in [(420, 300, 1., 1.), (525, 375, 1.25, 1.25)] {
            a.cfg.zoom = zoom;
            for (i, (only, _, _)) in CHIPS.iter().enumerate() {
                a.frame(w, h, scale, a.ui.now + 0.05);
                assert_eq!(a.palette.as_ref().unwrap().only, *only);
                assert!(a.ui.rect_of(Wid::PaletteChip(i as u8)).is_some(), "{only:?}");
                assert!(a.ui.rect_of(Wid::PaletteNext).is_some());
                if i == 0 {
                    assert!(a.ui.rect_of(Wid::PaletteChip((CHIPS.len() - 1) as u8)).is_none());
                }
                a.key(Key::parse("Tab").unwrap());
            }
            for (i, (only, _, _)) in CHIPS.iter().enumerate() {
                a.frame(w, h, scale, a.ui.now + 0.05);
                assert_eq!(a.palette.as_ref().unwrap().only, *only);
                assert!(a.ui.rect_of(Wid::PaletteChip(i as u8)).is_some(), "{only:?}");
                a.click(Wid::PaletteNext, Mods::default());
            }
        }
    }

    #[test]
    fn menu_after_reorder() {
        let mut s = super::super::stage::Stage::new("palette-menu", &["one", "two"]);
        let a = &mut s.0;
        a.programs.since = Some(a.ui.now);
        a.open_palette();
        a.palette.as_mut().unwrap().rows = ["one", "two"].map(|n| file_row(s.1.join(n), false, 0, "Files")).to_vec();
        a.palette_menu(0, true);
        a.palette.as_mut().unwrap().rows.swap(0, 1);
        a.menu_click(Wid::Menu(0, 4)); // Move to
        assert_eq!(a.palette.as_ref().unwrap().pick.as_ref().unwrap().skip[0], s.1.join("one"));
    }

    #[test]
    fn settings_by_name() {
        let mut s = crate::app::stage::Stage::new("palette-settings", &["a.txt"]);
        s.settle();
        s.frame();
        s.0.run(Cmd::Search);
        "dark mode".chars().for_each(|c| s.0.typed(c));
        s.settle();
        let find = |s: &crate::app::stage::Stage| s.0.palette.as_ref().unwrap().rows.iter().position(|r| r.head == "Settings");
        let i = find(&s).unwrap();
        let p = s.0.palette.as_mut().unwrap();
        assert_eq!((p.rows[i].title.as_str(), p.rows[i].keys.as_str()), ("Dark or light mode", "Appearance"));
        p.focus_result(i);
        s.keys("Enter");
        s.frame();
        assert_eq!((s.0.here().place.clone(), s.0.form.text("find")), (Place::Settings(1), "Dark or light mode".into()));
        // The keyboard is on it.
        s.frame();
        assert!(matches!(s.0.ui.focus, Wid::Act(_)) && s.0.ui.show_focus, "{:?}", s.0.ui.focus);
        // Every page is among them, and most rows have a name of their own.
        s.0.cfg.index_skip.push("C:\\Not a setting".into());
        let all = s.0.list_settings();
        assert!(all.iter().all(|s| !s.title.contains("Not a setting")));
        assert!(super::super::settings::PAGES.iter().all(|p| all.iter().any(|s| s.title == p.1 && s.find.is_empty())));
        assert!(all.len() > 60 && all.iter().all(|s| !s.title.is_empty()), "{}", all.len());
        // Listing them leaves the page that is open alone.
        assert_eq!(s.0.form.text("find"), "Dark or light mode");
        // A word that only a note has doesn't push files out of the way.
        s.0.run(Cmd::Search);
        "a.txt".chars().for_each(|c| s.0.typed(c));
        s.settle();
        assert_eq!(find(&s), None);
        // Among commands there are no files, so there are no results of a search either.
        s.0.palette.as_mut().unwrap().total = 7;
        s.0.palette.as_mut().unwrap().field.set(">nothing like that");
        s.0.palette_changed();
        assert!(s.0.palette.as_ref().unwrap().rows.is_empty());
    }

    #[test]
    fn skip_typed_destination() {
        let s = super::super::stage::Stage::new("palette-skip", &["source/inside/x"]);
        for name in ["source", "SOURCE/inside", "source/new"] {
            let p = s.1.join(name);
            let text = p.to_string_lossy().into_owned();
            let look = Look { text, only: Only::Folders, typed: Some(p), recent: Vec::new(), visits: Default::default(), make: true, picking: Some(&[]), here: Some(s.1.clone()), notes: Vec::new(), skip: vec![s.1.join("source")], programs: false, index: Default::default(), stop: Default::default() };
            assert!(look.find().rows.is_empty(), "{name}");
        }
    }

    #[test]
    fn highlight_boundaries() {
        assert_eq!(fit("Cafe\u{301}", "", &["cafe".into()]).unwrap().1, [(0, 6)]);
        assert!(score("Cafe", "", "cafe") > score("Café", "", "cafe"));
        assert!(score("Cafe", "", "café").is_none());
        assert!(score("Open", "résumé", "resume").is_some());
        let title = "İẞ";
        let (_, marks) = fit(title, "", &["i".into()]).unwrap();
        assert!(marks.iter().all(|&(a, b)| title.get(a..b).is_some()));
    }

    #[test]
    fn reopened_picker_rejects_old_results() {
        let mut s = super::super::stage::Stage::new("picker-test", &[]);
        s.0.programs.since = Some(s.0.ui.now);
        let a = &mut s.0;
        a.update_index();
        a.pick_folder("Choose", glyph::FOLDER, |_, _| {});
        let run = a.palette.as_ref().unwrap().run;
        a.close_palette();
        a.pick_folder("Again", glyph::FOLDER, |_, _| {});
        assert_ne!(a.palette.as_ref().unwrap().run, run);
    }

    #[test]
    fn programs_are_chosen_by_name() {
        let mut s = super::super::stage::Stage::new("picker-programs", &[]);
        let a = &mut s.0;
        a.programs.since = Some(a.ui.now);
        a.programs.list = [("Word", "x!w"), ("Paint", "shell:p"), ("Paint 3D", "x!3"), ("Paint", "shell:q")].map(|(n, id)| (n.to_string(), PathBuf::from(id))).to_vec();
        let got = Rc::new(std::cell::RefCell::new(None));
        let to = got.clone();
        a.pick_program("Open with", move |_, name, id| *to.borrow_mut() = Some((name, id)));
        let names = |a: &App| a.palette.as_ref().unwrap().rows.iter().filter(|r| r.head == "Programs").map(|r| r.title.clone()).collect::<Vec<_>>();
        assert_eq!(names(a), ["Paint", "Paint 3D", "Word"], "all of them, before anything is typed");
        a.palette.as_mut().unwrap().field.set("paint");
        a.palette_changed();
        assert_eq!(names(a), ["Paint", "Paint 3D"]);
        s.until(|a| !a.palette.as_ref().unwrap().waiting);
        s.0.palette_enter(Mods::default());
        assert_eq!(got.take(), Some((Some("Paint".to_string()), "shell:p".to_string())));
        assert!(s.0.palette.is_none());
        // One without a name in the start menu goes by its path.
        let exe = s.1.join("Mine.exe");
        std::fs::write(&exe, "x").unwrap();
        let to = got.clone();
        s.0.pick_program("Open with", move |_, name, id| *to.borrow_mut() = Some((name, id)));
        s.0.palette.as_mut().unwrap().field.set(&exe.to_string_lossy());
        s.0.palette_changed();
        s.until(|a| !a.palette.as_ref().unwrap().waiting);
        assert!(names(&s.0).is_empty());
        s.0.palette_enter(Mods::default());
        assert_eq!(got.take(), Some((None, exe.to_string_lossy().into_owned())));
    }

    #[test]
    fn picker_never_takes_another_folder() {
        let mut s = super::super::stage::Stage::new("picker-gone", &["old/a", "new/b"]);
        let (old, new) = (s.1.join("old"), s.1.join("new"));
        let got = Rc::new(std::cell::RefCell::new(Vec::new()));
        for choose in [true, false] {
            let a = &mut s.0;
            a.programs.since = Some(a.ui.now);
            let got = got.clone();
            a.pick_folder("Choose", glyph::FOLDER, move |_, p| got.borrow_mut().push(p));
            let p = a.palette.as_mut().unwrap();
            p.far.push(file_row(old.clone(), true, 0, "Folders"));
            p.field.set(&new.to_string_lossy());
            a.palette_changed();
            let p = a.palette.as_mut().unwrap();
            // The arrow keys were quicker than the results.
            p.chosen = choose.then(|| What::Folder(old.clone()));
            a.palette_enter(Mods::default());
            s.until(|a| a.palette.as_ref().is_none_or(|p| !p.waiting));
            assert_eq!(s.0.palette.is_some(), choose);
            s.0.close_palette();
        }
        assert_eq!(*got.borrow(), [new]);
    }

    #[test]
    fn new_folder_finishes_off_thread() {
        let mut s = super::super::stage::Stage::new("picker-make", &[]);
        let a = &mut s.0;
        a.programs.since = Some(a.ui.now);
        let done = Rc::new(std::cell::Cell::new(false));
        let flag = done.clone();
        a.pick_folder("Choose", glyph::FOLDER, move |_, p| flag.set(p.is_dir()));
        a.palette.as_mut().unwrap().rows = vec![Row::new(What::Make(s.1.join("new")), "new", glyph::FOLDER, "")];
        a.palette_open(0, Mods::default());
        assert!(!done.get());
        s.until(|_| done.get());
    }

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

    /// The one on the keyboard and the one in the texts.
    #[test]
    fn either_apostrophe_finds_the_other() {
        let mut s = crate::app::stage::Stage::new("palette-apostrophe", &["a.txt"]);
        s.0.here_mut().pick_all();
        for typed in [">what's using", ">what\u{2019}s using"] {
            s.0.run(Cmd::Search);
            typed.chars().for_each(|c| s.0.typed(c));
            assert!(s.0.palette.as_ref().unwrap().rows.iter().any(|r| r.title == Cmd::WhoUses.title()), "{typed}");
            s.0.close_palette();
        }
        // The rows in the settings are found the same way.
        s.0.form.seek = "isn't synced".into();
        assert!(!s.0.f_skip(&["OneDrive", "Also what isn\u{2019}t synced to this PC"]));
        assert!(s.0.f_skip(&["Google Drive", "Browse, search and copy files both ways"]));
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
    fn places_to_choose_are_in_a_useful_order() {
        let row = |name: &str, head: &str, score: i32| {
            let mut r = Row::new(What::Folder(PathBuf::from(format!("C:\\{name}"))), name, ' ', head);
            r.score = score;
            r
        };
        let names = |rows: Vec<Row>| rows.into_iter().map(|r| format!("{}: {}", r.head, r.title)).collect::<Vec<_>>();
        let rows = vec![row("Music", "Places", 0), row("Old", "Used last", 0), row("Sub", "In this folder", 0), row("Old", "Folders you use a lot", 0)];
        assert_eq!(names(in_order(rows, false)), ["Used last: Old", "In this folder: Sub", "Places: Music"]);
        // A weak match goes below a good one, and a new folder is never the first thing Enter does.
        let mut rows = vec![row("My old music", "Used last", 12), row("Music", "Places", 60), row("Sheet music", "Folders", 3)];
        rows.push(Row::new(What::Make("C:\\x\\Music".into()), "New folder", ' ', "New folder"));
        assert_eq!(names(in_order(rows, true)), ["Places: Music", "Used last: My old music", "Folders: Sheet music", "New folder: New folder"]);
    }

    #[test]
    fn folders_that_make_no_sense_are_left_out() {
        let (here, trip) = (Path::new("C:\\In"), Path::new("C:\\In\\Trip"));
        assert!(same_or_below(here, here, Some(here)), "where the files are already");
        assert!(!same_or_below(trip, here, Some(here)), "a folder in there is fine");
        assert!(same_or_below(&trip.join("Day 1"), trip, Some(here)), "but not one that is being moved");
        assert!(!same_or_below(Path::new("C:\\In\\Trip 2"), trip, Some(here)));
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
            let look = Look { text, only: Only::All, typed: Some(p), recent: Vec::new(), visits: Default::default(), make: picking.is_some_and(|e| e.is_empty()), picking, here: None, notes: Vec::new(), skip: Vec::new(), programs: false, index: Default::default(), stop: Default::default() };
            look.find().rows.into_iter().map(|r| r.title.trim_start_matches(&*dir.to_string_lossy()).to_string()).collect::<Vec<_>>()
        };
        assert_eq!(find("re", None), ["Recipes", "Reports", "Readme.txt"]);
        let some = find("re", Some(&[]));
        assert_eq!(some[..2], ["Recipes", "Reports"]);
        assert!(some.len() == 3 && some[2].starts_with("Create ") && some[2].ends_with("\\re"), "it may be a new one too: {some:?}");
        assert_eq!(find("re", Some(&["md"])), ["Recipes", "Reports"]);
        assert_eq!(find("re", Some(&["md", "txt"])), ["Recipes", "Reports", "Readme.txt"]);
        assert_eq!(find("Reports", None), ["\\Reports"]);
        let new = find("New one", Some(&[]));
        assert!(new.len() == 1 && new[0].starts_with("Create ") && new[0].ends_with("New one"), "{new:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
