//! Tidying up a folder: its files go into folders of their own, by type, by date, or by rules that
//! somebody made for it. All of it is shown first, and undo takes all of it back.
//!
//! The `tidy` crate says what goes where and never touches a file. The same rules can work by
//! themselves, which is what `keeper` is for.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gfx::{Align, Rect};
use tidy::{File, Rule, Test, KINDS};

use super::dialog::Dialog;
use super::form::{End, Line, Press};
use super::jobs::name_of;
use super::menu::Item;
use super::ops::Pairs;
use super::place::Place;
use super::run::path_key;
use super::undo::Change;
use super::{App, Focus};
use crate::config::Tidied;
use crate::helper::Ask;
use crate::sys::kind::{self, Kind};
use crate::sys::list::{self, Entry, Listing, HIDDEN, SYSTEM};
use crate::sys::{fmt, sort};
use crate::ui::{glyph, Button, Cursor, Wid};

const INTO: &str = "tidy_into";
const DAYS: &str = "tidy_days";
const TOKENS: &str = "Put in the type, a date\u{2026}";

const ROW: f32 = 30.0;
const HEAD: f32 = 34.0;
/// With more files than this, only the folders are shown at first.
const FEW: usize = 24;

/// Ways to sort that are good as they are: a name, and the folders it makes.
const WAYS: [(&str, &str); 7] = [
    ("By type", "{kind}"),
    ("By month", "{year}\\{month} {month-name}"),
    ("By year", "{year}"),
    ("By type and year", "{kind}\\{year}"),
    ("By extension", "{EXT}"),
    ("By first letter", "{first}"),
    ("By size", "{size}"),
];

/// Endings of files that aren't complete yet.
const PARTS: [&str; 10] = ["crdownload", "part", "partial", "download", "opdownload", "tmp", "aria2", "!ut", "!qb", "bc!"];

/// What the `tidy` crate calls each kind of file.
fn word(k: Kind) -> &'static str {
    match k {
        Kind::Image => "image",
        Kind::Video => "video",
        Kind::Audio => "audio",
        Kind::Pdf | Kind::Document | Kind::Sheet | Kind::Slides | Kind::Text => "document",
        Kind::Code => "code",
        Kind::Web => "web",
        Kind::Data | Kind::Database => "data",
        Kind::Archive => "archive",
        Kind::App | Kind::Installer => "program",
        Kind::Shortcut => "shortcut",
        Kind::Font => "font",
        Kind::Model => "model",
        Kind::DiskImage => "disk",
        Kind::Ebook => "book",
        Kind::Mail => "mail",
        Kind::Folder | Kind::System | Kind::Other => "",
    }
}

/// What there is to sort in a folder.
#[derive(Default)]
pub struct Seen {
    pub files: Vec<File>,
    pub entries: Vec<Entry>,
    /// Why it may be better to leave everything where it is.
    care: Option<&'static str>,
}

/// Reads a folder, without what is hidden, unfinished or only a link.
pub fn look(dir: &Path) -> Result<Seen, list::Trouble> {
    let l = list::read(dir, &mut |_| true)?;
    let unfinished = |name: &str| name.rsplit_once('.').filter(|n| PARTS.contains(&n.1)).map(|n| n.0.to_string());
    let low: Vec<String> = (0..l.len()).map(|i| l.name(i).to_lowercase()).collect();
    // The file itself can be there already while its parts still come in.
    let waiting: HashSet<String> = low.iter().filter_map(|n| unfinished(n)).collect();
    let fine = |i: &usize| {
        let (e, name) = (&l.entries[*i], &low[*i]);
        e.attrs & (HIDDEN | SYSTEM) == 0 && !e.link && !name.starts_with('.') && unfinished(name).is_none() && !waiting.contains(name)
    };
    let mut ids: Vec<usize> = (0..l.len()).filter(fine).collect();
    ids.sort_by(|&a, &b| sort::natural(l.name_bytes(a), l.name_bytes(b)));
    let file = |&i: &usize| {
        let e = &l.entries[i];
        let modified = fmt::wall(e.modified);
        // Downloads often keep the date of the server, and what somebody works on isn't old.
        File { name: l.name(i).into_owned(), dir: e.is_dir(), size: e.known_size().unwrap_or(0), modified, added: modified.max(fmt::wall(e.created)), kind: word(e.kind).into() }
    };
    Ok(Seen { files: ids.iter().map(file).collect(), entries: ids.iter().map(|&i| l.entries[i]).collect(), care: care(dir, &l) })
}

/// Why it may be better to leave the files of a folder alone.
fn care(dir: &Path, l: &Listing) -> Option<&'static str> {
    let own = path_key(dir);
    let under = |var: &str| std::env::var_os(var).is_some_and(|d| !d.is_empty() && format!("{own}\\").starts_with(&format!("{}\\", path_key(Path::new(&d)))));
    if !under("TEMP") && ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)", "ProgramData", "LOCALAPPDATA", "APPDATA"].into_iter().any(under) {
        return Some("Programs keep their files here, and can stop working when those are moved.");
    }
    const SIGNS: [&str; 12] = [".git", "package.json", "Cargo.toml", "go.mod", "pyproject.toml", "requirements.txt", "CMakeLists.txt", "Makefile", "pom.xml", "build.gradle", "composer.json", "Gemfile"];
    let project = |ext: &[u8]| [&b"sln"[..], b"csproj", b"vcxproj", b"uproject"].iter().any(|e| ext.eq_ignore_ascii_case(e));
    (SIGNS.iter().any(|s| l.find(s.as_ref()).is_some()) || (0..l.len()).any(|i| project(l.ext(i)))).then_some("This looks like a project. Its files usually have to stay where they are.")
}

/// What sorts the files.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct How {
    /// Something was typed for the days that isn't a number.
    invalid_days: bool,
    pub rules: Vec<Rule>,
    /// There is one rule, for everything that isn't a shortcut.
    all: bool,
    /// Only files that were selected.
    only: bool,
}

impl How {
    pub fn by(rules: Vec<Rule>) -> Self {
        Self { rules, ..Default::default() }
    }
}

pub struct Step {
    pub file: usize,
    pub to: PathBuf,
}

/// A folder, and what goes there.
pub struct Group {
    to: PathBuf,
    label: String,
    new: bool,
    pub steps: Vec<Step>,
}

#[derive(Default)]
pub struct Plan {
    of: Option<(How, u32)>,
    pub groups: Vec<Group>,
    /// Files that stay.
    left: Vec<usize>,
    /// Folders that aren't there yet, the outer ones first.
    pub made: Vec<PathBuf>,
    bad: Option<String>,
}

/// A name that nobody has yet, as "Report (2).pdf".
fn free(taken: &HashSet<String>, name: String, dir: bool) -> String {
    if !taken.contains(&name.to_lowercase()) {
        return name;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 && !dir => name.split_at(i),
        _ => (name.as_str(), ""),
    };
    (2..100_000).map(|n| format!("{stem} ({n}){ext}")).find(|n| !taken.contains(&n.to_lowercase())).unwrap_or_default()
}

/// Where everything goes. Reads the folders that files go to, so nothing in them is replaced.
pub fn work_out(dir: &Path, files: &[File], how: &How, picked: &HashSet<String>) -> Plan {
    if how.invalid_days {
        return Plan { bad: Some("Enter a whole number of days, for example 7".into()), ..Default::default() };
    }
    let mut plan = Plan { bad: how.rules.first().filter(|_| how.all).and_then(|r| tidy::check(r).into_iter().next()), ..Default::default() };
    let mut at: HashMap<String, (usize, HashSet<String>)> = HashMap::new();
    let mut goes = vec![false; files.len()];
    for s in tidy::plan(files, &how.rules, fmt::wall(fmt::now())) {
        let f = &files[s.file];
        let to = dir.join(&s.to);
        if how.only && !picked.contains(&f.name) || how.all && f.kind == "shortcut" || path_key(&to) == path_key(&dir.join(&f.name)) {
            continue;
        }
        let Some((folder, name)) = to.parent().zip(to.file_name()) else { continue };
        if f.dir && s.to.is_absolute() {
            let from = path_key(&dir.join(&f.name));
            if folder.ancestors().any(|d| path_key(d) == from) {
                continue;
            }
        }
        let groups = &mut plan.groups;
        let (g, taken) = at.entry(path_key(folder)).or_insert_with(|| {
            // One that is there already keeps the spelling it has.
            let new = !folder.exists();
            let folder = Some(folder).filter(|_| !new).map(list::real_name).filter(|f| f.starts_with(dir)).unwrap_or(folder.into());
            let label = folder.strip_prefix(dir).unwrap_or(&folder).to_string_lossy().into_owned();
            groups.push(Group { to: folder.clone(), label: if label.is_empty() { "New names".into() } else { label }, new, steps: Vec::new() });
            let names = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().to_lowercase());
            (groups.len() - 1, names.collect())
        });
        let name = free(taken, name.to_string_lossy().into_owned(), f.dir);
        if name.is_empty() {
            continue;
        }
        taken.insert(name.to_lowercase());
        goes[s.file] = true;
        let to = groups[*g].to.join(name);
        groups[*g].steps.push(Step { file: s.file, to });
    }
    plan.groups.sort_by(|a, b| a.to.starts_with(dir).cmp(&b.to.starts_with(dir)).reverse().then_with(|| sort::natural(a.label.as_bytes(), b.label.as_bytes())));
    let mut made = BTreeSet::new();
    for g in &plan.groups {
        made.extend(g.to.ancestors().take_while(|d| !d.exists()).map(Path::to_path_buf));
    }
    plan.made = made.into_iter().collect();
    plan.left = (0..files.len()).filter(|&i| !goes[i] && !files[i].dir && (!how.only || picked.contains(&files[i].name))).collect();
    plan
}

/// Moves that can still be made, and the folders they need. Files may have gone since then.
pub fn still(pairs: Pairs, made: Vec<PathBuf>) -> (Pairs, Vec<PathBuf>) {
    let pairs: Pairs = pairs.into_iter().filter(|p| p.0.symlink_metadata().is_ok()).collect();
    let made = made.into_iter().filter(|d| pairs.iter().any(|p| p.1.starts_with(d))).collect();
    (pairs, made)
}

/// What is in a row of the preview: a folder, a file in it by its number, or one that stays.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Row {
    Folder(u32),
    File(u32, u32),
    Left,
    Stays(u32),
}

/// The dialog that is open.
pub struct Tidying {
    run: u32,
    dir: PathBuf,
    read: bool,
    files: Arc<Vec<File>>,
    care: Option<&'static str>,
    trouble: Option<String>,
    /// Files that were selected.
    picked: Arc<HashSet<String>>,
    only: bool,
    by_rules: bool,
    /// The rules of this folder are going to work by themselves.
    auto: bool,
    stamp: u32,
    plan: Plan,
    busy: bool,
    rows: Vec<Row>,
    /// Files that somebody wants to stay, and folders that were opened or closed.
    stay: HashSet<usize>,
    turned: HashMap<PathBuf, bool>,
    show_left: bool,
    left_h: f32,
    list_at: f32,
}

impl Tidying {
    fn is_open(&self, g: &Group) -> bool {
        self.turned.get(&g.to).copied().unwrap_or(self.files.len() <= FEW)
    }
    fn lay_out(&mut self) {
        let mut rows = Vec::new();
        for (g, group) in self.plan.groups.iter().enumerate() {
            rows.push(Row::Folder(g as u32));
            if self.is_open(group) {
                rows.extend((0..group.steps.len()).map(|s| Row::File(g as u32, s as u32)));
            }
        }
        if !self.plan.left.is_empty() {
            rows.push(Row::Left);
            if self.show_left {
                rows.extend((0..self.plan.left.len()).map(|i| Row::Stays(i as u32)));
            }
        }
        self.rows = rows;
    }
    /// Takes a new plan. While something is half typed, the last good one stays on screen.
    fn follow(&mut self, mut plan: Plan) {
        if plan.bad.is_some() {
            let old = std::mem::take(&mut self.plan);
            (plan.groups, plan.left, plan.made) = (old.groups, old.left, old.made);
        }
        self.plan = plan;
        self.lay_out();
    }
    fn going(&self) -> impl Iterator<Item = &Step> {
        self.plan.groups.iter().flat_map(|g| &g.steps).filter(|s| !self.stay.contains(&s.file))
    }
}

/// What a rule looks for, in a few words.
fn says(r: &Rule) -> String {
    let quoted = |s: &str| format!("\u{201c}{s}\u{201d}");
    let parts: Vec<String> = r
        .when
        .iter()
        .map(|t| match t {
            Test::Kind(k) => kinds_text(k),
            Test::Ext(e) => e.iter().map(|e| e.trim_start_matches('.').to_uppercase()).collect::<Vec<_>>().join(", "),
            Test::NameHas(s) if s.contains(['*', '?']) => s.clone(),
            Test::NameHas(s) => format!("name has {}", quoted(s)),
            Test::Matches(s) => format!("name fits {}", quoted(s)),
            Test::LargerThan(n) => format!("larger than {}", fmt::size(*n)),
            Test::SmallerThan(n) => format!("smaller than {}", fmt::size(*n)),
            Test::OlderThan(d) => format!("older than {}", days(*d)),
            Test::NewerThan(d) => format!("newer than {}", days(*d)),
            Test::Folder(true) => "folders".into(),
            Test::Folder(false) => "files".into(),
        })
        .collect();
    let text = parts.join(if r.any { " or " } else { ", " });
    let mut c = text.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}
/// What a rule does with the files it finds.
fn does(r: &Rule) -> String {
    match (r.to.is_empty(), r.rename.is_empty()) {
        (false, true) => format!("\u{2192} {}", r.to),
        (false, false) => format!("\u{2192} {}\\{}", r.to, r.rename),
        _ => format!("New name: {}", r.rename),
    }
}
fn kinds_text(k: &[String]) -> String {
    KINDS.iter().filter(|x| k.iter().any(|k| k == x.0)).map(|x| x.1).collect::<Vec<_>>().join(", ")
}
fn days(n: u32) -> String {
    fmt::plural(n as u64, "day", "days")
}

/// "30", "30 days", "2 weeks", "6 months", "1 year".
fn read_days(s: &str) -> Option<u32> {
    let (n, unit) = number(s)?;
    let one = match unit.as_str() {
        "" | "d" | "day" | "days" => 1.0,
        "w" | "week" | "weeks" => 7.0,
        "m" | "month" | "months" => 30.0,
        "y" | "year" | "years" => 365.0,
        _ => return None,
    };
    (n > 0.0).then_some((n * one).round().min(36_500.0) as u32)
}
/// "100", "100 MB", "1.5gb". Without a unit it is megabytes.
fn read_size(s: &str) -> Option<u64> {
    let (n, unit) = number(s)?;
    let one = match unit.as_str() {
        "b" | "bytes" | "byte" => 1u64,
        "k" | "kb" | "kib" => 1 << 10,
        "" | "m" | "mb" | "mib" => 1 << 20,
        "g" | "gb" | "gib" => 1 << 30,
        "t" | "tb" | "tib" => 1 << 40,
        _ => return None,
    };
    Some((n * one as f64) as u64)
}
fn number(s: &str) -> Option<(f64, String)> {
    let s = s.trim().to_lowercase().replace(',', ".");
    let at = s.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(s.len());
    Some((s[..at].parse().ok()?, s[at..].trim().into()))
}

impl App {
    /// Tidies up the open folder, or only the files in it that are selected. One selected folder is
    /// looked into.
    pub fn tidy(&mut self) {
        let p = self.here();
        let Place::Folder(dir) = p.place.clone() else {
            return self.toast(glyph::BROOM, "Only a folder on this PC can be tidied up");
        };
        let chosen = p.chosen();
        if let [one] = chosen[..] {
            if p.entry(one).is_dir() && !p.entry(one).link {
                let inner = p.path(one);
                return self.tidy_up(inner, HashSet::new(), false);
            }
        }
        let picked = chosen.into_iter().filter(|&i| !p.entry(i).is_dir()).map(|i| name_of(&p.path(i))).collect();
        self.tidy_up(dir, picked, false);
    }

    fn tidied(&self, dir: &Path) -> Option<usize> {
        self.cfg.tidy.iter().position(|t| path_key(&t.path) == path_key(dir))
    }
    fn rules_of(&self, dir: &Path) -> &[Rule] {
        self.tidied(dir).map_or(&[], |i| &self.cfg.tidy[i].rules)
    }

    pub fn tidy_up(&mut self, dir: PathBuf, picked: HashSet<String>, rules: bool) {
        let run = self.id();
        let known = self.tidied(&dir).map(|i| &self.cfg.tidy[i]);
        self.tidying = Some(Box::new(Tidying {
            run,
            read: false,
            files: Arc::default(),
            care: None,
            trouble: None,
            only: !picked.is_empty(),
            by_rules: rules || known.is_some_and(|t| !t.rules.is_empty()) && picked.is_empty(),
            auto: known.is_some_and(|t| t.auto),
            picked: Arc::new(picked),
            stamp: 0,
            plan: Plan::default(),
            busy: false,
            rows: Vec::new(),
            stay: HashSet::new(),
            turned: HashMap::new(),
            show_left: false,
            left_h: 0.0,
            list_at: 0.0,
            dir: dir.clone(),
        }));
        let from = dir.clone();
        self.work.run(
            move || look(&from),
            move |app, seen| {
                let Some(t) = app.tidying.as_mut().filter(|t| t.run == run) else { return };
                match seen {
                    Ok(s) => (t.files, t.care) = (Arc::new(s.files), s.care),
                    Err(e) => t.trouble = Some(e.text().0.into()),
                }
                t.read = true;
            },
        );
        let by = self.cfg.tidy_by.clone();
        let mut d = Dialog::new(format!("Tidy up \u{201c}{}\u{201d}", name_of(&dir)), glyph::BROOM, App::draw_tidying)
            .wide(1060.0)
            .field(INTO, &by)
            .field(DAYS, "")
            .ready(App::can_tidy)
            .ok("Tidy up", App::tidy_now)
            .dismissed(|app| {
                app.leave_tidying();
            });
        // Nothing has to be typed, so the arrow keys choose a way right away. The two kinds of
        // tidying come first.
        let quick = self.tidying.as_ref().is_some_and(|t| !t.by_rules);
        d = d.start(WAYS.iter().position(|w| quick && w.1 == by).map_or(!quick as u16, |i| i as u16 + 2));
        d.footer = Some(Rc::new(App::draw_tidying_footer));
        self.open_dialog(d);
    }

    /// Ends the dialog, and starts what works by itself from now on.
    fn leave_tidying(&mut self) -> Option<Box<Tidying>> {
        let t = self.tidying.take()?;
        if let Some(i) = self.tidied(&t.dir) {
            let on = t.auto && !self.cfg.tidy[i].rules.is_empty();
            if self.cfg.tidy[i].auto != on {
                self.cfg.tidy[i].auto = on;
                self.changed();
            }
            if self.cfg.tidy[i].rules.is_empty() {
                self.cfg.tidy.remove(i);
                self.changed();
            }
        }
        self.keeper.again(self.ui.now);
        Some(t)
    }

    fn how_tidy(&self, t: &Tidying) -> How {
        if t.by_rules {
            return How { rules: self.rules_of(&t.dir).to_vec(), only: t.only, ..Default::default() };
        }
        let mut when = vec![Test::Folder(false)];
        let text = self.said(DAYS);
        let days = text.trim().parse().ok();
        let invalid_days = !text.trim().is_empty() && days.is_none();
        when.extend(days.filter(|&d| d > 0).map(Test::OlderThan));
        How { rules: vec![Rule { when, to: self.said(INTO).trim().replace('/', "\\"), ..Default::default() }], all: true, only: t.only, invalid_days }
    }

    fn can_tidy(&self) -> bool {
        let Some(t) = &self.tidying else { return false };
        t.plan.bad.is_none() && t.going().next().is_some() && t.plan.of.as_ref().is_some_and(|(h, s)| *h == self.how_tidy(t) && *s == t.stamp)
    }

    fn plan_tidying(&mut self) {
        let Some(mut t) = self.tidying.take() else { return };
        let now = (self.how_tidy(&t), t.stamp);
        if t.read && !t.busy && t.plan.of.as_ref() != Some(&now) {
            t.busy = true;
            let (dir, files, picked, run) = (t.dir.clone(), t.files.clone(), t.picked.clone(), t.run);
            self.work.run(
                move || Plan { of: Some(now.clone()), ..work_out(&dir, &files, &now.0, &picked) },
                move |app, plan| {
                    if let Some(t) = app.tidying.as_mut().filter(|t| t.run == run) {
                        t.busy = false;
                        t.follow(plan);
                    }
                },
            );
        }
        self.tidying = Some(t);
    }

    fn tidy_now(&mut self) {
        let into = self.said(INTO).trim().to_string();
        let Some(t) = self.leave_tidying() else { return };
        if !t.by_rules && self.cfg.tidy_by != into {
            self.cfg.tidy_by = into;
            self.changed();
        }
        let pairs: Pairs = t.going().map(|s| (t.dir.join(&t.files[s.file].name), s.to.clone())).collect();
        let (made, name) = (t.plan.made.clone(), name_of(&t.dir));
        self.work.run(move || still(pairs, made), move |app, (pairs, made)| app.put_in_order(&name, pairs, made));
    }

    fn put_in_order(&mut self, name: &str, pairs: Pairs, made: Vec<PathBuf>) {
        self.start(format!("Tidying up \u{201c}{name}\u{201d}"), glyph::BROOM, Ask::MovePairs(pairs), move |app, o| {
            app.say_failures("Some files couldn\u{2019}t be moved", &o);
            // Folders can go into others that are there already.
            let gone: Pairs = o.done.into_iter().chain(o.merged).collect();
            if gone.is_empty() {
                return;
            }
            let n = fmt::plural(gone.len() as u64, "file", "files");
            let change = Change::Moved(gone);
            app.touch(&change.dirs());
            app.want_paths(&made);
            app.did_making("tidying up", change, made);
            app.offer_undo(glyph::BROOM, format!("Tidied up {n}"));
        });
    }

    // Drawing

    fn draw_tidying(&mut self) {
        self.plan_tidying();
        let whole = self.form.at;
        let Some(area) = self.dialog_scroll().map(|d| d.1) else { return };
        let Some(mut t) = self.tidying.take() else { return };
        if let Some(d) = self.dialogs.last_mut() {
            // Rules are kept as soon as they are there.
            d.cancel = if t.by_rules { "Close" } else { "Cancel" }.into();
        }
        let beside = whole.w >= 520.0;
        let (left_w, space) = if beside { ((whole.w * 0.36).clamp(232.0, 340.0), if whole.w < 700.0 { 16.0 } else { 24.0 }) } else { (whole.w, 0.0) };
        if beside {
            let h = t.left_h;
            t.left_h = self.pinned(whole, left_w, h, |app| app.draw_tidying_options(&mut t));
        } else {
            self.draw_tidying_options(&mut t);
        }
        let rows = t.rows.len() as f32 * ROW + 12.0;
        let list = if beside {
            Rect::new(whole.x + left_w + space, area.y + 2.0, whole.w - left_w - space, area.h - 4.0)
        } else {
            self.f_gap(10.0);
            Rect::new(whole.x, self.form.at.y, whole.w, HEAD + rows.max(90.0))
        };
        t.list_at = if beside { HEAD + 2.0 } else { list.y - whole.y + HEAD };
        self.on_lines(t.rows.len(), App::tidy_press);
        if let (Wid::Line(i), true) = (self.ui.focus, self.reveal_stop) {
            self.reveal_stop = false;
            let y = t.list_at + 4.0 + i as f32 * ROW;
            if let Some((scroll, _)) = self.dialog_scroll() {
                scroll.reveal(y, ROW, 24.0);
            }
        }
        self.draw_where(&t, list, whole.y + t.list_at, area);
        let least = 440.0f32.min(self.ui.c.size().1 - 150.0);
        let h = if beside { t.left_h.max(least).max(HEAD + rows + 4.0) } else { list.bottom() - whole.y };
        self.form.at = Rect::new(whole.x, whole.y + h, whole.w, 0.0);
        self.tidying = Some(t);
    }

    fn set_tidying(&mut self, f: impl FnOnce(&mut Tidying)) {
        if let Some(t) = &mut self.tidying {
            f(t);
        }
    }

    fn draw_tidying_options(&mut self, t: &mut Tidying) {
        let rules = self.rules_of(&t.dir).len();
        let mine = if rules == 0 { "My rules".into() } else { format!("My rules  {rules}") };
        self.f_choice("", "", &["Quick", &mine], t.by_rules as usize, |app, i| app.set_tidying(|t| t.by_rules = i == 1));
        self.f_gap(8.0);
        if let Some(why) = t.care {
            let r = self.form.at;
            let (f, c, back) = (self.ui.f.small, self.ui.t.text, self.ui.t.warn);
            let h = self.ui.para(why, Rect::new(r.x, r.y - 9000.0, r.w - 44.0, 0.0), f, 17.0, 4, Align::Left, c);
            let b = self.form.take(h + 18.0);
            self.ui.c.round(b, 8.0, back.a(0.14));
            self.ui.c.icon(glyph::WARNING, Rect::new(b.x + 11.0, b.y, 16.0, b.h), 14.0, back);
            self.ui.para(why, Rect::new(b.x + 36.0, b.y + 9.0, b.w - 44.0, 0.0), f, 17.0, 4, Align::Left, c);
            self.ui.spoken_text(b, 0, why, None);
            self.f_gap(12.0);
        }
        if t.by_rules {
            self.draw_tidying_rules(t);
        } else {
            self.draw_tidying_ways();
        }
        if !t.picked.is_empty() {
            let n = t.picked.len();
            let text = if n == 1 { "Only the selected file".into() } else { format!("Only the {} selected files", fmt::count(n as u64)) };
            self.f_check(&text, t.only, |app| app.set_tidying(|t| t.only = !t.only));
        }
    }

    fn draw_tidying_ways(&mut self) {
        let l = fmt::local(fmt::now()).unwrap_or_default();
        let (year, month) = (l.wYear, tidy::MONTHS[(l.wMonth.clamp(1, 12) - 1) as usize]);
        let like = ["Images, Documents".into(), format!("{year}\\{:02} {month}", l.wMonth), format!("{year}, {}", year - 1), format!("Images\\{year}"), "PDF, JPG, ZIP".into(), "A, B, C".into(), "Small, Large".into()];
        let ways: Vec<(&str, &str)> = WAYS.iter().zip(&like).map(|(w, l)| (w.0, l.as_str())).collect();
        let into = self.form.text(INTO).trim().to_string();
        self.f_radios(&ways, WAYS.iter().position(|w| w.1 == into), |app, i| app.form.set(INTO, WAYS[i].1));
        self.f_gap(12.0);
        let l = self.form.take(20.0);
        self.small_label("Folders", l);
        let mut r = self.form.take(34.0);
        let add = r.cut_right(34.0);
        r.cut_right(4.0);
        self.field_in(r, INTO, "{kind}");
        self.ui.describe(Wid::Field(INTO), |n| n.name = "Folders".into());
        self.token_button(add, INTO, TOKENS, App::folder_tokens);
        self.f_gap(12.0);
        let mut r = self.form.take(34.0);
        let (body, c) = (self.ui.f.body, self.ui.t.text);
        for (part, text) in [(0, "Leave the last"), (1, ""), (2, "days alone")] {
            if part == 1 {
                self.field_in(r.cut_left(50.0), DAYS, "0");
                self.ui.describe(Wid::Field(DAYS), |n| n.name = "Leave files of so many days alone".into());
            } else {
                let w = self.ui.c.measure(text, body) + if part == 0 { 10.0 } else { 0.0 };
                r.cut_left(if part == 2 { 10.0 } else { 0.0 });
                let b = r.cut_left(w);
                self.ui.text(text, b, c);
            }
        }
        self.f_gap(12.0);
    }

    fn folder_tokens(field: &'static str) -> Vec<Item> {
        tidy::TOKENS.iter().map(|&(t, what)| Item::plain(what, move |app| app.put_token(field, t)).keys(t)).collect()
    }

    fn draw_tidying_rules(&mut self, t: &Tidying) {
        let rules = self.rules_of(&t.dir).to_vec();
        let dir = t.dir.clone();
        if rules.is_empty() {
            self.f_note("A rule says which files go where. The first one that fits a file decides.");
            self.f_gap(12.0);
        } else {
            let lines: Vec<Line> = rules
                .iter()
                .map(|r| {
                    let bad = !tidy::check(r).is_empty();
                    let title = if r.name.is_empty() { says(r) } else { r.name.clone() };
                    Line { title, note: if bad { "Needs a look".into() } else { does(r) }, glyph: if bad { glyph::WARNING } else { glyph::FOLDER }, end: End::Switch(r.on) }
                })
                .collect();
            let (d1, d2, d3) = (dir.clone(), dir.clone(), dir.clone());
            self.f_list(
                &lines,
                move |app, from, to| {
                    app.change_rules(&d1, |v| {
                        let r = v.remove(from);
                        v.insert(to.min(v.len()), r);
                    })
                },
                move |app, i| app.change_rules(&d2, |v| v[i].on = !v[i].on),
                Some(Rc::new(move |app, i| {
                    if let Some(r) = app.rules_of(&d3).get(i).cloned() {
                        app.edit_rule(d3.clone(), Some(i), r);
                    }
                })),
            );
            self.f_gap(8.0);
        }
        let r = self.form.take(34.0);
        let label = if rules.is_empty() { "Add a rule" } else { "Add another rule" };
        let b = Rect { w: self.ui.button_width(label, true), ..r };
        let id = self.on_drop_down(b, move |app| app.rule_items(&dir));
        self.ui.button(id, b, label, Some(glyph::ADD), if rules.is_empty() { Button::Main } else { Button::Plain }, true);
        self.f_gap(12.0);
        if !rules.is_empty() && t.care.is_none() {
            let note = if self.cfg.background { "New files go as soon as they arrive" } else { "New files go while Sift is open" };
            self.f_switch("Keep it tidy by itself", note, t.auto, |app| app.set_tidying(|t| t.auto = !t.auto));
            self.f_gap(6.0);
        }
    }

    /// Changes the rules of a folder. It gets its place in the settings with the first one.
    fn change_rules(&mut self, dir: &Path, f: impl FnOnce(&mut Vec<Rule>)) {
        let i = self.tidied(dir).unwrap_or_else(|| {
            self.cfg.tidy.push(Tidied { path: dir.into(), ..Default::default() });
            self.cfg.tidy.len() - 1
        });
        f(&mut self.cfg.tidy[i].rules);
        self.changed();
    }

    fn rule_items(&self, dir: &Path) -> Vec<Item> {
        let to = dir.to_path_buf();
        let mut v = vec![Item::new("Your own\u{2026}", glyph::EDIT, move |app| app.edit_rule(to.clone(), None, Rule::default())), Item::heading("Ready-made").line()];
        for r in tidy::examples() {
            if self.rules_of(dir).iter().any(|x| x.when == r.when) {
                continue;
            }
            let (to, rule) = (dir.to_path_buf(), Rule { on: true, ..r });
            // One of several words says enough.
            let some = Rule { when: rule.when.iter().take(if rule.any { 1 } else { 2 }).cloned().collect(), ..rule.clone() };
            let hint = says(&some);
            v.push(Item::plain(rule.name.clone(), move |app| app.change_rules(&to, |v| v.push(rule.clone()))).keys(if hint == some.name { String::new() } else { hint }));
        }
        v
    }

    /// The folders, and what goes there.
    fn draw_where(&mut self, t: &Tidying, list: Rect, top: f32, area: Rect) {
        let (back, edge, c1, c2, c3) = (self.ui.t.field, self.ui.t.border, self.ui.t.text, self.ui.t.text2, self.ui.t.text3);
        self.ui.c.round(list, 10.0, back);
        self.ui.c.stroke(list, 10.0, edge);
        let head = Rect::new(list.x + 14.0, list.y, list.w - 28.0, HEAD);
        self.ui.small("Where the files go", head, c2);
        self.ui.c.line_h(list.x + 1.0, list.y + HEAD - 1.0, list.w - 2.0, edge);
        let clip = Rect::new(list.x, list.y + HEAD, list.w, list.h - HEAD - 1.0).and(&area);
        if t.rows.is_empty() {
            let text = if let Some(e) = &t.trouble {
                e.as_str()
            } else if !t.read || t.busy {
                ""
            } else if t.by_rules && self.rules_of(&t.dir).is_empty() {
                "Add a rule to see what it does"
            } else {
                "There are no files to sort"
            };
            let r = Rect::new(clip.x, clip.y, clip.w, clip.h.min(220.0));
            let body = self.ui.f.body;
            self.ui.c.text(text, r, body, Align::Center, c3);
            return;
        }
        self.ui.c.push_clip(clip);
        let first = ((clip.y - top) / ROW).max(0.0) as usize;
        let last = (((clip.bottom() - top) / ROW).ceil().max(0.0) as usize).min(t.rows.len());
        let (body, strong, small) = (self.ui.f.body, self.ui.f.strong, self.ui.f.small);
        // Half-typed text leaves the last plan in place, but quieter.
        let pale = t.plan.bad.is_some();
        for (i, row) in t.rows.iter().enumerate().take(last).skip(first) {
            let r = Rect::new(list.x + 5.0, top + 5.0 + i as f32 * ROW, list.w - 10.0, ROW);
            let id = Wid::Line(i as u32);
            let mut inner = r.inset(9.0, 0.0);
            let App { ui, icons, .. } = self;
            let (accent, ink) = (ui.t.accent, if pale { c3 } else { c1 });
            match *row {
                Row::Folder(g) => {
                    let g = &t.plan.groups[g as usize];
                    let on = g.steps.iter().filter(|s| !t.stay.contains(&s.file)).count();
                    let open = t.is_open(g);
                    ui.hit_with(id, r, Cursor::Arrow, Some(&*g.to.to_string_lossy()));
                    ui.wash(id, r, 7.0);
                    ui.focus_ring(id, r.inset(2.0, 2.0), 6.0);
                    let b = inner.cut_left(18.0);
                    ui.hit(Wid::LineCheck(i as u32), b.inset(-5.0, 0.0));
                    ui.check(b, on == g.steps.len(), accent);
                    if on > 0 && on < g.steps.len() {
                        ui.c.round(b.center(8.0, 8.0), 2.0, accent);
                    }
                    inner.cut_left(9.0);
                    let c = ui.t.folder;
                    let at = inner.cut_left(18.0).center(18.0, 18.0);
                    icons.folder(ui, at, 18.0, c, None, 1.0);
                    inner.cut_left(9.0);
                    let chevron = inner.cut_right(14.0);
                    ui.c.icon(if open { glyph::DOWN } else { glyph::RIGHT }, chevron, 9.0, c3);
                    inner.cut_right(10.0);
                    let bytes: u64 = g.steps.iter().filter(|s| !t.stay.contains(&s.file)).map(|s| t.files[s.file].size).sum();
                    let n = fmt::plural(on as u64, "file", "files");
                    let text = if inner.w > 260.0 { format!("{n}  \u{b7}  {}", fmt::size(bytes)) } else { fmt::count(on as u64) };
                    let w = ui.c.measure(&text, small);
                    let q = inner.cut_right(w);
                    ui.c.text(&text, q, small, Align::Right, c3);
                    inner.cut_right(12.0);
                    let new = "New";
                    let nw = ui.c.measure(new, small);
                    let w = ui.c.measure(&g.label, strong).min(inner.w - if g.new { nw + 16.0 } else { 0.0 });
                    ui.c.text(&g.label, Rect { w, ..inner }, strong, Align::Left, if on == 0 { c3 } else { ink });
                    if g.new {
                        let tag = Rect::new(inner.x + w + 9.0, r.cy() - 8.0, nw + 10.0, 16.0);
                        ui.c.round(tag, 5.0, accent.a(0.16));
                        let link = ui.t.link;
                        ui.c.text(new, tag, small, Align::Center, link);
                    }
                    ui.describe(id, |n| {
                        n.name = format!("{}, {text}", g.label);
                        n.expanded = Some(open);
                    });
                }
                Row::File(g, s) => {
                    let s = &t.plan.groups[g as usize].steps[s as usize];
                    let f = &t.files[s.file];
                    let (on, new) = (!t.stay.contains(&s.file), name_of(&s.to));
                    let tip = format!("{}\n\u{2192} {}", f.name, s.to.to_string_lossy());
                    ui.hit_with(id, r, Cursor::Arrow, Some(&tip));
                    ui.wash(id, r, 7.0);
                    ui.focus_ring(id, r.inset(2.0, 2.0), 6.0);
                    inner.cut_left(27.0);
                    let b = inner.cut_left(18.0);
                    ui.check(b, on, accent);
                    inner.cut_left(9.0);
                    draw_icon(ui, icons, f, inner.cut_left(18.0), if on { 1.0 } else { 0.45 });
                    inner.cut_left(9.0);
                    let size = fmt::size(f.size);
                    if inner.w > 220.0 && !f.dir {
                        let q = inner.cut_right(64.0);
                        ui.c.text(&size, q, small, Align::Right, c3);
                        inner.cut_right(10.0);
                    }
                    let c = if on { ink } else { c3 };
                    if new == f.name {
                        ui.c.text_keep_end(&f.name, tail(f), inner, body, c);
                    } else {
                        // It gets another name on the way.
                        let half = (inner.w - 24.0) * 0.5;
                        let w = ui.c.measure(&f.name, body).min(half);
                        ui.c.text_keep_end(&f.name, tail(f), inner.cut_left(w), body, c3);
                        let arrow = inner.cut_left(24.0);
                        ui.c.icon(glyph::FORWARD, arrow, 10.0, c3);
                        ui.c.text_keep_end(&new, tail(f), inner, body, c);
                    }
                    ui.describe(id, |n| {
                        n.name = f.name.clone();
                        n.help = tip.clone();
                        n.checked = Some(on);
                    });
                }
                Row::Left => {
                    let n = t.plan.left.len();
                    ui.hit(id, r);
                    ui.wash(id, r, 7.0);
                    ui.focus_ring(id, r.inset(2.0, 2.0), 6.0);
                    inner.cut_left(27.0);
                    let chevron = inner.cut_right(14.0);
                    ui.c.icon(if t.show_left { glyph::DOWN } else { glyph::RIGHT }, chevron, 9.0, c3);
                    let text = if n == 1 { "1 file stays here".into() } else { format!("{} files stay here", fmt::count(n as u64)) };
                    ui.c.text(&text, inner, body, Align::Left, c2);
                    ui.describe(id, |n| {
                        n.name = text.clone();
                        n.expanded = Some(t.show_left);
                    });
                }
                Row::Stays(n) => {
                    let f = &t.files[t.plan.left[n as usize]];
                    ui.hit_with(id, r, Cursor::Arrow, None);
                    ui.focus_ring(id, r.inset(2.0, 2.0), 6.0);
                    inner.cut_left(54.0);
                    draw_icon(ui, icons, f, inner.cut_left(18.0), 0.6);
                    inner.cut_left(9.0);
                    ui.c.text_keep_end(&f.name, tail(f), inner, body, c3);
                    ui.describe(id, |n| n.name = format!("{} stays", f.name));
                }
            }
        }
        self.ui.c.pop_clip();
    }

    /// A row was clicked, or a key was pressed on it.
    fn tidy_press(&mut self, i: u32, p: Press) {
        let Some(t) = &mut self.tidying else { return };
        let Some(&row) = t.rows.get(i as usize) else { return };
        let mut to = i;
        match (row, p) {
            (Row::Folder(g), Press::Tick) => {
                let g = &t.plan.groups[g as usize];
                let all = g.steps.iter().all(|s| !t.stay.contains(&s.file));
                for s in &g.steps {
                    if all {
                        t.stay.insert(s.file);
                    } else {
                        t.stay.remove(&s.file);
                    }
                }
            }
            (Row::Folder(g), _) => {
                let g = &t.plan.groups[g as usize];
                let open = if let Press::Fold(shut) = p { !shut } else { !t.is_open(g) };
                t.turned.insert(g.to.clone(), open);
            }
            // As in a tree, left goes to the folder first.
            (Row::File(g, _), Press::Fold(true)) => to = t.rows.iter().position(|r| *r == Row::Folder(g)).unwrap_or_default() as u32,
            (Row::Stays(_), Press::Fold(true)) => to = t.rows.iter().position(|r| *r == Row::Left).unwrap_or_default() as u32,
            (Row::File(..) | Row::Stays(_), Press::Fold(_)) => {}
            (Row::File(g, s), _) => {
                let f = t.plan.groups[g as usize].steps[s as usize].file;
                if !t.stay.remove(&f) {
                    t.stay.insert(f);
                }
            }
            (Row::Left, _) => t.show_left = if let Press::Fold(shut) = p { !shut } else { !t.show_left },
            (Row::Stays(_), _) => {}
        }
        t.lay_out();
        self.focus = Focus::Form;
        self.ui.focus = Wid::Line(to);
        self.show_stop();
    }

    fn draw_tidying_footer(&mut self, r: Rect) {
        let Some(t) = &self.tidying else { return };
        let (c, text) = if let Some(bad) = &t.plan.bad {
            (self.ui.t.bad, bad.clone())
        } else if !t.read || t.plan.of.is_none() {
            (self.ui.t.text2, "Looking at the files\u{2026}".into())
        } else {
            let (mut n, mut bytes) = (0u64, 0u64);
            for s in t.going() {
                n += 1;
                bytes += t.files[s.file].size;
            }
            let folders = t.plan.groups.iter().filter(|g| g.steps.iter().any(|s| !t.stay.contains(&s.file))).count() as u64;
            let text = match n {
                0 => "Nothing moves".into(),
                _ => format!("{} into {}  \u{b7}  {}", fmt::plural(n, "file", "files"), fmt::plural(folders, "folder", "folders"), fmt::size(bytes)),
            };
            (self.ui.t.text2, text)
        };
        self.ui.small(&text, r, c);
    }
}

fn tail(f: &File) -> usize {
    f.name.rfind('.').filter(|_| !f.dir).map_or(0, |d| f.name.len() - d).min(9)
}

fn draw_icon(ui: &mut crate::ui::Ui, icons: &mut crate::ui::icons::Icons, f: &File, r: Rect, alpha: f32) {
    let at = r.center(18.0, 18.0);
    if f.dir {
        let c = ui.t.folder;
        icons.folder(ui, at, 18.0, c, None, alpha);
    } else {
        let ext = f.name.rfind('.').map_or("", |d| &f.name[d + 1..]);
        icons.file(ui, at, 18.0, kind::of(ext.as_bytes()), ext.as_bytes(), alpha);
    }
}

// The dialog for one rule

/// What a condition looks at.
#[derive(Clone, Copy, PartialEq, Debug)]
enum About {
    Kind,
    Ext,
    Name,
    Fits,
    Larger,
    Smaller,
    Older,
    Newer,
    Folder,
}

const ABOUT: [(About, &str, &str); 9] = [
    (About::Kind, "Type is", ""),
    (About::Ext, "Extension is", "pdf, docx"),
    (About::Name, "Name has", "invoice, or IMG_*.jpg"),
    (About::Fits, "Name fits expression", r"^\d{4}-\d{2}"),
    (About::Larger, "Larger than", "100 MB"),
    (About::Smaller, "Smaller than", "1 MB"),
    (About::Older, "Older than", "30 days"),
    (About::Newer, "Newer than", "7 days"),
    (About::Folder, "Is a folder", ""),
];
/// The fields of conditions. A condition keeps its field when another one goes.
const VALUES: [&str; 6] = ["tidy_v0", "tidy_v1", "tidy_v2", "tidy_v3", "tidy_v4", "tidy_v5"];
const TO: &str = "tidy_to";
const CALL: &str = "tidy_call";
const NAME: &str = "tidy_name";

#[derive(Clone, PartialEq, Debug)]
struct Condition {
    about: About,
    kinds: Vec<String>,
    field: usize,
}

struct Draft {
    dir: PathBuf,
    on: bool,
    any: bool,
    when: Vec<Condition>,
    /// The last rule that made sense, and what it finds.
    found: Option<(Rule, String)>,
}

/// A condition as it is shown, with the text of its field.
fn condition(t: &Test, field: usize) -> (Condition, String) {
    let size = |n| {
        let text = fmt::size(n);
        if read_size(&text) == Some(n) { text } else { format!("{n} bytes") }
    };
    let (about, text) = match t {
        Test::Kind(_) => (About::Kind, String::new()),
        Test::Ext(e) => (About::Ext, e.join(", ")),
        Test::NameHas(s) => (About::Name, s.clone()),
        Test::Matches(s) => (About::Fits, s.clone()),
        Test::LargerThan(n) => (About::Larger, size(*n)),
        Test::SmallerThan(n) => (About::Smaller, size(*n)),
        Test::OlderThan(d) => (About::Older, days(*d)),
        Test::NewerThan(d) => (About::Newer, days(*d)),
        Test::Folder(_) => (About::Folder, String::new()),
    };
    (Condition { about, kinds: if let Test::Kind(k) = t { k.clone() } else { Vec::new() }, field }, text)
}

fn test(c: &Condition, text: &str) -> Result<Test, String> {
    let text = text.trim();
    let some = |t: Test, why: &str| if text.is_empty() { Err(String::from(why)) } else { Ok(t) };
    let t = match c.about {
        About::Kind if c.kinds.is_empty() => return Err("Choose a type of file.".into()),
        About::Kind => Test::Kind(c.kinds.clone()),
        About::Ext => {
            let list: Vec<String> = text.split([',', ';', ' ']).map(|e| e.trim().trim_start_matches(['*', '.']).to_lowercase()).filter(|e| !e.is_empty()).collect();
            if list.is_empty() {
                return Err("Say which extension, for example pdf.".into());
            }
            Test::Ext(list)
        }
        About::Name => some(Test::NameHas(text.into()), "Say what the name has in it.")?,
        About::Fits => some(Test::Matches(text.into()), "Say what the name has to fit.")?,
        About::Larger => Test::LargerThan(read_size(text).ok_or("Give a size, for example 100 MB.")?),
        About::Smaller => Test::SmallerThan(read_size(text).ok_or("Give a size, for example 1 MB.")?),
        About::Older => Test::OlderThan(read_days(text).ok_or("Give a time, for example 30 days.")?),
        About::Newer => Test::NewerThan(read_days(text).ok_or("Give a time, for example 7 days.")?),
        About::Folder => Test::Folder(true),
    };
    tidy::problem(&t).map_or(Ok(t), Err)
}

impl App {
    fn edit_rule(&mut self, dir: PathBuf, index: Option<usize>, r: Rule) {
        let mut texts = [const { String::new() }; VALUES.len()];
        let mut when = Vec::new();
        for (i, t) in r.when.iter().take(VALUES.len()).enumerate() {
            let (c, text) = condition(t, i);
            texts[i] = text;
            when.push(c);
        }
        if when.is_empty() {
            when.push(Condition { about: About::Kind, kinds: Vec::new(), field: 0 });
        }
        let state = Rc::new(RefCell::new(Draft { dir: dir.clone(), on: r.on, any: r.any, when, found: None }));
        let (body, foot, ready, save) = (state.clone(), state.clone(), state.clone(), state);
        let mut d = Dialog::new(if index.is_some() { "Change a rule" } else { "New rule" }, glyph::BROOM, move |app| app.draw_rule(&body)).wide(640.0);
        for (name, text) in VALUES.into_iter().zip(&texts) {
            d = d.field(name, text);
        }
        d = d.field(TO, &r.to).field(CALL, &r.rename).field(NAME, &r.name);
        // The first condition says what it is about already. What is missing is its value.
        d = match r.when.first() {
            Some(Test::Kind(_) | Test::Folder(_)) | None => d.start(1),
            _ => {
                d.first = Some(VALUES[0]);
                d
            }
        };
        d.footer = Some(Rc::new(move |app, r| {
            let rule = app.drafted(&foot.borrow());
            let text = rule.map(|rule| app.finds(&mut foot.borrow_mut(), rule)).unwrap_or_else(|why| why);
            let c = app.ui.t.text2;
            app.ui.small(&text, r, c);
        }));
        d = d.ready(move |app| app.drafted(&ready.borrow()).is_ok()).ok("Save", {
            let dir = dir.clone();
            move |app| {
                let Ok(rule) = app.drafted(&save.borrow()) else { return };
                app.change_rules(&dir, |v| match index.filter(|&i| i < v.len()) {
                    Some(i) => v[i] = rule,
                    None => v.push(rule),
                });
            }
        });
        if let Some(i) = index {
            d = d.other("Remove", move |app| {
                let mut old = None;
                app.change_rules(&dir, |v| old = (i < v.len()).then(|| v.remove(i)));
                let Some(old) = old else { return };
                let (dir, name) = (dir.clone(), if old.name.is_empty() { says(&old) } else { old.name.clone() });
                app.toast_with(glyph::DELETE, format!("Removed \u{201c}{name}\u{201d}"), "Undo", move |app| app.change_rules(&dir, |v| v.insert(i.min(v.len()), old.clone())));
            });
        }
        self.open_dialog(d);
    }

    /// The rule as it stands in the dialog, or what is still missing.
    fn drafted(&self, d: &Draft) -> Result<Rule, String> {
        let when = d.when.iter().map(|c| test(c, &self.said(VALUES[c.field]))).collect::<Result<Vec<_>, _>>()?;
        let text = |name: &str| self.said(name).trim().to_string();
        let rule = Rule { name: text(NAME), on: d.on, when, any: d.any, to: text(TO).replace('/', "\\").trim_end_matches('\\').into(), rename: text(CALL) };
        // A drive needs its last stroke.
        let rule = if rule.to.ends_with(':') { Rule { to: format!("{}\\", rule.to), ..rule } } else { rule };
        tidy::check(&rule).into_iter().next().map_or(Ok(rule), Err)
    }

    /// Which files a rule finds in the folder.
    fn finds(&self, d: &mut Draft, rule: Rule) -> String {
        if let Some((_, text)) = d.found.as_ref().filter(|f| f.0 == rule) {
            return text.clone();
        }
        let files = self.tidying.as_ref().map(|t| t.files.clone()).unwrap_or_default();
        let steps = tidy::plan(&files, &[Rule { on: true, ..rule.clone() }], fmt::wall(fmt::now()));
        let names: Vec<&str> = steps.iter().take(3).map(|s| files[s.file].name.as_str()).collect();
        let text = match steps.len() {
            0 => "No file here fits yet".into(),
            n => format!("Fits {} here: {}{}", fmt::plural(n as u64, "file", "files"), names.join(", "), if n > 3 { "\u{2026}" } else { "" }),
        };
        d.found = Some((rule, text.clone()));
        text
    }

    fn draw_rule(&mut self, state: &Rc<RefCell<Draft>>) {
        let (when, any, dir) = {
            let d = state.borrow();
            (d.when.clone(), d.any, d.dir.clone())
        };
        let l = self.form.take(22.0);
        self.small_label(if when.len() < 2 { "Files like this" } else if any { "Files with any of these" } else { "Files with all of these" }, l);
        for (i, c) in when.iter().enumerate() {
            let mut r = self.form.take(34.0);
            self.f_gap(8.0);
            let x = r.cut_right(32.0);
            r.cut_right(4.0);
            let about = r.cut_left(if r.w < 420.0 { 128.0 } else { 178.0 });
            r.cut_left(8.0);
            let (_, label, hint) = ABOUT.iter().find(|a| a.0 == c.about).copied().unwrap_or(ABOUT[0]);
            let (set, now) = (state.clone(), c.about);
            self.pick_in(about, label, move |_| {
                let item = |a: &(About, &'static str, &str)| {
                    let (to, set) = (a.0, set.clone());
                    Item::plain(a.1, move |app| {
                        let field = {
                            let mut d = set.borrow_mut();
                            d.when[i].about = to;
                            VALUES[d.when[i].field]
                        };
                        app.form.set(field, "");
                        if !matches!(to, About::Kind | About::Folder) {
                            app.focus_field(field);
                        }
                    })
                    .on(to == now)
                };
                ABOUT.iter().map(item).collect()
            });
            match c.about {
                About::Folder => {}
                About::Kind => {
                    let text = kinds_text(&c.kinds);
                    let set = state.clone();
                    self.pick_in(r, if text.is_empty() { "Choose\u{2026}" } else { &text }, move |_| {
                        let kinds = set.borrow().when.get(i).map(|c| c.kinds.clone()).unwrap_or_default();
                        let item = |k: &(&'static str, &'static str)| {
                            let (word, set) = (k.0, set.clone());
                            Item::plain(k.1, move |_| {
                                let kinds = &mut set.borrow_mut().when[i].kinds;
                                if kinds.iter().any(|k| k == word) {
                                    kinds.retain(|k| k != word);
                                } else {
                                    kinds.push(word.into());
                                }
                            })
                            .on(kinds.iter().any(|x| x == k.0))
                        };
                        KINDS.iter().map(item).collect()
                    });
                }
                _ => {
                    self.field_in(r, VALUES[c.field], hint);
                    self.ui.describe(Wid::Field(VALUES[c.field]), |n| n.name = label.into());
                }
            }
            let set = state.clone();
            let id = self.on(move |_| {
                let mut d = set.borrow_mut();
                if d.when.len() > 1 {
                    d.when.remove(i);
                }
            });
            if when.len() > 1 {
                self.ui.icon_button(id, x, glyph::CLOSE, 9.0, "Leave this out", true, false);
                self.ui.focus_ring(id, x, 7.0);
            }
        }
        let r = self.form.take(30.0);
        let free = (0..VALUES.len()).find(|n| when.iter().all(|c| c.field != *n));
        let label = "Add a condition";
        let b = Rect { w: self.ui.button_width(label, true), ..r };
        let set = state.clone();
        let id = self.on(move |app| {
            let Some(field) = free else { return };
            app.form.set(VALUES[field], "");
            set.borrow_mut().when.push(Condition { about: About::Name, kinds: Vec::new(), field });
            app.focus_field(VALUES[field]);
        });
        self.ui.button(id, b, label, Some(glyph::ADD), Button::Quiet, free.is_some());
        if when.len() > 1 {
            let set = state.clone();
            self.form.at.y -= 35.0;
            let left = self.form.at;
            self.form.at = Rect::new(left.right() - 176.0, left.y, 176.0, 0.0);
            self.f_choice("", "", &["All of them", "Any"], any as usize, move |_, i| set.borrow_mut().any = i == 1);
            self.form.at = Rect::new(left.x, left.y + 35.0, left.w, 0.0);
        }
        self.f_gap(14.0);

        let l = self.form.take(20.0);
        self.small_label("Go to", l);
        let mut r = self.form.take(34.0);
        let choose = r.cut_right(self.ui.button_width("Choose\u{2026}", false));
        r.cut_right(6.0);
        let add = r.cut_right(34.0);
        r.cut_right(4.0);
        self.field_in(r, TO, "A folder in here, such as Invoices\\{year}");
        self.ui.describe(Wid::Field(TO), |n| n.name = "Go to".into());
        self.token_button(add, TO, TOKENS, App::folder_tokens);
        let from = dir.clone();
        let id = self.on(move |app| {
            let from = from.clone();
            app.pick_folder("Files go to\u{2026}", glyph::FOLDER, move |app, p| {
                let text = p.strip_prefix(&from).unwrap_or(&p).to_string_lossy().into_owned();
                app.form.set(TO, &text);
                app.focus_field(TO);
            })
        });
        self.ui.button(id, choose, "Choose\u{2026}", None, Button::Plain, true);
        self.f_gap(5.0);
        let to = self.form.text(TO).trim().replace('/', "\\");
        let whole = dir.join(&to);
        self.quiet_note(&if to.is_empty() { format!("They stay in \u{201c}{}\u{201d} without a folder", name_of(&dir)) } else { whole.to_string_lossy().into_owned() });
        self.f_gap(6.0);

        let l = self.form.take(20.0);
        self.small_label("New name", l);
        let mut r = self.form.take(34.0);
        let add = r.cut_right(34.0);
        r.cut_right(4.0);
        self.field_in(r, CALL, "Keep the old one");
        self.ui.describe(Wid::Field(CALL), |n| n.name = "New name".into());
        self.token_button(add, CALL, TOKENS, App::folder_tokens);
        self.f_gap(12.0);

        let l = self.form.take(20.0);
        self.small_label("Name of this rule", l);
        let r = self.form.take(34.0);
        let hint = self.drafted(&state.borrow()).map(|r| says(&r)).unwrap_or_else(|_| "Not needed".into());
        self.field_in(r, NAME, &hint);
        self.ui.describe(Wid::Field(NAME), |n| n.name = "Name of this rule".into());
        self.f_gap(8.0);
    }

    // Settings

    /// Folders with rules, and what those did by themselves.
    pub fn settings_tidy(&mut self) {
        self.f_head("Rules for tidying up");
        for i in 0..self.cfg.tidy.len() {
            let t = &self.cfg.tidy[i];
            let (name, dir, auto) = (name_of(&t.path), t.path.clone(), t.auto);
            let note = format!("{}  \u{b7}  {}", fmt::plural(t.rules.len() as u64, "rule", "rules"), dir.to_string_lossy());
            if self.f_skip(&[&name, &note, "tidy rules automatic by itself"]) {
                continue;
            }
            let mut r = self.f_row(54.0);
            let b = r.cut_right(35.0).center(32.0, 32.0);
            let id = self.on(move |app| {
                let old = app.cfg.tidy.remove(i);
                app.changed();
                app.toast_with(glyph::DELETE, format!("Removed the rules for \u{201c}{}\u{201d}", name_of(&old.path)), "Undo", move |app| {
                    app.cfg.tidy.insert(i.min(app.cfg.tidy.len()), old.clone());
                    app.changed();
                });
            });
            self.ui.icon_button(id, b, glyph::DELETE, 15.0, "Remove", true, false);
            self.ui.focus_ring(id, b, 6.0);
            let b = r.cut_right(35.0).center(32.0, 32.0);
            let id = self.on(move |app| app.tidy_up(dir.clone(), HashSet::new(), true));
            self.ui.icon_button(id, b, glyph::EDIT, 15.0, "Look at the rules", true, false);
            self.ui.focus_ring(id, b, 6.0);
            r.cut_right(10.0);
            let id = self.on(move |app| {
                if let Some(t) = app.cfg.tidy.get_mut(i) {
                    t.auto = !auto;
                }
                app.changed();
                app.keeper.again(app.ui.now);
            });
            let text = "By itself";
            let small = self.ui.f.small;
            let w = self.ui.c.measure(text, small);
            let s = r.cut_right(46.0 + w + 8.0);
            self.ui.hit(id, s);
            self.ui.switch(id, s, auto);
            self.ui.describe(id, |n| n.name = format!("Keep {name} tidy by itself"));
            let c2 = self.ui.t.text2;
            self.ui.small(text, s, c2);
            r.cut_right(12.0);
            self.f_label(&name, &note, r);
        }
        self.f_button("Keep a folder tidy", "Rules put its files into other folders, when you ask for it or by themselves", "Choose a folder\u{2026}", Button::Plain, |app| {
            app.pick_old_folder("Tidy up\u{2026}", glyph::BROOM, |app, dir| app.tidy_up(dir, HashSet::new(), true));
        });
        self.settings_put_away();
    }
}

#[cfg(test)]
mod tests {
    use super::super::stage::Stage;
    use super::*;

    impl Stage {
        fn tidy_with(&mut self, rules: bool) {
            let dir = self.1.clone();
            self.0.tidy_up(dir, HashSet::new(), rules);
            self.planned();
        }
        fn planned(&mut self) {
            self.settle();
            self.until(|a| a.tidying.as_ref().is_some_and(|t| t.plan.of.as_ref().is_some_and(|(h, s)| *h == a.how_tidy(t) && *s == t.stamp)));
        }
        fn rows(&self) -> Vec<String> {
            let t = self.0.tidying.as_ref().unwrap();
            let text = |r: &Row| match *r {
                Row::Folder(g) => format!("{}{}", t.plan.groups[g as usize].label, if t.plan.groups[g as usize].new { " (new)" } else { "" }),
                Row::File(g, s) => {
                    let s = &t.plan.groups[g as usize].steps[s as usize];
                    format!("  {} > {}", t.files[s.file].name, name_of(&s.to))
                }
                Row::Left => format!("{} stay", t.plan.left.len()),
                Row::Stays(n) => format!("  {}", t.files[t.plan.left[n as usize]].name),
            };
            t.rows.iter().map(text).collect()
        }
    }

    #[test]
    fn absolute_target_inside_source() {
        let s = Stage::new("tidy-self", &["Folder/a"]);
        let to = s.1.join("FOLDER/child").to_string_lossy().into_owned();
        let how = How::by(vec![Rule { when: vec![Test::Folder(true)], to, ..Default::default() }]);
        let seen = look(&s.1).unwrap();
        assert!(work_out(&s.1, &seen.files, &how, &HashSet::new()).groups.is_empty());
    }

    #[test]
    fn exact_size() {
        let t = Test::LargerThan(1234567);
        let (c, text) = condition(&t, 0);
        assert_eq!(test(&c, &text), Ok(t));
    }

    #[test]
    fn invalid_days() {
        let mut s = Stage::new("invalid-days", &["recent.txt"]);
        s.tidy_with(false);
        s.write(DAYS, "3x");
        s.planned();
        assert!(!s.0.can_tidy());
        assert!(s.0.tidying.as_ref().unwrap().plan.bad.is_some());
    }

    #[test]
    fn by_type_and_back_again() {
        let mut s = Stage::new("tidy-type", &["b.jpg", "a.png", "notes.txt", "Shortcut.lnk", ".hidden", "film.mp4.crdownload", "film.mp4", "setup.exe", "odd", "images\\A.png", "Work\\keep.txt"]);
        let before = s.on_disk();
        s.tidy_with(false);
        assert_eq!(s.rows(), ["Documents (new)", "  notes.txt > notes.txt", "images", "  a.png > a (2).png", "  b.jpg > b.jpg", "Other (new)", "  odd > odd", "Programs (new)", "  setup.exe > setup.exe", "1 stay"]);
        assert!(s.0.can_tidy());
        // One of them stays after all.
        let at = s.rows().iter().position(|r| r.contains("odd >")).unwrap() as u32;
        s.0.tidy_press(at, Press::Open);
        s.0.accept_dialog();
        s.until(|a| !a.undo.is_empty() && !a.toasts.is_empty());
        assert!(s.0.toasts[0].text().contains("Tidied up 4 files"), "{}", s.0.toasts[0].text());
        let after = s.on_disk();
        assert_eq!(after, [".hidden = .hidden", "Documents\\notes.txt = notes.txt", "Programs\\setup.exe = setup.exe", "Shortcut.lnk = Shortcut.lnk", "Work\\keep.txt = Work\\keep.txt", "film.mp4 = film.mp4", "film.mp4.crdownload = film.mp4.crdownload", "images\\A.png = images\\A.png", "images\\a (2).png = a.png", "images\\b.jpg = b.jpg", "odd = odd"]);
        assert!(!s.1.join("Other").exists());
        s.settle();
        s.0.undo();
        s.until(|a| a.redo.len() == 1);
        s.settle();
        assert_eq!(s.on_disk(), before);
        // The folders it needed are gone again, and the one that was there stays.
        assert!(!s.1.join("Documents").exists() && !s.1.join("Programs").exists() && s.1.join("images").exists());
        s.0.redo();
        s.until(|a| a.undo.len() == 1);
        s.settle();
        assert_eq!(s.on_disk(), after);
        // A folder that somebody put something in stays when it is taken back.
        std::fs::write(s.1.join("Documents\\more.txt"), "more").unwrap();
        s.0.undo();
        s.until(|a| a.redo.len() == 1);
        s.settle();
        assert!(s.1.join("Documents\\more.txt").exists() && s.1.join("notes.txt").exists() && !s.1.join("Programs").exists());
    }

    #[test]
    fn rules_of_a_folder() {
        let mut s = Stage::new("tidy-rules", &["Invoice 1.pdf", "letter.pdf", "a.jpg", "IMG_7.jpg", "song.mp3"]);
        s.tidy_with(true);
        assert_eq!(s.rows(), ["5 stay"]);
        assert!(!s.0.can_tidy());
        // One that is ready-made, and one of somebody's own that comes first.
        let items = s.0.rule_items(&s.1);
        assert!(items.iter().any(|i| i.label == "Images"));
        let example = tidy::examples().into_iter().find(|r| r.name == "Images").unwrap();
        let dir = s.1.clone();
        s.0.change_rules(&dir, |v| v.push(Rule { on: true, ..example }));
        s.planned();
        assert_eq!(s.rows()[0], "Images (new)");
        assert!(s.0.rule_items(&s.1).iter().all(|i| i.label != "Images"), "it is there already");
        s.0.edit_rule(dir.clone(), None, Rule::default());
        s.frame();
        let ready = |s: &Stage| s.0.dialogs.last().is_some_and(|d| d.is_ready(&s.0));
        assert!(!ready(&s), "it says nothing yet");
        // The first condition becomes a part of the name.
        let said = s.0.form.text("tidy_v0").to_string();
        assert_eq!(said, "");
        s.0.dismiss_dialog();
        s.0.edit_rule(dir.clone(), None, Rule { when: vec![Test::NameHas("invoice".into()), Test::Ext(vec!["pdf".into()])], ..Default::default() });
        s.frame();
        assert_eq!((s.0.form.text("tidy_v0"), s.0.form.text("tidy_v1")), ("invoice", "pdf"));
        assert!(!ready(&s), "it doesn't say where to");
        s.write(TO, "Papers/{year}");
        s.write(CALL, "Bill {name}");
        assert!(ready(&s));
        s.write("tidy_v1", " ");
        assert!(!ready(&s));
        s.write("tidy_v1", ".PDF, *.docx");
        s.0.accept_dialog();
        let rule = s.0.rules_of(&dir)[1].clone();
        assert_eq!(rule.when, [Test::NameHas("invoice".into()), Test::Ext(vec!["pdf".into(), "docx".into()])]);
        assert_eq!((rule.to.as_str(), rule.rename.as_str(), rule.on), ("Papers\\{year}", "Bill {name}", true));
        assert_eq!((says(&rule).as_str(), does(&rule).as_str()), ("Name has \u{201c}invoice\u{201d}, PDF, DOCX", "\u{2192} Papers\\{year}\\Bill {name}"));
        s.planned();
        let year = fmt::local(fmt::now()).unwrap().wYear;
        assert_eq!(s.rows(), ["Images (new)", "  a.jpg > a.jpg", "  IMG_7.jpg > IMG_7.jpg", &format!("Papers\\{year} (new)"), "  Invoice 1.pdf > Bill Invoice 1.pdf", "2 stay"]);
        // Closing keeps the rules, and starts what works by itself.
        s.0.set_tidying(|t| t.auto = true);
        s.0.dismiss_dialog();
        assert!(s.0.tidying.is_none() && s.0.cfg.tidy.len() == 1 && s.0.cfg.tidy[0].auto && s.0.keeper.next.is_some());
        s.0.keeper = Default::default();
        s.0.cfg.tidy[0].auto = false;
        // Without any rules there is nothing left to remember.
        s.tidy_with(false);
        assert!(s.0.tidying.as_ref().unwrap().by_rules, "a folder with rules starts with them");
        s.0.change_rules(&dir, |v| v.clear());
        s.0.dismiss_dialog();
        assert!(s.0.cfg.tidy.is_empty());
    }

    #[test]
    fn only_what_is_selected_and_old_enough() {
        let mut s = Stage::new("tidy-some", &["1.txt", "2.txt", "3.txt"]);
        let i = s.0.here().list.find("2.txt".as_ref()).unwrap();
        s.0.here_mut().pick_only(i);
        s.0.tidy();
        s.planned();
        assert_eq!(s.rows(), ["Documents (new)", "  2.txt > 2.txt"]);
        s.0.set_tidying(|t| t.only = false);
        s.planned();
        assert_eq!(s.rows().len(), 4);
        s.write(DAYS, "3");
        s.planned();
        assert_eq!(s.rows(), ["3 stay"]);
        s.write(DAYS, "0");
        s.write(INTO, "{kind}\\{nothing}");
        s.planned();
        // What can't be read yet leaves the last good plan on screen, but can't be used.
        assert!(s.0.tidying.as_ref().unwrap().plan.bad.is_some() && !s.0.can_tidy());
        s.write(INTO, "{first}/{ext}");
        s.planned();
        assert_eq!(s.rows()[0], "#\\txt (new)");
    }

    #[test]
    fn numbers_people_type() {
        assert_eq!([read_days("30"), read_days("2 weeks"), read_days("1 Month"), read_days("1.5 y"), read_days("0"), read_days("soon")], [Some(30), Some(14), Some(30), Some(548), None, None]);
        assert_eq!([read_size("100"), read_size("1,5 GB"), read_size("20kb"), read_size("12 b"), read_size("MB")], [Some(100 << 20), Some(3 << 29), Some(20 << 10), Some(12), None]);
        let names: HashSet<String> = ["a.txt", "a (2).txt", "folder.old"].map(String::from).into();
        assert_eq!(free(&names, "A.txt".into(), false), "A (3).txt");
        assert_eq!(free(&names, "Folder.old".into(), true), "Folder.old (2)");
        assert_eq!(free(&names, "b".into(), false), "b");
    }

    #[test]
    fn conditions_survive_the_dialog() {
        let all = [Test::Kind(vec!["image".into(), "video".into()]), Test::Ext(vec!["tar.gz".into(), "zip".into()]), Test::NameHas("a*b".into()), Test::Matches("^x+$".into()), Test::LargerThan(100 << 20), Test::SmallerThan(5 << 10), Test::OlderThan(1), Test::NewerThan(90), Test::Folder(true)];
        for t in all {
            let (c, text) = condition(&t, 0);
            assert_eq!(test(&c, &text), Ok(t));
        }
        assert!(test(&Condition { about: About::Fits, kinds: vec![], field: 0 }, "(").is_err());
    }

    #[test]
    fn some_folders_are_better_left_alone() {
        let s = Stage::new("tidy-care", &["Cargo.toml", "main.rs"]);
        assert!(look(&s.1).unwrap().care.is_some_and(|c| c.contains("project")));
        assert!(look(Path::new(&std::env::var("SystemRoot").unwrap())).unwrap().care.is_some_and(|c| c.contains("Programs")));
        let s = Stage::new("tidy-fine", &["letter.txt"]);
        assert_eq!(look(&s.1).unwrap().care, None);
    }
}
