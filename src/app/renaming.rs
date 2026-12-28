//! New names for many files at once, with a preview that follows every key.
//!
//! The `rename` crate works the names out and never touches a file. Here is the dialog around it,
//! what it needs to know about the files, and the renaming itself, which happens in one go so that
//! undo takes all of it back.

use std::cmp::Reverse;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use connect::Cancel;
use fileops::Progress;
use gfx::{Align, FxMap, Rect};
use rename::{Bad, Case, Date, Detail, File, Part, Problem, Recipe, Renamed};

use super::dialog::Dialog;
use super::jobs::{name_of, things};
use super::menu::Item;
use super::place::Place;
use super::undo::Change;
use super::{App, Focus};
use crate::helper::{Ask, Role, Tell};
use crate::sys::{fmt, kind, sort};
use crate::ui::{glyph, Button, Cursor, Wid};

const PATTERN: &str = "rename_pattern";
const FIND: &str = "rename_find";
const WITH: &str = "rename_with";
const START: &str = "rename_start";
const STEP: &str = "rename_step";
const DIGITS: &str = "rename_digits";

const ROW: f32 = 30.0;
const HEAD: f32 = 32.0;
/// So many names are worked out between two frames. More than that happens on a worker.
const DIRECT: usize = 3000;
/// How many recipes are remembered.
pub const RECENT: usize = 8;

/// Patterns that are good as they are.
const READY: [(&str, &str); 7] = [
    ("Old name and number", "{name} {n}"),
    ("Date and old name", "{date} {name}"),
    ("Folder and number", "{folder} {n}"),
    ("Photos by the time they were taken", "{taken:yyyy-mm-dd hh.nn.ss}"),
    ("Photos by day, with a number", "{taken:yyyy-mm-dd} {n}"),
    ("Songs by track and title", "{track:2} {title}"),
    ("Songs by artist and title", "{artist} - {title}"),
];

/// The order in which files are counted.
#[derive(Clone, Copy, PartialEq, Debug)]
enum By {
    List,
    Name,
    Oldest,
    Newest,
    Taken,
}

impl By {
    const ALL: [By; 5] = [By::List, By::Name, By::Oldest, By::Newest, By::Taken];
    fn label(self) -> &'static str {
        match self {
            By::List => "As listed",
            By::Name => "By name",
            By::Oldest => "Oldest first",
            By::Newest => "Newest first",
            By::Taken => "Date taken",
        }
    }
}

/// What the files said about themselves, by their position in the list at the start.
#[derive(Clone, Default)]
struct Found(FxMap<(usize, Detail), String>);

impl Found {
    fn taken(&self, file: usize) -> Option<Date> {
        moment(self.0.get(&(file, Detail::Taken))?)
    }
}

/// The same for a list that has been put in another order.
struct Sorted<'a>(&'a Found, &'a [usize], Date);

impl rename::Details for Sorted<'_> {
    fn text(&self, file: usize, what: Detail) -> Option<String> {
        self.0 .0.get(&(*self.1.get(file)?, what)).cloned()
    }
    fn taken(&self, file: usize) -> Option<Date> {
        self.0.taken(*self.1.get(file)?)
    }
    fn today(&self) -> Date {
        self.2
    }
}

/// The new names, and what they were worked out from.
#[derive(Default)]
struct Plan {
    of: Option<(Recipe, u32)>,
    rows: Vec<Renamed>,
    bad: Option<Bad>,
    changed: usize,
    /// Rows that stand in the way.
    wrong: Vec<usize>,
    /// How many files don't have what the pattern asks for, and what that is.
    without: usize,
    lacks: Option<Detail>,
}

/// The dialog that is open.
pub struct Batch {
    run: u32,
    pane: u32,
    /// The files as they were listed, and where each one was.
    all: Arc<Vec<File>>,
    rows: Vec<usize>,
    /// When they aren't on this PC: the account, and what it calls them.
    account: Option<(String, Vec<connect::Item>)>,
    folders: usize,
    /// The order they are counted in: positions in `all`, and the files themselves.
    ids: Arc<Vec<usize>>,
    files: Arc<Vec<File>>,
    by: By,
    /// Everything in the folders of these files. Empty until they have been read.
    names: Option<Arc<HashSet<String>>>,
    found: Arc<Found>,
    asked: Vec<Detail>,
    waiting: Vec<u32>,
    /// Files whose details have been read, and how many there are.
    read: (usize, usize),
    /// Everything that isn't typed.
    set: Recipe,
    /// Goes up when the same recipe may give other names.
    stamp: u32,
    today: Date,
    plan: Plan,
    busy: bool,
    /// How high the options came out, for keeping them in place while the names scroll.
    left_h: f32,
    /// How far down the names start.
    names_at: f32,
    next: Wid,
    /// The problem that was looked at last.
    at: Option<usize>,
}

fn key(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\").to_uppercase()
}

fn date(t: fmt::Ticks) -> Date {
    fmt::local(t).map_or_else(Date::default, |s| Date { year: s.wYear, month: s.wMonth as u8, day: s.wDay as u8, hour: s.wHour as u8, minute: s.wMinute as u8, second: s.wSecond as u8 })
}

/// A date the way the helper writes it: "20240503101112".
fn moment(s: &str) -> Option<Date> {
    let n = |a: usize, b: usize| s.get(a..b)?.parse::<u16>().ok();
    Some(Date { year: n(0, 4)?, month: n(4, 6)? as u8, day: n(6, 8)? as u8, hour: n(8, 10)? as u8, minute: n(10, 12)? as u8, second: n(12, 14)? as u8 })
}

/// Nobody can give several files one name. A name without anything that tells them apart gets a
/// number, as Windows does it.
fn with_number(r: &Recipe, files: usize) -> Option<Recipe> {
    (files > 1 && !r.pattern.trim().is_empty() && !r.pattern.contains(['{', '}'])).then(|| Recipe { pattern: format!("{} {{n}}", r.pattern.trim_end()), ..r.clone() })
}

/// What a recipe does, in a few words.
fn summary(r: &Recipe) -> String {
    let mut parts = Vec::new();
    if !r.pattern.is_empty() {
        parts.push(r.pattern.clone());
    }
    if !r.find.is_empty() {
        parts.push(if r.with.is_empty() { format!("without \u{201c}{}\u{201d}", r.find) } else { format!("\u{201c}{}\u{201d} \u{2192} \u{201c}{}\u{201d}", r.find, r.with) });
    }
    parts.extend(match r.case {
        Case::Keep => None,
        c => Some(CASES[c as usize].to_string()),
    });
    parts.extend(match r.extension_case {
        Case::Keep => None,
        c => Some(format!("extension in {}", if c == Case::Upper { "capitals" } else { "small letters" })),
    });
    if r.clean {
        parts.push("tidy spaces".into());
    }
    capital_first(&parts.join(", "))
}

fn capital_first(s: &str) -> String {
    match s.chars().next() {
        Some(c) if s.starts_with("without") || s.starts_with("extension") || s.starts_with("tidy") => c.to_uppercase().chain(s.chars().skip(1)).collect(),
        _ => s.into(),
    }
}

const CASES: [&str; 5] = ["As they are", "lower case", "UPPER CASE", "Every Word", "First word"];
const CASE: [Case; 5] = [Case::Keep, Case::Lower, Case::Upper, Case::Title, Case::Sentence];

/// Where two names differ, as byte ranges in the new one.
fn difference(old: &str, new: &str) -> (usize, usize) {
    let front: usize = old.chars().zip(new.chars()).take_while(|(a, b)| a == b).map(|(a, _)| a.len_utf8()).sum();
    let back: usize = old[front..].chars().rev().zip(new[front..].chars().rev()).take_while(|(a, b)| a == b).map(|(a, _)| a.len_utf8()).sum();
    (front, new.len() - back)
}

/// Things inside a folder that gets a new name as well have to go first. Each part of the answer
/// can be renamed at once.
fn layers(pairs: Vec<(PathBuf, PathBuf)>) -> Vec<Vec<(PathBuf, PathBuf)>> {
    let from: HashSet<String> = pairs.iter().map(|p| key(&p.0)).collect();
    let mut out: Vec<Vec<(PathBuf, PathBuf)>> = Vec::new();
    for p in pairs {
        let depth = p.0.ancestors().skip(1).filter(|a| from.contains(&key(a))).count();
        if out.len() <= depth {
            out.resize_with(depth + 1, Vec::new);
        }
        out[depth].push(p);
    }
    out.reverse();
    out.retain(|l| !l.is_empty());
    out
}

fn work_out(files: &[File], details: &Sorted, recipe: &Recipe, names: &HashSet<String>) -> Plan {
    let mut plan = Plan::default();
    match rename::plan(files, recipe, details, &|p| names.contains(&key(p))) {
        Ok(rows) => {
            plan.changed = rows.iter().filter(|r| r.changed).count();
            plan.wrong = (0..rows.len()).filter(|&i| rows[i].problem.is_some()).collect();
            plan.without = rows.iter().filter(|r| r.missing.is_some()).count();
            plan.lacks = rows.iter().find_map(|r| r.missing);
            plan.rows = rows;
        }
        Err(bad) => plan.bad = Some(bad),
    }
    plan
}

impl Batch {
    fn arrange(&mut self) {
        let mut ids: Vec<usize> = (0..self.all.len()).collect();
        let (all, found) = (&self.all, &self.found);
        match self.by {
            By::List => (),
            By::Name => ids.sort_by(|&a, &b| {
                let name = |i: usize| all[i].path.file_name().unwrap_or_default().as_encoded_bytes();
                sort::natural(name(a), name(b))
            }),
            By::Oldest => ids.sort_by_key(|&i| all[i].modified),
            By::Newest => ids.sort_by_key(|&i| Reverse(all[i].modified)),
            By::Taken => ids.sort_by_key(|&i| found.taken(i).unwrap_or(all[i].modified)),
        }
        self.files = if self.by == By::List { all.clone() } else { Arc::new(ids.iter().map(|&i| all[i].clone()).collect()) };
        self.ids = Arc::new(ids);
        self.stamp += 1;
        self.at = None;
    }

    /// Takes a new plan. While something is half typed, the last good names stay on screen.
    fn follow(&mut self, mut plan: Plan) {
        if plan.bad.is_some() {
            plan.rows = std::mem::take(&mut self.plan.rows);
        }
        if self.at.is_some_and(|i| !plan.wrong.contains(&i)) {
            self.at = None;
        }
        self.plan = plan;
    }
}

impl App {
    pub fn bulk_rename(&mut self) {
        let p = self.here();
        let account = match &p.place {
            Place::Cloud { account, .. } if p.caps.rename => Some(account.clone()),
            _ if p.on_disk() => None,
            _ => return self.toast(glyph::RENAME, "Names can\u{2019}t be changed here"),
        };
        // Without a selection it is about every file in the list.
        let chosen = if p.picked.count > 0 { p.chosen() } else { (0..p.len()).filter(|&i| !p.entry(i).is_dir()).collect() };
        if chosen.is_empty() {
            return self.toast(glyph::RENAME, "There is nothing to rename here");
        }
        let files: Vec<File> = chosen
            .iter()
            .map(|&i| {
                let e = p.entry(i);
                File { path: p.path(i), dir: e.is_dir(), size: e.known_size().unwrap_or(0), created: date(e.created), modified: date(e.modified) }
            })
            .collect();
        let rows: Vec<usize> = chosen.iter().map(|&i| p.row(i)).collect();
        let (pane, title) = (p.id, format!("Rename {}", things(&files.iter().map(|f| f.path.clone()).collect::<Vec<_>>())));
        let mut dirs: Vec<PathBuf> = files.iter().filter_map(|f| f.path.parent().map(Path::to_path_buf)).collect();
        dirs.sort();
        dirs.dedup();
        // Files of an account are all in the folder that is open.
        let names = account.is_some().then(|| Arc::new((0..p.list.len()).map(|i| key(Path::new(&*p.list.name(i)))).collect()));
        let account = account.map(|a| (a, rows.iter().filter_map(|&r| p.list.remote.get(r).cloned()).collect::<Vec<_>>()));
        if account.as_ref().is_some_and(|a| a.1.len() != files.len()) {
            return;
        }
        let run = self.id();
        let all = Arc::new(files);
        self.renaming = Some(Box::new(Batch {
            run,
            pane,
            rows,
            account,
            folders: dirs.len(),
            ids: Arc::new((0..all.len()).collect()),
            files: all.clone(),
            all,
            by: By::List,
            names,
            found: Arc::default(),
            asked: Vec::new(),
            waiting: Vec::new(),
            read: (0, 0),
            set: Recipe::default(),
            stamp: 0,
            today: date(fmt::now()),
            plan: Plan::default(),
            busy: false,
            left_h: 0.0,
            names_at: 0.0,
            next: Wid::None,
            at: None,
        }));
        if self.renaming.as_ref().is_some_and(|b| b.names.is_none()) {
            self.work.run(
                move || {
                    let entries = dirs.iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten().flatten();
                    entries.map(|e| key(&e.path())).collect::<HashSet<String>>()
                },
                move |app, names| {
                    if let Some(b) = app.renaming.as_mut().filter(|b| b.run == run) {
                        b.names = Some(Arc::new(names));
                        b.stamp += 1;
                    }
                },
            );
        }
        let mut d = Dialog::new(title, glyph::RENAME, App::draw_renaming)
            .wide(1060.0)
            .ready(App::can_rename)
            .ok("Rename", App::rename_batch)
            .dismissed(|app| {
                if let Some(b) = app.renaming.take() {
                    app.stop_reading(&b);
                    let recipe = app.recipe_typed(&b);
                    app.remember_recipe(recipe);
                }
            });
        for name in [PATTERN, FIND, WITH, START, STEP, DIGITS] {
            d = d.field(name, "");
        }
        d.footer = Some(Rc::new(App::draw_renaming_footer));
        self.open_dialog(d);
    }

    /// The recipe as it stands in the dialog.
    fn recipe_typed(&self, b: &Batch) -> Recipe {
        let number = |name: &str| self.said(name).trim().parse::<i64>().ok();
        Recipe {
            pattern: self.said(PATTERN),
            find: self.said(FIND),
            with: self.said(WITH),
            start: number(START).unwrap_or(1),
            step: number(STEP).unwrap_or(1),
            digits: number(DIGITS).unwrap_or(0).clamp(0, 20) as usize,
            ..b.set.clone()
        }
    }

    fn can_rename(&self) -> bool {
        let Some(b) = &self.renaming else { return false };
        let typed = self.recipe_typed(b);
        let recipe = with_number(&typed, b.files.len()).unwrap_or(typed);
        let p = &b.plan;
        b.waiting.is_empty() && p.bad.is_none() && p.wrong.is_empty() && p.changed > 0 && p.of.as_ref().is_some_and(|(r, s)| *r == recipe && *s == b.stamp)
    }

    /// Brings the preview up to date with what is typed.
    fn plan_names(&mut self) {
        let Some(mut b) = self.renaming.take() else { return };
        let typed = self.recipe_typed(&b);
        let recipe = with_number(&typed, b.files.len()).unwrap_or(typed);
        self.read_details(&mut b, &recipe);
        let now = (recipe, b.stamp);
        if let Some(names) = b.names.clone().filter(|_| !b.busy && b.plan.of.as_ref() != Some(&now)) {
            let (files, ids, found, today, run) = (b.files.clone(), b.ids.clone(), b.found.clone(), b.today, b.run);
            let job = move || Plan { of: Some(now.clone()), ..work_out(&files, &Sorted(&found, &ids, today), &now.0, &names) };
            if b.files.len() <= DIRECT {
                b.follow(job());
            } else {
                b.busy = true;
                self.work.run(job, move |app, plan| {
                    if let Some(b) = app.renaming.as_mut().filter(|b| b.run == run) {
                        b.busy = false;
                        b.follow(plan);
                    }
                });
            }
        }
        self.renaming = Some(b);
    }

    /// Reads what the recipe needs to know from the files themselves.
    fn read_details(&mut self, b: &mut Batch, recipe: &Recipe) {
        let mut need = rename::needs(recipe);
        if b.by == By::Taken && !need.contains(&Detail::Taken) {
            need.push(Detail::Taken);
        }
        need.retain(|d| !b.asked.contains(d));
        if need.is_empty() {
            return;
        }
        b.asked.extend(&need);
        if b.account.is_some() {
            return;
        }
        let files: Vec<usize> = b.ids.iter().copied().filter(|&i| !b.all[i].dir).collect();
        if b.waiting.is_empty() {
            b.read = (0, 0);
        }
        b.read.1 += files.len();
        // The helper starts with what came last, and the top of the list matters most.
        for part in files.chunks(12).rev() {
            let (run, ids, want) = (b.run, part.to_vec(), need.clone());
            let paths = part.iter().map(|&i| b.all[i].path.clone()).collect();
            let mut mine = 0;
            let id = self.ask(Role::Shell, Ask::Details { paths, want: need.clone() }, move |app, tell, _| {
                let Some(b) = app.renaming.as_mut().filter(|b| b.run == run) else { return false };
                if mine == 0 {
                    mine = ids.len();
                    b.read.0 += mine;
                }
                if let Tell::Details(rows) = tell {
                    let found = Arc::make_mut(&mut b.found);
                    for (i, row) in ids.iter().zip(rows) {
                        for (d, text) in want.iter().zip(row).filter(|(_, t)| !t.is_empty()) {
                            found.0.insert((*i, *d), text);
                        }
                    }
                }
                b.waiting.pop();
                b.stamp += 1;
                if b.waiting.is_empty() && b.by == By::Taken {
                    b.arrange();
                }
                false
            });
            b.waiting.push(id);
        }
    }

    fn stop_reading(&mut self, b: &Batch) {
        for id in &b.waiting {
            self.forget(Role::Shell, *id);
        }
    }

    fn remember_recipe(&mut self, r: Recipe) {
        let plain = Recipe { start: r.start, step: r.step, digits: r.digits, regex: r.regex, match_case: r.match_case, first_only: r.first_only, part: r.part, per_folder: r.per_folder, with: r.with.clone(), ..Default::default() };
        if r == plain {
            return;
        }
        self.cfg.renames.retain(|x| *x != r);
        self.cfg.renames.insert(0, r);
        self.cfg.renames.truncate(RECENT);
        self.changed();
    }

    // What there is to choose

    fn use_recipe(&mut self, r: Recipe) {
        let number = |n: i64, usual: i64| if n == usual { String::new() } else { n.to_string() };
        for (name, text) in [(PATTERN, r.pattern.clone()), (FIND, r.find.clone()), (WITH, r.with.clone()), (START, number(r.start, 1)), (STEP, number(r.step, 1)), (DIGITS, number(r.digits as i64, 0))] {
            self.form.set(name, &text);
        }
        if let Some(b) = &mut self.renaming {
            b.set = r;
        }
        self.focus = Focus::Form;
        self.ui.focus = Wid::Field(PATTERN);
    }

    fn put_token(&mut self, field: &'static str, token: &str) {
        let now = self.ui.now;
        let f = self.form.fields.entry(field).or_default();
        // Coming here with Tab selects the whole field, and that isn't meant to be replaced.
        let at = if f.selection() == Some((0, f.text.len())) { f.text.len() } else { f.caret };
        f.select(at, at);
        f.insert(token);
        f.touched = now;
        self.focus = Focus::Form;
        self.ui.focus = Wid::Field(field);
    }

    fn token_items(field: &'static str) -> Vec<Item> {
        let item = |t: &&'static str| {
            let t = *t;
            let what = rename::TOKENS.iter().find(|x| x.0 == t).map_or("", |x| x.1);
            Item::plain(what, move |app| app.put_token(field, t)).keys(t)
        };
        let some = |list: &[&'static str]| list.iter().map(item).collect::<Vec<_>>();
        let mut v = some(&["{name}", "{n}", "{date}", "{taken}", "{folder}"]);
        v.push(Item::sub("Dates", glyph::CALENDAR, some(&["{date}", "{created}", "{taken}", "{today}", "{date:yyyy-mm-dd}", "{taken:yyyy-mm-dd hh.nn.ss}"])).line());
        v.push(Item::sub("Photos and videos", glyph::PICTURE, some(&["{taken}", "{camera}", "{width}", "{height}", "{length}"])));
        v.push(Item::sub("Music", glyph::MUSIC, some(&["{title}", "{artist}", "{album}", "{track}", "{track:2}", "{length}"])));
        v.push(Item::sub("Documents and files", glyph::DOCUMENT, some(&["{title}", "{author}", "{size}", "{ext}"])));
        v.push(Item::sub("Part of the old name", glyph::CUT, some(&["{name:1-5}", "{name:3-}", "{name:-4}"])));
        v.push(Item::sub("Capital and small letters", glyph::FONT, some(&["{name|upper}", "{title|lower}", "{name|title}", "{name|sentence}", "{name|trim}"])));
        if field == PATTERN {
            let ready = READY.iter().map(|&(what, pattern)| {
                Item::plain(what, move |app| {
                    app.form.set(PATTERN, pattern);
                    app.put_token(PATTERN, "");
                })
                .keys(pattern)
            });
            v.push(Item::sub("Ready-made", glyph::STAR, ready.collect()).line());
        }
        v
    }

    // Drawing

    fn draw_renaming(&mut self) {
        self.plan_names();
        let whole = self.form.at;
        let Some(area) = self.dialog_scroll().map(|d| d.1) else { return };
        let Some(mut b) = self.renaming.take() else { return };
        let beside = whole.w >= 480.0;
        let (left_w, space) = if beside { ((whole.w * 0.37).clamp(232.0, 350.0), if whole.w < 700.0 { 14.0 } else { 22.0 }) } else { (whole.w, 0.0) };
        // The options stay where they are while the names go by. In a low window they scroll as far
        // as they have to.
        let from = if beside { area.y - (b.left_h - area.h).max(0.0).min(area.y - whole.y) } else { whole.y };
        self.form.at = Rect::new(whole.x, from, left_w, 0.0);
        self.draw_renaming_options(&mut b);
        b.left_h = self.form.at.y - from;
        if beside && self.reveal_stop {
            if let Some(f) = self.ui.focus_rect.filter(|f| f.x < whole.x + left_w && f.y > whole.y - 1.0) {
                self.reveal_stop = false;
                let (y, more) = (f.y - from, (b.left_h - area.h).max(0.0));
                let hidden = area.y - from;
                if y - 14.0 < hidden || y + f.h + 14.0 > hidden + area.h {
                    if let Some((scroll, _)) = self.dialog_scroll() {
                        scroll.to = if y - 14.0 < hidden { (y - 14.0).max(0.0) } else { (y + f.h + 14.0 - area.h).min(more) };
                    }
                }
            }
        }
        b.next = self.on(App::next_problem);

        let rows = b.files.len() as f32 * ROW + 8.0;
        let list = if beside {
            Rect::new(whole.x + left_w + space, area.y + 2.0, whole.w - left_w - space, area.h - 4.0)
        } else {
            self.f_gap(10.0);
            Rect::new(whole.x, self.form.at.y, whole.w, HEAD + rows)
        };
        b.names_at = if beside { HEAD + 2.0 } else { list.y - whole.y + HEAD };
        let top = whole.y + b.names_at;
        self.draw_names(&b, list, top, area);
        let least = 430.0f32.min(self.ui.c.size().1 - 150.0);
        let h = if beside { b.left_h.max(least).max(HEAD + rows + 4.0) } else { list.bottom() - whole.y };
        self.form.at = Rect::new(whole.x, whole.y + h, whole.w, 0.0);
        self.renaming = Some(b);
    }

    fn small_label(&mut self, text: &str, r: Rect) {
        let c = self.ui.t.text2;
        self.ui.small(text, r, c);
    }

    /// What is wrong with a field, right below it.
    fn field_problem(&mut self, b: &Batch, field: rename::Field) -> bool {
        let Some(why) = b.plan.bad.as_ref().filter(|x| x.field == field).map(|x| x.why.clone()) else { return false };
        let r = self.form.at;
        let (f, c) = (self.ui.f.small, self.ui.t.bad);
        let h = self.ui.para(&why, Rect::new(r.x + 2.0, r.y, r.w - 4.0, 0.0), f, 17.0, 3, Align::Left, c);
        self.ui.spoken_text(Rect::new(r.x, r.y, r.w, h), 0, &why, None);
        self.f_gap(h + 4.0);
        true
    }

    fn quiet_note(&mut self, text: &str) {
        let r = self.form.at;
        let (f, c) = (self.ui.f.small, self.ui.t.text3);
        let h = self.ui.para(text, Rect::new(r.x + 2.0, r.y, r.w - 4.0, 0.0), f, 17.0, 3, Align::Left, c);
        self.f_gap(h + 4.0);
    }

    /// A square button with letters on it that stays pressed.
    fn toggle_in(&mut self, r: Rect, text: &str, tip: &str, on: bool, f: impl Fn(&mut App) + 'static) {
        let id = self.on(f);
        let ui = &mut self.ui;
        ui.hit_with(id, r, Cursor::Arrow, Some(tip));
        ui.describe(id, |n| {
            n.name = tip.into();
            n.selected = Some(on);
        });
        if on {
            let c = ui.t.select;
            ui.c.round(r, 7.0, c);
        }
        ui.wash(id, r, 7.0);
        ui.focus_ring(id, r, 7.0);
        let c = if on { ui.t.link } else { ui.t.text2 };
        let style = ui.f.strong;
        ui.c.text(text, r, style, Align::Center, c);
    }

    fn token_button(&mut self, r: Rect, field: &'static str) {
        let id = Wid::Act(self.form.next());
        self.on(move |app| {
            // Whoever changes their mind goes on typing.
            app.ui.focus = Wid::Field(field);
            app.open_menu(App::token_items(field), r, id);
        });
        self.ui.icon_button(id, r, glyph::ADD, 14.0, "Put in the old name, a number, a date\u{2026}", true, false);
        self.ui.focus_ring(id, r, 7.0);
    }

    fn draw_renaming_options(&mut self, b: &mut Batch) {
        let files = b.files.len();
        let typed = self.recipe_typed(b);
        let numbered = with_number(&typed, files);
        let recipe = numbered.as_ref().unwrap_or(&typed);
        let gap = 8.0;

        // The new name
        let mut l = self.form.take(22.0);
        let recent = l.cut_right(26.0);
        self.small_label("New name", l);
        let some = !self.cfg.renames.is_empty();
        let id = self.on_drop_down(recent, |app| {
            let mut v = vec![Item::heading("Used before")];
            v.extend(app.cfg.renames.iter().map(|r| {
                let again = r.clone();
                Item::plain(summary(r), move |app| app.use_recipe(again.clone()))
            }));
            v
        });
        if some {
            self.ui.icon_button(id, recent.offset(0.0, -2.0), glyph::RECENT, 13.0, "Used before", true, false);
            self.ui.focus_ring(id, recent.offset(0.0, -2.0), 6.0);
        }
        let mut r = self.form.take(34.0);
        let add = r.cut_right(34.0);
        r.cut_right(4.0);
        self.field_in(r, PATTERN, if files > 1 { "Keep the old names" } else { "Keep the old name" });
        self.ui.describe(Wid::Field(PATTERN), |n| n.name = "New name".into());
        self.on_edit(PATTERN, App::plan_names);
        self.token_button(add, PATTERN);
        self.f_gap(4.0);
        if !self.field_problem(b, rename::Field::Pattern) {
            let twice = b.plan.wrong.iter().any(|&i| matches!(b.plan.rows[i].problem, Some(Problem::Twice(_))));
            if numbered.is_some() {
                self.quiet_note("With a number, as no two names can be the same.");
            } else if twice && !typed.pattern.trim().is_empty() && !rename::counts(recipe) {
                self.f_link("Add a number, so that no two are the same", |app| {
                    let text = format!("{} {{n}}", app.form.text(PATTERN).trim_end());
                    app.form.set(PATTERN, &text);
                });
            }
        }
        self.f_gap(gap - 4.0);

        // Counting
        if rename::counts(recipe) {
            let l = self.form.take(20.0);
            let r = self.form.take(34.0);
            // Without much room, the order goes on a line of its own.
            let narrow = r.w < 290.0;
            const W: f32 = 56.0;
            for (i, (label, name, hint)) in [("Start at", START, "1"), ("Step", STEP, "1"), ("Digits", DIGITS, "Auto")].into_iter().enumerate() {
                let x = r.x + i as f32 * (W + 8.0);
                self.small_label(label, Rect::new(x, l.y, W, l.h));
                self.field_in(Rect::new(x, r.y, W, r.h), name, hint);
                self.ui.describe(Wid::Field(name), |n| n.name = label.into());
                self.on_edit(name, App::plan_names);
            }
            let o = if narrow {
                self.f_gap(8.0);
                self.form.take(34.0)
            } else {
                let x = 3.0 * (W + 8.0);
                self.small_label("Order", Rect::new(r.x + x, l.y, r.w - x, l.h));
                Rect::new(r.x + x, r.y, r.w - x, r.h)
            };
            let by = b.by;
            self.pick_in(o, by.label(), move |_| {
                let pick = |to: By| {
                    Item::plain(to.label(), move |app| {
                        if let Some(b) = &mut app.renaming {
                            b.by = to;
                            b.arrange();
                        }
                    })
                    .on(by == to)
                };
                By::ALL.map(pick).into()
            });
            self.f_gap(gap);
            if b.folders > 1 {
                self.f_check("Start again in every folder", b.set.per_folder, |app| app.set_recipe(|r| r.per_folder = !r.per_folder));
            }
        }

        // Find and replace
        let l = self.form.take(20.0);
        self.small_label("Find", l);
        let mut r = self.form.take(34.0);
        let (regex, _, case) = (r.cut_right(34.0), r.cut_right(4.0), r.cut_right(34.0));
        r.cut_right(4.0);
        self.field_in(r, FIND, "Text in the old name");
        self.ui.describe(Wid::Field(FIND), |n| n.name = "Find".into());
        self.on_edit(FIND, App::plan_names);
        self.toggle_in(case, "Aa", "Capital and small letters are different", b.set.match_case, |app| app.set_recipe(|r| r.match_case = !r.match_case));
        self.toggle_in(regex, ".*", "Regular expression", b.set.regex, |app| app.set_recipe(|r| r.regex = !r.regex));
        self.f_gap(4.0);
        self.field_problem(b, rename::Field::Find);
        self.f_gap(gap - 4.0);
        let l = self.form.take(20.0);
        self.small_label("Replace with", l);
        let mut r = self.form.take(34.0);
        let add = r.cut_right(34.0);
        r.cut_right(4.0);
        self.field_in(r, WITH, "Nothing");
        self.ui.describe(Wid::Field(WITH), |n| n.name = "Replace with".into());
        self.on_edit(WITH, App::plan_names);
        self.token_button(add, WITH);
        self.f_gap(4.0);
        if !self.field_problem(b, rename::Field::With) && b.set.regex {
            self.quiet_note("$1 is what the first pair of brackets found.");
        }
        if !typed.find.is_empty() {
            self.f_choice(if self.form.at.w < 290.0 { "" } else { "Look in" }, "", &["Name", "Extension", "Both"], b.set.part as usize, |app, i| app.set_recipe(|r| r.part = [Part::Name, Part::Extension, Part::Both][i]));
            self.f_check("Only the first one in each name", b.set.first_only, |app| app.set_recipe(|r| r.first_only = !r.first_only));
        }
        self.f_gap(gap - 4.0);

        // Letters
        let l = self.form.take(20.0);
        let r = self.form.take(34.0);
        let w = (r.w - 8.0) * 0.5;
        for (i, (label, at)) in [("Letters", b.set.case), ("Extension", b.set.extension_case)].into_iter().enumerate() {
            let x = r.x + i as f32 * (w + 8.0);
            self.small_label(label, Rect::new(x, l.y, w, l.h));
            let n = if i == 0 { 5 } else { 3 };
            let value = if i == 1 && at == Case::Keep { "As it is" } else { CASES[at as usize] };
            self.pick_in(Rect::new(x, r.y, w, r.h), value, move |_| {
                let pick = |k: usize| Item::plain(if i == 1 && k == 0 { "As it is" } else { CASES[k] }, move |app| app.set_recipe(|r| if i == 0 { r.case = CASE[k] } else { r.extension_case = CASE[k] })).on(CASE[k] == at);
                (0..n).map(pick).collect()
            });
        }
        self.f_gap(gap);
        self.f_check("Tidy up spaces and underscores", b.set.clean, |app| app.set_recipe(|r| r.clean = !r.clean));
    }

    fn set_recipe(&mut self, f: impl FnOnce(&mut Recipe)) {
        if let Some(b) = &mut self.renaming {
            f(&mut b.set);
        }
    }

    /// The names as they are and as they will be.
    fn draw_names(&mut self, b: &Batch, list: Rect, top: f32, area: Rect) {
        let (back, edge, c2, c3) = (self.ui.t.field, self.ui.t.border, self.ui.t.text2, self.ui.t.text3);
        self.ui.c.round(list, 10.0, back);
        self.ui.c.stroke(list, 10.0, edge);
        let inner = list.inset(12.0, 0.0);
        let arrow = 26.0;
        let icon = 26.0;
        // Without room for both names, only the new one is shown. Resting on it shows the other.
        let both = inner.w >= 340.0;
        let half = if both { ((inner.w - icon - arrow) * 0.5).floor() } else { inner.w - icon };
        let (x1, x2) = (inner.x + icon, inner.x + icon + if both { half + arrow } else { 0.0 });
        if both {
            self.ui.small("Now", Rect::new(x1, list.y, half, HEAD), c2);
        }
        self.ui.small("New name", Rect::new(x2, list.y, half, HEAD), c2);
        self.ui.c.line_h(list.x + 1.0, list.y + HEAD - 1.0, list.w - 2.0, edge);

        let clip = Rect::new(list.x, list.y + HEAD, list.w, list.h - HEAD - 1.0).and(&area);
        self.ui.c.push_clip(clip);
        let first = ((clip.y - top) / ROW).max(0.0) as usize;
        let last = (((clip.bottom() - top) / ROW).ceil().max(0.0) as usize).min(b.files.len());
        let body = self.ui.f.body;
        // Half-typed patterns leave the last names in place, but quieter.
        let pale = b.plan.bad.is_some();
        for i in first..last {
            let f = &b.files[i];
            let r = Rect::new(list.x + 4.0, top + 4.0 + i as f32 * ROW, list.w - 8.0, ROW);
            let old = name_of(&f.path);
            let ext = if f.dir { "" } else { f.path.extension().and_then(|e| e.to_str()).unwrap_or("") };
            let tail = if ext.is_empty() || ext.len() > 8 { 0 } else { ext.len() + 1 };
            let row = b.plan.rows.get(i);
            let (short, why) = match row.and_then(|r| r.problem.as_ref()) {
                Some(Problem::Name(why)) => ("Not allowed", why.clone()),
                Some(Problem::Twice(j)) => ("Twice", format!("\u{201c}{}\u{201d} would get the same name.", b.files.get(*j).map(|f| name_of(&f.path)).unwrap_or_default())),
                Some(Problem::Taken) => ("Taken", "Something else in this folder has this name.".into()),
                None => ("", String::new()),
            };
            let new = row.map(|r| r.name.as_str()).unwrap_or(&old);
            let id = self.on(|_| {});
            let tip = if why.is_empty() { format!("{old}\n{new}") } else { format!("{old}\n{new}\n{why}") };
            let ui = &mut self.ui;
            let (w1, w2) = (ui.c.measure(&old, body), ui.c.measure(new, body));
            let hot = (!both || w1 > half || w2 > half || !why.is_empty()).then_some(tip.as_str());
            ui.hit_with(id, r, Cursor::Arrow, hot);
            if b.at == Some(i) {
                let c = ui.t.bad.a(0.16);
                ui.c.round(r, 6.0, c);
            }
            let App { ui, icons, .. } = self;
            let at = Rect::new(inner.x, r.y, 18.0, r.h).center(18.0, 18.0);
            if f.dir {
                let c = ui.t.folder;
                icons.folder(ui, at, 18.0, c, None, 1.0);
            } else {
                icons.file(ui, at, 18.0, kind::of(ext.to_lowercase().as_bytes()), ext.as_bytes(), 1.0);
            }
            let line = |x: f32, w: f32| Rect::new(x, r.y, w, r.h);
            if both {
                ui.c.text_keep_end(&old, tail, line(x1, half), body, c2);
            }
            let changed = row.is_some_and(|r| r.changed);
            let c = if pale { c3 } else if !why.is_empty() { ui.t.bad } else if changed { ui.t.text } else { c3 };
            if changed && both {
                ui.c.icon(glyph::FORWARD, line(x1 + half, arrow), 10.0, c3);
            }
            let mut to = line(x2, half);
            if !short.is_empty() {
                let small = ui.f.small;
                let w = ui.c.measure(short, small) + 4.0;
                let q = to.cut_right(w);
                to.cut_right(8.0);
                ui.c.text(short, q, small, Align::Right, c);
            }
            let missing = row.and_then(|r| r.missing);
            if let Some(d) = missing {
                let text = if !b.waiting.is_empty() { "Reading\u{2026}".into() } else if both { format!("No {}, so it keeps its name", d.word()) } else { format!("{old} has no {}", d.word()) };
                ui.small(&text, to, c3);
            } else if row.is_some() {
                let tail = new.rfind('.').map_or(0, |d| new.len() - d);
                if changed && !pale && why.is_empty() && w2 <= to.w {
                    let (from, end) = difference(&old, new);
                    // When nothing of the old name is left, there is nothing to point out.
                    if from < end && (from + (new.len() - end).saturating_sub(tail)) * 3 >= new.len() - tail {
                        ui.marks(new, &[(from, end)], to, body);
                    }
                }
                ui.c.text_keep_end(new, if tail > 9 || f.dir { 0 } else { tail }, to, body, c);
            }
            let said = if changed { format!("{old} becomes {new}. {why}") } else { format!("{old} stays") };
            ui.describe(id, |n| n.name = said);
        }
        self.ui.c.pop_clip();
    }

    fn draw_renaming_footer(&mut self, r: Rect) {
        let Some(b) = self.renaming.take() else { return };
        let (p, c2) = (&b.plan, self.ui.t.text2);
        let all = b.files.len() as u64;
        if !b.waiting.is_empty() {
            let text = format!("Reading details\u{2026} {} of {}", fmt::count(b.read.0 as u64), fmt::count(b.read.1 as u64));
            self.ui.small(&text, r, c2);
        } else if !p.wrong.is_empty() {
            let label = match p.wrong.len() {
                1 => "1 name doesn\u{2019}t work".into(),
                n => format!("{} names don\u{2019}t work", fmt::count(n as u64)),
            };
            let w = self.ui.button_width(&label, true).min(r.w);
            self.ui.button(b.next, Rect { w, ..r }, &label, Some(glyph::WARNING), Button::Quiet, true);
        } else if p.bad.is_none() && p.of.is_some() {
            let mut text = match p.changed as u64 {
                0 => "Nothing changes yet".to_string(),
                n if n == all && n == 1 => "It gets a new name".into(),
                n if n == all => format!("All {} get a new name", fmt::count(n)),
                n => format!("{} of {} get a new name", fmt::count(n), fmt::count(all)),
            };
            if let Some(d) = p.lacks.filter(|_| p.changed > 0) {
                let a = if d.word().starts_with('a') { "an" } else { "a" };
                text += &format!(", {} without {a} {}", fmt::count(p.without as u64), d.word());
            }
            self.ui.small(&text, r, c2);
        }
        self.renaming = Some(b);
    }

    fn next_problem(&mut self) {
        let Some(b) = &mut self.renaming else { return };
        let Some(&first) = b.plan.wrong.first() else { return };
        let to = b.at.and_then(|at| b.plan.wrong.iter().copied().find(|&i| i > at)).unwrap_or(first);
        b.at = Some(to);
        let y = b.names_at + to as f32 * ROW;
        if let Some((scroll, _)) = self.dialog_scroll() {
            scroll.reveal(y, ROW, 90.0);
        }
    }

    // Doing it

    fn rename_batch(&mut self) {
        let Some(b) = self.renaming.take() else { return };
        self.stop_reading(&b);
        let recipe = self.recipe_typed(&b);
        self.remember_recipe(recipe);
        let Batch { pane, all, rows, account, ids, files, plan, .. } = *b;
        let changed: Vec<usize> = (0..files.len()).filter(|&i| plan.rows.get(i).is_some_and(|r| r.changed)).collect();
        if let Some((account, items)) = account {
            let list = changed.iter().map(|&i| (items[ids[i]].clone(), plan.rows[i].name.clone())).collect();
            return self.rename_many_remote(account, list);
        }
        // The new names show at once where the list isn't read again right away, as in a search.
        let now: Vec<(usize, PathBuf, String)> = changed.iter().map(|&i| (rows[ids[i]], all[ids[i]].path.clone(), plan.rows[i].name.clone())).collect();
        let pairs: Vec<(PathBuf, PathBuf)> = now.iter().map(|(_, from, name)| (from.clone(), from.with_file_name(name))).collect();
        let items = fmt::plural(pairs.len() as u64, "item", "items");
        self.rename_job(format!("Renaming {items}"), layers(pairs), move |app, done, wrong| {
            if !done.is_empty() {
                if let Some(p) = app.pane_by_id(pane).filter(|_| wrong.is_none()) {
                    for (row, from, name) in &now {
                        if *row < p.list.len() && p.list.path(*row) == *from {
                            p.list.rename(*row, name);
                        }
                    }
                }
                let new: Vec<PathBuf> = done.iter().flatten().map(|p| p.1.clone()).collect();
                app.want_paths(&new);
                let dirs = Change::Renamed(done.iter().flatten().cloned().collect()).dirs();
                app.touch(&dirs);
                for part in done {
                    let olds: Vec<PathBuf> = part.iter().map(|p| p.0.clone()).collect();
                    app.did(format!("renaming {}", things(&olds)), Change::Renamed(part));
                }
            }
            match wrong {
                Some((e, pairs)) => app.rename_failed(e, pairs),
                None => app.toast_with(glyph::RENAME, format!("Renamed {items}"), "Undo", App::undo),
            }
        });
    }

    /// The same for files in an account, one after the other.
    fn rename_many_remote(&mut self, account: String, list: Vec<(connect::Item, String)>) {
        let (cancel, total) = (Cancel::new(), list.len());
        let job = self.own_job(format!("Renaming {}", fmt::plural(total as u64, "item", "items")), glyph::RENAME, cancel.clone());
        let (tx, id) = (self.work.tx.clone(), account.clone());
        self.on_account(
            &account,
            move |p| {
                let mut done = 0;
                for (item, name) in &list {
                    if cancel.is_cancelled() {
                        break;
                    }
                    let (at, now) = (Progress { files: done as u64, total_files: total as u64, ..Default::default() }, item.name.clone());
                    tx.send(move |app| app.job_progress(job, at, now));
                    if let Err(e) = p.rename(item, name, &cancel) {
                        return Ok((done, Some(format!("\u{201c}{}\u{201d} kept its name. {e}", item.name))));
                    }
                    done += 1;
                }
                Ok((done, None))
            },
            move |app, r| {
                app.end_job(job);
                app.account_changed(&id);
                match r {
                    Ok((_, Some(wrong))) => app.warn(wrong),
                    Ok((n, None)) => app.toast(glyph::RENAME, format!("Renamed {}", fmt::plural(n as u64, "item", "items"))),
                    Err(e) => app.warn(e.to_string()),
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layers_go_from_the_inside_out() {
        let pair = |a: &str, b: &str| (PathBuf::from(a), PathBuf::from(b));
        let flat = layers(vec![pair("C:\\a\\1", "C:\\a\\2"), pair("C:\\a\\2", "C:\\a\\1")]);
        assert_eq!(flat.len(), 1);
        let deep = layers(vec![pair("C:\\a", "C:\\b"), pair("C:\\A\\in\\x", "C:\\A\\in\\y"), pair("C:\\a\\in", "C:\\a\\out"), pair("C:\\ab", "C:\\ac")]);
        let first: Vec<_> = deep.iter().map(|l| l[0].0.to_string_lossy().into_owned()).collect();
        assert_eq!(first, ["C:\\A\\in\\x", "C:\\a\\in", "C:\\a"]);
        assert_eq!(deep[2].len(), 2);
    }

    struct Stage(App, PathBuf);

    impl Stage {
        fn new(name: &str, files: &[&str]) -> Self {
            let dir = std::env::temp_dir().join(format!("renaming-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            for f in files {
                let p = dir.join(f);
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(p, f).unwrap();
            }
            let mut app = App::new(Default::default(), || {}, true);
            app.add_tab(vec![Place::Folder(dir.clone())], true);
            let mut s = Self(app, dir);
            s.until(|a| !a.here().list.is_empty());
            s
        }
        fn frame(&mut self) {
            let now = self.0.ui.now + 0.05;
            self.0.frame(1100, 760, 1.0, now);
        }
        fn until(&mut self, f: impl Fn(&App) -> bool) {
            for _ in 0..800 {
                self.frame();
                if f(&self.0) {
                    return;
                }
                if let Some(then) = self.0.work.wait(std::time::Duration::from_millis(10)) {
                    then(&mut self.0);
                }
            }
            panic!("this didn't happen in time");
        }
        fn open(&mut self) {
            self.0.here_mut().pick_all();
            self.0.bulk_rename();
            self.until(|a| a.renaming.as_ref().is_some_and(|b| b.plan.of.is_some()));
        }
        fn write(&mut self, field: &'static str, text: &str) {
            self.0.focus_field(field);
            text.chars().for_each(|c| self.0.typed(c));
        }
        fn new_names(&self) -> Vec<String> {
            self.0.renaming.as_ref().unwrap().plan.rows.iter().map(|r| r.name.clone()).collect()
        }
        /// Every file in the folder, with what it holds: its first name.
        fn on_disk(&self) -> Vec<String> {
            fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) {
                for e in std::fs::read_dir(dir).unwrap().flatten() {
                    let p = e.path();
                    if p.is_dir() {
                        walk(&p, base, out);
                    } else {
                        out.push(format!("{} = {}", p.strip_prefix(base).unwrap().to_string_lossy(), std::fs::read_to_string(&p).unwrap()));
                    }
                }
            }
            let mut out = Vec::new();
            walk(&self.1, &self.1, &mut out);
            out.sort();
            out
        }
    }
    impl Drop for Stage {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.1);
        }
    }

    #[test]
    fn many_files_and_back() {
        let mut s = Stage::new("many", &["b.txt", "a.txt", "c.md"]);
        s.open();
        assert!(!s.0.can_rename());
        s.write(PATTERN, "Report");
        // The preview is right without waiting for another frame, so Enter can follow at once.
        assert_eq!(s.new_names(), ["Report 1.txt", "Report 2.txt", "Report 3.md"]);
        assert!(s.0.can_rename());
        s.frame();
        s.write(START, "9");
        s.write(STEP, "-1");
        assert_eq!(s.new_names(), ["Report 9.txt", "Report 8.txt", "Report 7.md"]);
        s.0.accept_dialog();
        assert!(s.0.renaming.is_none() && s.0.dialogs.is_empty());
        s.until(|a| !a.toasts.is_empty() && a.here().list.find("Report 8.txt".as_ref()).is_some());
        assert_eq!(s.on_disk(), ["Report 7.md = c.md", "Report 8.txt = b.txt", "Report 9.txt = a.txt"]);
        assert_eq!(s.0.cfg.renames.len(), 1);
        assert_eq!(s.0.cfg.renames[0].pattern, "Report");
        s.0.undo();
        s.until(|a| a.here().list.find("a.txt".as_ref()).is_some());
        assert_eq!(s.on_disk(), ["a.txt = a.txt", "b.txt = b.txt", "c.md = c.md"]);
        s.0.redo();
        s.until(|a| a.here().list.find("Report 9.txt".as_ref()).is_some());
    }

    #[test]
    fn names_that_trade_places() {
        let mut s = Stage::new("trade", &["left.txt", "right.txt"]);
        s.open();
        s.write(FIND, "(left|right)");
        s.write(WITH, "x");
        assert_eq!(s.new_names(), ["left.txt", "right.txt"]);
        s.0.set_recipe(|r| r.regex = true);
        s.frame();
        assert_eq!(s.new_names(), ["x.txt", "x.txt"]);
        assert!(!s.0.can_rename());
        s.0.next_problem();
        assert_eq!(s.0.renaming.as_ref().unwrap().at, Some(0));
        s.0.next_problem();
        s.0.next_problem();
        assert_eq!(s.0.renaming.as_ref().unwrap().at, Some(0));
        s.0.accept_dialog();
        assert!(s.0.renaming.is_some(), "a dialog with problems stays open");
        // While something is half typed, the last names stay on screen but can't be used.
        s.write(FIND, "(");
        assert_eq!(s.new_names(), ["x.txt", "x.txt"]);
        assert!(s.0.renaming.as_ref().unwrap().plan.bad.is_some() && !s.0.can_rename());
        s.write(FIND, "^(.)(.*)t$");
        s.write(WITH, "$2$1t");
        assert_eq!(s.new_names(), ["eflt.txt", "ighrt.txt"]);
        s.0.dismiss_dialog();
        assert!(s.0.renaming.is_none());
        assert_eq!(s.0.cfg.renames[0].with, "$2$1t");
        s.open();
        let again = s.0.cfg.renames[0].clone();
        s.0.use_recipe(again);
        s.frame();
        assert_eq!(s.new_names(), ["eflt.txt", "ighrt.txt"]);
    }

    #[test]
    fn a_name_that_is_taken() {
        let mut s = Stage::new("taken", &["a.txt", "b.txt"]);
        let b = s.0.here().list.find("a.txt".as_ref()).unwrap();
        s.0.here_mut().pick_only(b);
        s.0.bulk_rename();
        s.until(|a| a.renaming.as_ref().is_some_and(|b| b.plan.of.is_some()));
        s.write(PATTERN, "B");
        assert_eq!(s.0.renaming.as_ref().unwrap().plan.rows[0].problem, Some(Problem::Taken));
        s.write(PATTERN, "A");
        assert!(s.0.can_rename(), "only capital letters change");
        s.0.accept_dialog();
        s.until(|a| a.here().list.find("A.txt".as_ref()).is_some_and(|i| a.here().list.name(i) == "A.txt"));
        assert_eq!(s.on_disk(), ["A.txt = a.txt", "b.txt = b.txt"]);
    }

    /// As in the results of a search, where a folder and something inside it can both be selected.
    #[test]
    fn folders_and_what_is_in_them() {
        let s = Stage::new("nested", &["old\\old\\old 1.txt", "old\\old 2.txt", "old 3.txt"]);
        let to = |p: &str| (s.1.join(p), s.1.join(p).with_file_name(Path::new(p).file_name().unwrap().to_string_lossy().replace("old", "new")));
        let parts = layers(["old", "old\\old", "old\\old\\old 1.txt", "old\\old 2.txt", "old 3.txt"].map(to).into());
        for p in &parts {
            fileops::rename_all(p).unwrap();
        }
        assert_eq!(s.on_disk(), ["new 3.txt = old 3.txt", "new\\new 2.txt = old\\old 2.txt", "new\\new\\new 1.txt = old\\old\\old 1.txt"]);
        for p in parts.iter().rev() {
            fileops::rename_all(&p.iter().map(|(a, b)| (b.clone(), a.clone())).collect::<Vec<_>>()).unwrap();
        }
        assert_eq!(s.on_disk()[2], "old\\old\\old 1.txt = old\\old\\old 1.txt");
    }

    #[test]
    fn differences_are_whole_letters() {
        for (old, new, part) in [("IMG_1.jpg", "Holiday 1.jpg", "Holiday "), ("a.txt", "a.txt", ""), ("aa.txt", "aaa.txt", "a"), ("é1.png", "è1.png", "è"), ("雪.a", "雨.a", "雨"), ("", "x", "x"), ("abc", "ab", "")] {
            let (a, b) = difference(old, new);
            assert_eq!(&new[a..b.max(a)], part, "{old} {new}");
        }
    }

    #[test]
    fn names_that_need_a_number() {
        let r = |s: &str| Recipe { pattern: s.into(), ..Default::default() };
        assert_eq!(with_number(&r("Holiday "), 2).map(|r| r.pattern), Some("Holiday {n}".into()));
        assert!(with_number(&r("Holiday"), 1).is_none());
        assert!(with_number(&r(" "), 2).is_none());
        assert!(with_number(&r("{name}"), 2).is_none());
        // Half a token shouldn't turn into something else for a moment.
        assert!(with_number(&r("Holiday {"), 2).is_none());
    }

    #[test]
    fn moments() {
        assert_eq!(moment("20240503101112"), Some(Date { year: 2024, month: 5, day: 3, hour: 10, minute: 11, second: 12 }));
        assert_eq!(moment("2024"), None);
        assert_eq!(moment("yesterday, late"), None);
    }

    #[test]
    fn every_token_in_the_menu_is_one() {
        fn check(items: &[Item]) {
            for i in items {
                assert!(!i.label.is_empty());
                if i.sub.is_empty() {
                    let r = Recipe { pattern: i.keys.clone(), ..Default::default() };
                    assert!(rename::plan(&[], &r, &Sorted(&Found::default(), &[], Date::default()), &|_| false).is_ok(), "{}", i.keys);
                } else {
                    check(&i.sub);
                }
            }
        }
        check(&App::token_items(PATTERN));
        check(&App::token_items(WITH));
    }

    #[test]
    fn summaries() {
        let r = Recipe { pattern: "{n}".into(), find: "a".into(), case: Case::Lower, ..Default::default() };
        assert_eq!(summary(&r), "{n}, without \u{201c}a\u{201d}, lower case");
        assert_eq!(summary(&Recipe { find: "a".into(), ..Default::default() }), "Without \u{201c}a\u{201d}");
        assert_eq!(summary(&Recipe { clean: true, ..Default::default() }), "Tidy spaces");
    }
}
