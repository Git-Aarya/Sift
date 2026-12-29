//! The filters above search results: where to look, what kind of file, how old and how large.
//! Choosing one only changes the text of the search. So everything in here can be typed as well,
//! and it is kept when a search is saved.

use std::path::{Path, PathBuf};

use gfx::{Align, Rect};
use index::query::{parts, About};

use super::dialog::Dialog;
use super::menu::Item;
use super::ops::capital;
use super::pane::Pane;
use super::place::Place;
use super::world::World;
use super::{parse_query, App, Focus};
use crate::cmd::{Cmd, Key};
use crate::sys::drives::Known;
use crate::sys::fmt;
use crate::ui::{glyph, Cursor, Wid};

/// What there is to choose from: what it is called, how it is typed, and its sign.
type Choice = (&'static str, &'static str, char);

const KINDS: [Choice; 11] = [
    ("Files", "is:file", glyph::PAGE),
    ("Folders", "is:folder", glyph::FOLDER),
    ("Documents", "kind:documents", glyph::DOCUMENT),
    ("PDFs", "kind:pdf", glyph::DOCUMENT),
    ("Spreadsheets", "kind:sheets", glyph::LIST),
    ("Pictures", "kind:pictures", glyph::PICTURE),
    ("Videos", "kind:videos", glyph::VIDEO),
    ("Music", "kind:music", glyph::MUSIC),
    ("Archives", "kind:archives", glyph::ZIP),
    ("Code", "kind:code", glyph::CODE),
    ("Programs", "kind:programs", glyph::APPS),
];
const DATES: [Choice; 6] = [
    ("Today", "date:today", glyph::CLOCK),
    ("Yesterday", "date:yesterday", glyph::CLOCK),
    ("Past week", "date:week", glyph::CALENDAR),
    ("Past month", "date:month", glyph::CALENDAR),
    ("Past year", "date:year", glyph::CALENDAR),
    ("Over a year ago", "date:>365d", glyph::RECENT),
];
const SIZES: [Choice; 5] = [
    ("Empty", "size:empty", glyph::PAGE),
    ("Under 1 MB", "size:<1mb", glyph::CHART),
    ("Over 10 MB", "size:>10mb", glyph::CHART),
    ("Over 100 MB", "size:>100mb", glyph::CHART),
    ("Over 1 GB", "size:>1gb", glyph::CHART),
];

/// A button in the row above the results, for the keyboard.
#[derive(Clone, Copy)]
pub struct Pill {
    pub side: u8,
    pub id: Wid,
    /// It opens a menu.
    opens: bool,
}

fn choices(about: About) -> &'static [Choice] {
    match about {
        About::Kind => &KINDS,
        About::Date => &DATES,
        About::Size => &SIZES,
        _ => &[],
    }
}

/// How high the row is, and what is in it.
const HIGH: f32 = 42.0;
const PILL: f32 = 28.0;

/// The rest of a search and its parts about one thing.
fn split(text: &str, mine: impl Fn(&str) -> bool) -> (String, String) {
    let (a, b): (Vec<&str>, Vec<&str>) = parts(text).into_iter().partition(|p| !mine(p));
    let join = |v: Vec<&str>| {
        // Quotes that nobody closed would go on into what comes after them.
        let whole = |p: &str| if p.matches('"').count() % 2 == 1 { format!("{p}\"") } else { p.to_string() };
        v.into_iter().map(whole).collect::<Vec<_>>().join(" ")
    };
    (join(a), join(b))
}
fn apart(text: &str, about: About) -> (String, String) {
    split(text, |p| parse_query(p).about() == about)
}
/// The same search with something else said about one thing, or nothing.
fn with(text: &str, about: About, new: &str) -> String {
    let rest = apart(text, about).0;
    if rest.is_empty() || new.is_empty() { rest + new } else { format!("{rest} {new}") }
}

/// Whether two parts come down to the same.
fn same(a: &str, b: &str) -> bool {
    let sense = |s: &str| {
        let q = parse_query(s);
        // What has one of these kinds or endings is a file anyway.
        let files = q.folders == Some(false) && !(q.kinds.is_empty() && q.exts.is_empty());
        (q.kinds, q.exts, q.folders.filter(|_| !files), q.size, q.modified)
    };
    a == b || sense(a) == sense(b)
}

/// What is said about something, without its name and quotes: "10mb" for `size:"10mb"`.
fn value(part: &str) -> String {
    let s = part.replace('"', "");
    s.split_once(':').map_or(s.clone(), |v| v.1.to_string())
}

/// What a filter says, in the words of the menus as far as possible.
fn said(about: About, text: &str) -> String {
    if let Some(c) = choices(about).iter().find(|c| same(c.1, text)) {
        return c.0.into();
    }
    let v = value(text).to_lowercase();
    // The names of months and days.
    let names = |s: &str| s.split(' ').map(capital).collect::<Vec<_>>().join(" ");
    match about {
        About::Kind => {
            let one = |p: &str| {
                let q = parse_query(p);
                let known = KINDS.iter().find(|c| same(c.1, p)).map(|c| c.0.to_string());
                known.unwrap_or_else(|| if q.exts.is_empty() { capital(&value(p)) } else { q.exts.join(", ").to_uppercase() })
            };
            let all = parts(text);
            all.iter().filter(|p| all.len() == 1 || **p != "is:file").map(|p| one(p)).collect::<Vec<_>>().join(", ")
        }
        About::Date => {
            let days = |s: &str| s.strip_suffix('d').and_then(|n| n.parse::<u64>().ok()).map(|n| fmt::plural(n, "day", "days"));
            match (v.split_once(".."), v.strip_prefix('>'), v.strip_prefix('<')) {
                (Some(("1980", b)), ..) => format!("Until {}", names(b)),
                (Some((a, "today")), ..) => format!("Since {}", names(a)),
                (Some((a, b)), ..) => format!("{} \u{2013} {}", names(a), names(b)),
                (_, Some(a), _) => days(a).map_or_else(|| format!("After {}", names(a)), |d| format!("Over {d} ago")),
                (.., Some(a)) => days(a).map_or_else(|| format!("Before {}", names(a)), |d| format!("Past {d}")),
                _ => names(&v),
            }
        }
        About::Size => match parse_query(text).size {
            (0, b) => format!("Under {}", fmt::size(b.saturating_add(1))),
            (a, u64::MAX) => format!("Over {}", fmt::size(a - 1)),
            (a, b) if a == b => fmt::size(a),
            (a, b) => format!("{} \u{2013} {}", fmt::size(a), fmt::size(b)),
        },
        _ => v,
    }
}

/// A search as a title: what is looked for first, and then the filters.
pub fn title(text: &str) -> String {
    let get = |about| Some(apart(text, about).1).filter(|s| !s.is_empty());
    let quoted = |s: String| format!("\u{201c}{}\u{201d}", s.replace('"', "").trim());
    let mut out: Vec<String> = Vec::new();
    let (words, places) = split(&apart(text, About::Name).1, |p| p.get(..3).is_some_and(|s| s.eq_ignore_ascii_case("in:")));
    let places = parts(&places).into_iter().map(|p| quoted(value(p))).collect::<Vec<_>>().join(" and ");
    out.extend(match (words.is_empty(), places.is_empty()) {
        (true, true) => None,
        (true, false) => Some(format!("In {places}")),
        (false, true) => Some(quoted(words)),
        (false, false) => Some(format!("{} in {places}", quoted(words))),
    });
    out.extend(get(About::Text).map(|s| quoted(value(&s)) + " in files"));
    out.extend([About::Kind, About::Date, About::Size].into_iter().filter_map(|a| get(a).map(|s| said(a, &s))));
    out.extend(get(About::Hidden).map(|_| "Hidden".into()));
    out.join(" \u{b7} ")
}

/// A filter for what is between two dates or sizes. One of them may be left out.
fn range(about: About, from: &str, to: &str) -> Option<String> {
    let clean = |s: &str| {
        let s = s.replace('"', "").trim().to_lowercase();
        if about == About::Date {
            return s;
        }
        let s = s.replace(' ', "").replace(',', ".");
        // People think in megabytes.
        if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b == b'.') { s + "mb" } else { s }
    };
    let (a, b, dates) = (clean(from), clean(to), about == About::Date);
    let v = match (a.is_empty(), b.is_empty()) {
        (true, true) => return None,
        (false, false) => format!("{a}..{b}"),
        (false, true) if dates => format!("{a}..today"),
        (true, false) if dates => format!("1980..{b}"),
        (false, true) => format!(">{a}"),
        (true, false) => format!("<{b}"),
    };
    let key = if dates { "date" } else { "size" };
    let s = if v.contains(' ') { format!("{key}:\"{v}\"") } else { format!("{key}:{v}") };
    let q = parse_query(&s);
    (q.about() == about && q.size.0 <= q.size.1 && q.modified.0 <= q.modified.1).then_some(s)
}

/// What is typed in the two fields for a filter that is there already.
fn ends(about: About, text: &str) -> (String, String) {
    let v = value(text);
    // Bare numbers mean bytes in a query and megabytes in the dialog.
    let end = |s: &str| if about == About::Size && !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b == b'.') { format!("{s}b") } else { s.to_owned() };
    match (v.split_once(".."), v.strip_prefix('>'), v.strip_prefix('<')) {
        (Some((a, b)), ..) => (if about == About::Date && a == "1980" { String::new() } else { end(a) }, end(b)),
        (_, Some(a), _) if about == About::Size => (end(a), String::new()),
        (.., Some(b)) if about == About::Size => (String::new(), end(b)),
        _ => Default::default(),
    }
}

/// The rest of a path below a folder.
fn under<'a>(p: &'a str, top: &str) -> Option<&'a str> {
    let top = top.trim_end_matches('\\');
    let (a, rest) = p.split_at_checked(top.len())?;
    let below = rest.strip_prefix('\\').or(rest.is_empty().then_some(""))?;
    (a.to_lowercase() == top.to_lowercase()).then_some(below)
}

/// Where something is, as short as it can be said: below the folder that was searched, or below
/// one that everybody knows by name.
pub fn whereabouts(p: &Pane, world: &World, dir: &Path) -> String {
    let full = dir.to_string_lossy();
    if let Place::Search { within: Some(top), .. } | Place::Twins(top) = &p.place {
        if let Some(rest) = under(&full, &top.to_string_lossy()) {
            return if rest.is_empty() { "This folder".into() } else { rest.into() };
        }
    }
    let known = world.known.iter().filter(|k| k.0 != Known::Home).filter_map(|(k, at)| Some((k.title(), under(&full, &at.to_string_lossy())?)));
    match known.min_by_key(|k| k.1.len()) {
        Some((name, "")) => name.into(),
        Some((name, rest)) => format!("{name}\\{rest}"),
        None => full.into_owned(),
    }
}

/// Where a search looks when no folder was chosen. What people wrote is in their own folders, and
/// reading every file there is would take ages.
fn everywhere(text: &str) -> &'static str {
    if apart(text, About::Text).1.is_empty() { "This PC" } else { "Your files" }
}

impl App {
    /// What a pane searches for, and where.
    fn searched(&self, id: u32) -> Option<(String, Option<PathBuf>)> {
        match &self.tabs[self.tab].panes.iter().find(|p| p.id == id)?.place {
            Place::Search { text, within } => Some((text.clone(), within.clone())),
            _ => None,
        }
    }

    /// Changes what a pane searches for.
    fn sift(&mut self, id: u32, change: impl FnOnce(&mut String, &mut Option<PathBuf>)) {
        let Some((mut text, mut within)) = self.searched(id) else { return };
        change(&mut text, &mut within);
        // Whoever does this with keys can go on with the next filter.
        let key = self.pill_at().filter(|_| self.ui.show_focus);
        if let Some(side) = self.tabs[self.tab].panes.iter().position(|p| p.id == id) {
            self.activate(side as u8);
        }
        self.go_in(id, Place::Search { text, within });
        if let Some(p) = key {
            (self.focus, self.ui.focus) = (Focus::Form, p.id);
        }
    }

    /// The command: what can be chosen for the open search. Anywhere else it lists everything in
    /// the open folder and below it, to choose from.
    pub fn open_filters(&mut self) {
        let p = self.here();
        if let Place::Search { .. } = p.place {
            let items = self.sieve_items(p.id);
            return self.menu_by_cursor(items);
        }
        let (text, within) = (p.filter.text.trim().to_string(), p.place.folder().map(Path::to_path_buf));
        self.go(Place::Search { text, within });
    }

    // Menus

    fn choice_items(&self, id: u32, about: About) -> Vec<Item> {
        let now = self.searched(id).map(|s| apart(&s.0, about).1).unwrap_or_default();
        let set = |typed: &'static str| move |app: &mut App| app.sift(id, |t, _| *t = with(t, about, typed));
        let (any, other, sign) = match about {
            About::Kind => ("Any kind", "By ending\u{2026}", glyph::TEXT),
            About::Date => ("Any time", "Between two dates\u{2026}", glyph::EDIT),
            _ => ("Any size", "Another size\u{2026}", glyph::EDIT),
        };
        let mut out = vec![Item::plain(any, set("")).on(now.is_empty())];
        out.extend(choices(about).iter().map(|&(name, typed, sign)| Item::new(name, sign, set(typed)).on(!now.is_empty() && same(typed, &now))));
        out[1].line = true;
        let own = !now.is_empty() && !out.iter().any(|i| i.on);
        out.push(Item::new(other, sign, move |app| if about == About::Kind { app.ask_endings(id) } else { app.ask_range(id, about) }).on(own).line());
        out
    }

    fn where_items(&self, id: u32) -> Vec<Item> {
        let Some((text, within)) = self.searched(id) else { return Vec::new() };
        let to = |d: Option<PathBuf>| move |app: &mut App| app.sift(id, |_, w| *w = d.clone());
        let mut out = vec![Item::new(everywhere(&text), glyph::DESKTOP, to(None)).on(within.is_none())];
        let mut seen: Vec<PathBuf> = Vec::new();
        // The folder that is searched and those it is in, and then the ones people use most.
        let near = within.iter().flat_map(|d| d.ancestors()).filter(|a| !a.as_os_str().is_empty()).take(3).map(|a| (a.to_path_buf(), true));
        let known = self.world.known.iter().filter(|k| k.0 != Known::Home).map(|k| (k.1.clone(), false));
        let mut last = None;
        for (d, near) in near.chain(known) {
            if seen.contains(&d) {
                continue;
            }
            let at = Place::Folder(d.clone());
            let item = Item::new(self.names().title(&at), self.names().glyph(&at), to(Some(d.clone()))).on(within.as_ref() == Some(&d));
            out.push(if last != Some(near) { item.line() } else { item });
            last = Some(near);
            seen.push(d);
        }
        out.push(Item::new("Another folder\u{2026}", glyph::MORE, move |app| app.pick_old_folder("Where to search", glyph::SEARCH, move |app, d| app.sift(id, |_, w| *w = Some(d)))).line());
        out
    }

    /// Everything the row of filters offers, for the keyboard and for windows without room for it.
    pub fn sieve_items(&self, id: u32) -> Vec<Item> {
        let Some((text, _)) = self.searched(id) else { return Vec::new() };
        let has = |about| !apart(&text, about).1.is_empty();
        let sub = |name: &str, about, sign| Item::sub(name, sign, self.choice_items(id, about)).on(has(about));
        vec![
            Item::sub("Where", glyph::FOLDER, self.where_items(id)),
            sub("Kind", About::Kind, glyph::APPS),
            sub("Date", About::Date, glyph::CALENDAR),
            sub("Size", About::Size, glyph::CHART),
            Item::new("Look inside files", glyph::TEXT, move |app| app.toggle_inside(id)).on(has(About::Text)).line(),
            Item::new("Clear the filters", glyph::CLOSE, move |app| app.clear_sieve(id)).off(![About::Kind, About::Date, About::Size].into_iter().any(has)),
            Item { label: "Edit the search".into(), ..self.item(Cmd::EditPath) }.line(),
            self.item(Cmd::SaveSearch),
        ]
    }

    fn clear_sieve(&mut self, id: u32) {
        self.sift(id, |t, _| *t = split(t, |p| matches!(parse_query(p).about(), About::Kind | About::Date | About::Size)).0);
    }

    /// Looks for the words inside files, or in their names again.
    fn toggle_inside(&mut self, id: u32) {
        let Some((text, _)) = self.searched(id) else { return };
        let (rest, inside) = apart(&text, About::Text);
        if !inside.is_empty() {
            return self.sift(id, |t, _| *t = format!("{} {rest}", value(&inside)).trim().into());
        }
        // Words that must not be in the name, or are about folders, stay what they are.
        let (rest, words) = split(&text, |p| {
            let q = parse_query(p);
            q.about() == About::Name && !q.words.is_empty() && q.path.is_empty()
        });
        let words = words.replace('"', "");
        if !words.is_empty() {
            return self.sift(id, |t, _| *t = format!("text:\"{words}\" {rest}").trim().into());
        }
        self.prompt("Look inside files", glyph::TEXT, "Text to look for", "", "Search", move |app, s| {
            app.sift(id, |t, _| *t = with(t, About::Text, &format!("text:\"{}\"", s.replace('"', ""))));
        });
    }

    fn ask_endings(&mut self, id: u32) {
        let now = self.searched(id).map(|s| parse_query(&s.0).exts.join(", ")).unwrap_or_default();
        self.prompt("Files with these endings", glyph::TEXT, "Endings, such as pdf, docx", &now, "Search", move |app, s| {
            let all: Vec<&str> = s.split([',', ' ', ';', '"']).map(|e| e.trim_matches(['.', '*'])).filter(|e| !e.is_empty()).collect();
            if !all.is_empty() {
                app.sift(id, |t, _| *t = with(t, About::Kind, &format!("ext:{}", all.join(","))));
            }
        });
    }

    fn ask_range(&mut self, id: u32, about: About) {
        let (from, to) = self.searched(id).map(|s| ends(about, &apart(&s.0, about).1)).unwrap_or_default();
        let (name, sign, a, b, note) = if about == About::Date {
            ("Changed between two dates", glyph::CALENDAR, "From", "To", "Such as 2026-12-24, 2025, November, Monday or yesterday. One of them is enough.")
        } else {
            ("Size", glyph::CHART, "Larger than", "Smaller than", "Such as 500 KB, 20 MB or 1.5 GB. One of them is enough.")
        };
        let now = move |app: &App| range(about, &app.said("from"), &app.said("to"));
        let d = Dialog::new(name, sign, move |app| {
            app.f_field(a, "from", "");
            app.f_field(b, "to", "");
            app.f_note(note);
        });
        self.open_dialog(d.field("from", &from).field("to", &to).ready(move |app| now(app).is_some()).ok("Search", move |app| {
            if let Some(new) = now(app) {
                app.sift(id, |t, _| *t = with(t, about, &new));
            }
        }));
    }

    // The row above the results

    /// Which button of that row has the keyboard.
    pub fn pill_at(&self) -> Option<Pill> {
        self.pills.iter().find(|p| p.id == self.ui.focus && self.focus == Focus::Form && self.dialogs.is_empty()).copied()
    }

    /// A key while a button of that row has the keyboard. Tab stops there once, and the arrow keys
    /// do the rest. Returns whether it meant something there.
    pub fn pill_key(&mut self, k: Key) -> bool {
        let Some(at) = self.pill_at().filter(|_| !k.ctrl && !k.alt) else { return false };
        let row: Vec<Wid> = self.pills.iter().filter(|p| p.side == at.side).map(|p| p.id).collect();
        let i = row.iter().position(|id| *id == at.id).unwrap_or(0);
        let to = match k.code {
            0x25 => i.saturating_sub(1),
            0x27 => (i + 1).min(row.len() - 1),
            0x24 => 0,
            0x23 => row.len() - 1,
            0x26 => i,
            0x0d | 0x20 => {
                self.form_click(at.id);
                return true;
            }
            0x28 if at.opens => {
                self.form_click(at.id);
                return true;
            }
            0x1b | 0x28 => {
                self.focus = Focus::Files;
                return true;
            }
            _ => return false,
        };
        (self.ui.focus, self.ui.show_focus) = (row[to], true);
        true
    }

    /// Draws the filters at the top of `r`. Returns how much room they took.
    pub fn draw_sieve(&mut self, side: u8, r: Rect) -> f32 {
        let id = self.tabs[self.tab].panes[side as usize].id;
        let Some((text, within)) = self.searched(id) else { return 0.0 };
        let edge = self.ui.t.border;
        self.ui.c.line_h(r.x, r.y + HIGH - 1.0, r.w, edge);
        let mut line = Rect::new(r.x + 9.0, r.y, r.w - 18.0, HIGH - 1.0);
        let kept = self.cfg.searches.iter().any(|s| s.text == text && s.within == within) || within.is_none() && super::side::SMART.iter().any(|s| s.1 == text);
        let save = (!kept && !text.is_empty()).then(|| line.cut_right(32.0).center(30.0, PILL));
        let get = |about| Some(apart(&text, about).1).filter(|s| !s.is_empty()).map(|s| said(about, &s));
        let place = match &within {
            Some(d) => self.names().title(&Place::Folder(d.clone())),
            None => everywhere(&text).into(),
        };
        let filters = [("Kind", About::Kind), ("Date", About::Date), ("Size", About::Size)].map(|(name, about)| (name, about, get(about)));
        let some = filters.iter().filter(|f| f.2.is_some()).count();
        let inside = apart(&text, About::Text).1;

        let mut x = line.x;
        let wide = self.pill_width(&place) + filters.iter().map(|f| self.pill_width(f.2.as_deref().unwrap_or(f.0))).sum::<f32>() + self.pill_width("Inside files") + 40.0;
        let label = if some > 0 { format!("Filters: {some}") } else { "Filters".into() };
        // The menu has the folders in it too, for when there isn't even room for two.
        if wide <= line.w || self.pill_width(&place) + self.pill_width(&label) <= line.w {
            x += self.pill(side, x, line, &place, within.is_some(), "Where to look", move |app| app.where_items(id));
        }
        if wide > line.w {
            self.pill(side, x, line, &label, some > 0, "Filters", move |app| app.sieve_items(id));
            self.pill_save(side, save);
            return HIGH;
        }
        for (name, about, now) in filters {
            x += self.pill(side, x, line, now.as_deref().unwrap_or(name), now.is_some(), name, move |app| app.choice_items(id, about));
        }
        let on = !inside.is_empty();
        let b = Rect::new(x, line.cy() - PILL * 0.5, self.pill_width("Inside files") - 24.0, PILL);
        let look = self.on(move |app| app.toggle_inside(id));
        self.pill_back(look, b, on, "Look for the words inside files", "Inside files");
        self.pills.push(Pill { side, id: look, opens: false });
        x = b.right() + 6.0;
        if some > 0 {
            let first = self.pills.iter().find(|p| p.side == side).map(|p| p.id);
            let clear = self.on(move |app| {
                // The keyboard can't stay on a button that goes away.
                if let Some(first) = first.filter(|_| app.pill_at().is_some()) {
                    app.ui.focus = first;
                }
                app.clear_sieve(id);
            });
            let b = Rect::new(x, line.cy() - PILL * 0.5, 28.0, PILL);
            self.ui.icon_button(clear, b, glyph::CLOSE, 9.0, "Clear the filters", true, false);
            self.pill_ring(clear, b);
            self.pills.push(Pill { side, id: clear, opens: false });
        }
        self.pill_save(side, save);
        HIGH
    }

    /// With the gap after it.
    fn pill_width(&mut self, label: &str) -> f32 {
        let f = self.ui.f.body;
        self.ui.c.measure(label, f).min(190.0).ceil() + 24.0 + 18.0 + 6.0
    }

    /// A button with a menu. Returns how much room it took.
    #[allow(clippy::too_many_arguments)]
    fn pill(&mut self, side: u8, x: f32, line: Rect, label: &str, on: bool, tip: &str, items: impl Fn(&App) -> Vec<Item> + 'static) -> f32 {
        let w = self.pill_width(label);
        let b = Rect::new(x, line.cy() - PILL * 0.5, (w - 6.0).min(line.right() - x), PILL);
        let id = self.on_drop_down(b, items);
        self.pill_back(id, b, on, tip, label);
        let ink = if on { self.ui.t.link } else { self.ui.t.text3 };
        self.ui.c.icon(glyph::DOWN, Rect::new(b.right() - 24.0, b.y, 14.0, b.h), 8.0, ink);
        self.ui.describe(id, |n| n.expanded = Some(false));
        self.pills.push(Pill { side, id, opens: true });
        w
    }

    /// The button that keeps the search, at the end of the row.
    fn pill_save(&mut self, side: u8, at: Option<Rect>) {
        let Some(b) = at else { return };
        let id = self.on(move |app| {
            app.activate(side);
            app.run(Cmd::SaveSearch);
        });
        self.ui.icon_button(id, b, glyph::SAVE, 14.0, "Save this search in the sidebar", true, false);
        self.pill_ring(id, b);
        self.pills.push(Pill { side, id, opens: false });
    }

    /// Shows which one has the keyboard.
    fn pill_ring(&mut self, id: Wid, b: Rect) {
        if self.focus == Focus::Form {
            self.ui.focus_ring(id, b, PILL * 0.5);
        }
    }

    fn pill_back(&mut self, id: Wid, b: Rect, on: bool, tip: &str, label: &str) {
        let f = self.ui.f.body;
        let ui = &mut self.ui;
        ui.hit_with(id, b, Cursor::Arrow, Some(tip));
        ui.describe(id, |n| (n.name, n.value, n.selected) = (tip.into(), label.into(), Some(on)));
        let glow = ui.glow(id);
        let t = &ui.t;
        let (fill, edge, ink) = if on {
            (t.link.a(if t.dark { 0.17 } else { 0.10 } + 0.06 * glow), t.link.a(0.5), t.text)
        } else {
            (t.field.mix(t.hover, glow), t.border, t.text2.mix(t.text, glow))
        };
        ui.c.round(b, PILL * 0.5, fill);
        ui.c.stroke(b, PILL * 0.5, edge);
        ui.c.text(label, Rect::new(b.x + 12.0, b.y, (b.w - 24.0).min(190.0), b.h), f, Align::Left, ink);
        self.pill_ring(id, b);
    }
}

#[cfg(test)]
mod tests {
    use super::super::stage::Stage;
    use super::*;

    #[test]
    fn edit_byte_range() {
        for text in ["size:1980..2000", "size:>15", "size:<400"] {
            let (a, b) = ends(About::Size, text);
            let edited = range(About::Size, &a, &b).unwrap();
            assert_eq!(parse_query(&edited).size, parse_query(text).size);
        }
    }

    #[test]
    fn one_filter_at_a_time() {
        use About::*;
        assert_eq!(with("report", Kind, "kind:pictures"), "report kind:pictures");
        assert_eq!(with("is:file report ext:pdf *.doc kind:image", Kind, ""), "report");
        assert_eq!(with("", Size, "size:>1mb"), "size:>1mb");
        assert_eq!(with("a DATE:week b", Date, "date:today"), "a b date:today");
        // What comes next must not end up between the quotes.
        assert_eq!(with("\"two words", Size, "size:empty"), "\"two words\" size:empty");
        assert_eq!(with("a kind:cow", Kind, "is:folder"), "a kind:cow is:folder");
    }

    #[test]
    fn filters_in_words() {
        use About::*;
        for (about, typed, words) in [
            (Kind, "kind:image", "Pictures"),
            (Kind, "is:file kind:image", "Pictures"),
            (Kind, "is:file", "Files"),
            (Kind, "kind:audio kind:video", "Music, Videos"),
            (Kind, "ext:pdf,docx", "PDF, DOCX"),
            (Kind, "*.rs", "RS"),
            (Kind, "kind:font", "Font"),
            (Date, "modified:week", "Past week"),
            (Date, "date:>365d", "Over a year ago"),
            (Date, "date:<3d", "Past 3 days"),
            (Date, "date:>1d", "Over 1 day ago"),
            (Date, "date:2026-12", "2026-12"),
            (Date, "date:\"nov 2025..mar 2026\"", "Nov 2025 \u{2013} Mar 2026"),
            (Date, "date:2026-01..today", "Since 2026-01"),
            (Date, "date:1980..2020", "Until 2020"),
            (Date, "date:nov", "Nov"),
            (Size, "size:>500mb", "Over 500 MB"),
            (Size, "size:<1mb", "Under 1 MB"),
            (Size, "size:2kb..3kb", "2 KB \u{2013} 3 KB"),
            (Size, "size:large", "10 MB \u{2013} 1 GB"),
            (Size, "size:7", "7 bytes"),
        ] {
            assert_eq!(said(about, typed), words, "{typed}");
        }
        assert_eq!(title("report"), "\u{201c}report\u{201d}");
        assert_eq!(title("kind:image \"my cat\" -dog date:week"), "\u{201c}my cat -dog\u{201d} \u{b7} Pictures \u{b7} Past week");
        assert_eq!(title("text:\"two words\" size:empty is:hidden"), "\u{201c}two words\u{201d} in files \u{b7} Empty \u{b7} Hidden");
        assert_eq!(title("in:\"garden house\" view"), "\u{201c}view\u{201d} in \u{201c}garden house\u{201d}");
        assert_eq!(title("In:work in:2026"), "In \u{201c}work\u{201d} and \u{201c}2026\u{201d}");
        assert_eq!(title(""), "");
    }

    #[test]
    fn between_two_ends() {
        use About::*;
        assert_eq!(range(Size, "1,5 GB", "").as_deref(), Some("size:>1.5gb"));
        assert_eq!(range(Size, "", "20").as_deref(), Some("size:<20mb"));
        assert_eq!(range(Size, "1 kb", "2 KB").as_deref(), Some("size:1kb..2kb"));
        assert_eq!(range(Date, "Nov 2025", "").as_deref(), Some("date:\"nov 2025..today\""));
        assert_eq!(range(Date, "", "2020").as_deref(), Some("date:1980..2020"));
        for (about, a, b) in [(Size, "", " "), (Size, "much", ""), (Size, "3mb", "2mb"), (Date, "2025-13", ""), (Date, "2026", "2025"), (Date, "soon", "today")] {
            assert_eq!(range(about, a, b), None, "{a} {b}");
        }
        for (about, a, b) in [(Size, "1.5gb", ""), (Size, "", "20mb"), (Size, "1kb", "2kb"), (Date, "nov 2025", "today"), (Date, "", "2020")] {
            assert_eq!(ends(about, &range(about, a, b).unwrap()), (a.to_string(), b.to_string()));
        }
        assert_eq!(ends(Date, "date:week"), Default::default());
    }

    #[test]
    fn short_ways_to_say_where() {
        assert_eq!(under("C:\\a\\b", "c:\\A"), Some("b"));
        assert_eq!(under("C:\\a", "C:\\a"), Some(""));
        assert_eq!(under("C:\\ab", "C:\\a"), None);
        assert_eq!(under("D:\\x\\y", "D:\\"), Some("x\\y"));
        assert_eq!(under("C:\\\u{e4}b", "C:\\a"), None);
        let world = World { known: vec![(Known::Home, "C:\\me".into()), (Known::Documents, "C:\\me\\Papers".into())], ..Default::default() };
        let mut s = Stage::new("whereabouts", &[]);
        let p = s.0.here_mut();
        let mut at = |place: Place, dir: &str| {
            p.place = place;
            p.stay.clear();
            whereabouts(p, &world, Path::new(dir))
        };
        let here = |d: &str| Place::Search { text: "a".into(), within: Some(d.into()) };
        assert_eq!(at(here("C:\\me"), "C:\\me\\Papers\\Tax"), "Papers\\Tax");
        assert_eq!(at(here("C:\\me"), "C:\\me"), "This folder");
        assert_eq!(at(Place::Recent, "C:\\me\\papers\\Tax"), "Documents\\Tax");
        assert_eq!(at(Place::Recent, "C:\\me\\Papers"), "Documents");
        assert_eq!(at(Place::Recent, "C:\\me\\Other"), "C:\\me\\Other");
    }

    #[test]
    fn filters_without_a_mouse() {
        let mut s = Stage::new("sieve-keys", &["a.txt"]);
        s.0.open_filters();
        s.frame();
        s.frame();
        let ids: Vec<Wid> = s.0.pills.iter().map(|p| p.id).collect();
        assert_eq!(ids.len(), 5, "where, kind, date, size, inside");
        // They come before the files, and Tab stops there only once.
        s.0.focus = Focus::Files;
        s.keys("Shift+Tab");
        assert_eq!((s.0.focus, s.0.ui.focus), (Focus::Form, ids[0]));
        s.keys("Tab");
        assert_eq!(s.0.focus, Focus::Files);
        s.keys("Tab");
        assert_eq!(s.0.focus, Focus::Side);
        s.keys("Tab");
        assert_eq!((s.0.focus, s.0.ui.focus), (Focus::Form, ids[0]));
        // The arrow keys go along the row.
        s.keys("Left Right");
        assert_eq!(s.0.ui.focus, ids[1]);
        s.keys("End Right");
        assert_eq!(s.0.ui.focus, ids[4]);
        s.keys("Home Right Down");
        assert!(s.0.menu.is_some());
        // "Any kind" comes first.
        s.keys("Down Down Enter");
        s.settle();
        assert!(s.0.menu.is_none());
        let Place::Search { text, .. } = &s.0.here().place else { panic!() };
        assert_eq!(text, "is:file");
        assert_eq!(s.0.ui.focus, ids[1], "the next filter is one key away");
        // The one that clears them is gone afterwards.
        s.keys("End Left Enter");
        s.settle();
        let Place::Search { text, .. } = &s.0.here().place else { panic!() };
        assert_eq!((text.as_str(), s.0.ui.focus), ("", ids[0]));
        s.keys("Escape");
        assert_eq!(s.0.focus, Focus::Files);
    }

    #[test]
    fn choosing_filters() {
        let mut s = Stage::new("sieve", &["a.txt"]);
        let (dir, id) = (s.1.clone(), s.0.here().id);
        s.0.open_filters();
        let at = |s: &Stage| match &s.0.here().place {
            Place::Search { text, within } => (text.clone(), within.clone()),
            p => panic!("{p:?}"),
        };
        assert_eq!(at(&s), (String::new(), Some(dir.clone())));
        s.frame();
        let pick = |s: &mut Stage, items: Vec<Item>, name: &str| (items.iter().find(|i| i.label == name).unwrap().run.clone().unwrap())(&mut s.0);
        let items = s.0.choice_items(id, About::Kind);
        assert!(items[0].on);
        pick(&mut s, items, "Documents");
        assert_eq!(at(&s).0, "kind:documents");
        let items = s.0.choice_items(id, About::Kind);
        assert_eq!(items.iter().filter(|i| i.on).map(|i| i.label.as_str()).collect::<Vec<_>>(), ["Documents"]);
        let items = s.0.where_items(id);
        assert!(items.iter().any(|i| i.on && !i.line || i.on));
        pick(&mut s, items, "This PC");
        assert_eq!(at(&s).1, None);
        // The words go into the files and come back out.
        s.0.sift(id, |t, _| *t = "two \"nice words\" -no size:empty".into());
        s.0.toggle_inside(id);
        assert_eq!(at(&s).0, "text:\"two nice words\" -no size:empty");
        s.0.toggle_inside(id);
        assert_eq!(at(&s).0, "two nice words -no size:empty");
        s.0.clear_sieve(id);
        assert_eq!(at(&s).0, "two nice words -no");
        s.0.ask_endings(id);
        s.0.form.set("text", ".pdf; *.docx");
        s.0.accept_dialog();
        assert_eq!(at(&s).0, "two nice words -no ext:pdf,docx");
        s.0.ask_range(id, About::Date);
        assert!(!s.0.dialogs[0].is_ready(&s.0));
        s.0.form.set("from", "Monday");
        s.0.accept_dialog();
        assert_eq!(at(&s).0, "two nice words -no ext:pdf,docx date:monday..today");
        assert_eq!(s.0.here().back.len(), 9);
    }
}
