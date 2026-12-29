//! One list of files: where it is, what is in it, what is selected, and how it got there.

use std::ffi::OsString;
use std::path::PathBuf;

use connect::{Cancel, Caps};
use fileops::bin::Binned;
use gfx::{FxMap, FxSet, Rect};

use super::arrange::{arrange, mostly_pictures, Extra, Rules, Section};
use super::columns::Across;
use super::flow::Flow;
use super::place::Place;
use super::run::path_key;
use super::thumbs::contents;
use crate::config::{Column, Config, Group, Mode, View};
use crate::sys::fmt;
use crate::sys::list::{Entry, Listing};
use crate::sys::watch::Watch;
use crate::sys::wide::os;
use crate::ui::{Field, Scroll};

/// A set of row numbers.
#[derive(Default, Clone)]
pub struct Bits {
    words: Vec<u64>,
    pub count: usize,
}

impl Bits {
    pub fn get(&self, i: usize) -> bool {
        self.words.get(i / 64).is_some_and(|w| w >> (i % 64) & 1 == 1)
    }
    pub fn set(&mut self, i: usize, on: bool) {
        if self.get(i) == on {
            return;
        }
        if i / 64 >= self.words.len() {
            self.words.resize(i / 64 + 1, 0);
        }
        self.words[i / 64] ^= 1 << (i % 64);
        if on {
            self.count += 1;
        } else {
            self.count -= 1;
        }
    }
    pub fn clear(&mut self) {
        self.words.clear();
        self.count = 0;
    }
    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.words.iter().enumerate().flat_map(|(w, &bits)| (0..64).filter(move |b| bits >> b & 1 == 1).map(move |b| w * 64 + b))
    }
}

pub enum State {
    Loading,
    Ready,
    Failed { title: String, text: String, fix: Fix },
}

/// What might help after a place couldn't be opened.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fix {
    Nothing,
    Retry,
    /// Sign in to the account again.
    Reconnect,
    /// Sign in to another computer in the network.
    SignIn,
}

/// How a place is shown until someone changes it.
fn usual_view(place: &Place, cfg: &Config) -> View {
    let list = View { mode: Mode::Details, group: Group::None, ..cfg.default_view.clone() };
    let newest = View { sort: Column::Modified, down: true, ..list.clone() };
    match place {
        Place::Recent | Place::Bin => View { group: Group::Date, ..newest },
        _ if place.archive_results() => list,
        Place::Search { .. } => View { sort: Column::Rank, down: false, ..list },
        Place::Cloud { account, trail } => match cfg.accounts.iter().find(|a| a.id == *account).map(|a| a.service) {
            Some(s) if s.is_mail() => View { group: Group::Date, ..newest },
            // Projects someone worked on last come first.
            Some(connect::Service::GitHub) | None if trail.is_empty() && !place.on_phone() => newest,
            _ => list,
        },
        _ => cfg.default_view.clone(),
    }
}

/// Whether folders can be shown beside each other there.
fn has_columns(place: &Place, cfg: &Config) -> bool {
    match place {
        Place::Folder(_) | Place::Archive { .. } => !place.archive_results(),
        Place::Cloud { account, .. } => !cfg.accounts.iter().any(|a| a.id == *account && a.service.is_mail()),
        _ => false,
    }
}

/// A place in the history, and how it looked when it was left.
#[derive(Clone)]
pub struct Spot {
    pub place: Place,
    pub scroll: f32,
    pub name: Option<OsString>,
}

/// What a loader brings back.
#[derive(Default)]
pub struct Loaded {
    pub list: Listing,
    /// Groups the loader made itself, as (first row, title). Keeps the rows in the given order.
    pub sets: Vec<Section>,
    pub caps: Caps,
    /// What the rows stand for in the Recycle Bin.
    pub bin: Vec<Binned>,
    /// Something worth saying about the list, such as that it was cut short.
    pub note: String,
    /// More rows are on their way.
    pub partial: bool,
}

pub struct Pane {
    /// Never reused, so late results can tell whether their pane still exists.
    pub id: u32,
    pub place: Place,
    pub list: Listing,
    pub sets: Vec<Section>,
    pub extra: Extra,
    pub bin: Vec<Binned>,
    pub caps: Caps,
    pub note: String,
    /// What the folder is made of, on a page that shows that.
    pub compare: Option<Box<super::compare::Compare>>,
    pub space: Option<std::rc::Rc<super::space::Space>>,
    pub view: View,
    /// This folder has view settings of its own.
    pub own_view: bool,
    /// Row numbers in the order they are shown.
    pub order: Vec<u32>,
    pub groups: Vec<Section>,
    pub flow: Flow,
    /// The list on screen, and the part of it that scrolls.
    pub area: Rect,
    pub scroll: Scroll,
    pub picked: Bits,
    /// Positions in `order`.
    pub cursor: Option<usize>,
    pub anchor: usize,
    pub filter: Field,
    pub query: index::Query,
    pub back: Vec<Spot>,
    pub next: Vec<Spot>,
    pub state: State,
    /// Counts loads, so results of an older one are dropped.
    pub run: u32,
    pub since: f64,
    pub cancel: Cancel,
    /// The request to a helper that fills this list, for stopping it.
    pub helper: Option<u32>,
    pub watch: Option<Watch>,
    /// When to read the folder again after something in it changed.
    pub stale: Option<f64>,
    /// Nothing of this place has been here to see yet.
    pub new: bool,
    /// Names to select once they show up, and whether to start renaming the first.
    pub want: Vec<OsString>,
    pub want_rename: bool,
    /// Files that got another name in a list of results, and the rows they had. They stay there
    /// until the search is made again, even if the new names don't fit it.
    pub stay: Vec<(usize, PathBuf)>,
    /// Select the first item as soon as there is one.
    pub want_first: bool,
    pub restore: Option<f32>,
    /// Scroll to the cursor with the next frame. At once, when true.
    pub see: Option<bool>,
    /// How much of the bottom of the list the bar for the selection covers.
    pub covered: f32,
    /// Folders are shown beside each other, wherever that is possible.
    pub columns: bool,
    pub across: Across,
    /// The list this one stands beside, when it is a column, and which column it is.
    pub owner: u32,
    pub column: u8,
}

impl Pane {
    pub fn new(id: u32, place: Place, cfg: &Config) -> Self {
        let mut p = Self {
            id,
            place,
            list: Listing::default(),
            sets: Vec::new(),
            extra: Extra::default(),
            bin: Vec::new(),
            caps: Caps::default(),
            note: String::new(),
            compare: None,
            space: None,
            view: View::default(),
            own_view: false,
            order: Vec::new(),
            groups: Vec::new(),
            flow: Flow::default(),
            area: Rect::default(),
            scroll: Scroll::default(),
            picked: Bits::default(),
            cursor: None,
            anchor: 0,
            filter: Field::default(),
            query: index::Query::default(),
            back: Vec::new(),
            next: Vec::new(),
            state: State::Ready,
            run: 0,
            since: 0.0,
            cancel: Cancel::new(),
            helper: None,
            watch: None,
            stale: None,
            new: true,
            want: Vec::new(),
            want_rename: false,
            stay: Vec::new(),
            want_first: false,
            restore: None,
            see: None,
            covered: 0.0,
            columns: cfg.in_columns,
            across: Across::default(),
            owner: 0,
            column: 0,
        };
        p.use_view(cfg);
        p
    }

    pub fn use_view(&mut self, cfg: &Config) {
        let key = self.place.key();
        self.own_view = cfg.views.contains_key(&key);
        self.view = cfg.views.get(&key).cloned().unwrap_or_else(|| usual_view(&self.place, cfg));
        if self.columns && has_columns(&self.place, cfg) {
            self.view.mode = Mode::Columns;
        }
    }

    /// Keeps how it is shown now for this place. When it only stopped showing columns, that is not
    /// a choice about this place, so nothing is kept unless there is something special about it.
    pub fn keep_view(&mut self, cfg: &mut Config, left_columns: bool) {
        let (key, usual) = (self.place.key(), usual_view(&self.place, cfg));
        let mut v = self.view.clone();
        if v.mode == Mode::Columns {
            v.mode = cfg.views.get(&key).unwrap_or(&usual).mode;
        }
        self.own_view = !left_columns || v != usual;
        if self.own_view {
            cfg.views.insert(key, v);
        } else {
            cfg.views.remove(&key);
        }
    }

    /// Swaps what two panes show, with everything that is known about it. Each keeps its own
    /// history and whatever is typed in it.
    pub fn trade(&mut self, o: &mut Pane) {
        use std::mem::swap;
        swap(&mut self.place, &mut o.place);
        swap(&mut self.list, &mut o.list);
        swap(&mut self.sets, &mut o.sets);
        swap(&mut self.extra, &mut o.extra);
        swap(&mut self.bin, &mut o.bin);
        swap(&mut self.caps, &mut o.caps);
        swap(&mut self.note, &mut o.note);
        swap(&mut self.view, &mut o.view);
        swap(&mut self.own_view, &mut o.own_view);
        swap(&mut self.order, &mut o.order);
        swap(&mut self.groups, &mut o.groups);
        swap(&mut self.flow, &mut o.flow);
        swap(&mut self.area, &mut o.area);
        swap(&mut self.scroll, &mut o.scroll);
        swap(&mut self.picked, &mut o.picked);
        swap(&mut self.cursor, &mut o.cursor);
        swap(&mut self.anchor, &mut o.anchor);
        swap(&mut self.state, &mut o.state);
        swap(&mut self.watch, &mut o.watch);
        swap(&mut self.stale, &mut o.stale);
        swap(&mut self.new, &mut o.new);
        // Whatever is still being read was meant for the other one.
        for p in [self, o] {
            p.run += 1;
            p.cancel.cancel();
            p.cancel = Cancel::new();
        }
    }

    /// The place an item leads to, when it is a folder.
    pub fn inside(&self, pos: usize) -> Option<Place> {
        if pos >= self.len() || !self.entry(pos).is_dir() {
            return None;
        }
        match &self.place {
            Place::Archive { file, .. } => {
                let inner = super::remote::archive_path(file, &self.path(pos))?;
                Some(Place::Archive { file: file.clone(), inner })
            }
            Place::Cloud { account, trail } => {
                let item = self.list.remote.get(self.row(pos))?;
                let mut trail = trail.clone();
                trail.push(super::place::Step { id: item.id.clone(), name: item.name.clone() });
                Some(Place::Cloud { account: account.clone(), trail })
            }
            Place::Bin => None,
            _ => Some(Place::at(self.path(pos))),
        }
    }

    /// The position of the only selected item.
    pub fn only(&self) -> Option<usize> {
        if self.picked.count != 1 {
            return None;
        }
        self.cursor.filter(|&c| c < self.len() && self.is_picked(c)).or_else(|| self.chosen().first().copied())
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }
    /// The row number at a position.
    pub fn row(&self, pos: usize) -> usize {
        self.order[pos] as usize
    }
    pub fn entry(&self, pos: usize) -> &Entry {
        &self.list.entries[self.row(pos)]
    }
    pub fn path(&self, pos: usize) -> PathBuf {
        self.list.path(self.row(pos))
    }
    pub fn name_at(&self, pos: usize) -> OsString {
        os(self.list.name_bytes(self.row(pos))).to_os_string()
    }
    pub fn is_picked(&self, pos: usize) -> bool {
        self.picked.get(self.row(pos))
    }
    /// Rows are real files on this PC, which can be copied, renamed and so on.
    pub fn on_disk(&self) -> bool {
        matches!(self.place, Place::Folder(_) | Place::Search { .. } | Place::Tag(_) | Place::Recent | Place::Twins(_))
    }

    /// Gives rows the names that their files got. That shows at once, without reading anything
    /// again. Returns what stood for each file before, and what does now.
    pub fn rows_renamed(&mut self, pairs: &[(PathBuf, PathBuf)]) -> Vec<(u64, u64)> {
        let mut same = Vec::new();
        if !self.on_disk() || self.list.is_empty() {
            return same;
        }
        let new: FxMap<String, &PathBuf> = pairs.iter().map(|(from, to)| (path_key(from), to)).collect();
        let done: FxSet<String> = pairs.iter().map(|(_, to)| path_key(to)).collect();
        let search = matches!(self.place, Place::Search { .. });
        for (_, p) in &mut self.stay {
            if let Some(to) = new.get(&path_key(p)) {
                *p = to.to_path_buf();
            }
        }
        let mut had: FxSet<String> = self.stay.iter().map(|s| path_key(&s.1)).collect();
        for i in 0..self.list.len() {
            let old = self.list.path(i);
            let key = path_key(&old);
            let now = match new.get(&key) {
                Some(to) if to.parent() == old.parent() => {
                    let was = contents(&self.list, i);
                    self.list.rename(i, &to.file_name().unwrap_or_default().to_string_lossy());
                    same.push((was, contents(&self.list, i)));
                    to.to_path_buf()
                }
                // Some lists show a new name before the file has it.
                None if done.contains(&key) => old,
                _ => continue,
            };
            if search && had.insert(path_key(&now)) {
                self.stay.push((i, now));
            }
        }
        self.stay.sort_by_key(|s| s.0);
        same
    }

    /// Puts a new listing in place. When it is the same folder read again, the selection, cursor
    /// and scroll position stay on the same names.
    pub fn show(&mut self, got: Loaded, cfg: &Config, same: bool) {
        let keep: FxSet<Vec<u8>> = if same { self.picked.iter().map(|i| self.key_of(i)).collect() } else { FxSet::default() };
        let cursor = self.cursor.filter(|&c| same && c < self.len()).map(|c| (c, self.key_of(self.row(c))));
        let anchor = self.order.get(self.anchor).filter(|_| same).map(|&i| self.key_of(i as usize));
        let measured: FxMap<Vec<u8>, u64> = if same { self.list.entries.iter().enumerate().filter(|(_, e)| e.is_dir() && e.known_size().is_some()).map(|(i, e)| (self.key_of(i), e.size)).collect() } else { FxMap::default() };
        self.list = got.list;
        self.sets = got.sets;
        self.bin = got.bin;
        self.caps = got.caps;
        self.note = got.note;
        self.extra = Extra::default();
        self.state = if got.partial { State::Loading } else { State::Ready };
        self.picked.clear();
        if !measured.is_empty() && !matches!(self.place, Place::Archive { .. }) {
            for i in 0..self.list.len() {
                if self.list.entries[i].is_dir() {
                    if let Some(&s) = measured.get(&self.key_of(i)) {
                        self.list.entries[i].size = s;
                    }
                }
            }
        }
        let phone = self.place.on_phone();
        if !same && !self.own_view && cfg.auto_view && self.view.mode != Mode::Columns && (phone || matches!(self.place, Place::Folder(_))) && mostly_pictures(&self.list) {
            self.view.mode = Mode::Grid;
            if phone {
                // Thousands of them, and the last ones are what people look for.
                (self.view.sort, self.view.down) = (Column::Modified, true);
            }
        }
        self.mark(cfg);
        self.arrange(cfg);
        // Only restore selections that are still visible.
        self.cursor = None;
        let mut start = None;
        if !keep.is_empty() || cursor.is_some() {
            for (pos, &row) in self.order.iter().enumerate() {
                let key = self.key_of(row as usize);
                if keep.contains(&key) {
                    self.picked.set(row as usize, true);
                }
                if cursor.as_ref().is_some_and(|(_, k)| k == &key) {
                    self.cursor = Some(pos);
                }
                if anchor.as_ref() == Some(&key) {
                    start = Some(pos);
                }
                if keep.is_empty() && start.is_some() && self.cursor.is_some() {
                    break;
                }
            }
        }
        if self.cursor.is_none() && !self.order.is_empty() {
            self.cursor = cursor.map(|(old, _)| old.min(self.len() - 1));
        }
        self.anchor = start.or(self.cursor).unwrap_or(0);
        if self.find_wanted(cfg) {
            self.see = Some(!same);
        }
    }

    /// Identifies a row across two readings of the same place.
    pub(super) fn key_of(&self, i: usize) -> Vec<u8> {
        let mut k = self.list.name_bytes(i).to_vec();
        k.push(self.list.entries[i].is_dir() as u8);
        if self.list.dirs.len() > 1 || !matches!(self.place, Place::Folder(_)) && !self.list.dirs.is_empty() {
            k.push(0);
            k.extend_from_slice(self.list.dirs[self.list.entries[i].dir as usize].as_os_str().as_encoded_bytes());
        }
        if let Some(r) = self.list.remote.get(i) {
            k.push(0);
            k.extend_from_slice(r.id.as_bytes());
        }
        // The same file can have been deleted more than once.
        if let Some(b) = self.bin.get(i).filter(|_| self.place == Place::Bin) {
            k.push(0);
            k.extend_from_slice(b.stored.as_os_str().as_encoded_bytes());
        }
        k
    }

    /// Selects names that were asked for before they existed, such as a file just pasted.
    pub fn find_wanted(&mut self, cfg: &Config) -> bool {
        if self.want.is_empty() {
            return false;
        }
        let want = std::mem::take(&mut self.want);
        let mut found: Vec<usize> = want.iter().filter_map(|n| {
            if self.place.archive_results() {
                return (0..self.list.len()).find(|&i| self.list.path(i).as_os_str() == n);
            }
            if matches!(self.place, Place::Archive { .. }) {
                return (0..self.list.len()).find(|&i| self.list.name_bytes(i) == n.as_encoded_bytes());
            }
            self.list.find(n)
        }).collect();
        if found.is_empty() {
            if !self.place.archive_results() || matches!(self.state, State::Loading) {
                self.want = want;
            }
            return false;
        }
        let shown = |p: &Self| {
            let mut b = Bits::default();
            p.order.iter().for_each(|&i| b.set(i as usize, true));
            b
        };
        let mut seen = shown(self);
        if !self.query.is_empty() && found.iter().any(|&i| !seen.get(i)) {
            // Someone who just made something wants to see it, whatever was looked for before.
            self.filter.set("");
            self.query = Default::default();
            self.arrange(cfg);
            seen = shown(self);
        }
        found.retain(|&i| seen.get(i));
        if found.is_empty() {
            return false;
        }
        self.picked.clear();
        found.iter().for_each(|&i| self.picked.set(i, true));
        self.cursor = self.order.iter().position(|&i| i as usize == found[0]);
        if let Some(c) = self.cursor {
            self.anchor = c;
        }
        true
    }

    /// Looks up tags and folder colours for the rows.
    pub fn mark(&mut self, cfg: &Config) {
        self.extra.tags.clear();
        self.extra.colors.clear();
        self.extra.notes.clear();
        if !self.on_disk() {
            return;
        }
        let dirs: FxMap<String, u32> = self.list.dirs.iter().enumerate().map(|(i, d)| (d.to_string_lossy().trim_end_matches('\\').to_lowercase(), i as u32)).collect();
        let find = |key: &str| {
            let (dir, name) = key.rsplit_once('\\')?;
            let d = *dirs.get(dir)?;
            (0..self.list.len()).find(|&i| self.list.entries[i].dir == d && self.list.name(i).to_lowercase() == name).map(|i| i as u32)
        };
        let tags: Vec<_> = cfg.tags.iter().filter_map(|(k, t)| find(k).map(|i| (i, t.clone()))).collect();
        let colors: Vec<_> = cfg.folder_colors.iter().filter_map(|(k, c)| find(k).map(|i| (i, *c))).collect();
        let notes: Vec<_> = cfg.notes.keys().filter_map(|k| find(k)).collect();
        self.extra.tags.extend(tags);
        self.extra.colors.extend(colors);
        self.extra.notes.extend(notes);
    }

    pub fn arrange(&mut self, cfg: &Config) {
        let cursor = self.cursor.filter(|&c| c < self.len()).map(|c| self.order[c]);
        let anchor = self.order.get(self.anchor).copied();
        if self.sets.is_empty() {
            let rules = Rules { view: &self.view, show_hidden: cfg.show_hidden, show_system: cfg.show_system, folders_first: cfg.folders_first, filter: &self.query, today: fmt::today() };
            (self.order, self.groups) = arrange(&self.list, &self.extra, &rules);
        } else {
            // Groups the loader made stay in its order. Only the filter applies to them.
            self.order.clear();
            self.groups.clear();
            for (n, s) in self.sets.iter().enumerate() {
                let end = self.sets.get(n + 1).map_or(self.list.len(), |next| next.start);
                let start = self.order.len();
                let (l, q) = (&self.list, &self.query);
                self.order.extend((s.start..end).filter(|&i| q.is_empty() || q.matches(l.name_bytes(i), l.ext(i), l.entries[i].known_size().unwrap_or(0), l.entries[i].modified as u64, l.entries[i].attrs)).map(|i| i as u32));
                if self.order.len() > start {
                    self.groups.push(Section { start, title: s.title.clone() });
                }
            }
        }
        if let Some(c) = cursor {
            self.cursor = self.order.iter().position(|&i| i == c);
        }
        self.anchor = anchor.and_then(|a| self.order.iter().position(|&i| i == a)).or(self.cursor).unwrap_or(0);
        // Nothing may stay selected that can't be seen: it would be deleted along with the rest.
        if self.picked.count > 0 && self.order.len() < self.list.len() {
            let mut seen = Bits::default();
            self.order.iter().filter(|&&i| self.picked.get(i as usize)).for_each(|&i| seen.set(i as usize, true));
            self.picked = seen;
        }
    }

    pub fn pick_none(&mut self) {
        self.picked.clear();
    }
    pub fn pick_only(&mut self, pos: usize) {
        self.picked.clear();
        self.picked.set(self.row(pos), true);
        self.cursor = Some(pos);
        self.anchor = pos;
    }
    pub fn pick_toggle(&mut self, pos: usize) {
        let i = self.row(pos);
        self.picked.set(i, !self.picked.get(i));
        self.cursor = Some(pos);
        self.anchor = pos;
    }
    /// Selects from the anchor to `pos`, on top of what was selected when `add` is set.
    pub fn pick_to(&mut self, pos: usize, add: bool) {
        if !add {
            self.picked.clear();
        }
        let a = self.anchor.min(self.len().saturating_sub(1));
        for p in a.min(pos)..=a.max(pos) {
            self.picked.set(self.row(p), true);
        }
        self.cursor = Some(pos);
    }
    pub fn pick_all(&mut self) {
        for p in 0..self.len() {
            self.picked.set(self.row(p), true);
        }
    }
    pub fn pick_invert(&mut self) {
        for p in 0..self.len() {
            let i = self.row(p);
            self.picked.set(i, !self.picked.get(i));
        }
    }

    /// The groups of copies of which nothing would be left without the selected ones: for each, the
    /// first selected row that is really there.
    pub fn whole_sets(&self) -> Vec<usize> {
        let ends = self.sets.iter().skip(1).map(|s| s.start).chain([self.list.len()]);
        // The list can be behind the disk, so a row that isn't selected may be gone by now.
        let there = |i: usize| std::fs::symlink_metadata(self.list.path(i)).is_ok();
        let whole = self.sets.iter().zip(ends).filter_map(|(s, end)| {
            let mut rows = s.start..end;
            if !rows.clone().any(|i| self.picked.get(i)) || rows.clone().any(|i| !self.picked.get(i) && there(i)) {
                return None;
            }
            rows.find(|&i| self.picked.get(i) && there(i))
        });
        whole.collect()
    }

    /// Selected positions, from top to bottom.
    pub fn chosen(&self) -> Vec<usize> {
        if self.picked.count == 0 {
            return Vec::new();
        }
        (0..self.len()).filter(|&p| self.is_picked(p)).collect()
    }
    pub fn chosen_paths(&self) -> Vec<PathBuf> {
        self.chosen().into_iter().map(|p| self.path(p)).collect()
    }

    pub fn set_filter(&mut self, cfg: &Config) {
        self.query = crate::app::parse_query(&self.filter.text);
        self.arrange(cfg);
        self.scroll.jump(0.0);
        if self.cursor.is_none() && !self.order.is_empty() {
            self.cursor = Some(0);
        }
    }

    pub fn spot(&self) -> Spot {
        Spot { place: self.place.clone(), scroll: self.scroll.to, name: self.cursor.filter(|&c| c < self.len()).map(|c| if self.place.archive_results() { self.path(c).into_os_string() } else { self.name_at(c) }) }
    }

    /// Scrolls so that the cursor can be seen.
    pub fn reveal(&mut self) {
        self.bring_up();
        // The next frame knows better how much there is and what covers it.
        self.see = self.see.or(Some(false));
    }
    pub fn bring_up(&mut self) {
        if let Some(c) = self.cursor.filter(|&c| c < self.flow.n) {
            let r = self.flow.rect(c);
            let head = self.flow.head;
            self.scroll.reveal(r.y - head, r.h + head + self.covered, 4.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listing(names: &[&str]) -> Loaded {
        let mut list = Listing::of("X:\\test".into());
        for name in names {
            list.push(name, Default::default());
        }
        Loaded { list, ..Default::default() }
    }

    #[test]
    fn archive_selection_respects_case() {
        let cfg = Config::default();
        let mut p = Pane::new(1, Place::Archive { file: "test.zip".into(), inner: String::new() }, &cfg);
        p.want = vec!["readme".into()];
        p.show(listing(&["README", "readme"]), &cfg, false);
        assert!(p.picked.get(1) && !p.picked.get(0));
    }
    #[test]
    fn search_identity_includes_parent() {
        let cfg = Config::default();
        let mut p = Pane::new(1, Place::Search { text: "a".into(), within: None }, &cfg);
        p.show(listing(&["a"]), &cfg, false);
        p.pick_only(0);
        let mut got = listing(&["a"]);
        got.list.dirs[0] = "X:\\other".into();
        p.show(got, &cfg, true);
        assert!(p.chosen().is_empty());
    }

    #[test]
    fn shift_after_sort() {
        let cfg = Config::default();
        let mut p = Pane::new(1, Place::Folder("X:\\test".into()), &cfg);
        p.show(listing(&["a", "b", "c"]), &cfg, false);
        p.pick_only(0);
        p.pick_to(1, false);
        p.view.down = !p.view.down;
        p.arrange(&cfg);
        p.pick_to(1, false);
        assert_eq!(p.chosen(), [1, 2]);
    }

    #[test]
    fn shift_after_reload() {
        let cfg = Config::default();
        let mut p = Pane::new(1, Place::Folder("X:\\test".into()), &cfg);
        p.show(listing(&["b", "c"]), &cfg, false);
        p.pick_only(0);
        p.show(listing(&["a", "b", "c"]), &cfg, true);
        p.pick_to(2, false);
        assert_eq!(p.chosen(), [1, 2]);
    }

    #[test]
    fn reload_drops_hidden_selection() {
        let cfg = Config::default();
        let mut p = Pane::new(1, Place::Folder("X:\\test".into()), &cfg);
        p.show(listing(&["a"]), &cfg, false);
        p.pick_only(0);
        let mut got = listing(&["a"]);
        got.list.entries[0].attrs |= 2;
        p.show(got, &cfg, true);
        assert_eq!(p.len(), 0);
        assert_eq!(p.picked.count, 0);
    }
}
