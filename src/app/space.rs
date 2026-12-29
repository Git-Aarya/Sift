//! What takes up the space: a map of a folder in which every rectangle is as large as the thing it
//! stands for, what kinds of files there are, and which ones are the largest.

use std::collections::BinaryHeap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use connect::Cancel;
use gfx::{Align, Color, Corners, Rect};

use super::load::Run;
use super::menu::Item;
use super::pane::State;
use super::place::Place;
use super::App;
use crate::config::Column;
use crate::sys::fmt;
use crate::sys::kind::{self, Kind};
use crate::sys::list::{self, CLOUD_ONLY};
use crate::ui::theme::TAGS;
use crate::ui::{glyph, Button, Cursor};

/// How many things the map can show, how many of the folders among them show their contents, and
/// how many things each of those shows.
const BLOCKS: usize = 160;
const DEEP: usize = 48;
const KIDS: usize = 24;
/// How many rows the lists have.
const ROWS: usize = 40;

/// Kinds that count as one here: their name, the search that finds them, and a colour.
const CLASSES: [(&str, &str, Color); 8] = [
    ("Videos", "type:video", TAGS[6].1),
    ("Images", "type:image", TAGS[3].1),
    ("Audio", "type:audio", TAGS[0].1),
    ("Documents", "type:documents", TAGS[5].1),
    ("Code and data", "type:code type:data", TAGS[4].1),
    ("Archives", "type:archive type:installer type:diskimage", TAGS[1].1),
    ("Apps and system", "type:app type:system type:font", TAGS[2].1),
    ("Other", "", TAGS[7].1),
];

fn class_of(k: Kind) -> u8 {
    match k {
        Kind::Video => 0,
        Kind::Image => 1,
        Kind::Audio => 2,
        Kind::Pdf | Kind::Document | Kind::Sheet | Kind::Slides | Kind::Text | Kind::Ebook | Kind::Mail => 3,
        Kind::Code | Kind::Web | Kind::Data | Kind::Database => 4,
        Kind::Archive | Kind::DiskImage | Kind::Installer => 5,
        Kind::App | Kind::System | Kind::Font | Kind::Shortcut => 6,
        Kind::Folder | Kind::Model | Kind::Other => 7,
    }
}

/// Something in the folder, and the largest things in it.
#[derive(Clone, Debug, Default, PartialEq)]
struct Block {
    path: PathBuf,
    dir: bool,
    size: u64,
    files: u64,
    /// The class that most of it belongs to.
    class: u8,
    kids: Vec<Block>,
}

impl Block {
    fn name(&self) -> String {
        self.path.file_name().unwrap_or(self.path.as_os_str()).to_string_lossy().into_owned()
    }
}

/// What a folder adds up to.
#[derive(Clone, Debug, Default)]
pub struct Space {
    total: u64,
    files: u64,
    /// Bytes that are only online and take up nothing here.
    online: u64,
    /// Largest first.
    blocks: Vec<Block>,
    /// Bytes of each class.
    classes: [u64; CLASSES.len()],
    largest: Vec<(PathBuf, u64)>,
    /// When the index last looked. Without it, everything was counted just now.
    pub seen: Option<i64>,
    /// Still counting.
    partial: bool,
}

impl Space {
    /// Reads it from the index, which has everything ready.
    fn from_index(ix: &index::Index, dir: &Path, stop: &AtomicBool) -> Option<Space> {
        let top = ix.find(dir)?;
        let mut parts: Vec<index::Id> = ix.children(top).into_iter().take(BLOCKS).collect();
        let tops = parts.len();
        let mut owner = Vec::new();
        for i in 0..tops.min(DEEP) {
            for k in ix.children(parts[i]).into_iter().take(KIDS) {
                parts.push(k);
                owner.push(i);
            }
        }
        let got = ix.contents(top, &parts, ROWS, |e| class_of(kind::of(e)), stop);
        // A saturated sum means the index cannot give a reliable breakdown. Count on disk.
        let total = got.kinds.iter().try_fold(0u64, |n, k| n.checked_add(k.size))?;
        if total == u64::MAX {
            return None;
        }
        let mut all = parts.iter().zip(&got.parts).map(|(&id, (sum, class))| {
            let i = ix.info(id)?;
            Some(Block { dir: i.attrs & list::DIRECTORY != 0, path: i.path, size: sum.size, files: sum.files, class: (*class).min(CLASSES.len() as u8 - 1), kids: Vec::new() })
        });
        let mut blocks: Vec<Block> = all.by_ref().take(tops).map(Option::unwrap_or_default).collect();
        for (k, i) in all.zip(owner) {
            if let Some(k) = k {
                blocks[i].size += k.size;
                blocks[i].files += k.files;
                if k.size > 0 {
                    blocks[i].kids.push(k);
                }
            }
        }
        let mut s = Space {
            total,
            files: got.kinds.iter().map(|k| k.files).sum(),
            online: got.online,
            classes: std::array::from_fn(|i| got.kinds[i].size),
            largest: got.largest.iter().filter_map(|&i| ix.info(i)).map(|i| (i.path, i.size)).collect(),
            seen: Some(ix.updated()),
            blocks,
            partial: false,
        };
        s.tidy();
        Some(s)
    }

    fn tidy(&mut self) {
        self.blocks.retain(|b| b.size > 0);
        for b in &mut self.blocks {
            // What most of a folder is made of counts for all of it, not just for the loose files.
            let mut sums = [0u64; CLASSES.len()];
            let loose = b.size - b.kids.iter().map(|k| k.size).sum::<u64>().min(b.size);
            sums[b.class as usize] += loose;
            b.kids.iter().for_each(|k| sums[k.class as usize] += k.size);
            b.class = (0..sums.len()).max_by_key(|&i| sums[i]).unwrap_or(0) as u8;
            b.kids.sort_by_key(|k| std::cmp::Reverse(k.size));
        }
        self.blocks.sort_by_key(|b| std::cmp::Reverse(b.size));
    }
}

/// A part of the folder while it is being counted.
struct Part {
    path: PathBuf,
    dir: bool,
    /// The part it is in.
    up: Option<usize>,
    files: u64,
    classes: [u64; CLASSES.len()],
}

#[derive(Default)]
struct Count {
    parts: Vec<Part>,
    /// What is in none of them.
    loose: [u64; CLASSES.len()],
    files: u64,
    online: u64,
    largest: BinaryHeap<std::cmp::Reverse<(u64, PathBuf)>>,
}

impl Count {
    fn space(&self, partial: bool) -> Space {
        let mut s = Space { files: self.files, online: self.online, partial, classes: self.loose, ..Default::default() };
        let block = |p: &Part| Block { path: p.path.clone(), dir: p.dir, size: p.classes.iter().sum(), files: p.files, class: (0..CLASSES.len()).max_by_key(|&i| p.classes[i]).unwrap_or(0) as u8, kids: Vec::new() };
        let mut at = vec![usize::MAX; self.parts.len()];
        for (i, p) in self.parts.iter().enumerate() {
            (0..CLASSES.len()).for_each(|c| s.classes[c] += p.classes[c]);
            if p.up.is_none() {
                at[i] = s.blocks.len();
                s.blocks.push(block(p));
            }
        }
        for p in &self.parts {
            if let Some(b) = p.up.and_then(|u| s.blocks.get_mut(at[u])) {
                let k = block(p);
                b.size += k.size;
                b.files += k.files;
                if k.size > 0 {
                    b.kids.push(k);
                }
            }
        }
        s.total = s.classes.iter().sum();
        s.largest = self.largest.clone().into_sorted_vec().into_iter().map(|r| (r.0 .1, r.0 .0)).collect();
        s.tidy();
        s.blocks.truncate(BLOCKS);
        s.blocks.iter_mut().for_each(|b| b.kids.truncate(KIDS));
        s
    }

    /// Adds one folder that was read. `up` is the part it is in and `level` how deep that is.
    /// Returns the folders in it, with the parts they belong to.
    fn add(&mut self, l: &list::Listing, up: Option<usize>, level: u8) -> Vec<(PathBuf, Option<usize>, u8)> {
        let mut below = Vec::new();
        let mut files: Vec<(u64, u8, usize)> = Vec::new();
        for (i, e) in l.entries.iter().enumerate() {
            if e.is_dir() {
                if e.link {
                    continue;
                }
                if level < 2 {
                    self.parts.push(Part { path: l.path(i), dir: true, up, files: 0, classes: Default::default() });
                    below.push((l.path(i), Some(self.parts.len() - 1), level + 1));
                } else {
                    below.push((l.path(i), up, level));
                }
                continue;
            }
            let size = e.known_size().unwrap_or(0);
            if e.attrs & CLOUD_ONLY != 0 {
                self.online += size;
                continue;
            }
            self.files += 1;
            files.push((size, class_of(kind::of(l.ext(i))), i));
        }
        // Only the largest files can be parts of their own. The others would be too small to see.
        files.sort_unstable_by_key(|f| std::cmp::Reverse(f.0));
        for (n, &(size, class, i)) in files.iter().enumerate() {
            if self.largest.len() < ROWS || self.largest.peek().is_some_and(|least| least.0 .0 < size) {
                if self.largest.len() >= ROWS {
                    self.largest.pop();
                }
                self.largest.push(std::cmp::Reverse((size, l.path(i))));
            }
            if level < 2 && n < if level == 0 { BLOCKS } else { KIDS } {
                let mut p = Part { path: l.path(i), dir: false, up, files: 1, classes: Default::default() };
                p.classes[class as usize] = size;
                self.parts.push(p);
                continue;
            }
            match up {
                Some(u) => {
                    self.parts[u].classes[class as usize] += size;
                    self.parts[u].files += 1;
                }
                None => self.loose[class as usize] += size,
            }
        }
        below
    }
}

/// Counts everything below a folder that isn't in the index. Tells `part` how far it is.
fn count(root: &Path, cancel: &Cancel, part: &mut dyn FnMut(Space)) -> Space {
    const THREADS: usize = 6;
    let queue = Mutex::new(vec![(root.to_path_buf(), None, 0u8)]);
    let (busy, left) = (AtomicUsize::new(0), AtomicUsize::new(THREADS));
    let all = Mutex::new(Count::default());
    std::thread::scope(|s| {
        for _ in 0..THREADS {
            s.spawn(|| {
                while !cancel.is_cancelled() {
                    let next = {
                        let mut q = queue.lock().unwrap();
                        let next = q.pop();
                        if next.is_some() {
                            busy.fetch_add(1, Ordering::SeqCst);
                        }
                        next
                    };
                    let Some((dir, up, level)) = next else {
                        if busy.load(Ordering::SeqCst) == 0 {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(3));
                        continue;
                    };
                    let l = list::read(&dir, &mut |_| !cancel.is_cancelled()).unwrap_or_default();
                    let below = all.lock().unwrap().add(&l, up, level);
                    queue.lock().unwrap().extend(below);
                    busy.fetch_sub(1, Ordering::SeqCst);
                }
                left.fetch_sub(1, Ordering::SeqCst);
            });
        }
        let mut next = Instant::now() + Duration::from_millis(250);
        while left.load(Ordering::SeqCst) > 0 {
            std::thread::sleep(Duration::from_millis(5));
            if Instant::now() > next {
                next = Instant::now() + Duration::from_millis(700);
                let now = all.lock().unwrap().space(true);
                part(now);
            }
        }
    });
    all.into_inner().unwrap().space(false)
}

/// Splits `r` so that each part is as large as its number says, and as close to a square as
/// possible. The numbers come largest first and are above zero.
fn squares(sizes: &[f64], r: Rect) -> Vec<Rect> {
    let mut out = Vec::with_capacity(sizes.len());
    let total: f64 = sizes.iter().sum();
    if total <= 0.0 || r.w <= 0.0 || r.h <= 0.0 {
        return vec![Rect::default(); sizes.len()];
    }
    let scale = r.w as f64 * r.h as f64 / total;
    let mut left = r;
    let mut i = 0;
    while i < sizes.len() {
        let side = left.w.min(left.h).max(0.01) as f64;
        let (mut sum, mut worst, mut j) = (0.0, f64::MAX, i);
        // More go next to each other for as long as that makes them less narrow.
        while j < sizes.len() {
            let area = sizes[j] * scale;
            let s = sum + area;
            let shape = (side * side * sizes[i] * scale / (s * s)).max(s * s / (side * side * area));
            if j > i && shape > worst {
                break;
            }
            (worst, sum, j) = (shape, s, j + 1);
        }
        let wide = left.w >= left.h;
        let thick = if j == sizes.len() { if wide { left.w } else { left.h } } else { (sum / side) as f32 };
        let mut at = 0.0;
        for &size in &sizes[i..j] {
            let len = (size * scale / sum * side) as f32;
            out.push(if wide { Rect::new(left.x, left.y + at, thick, len) } else { Rect::new(left.x + at, left.y, len, thick) });
            at += len;
        }
        if wide {
            left.cut_left(thick);
        } else {
            left.cut_top(thick);
        }
        i = j;
    }
    out
}

/// Which of the blocks are large enough to be seen in `r`, and where they go. What is too small
/// is put together, as `None`.
fn lay_out(sizes: &[u64], loose: u64, r: Rect) -> Vec<(Option<usize>, Rect)> {
    /// Less than this many square pixels can't be told apart from a speck.
    const LEAST: f64 = 40.0;
    let total = sizes.iter().sum::<u64>() + loose;
    if total == 0 {
        return Vec::new();
    }
    let least = total as f64 * LEAST / (r.w as f64 * r.h as f64).max(1.0);
    let shown = sizes.iter().take_while(|&&s| s as f64 >= least).count();
    let rest = sizes[shown..].iter().sum::<u64>() + loose;
    let mut all: Vec<(Option<usize>, f64)> = (0..shown).map(|i| (Some(i), sizes[i] as f64)).collect();
    if rest as f64 >= least {
        let at = all.partition_point(|a| a.1 > rest as f64);
        all.insert(at, (None, rest as f64));
    }
    let rects = squares(&all.iter().map(|a| a.1).collect::<Vec<_>>(), r);
    all.into_iter().zip(rects).map(|(a, r)| (a.0, r)).collect()
}

fn percent(part: u64, whole: u64) -> String {
    match part as f64 * 100.0 / whole.max(1) as f64 {
        p if p >= 9.95 => format!("{p:.0}%"),
        p if p >= 0.1 => format!("{p:.1}%"),
        _ => "< 0.1%".into(),
    }
}

impl App {
    /// Finds out what a pane's folder is made of.
    pub fn load_space(&mut self, run: Run, dir: PathBuf, cancel: Cancel) {
        if !self.is_indexed(&dir) {
            return self.count_space(run, dir, cancel);
        }
        let index = self.index.open.clone();
        let d = dir.clone();
        self.work.run(
            move || Space::from_index(&index.get(), &list::real_name(&d), &AtomicBool::new(false)),
            move |app, got| match got {
                Some(s) => app.space_ready(run, s),
                // Left out of the index, or the index isn't there yet.
                None => app.count_space(run, dir, cancel),
            },
        );
        if !self.index.is_fresh_for(self.ui.now, 60.0) {
            self.update_index();
        }
    }

    fn count_space(&mut self, run: Run, dir: PathBuf, cancel: Cancel) {
        self.work.slow(move |tx| {
            let s = count(&dir, &cancel, &mut |s| tx.send(move |app| app.space_ready(run, s)));
            if !cancel.is_cancelled() {
                tx.send(move |app| app.space_ready(run, s));
            }
        });
    }

    fn space_ready(&mut self, run: Run, s: Space) {
        if let Some(p) = self.pane_by_id(run.id).filter(|p| run.is_of(p)) {
            p.state = State::Ready;
            p.space = Some(Rc::new(s));
        }
    }

    pub fn draw_space(&mut self, side: u8, r: Rect, dir: &Path) {
        let Some(space) = self.side_pane(side).map(|p| p.space.clone()) else { return };
        let dir = dir.to_path_buf();
        self.scrolled(side, r, 1280.0, move |app| {
            app.space_head(&dir, space.as_deref());
            match &space {
                Some(s) if s.total > 0 => app.space_body(&dir, s, r.h),
                Some(s) if !s.partial => {
                    app.f_gap(60.0);
                    let (at, c) = (app.form.take(24.0), app.ui.t.text3);
                    let f = app.ui.f.body;
                    let text = if s.online > 0 { "Everything in here is only online and takes up no space on this PC." } else { "There is nothing in here that takes up space." };
                    app.ui.c.text(text, at, f, Align::Center, c);
                }
                _ => {
                    app.f_gap(20.0);
                    let r = app.form.take(4.0);
                    let c = app.ui.t.link;
                    app.ui.bar(r, -1.0, c);
                }
            }
        });
    }

    fn space_head(&mut self, dir: &Path, s: Option<&Space>) {
        let mut r = self.form.take(58.0);
        let (a, b) = (dir.to_path_buf(), dir.to_path_buf());
        let buttons: [(&str, char, super::menu::Do); 2] = [("Find duplicates", glyph::COPY, Rc::new(move |app: &mut App| app.go(Place::Twins(a.clone())))), ("Open folder", glyph::FOLDER, Rc::new(move |app: &mut App| app.go(Place::Folder(b.clone()))))];
        let wide = r.w > 560.0;
        for (label, ch, run) in buttons {
            let id = self.on_do(run);
            if wide {
                let w = self.ui.button_width(label, true);
                let b = r.cut_right(w).center(w, 32.0);
                self.ui.button(id, b, label, Some(ch), Button::Plain, true);
            } else {
                let b = r.cut_right(32.0).center(32.0, 32.0);
                self.ui.icon_button(id, b, ch, 14.0, label, true, false);
                self.ui.focus_ring(id, b, 7.0);
            }
            r.cut_right(8.0);
        }
        let title = self.names().title(&Place::Folder(dir.into()));
        let (huge, c1, c2) = (self.ui.f.huge, self.ui.t.text, self.ui.t.text2);
        self.ui.c.text(&title, Rect::new(r.x, r.y - 2.0, r.w, 34.0), huge, Align::Left, c1);
        let drive = self.world.drives.iter().find(|d| d.root == dir).filter(|d| d.total > 0).cloned();
        let mut note = match s {
            Some(s) => format!("{} in {}", fmt::size(s.total), fmt::plural(s.files, "file", "files")),
            None => "Adding everything up\u{2026}".into(),
        };
        if let Some(s) = s {
            if s.partial {
                note += " so far";
            }
            if s.online > 0 {
                note += &format!(", and {} that are only online", fmt::size(s.online));
            }
            if let Some((d, free)) = drive.as_ref().and_then(|d| Some((d, d.room()?))) {
                note += &format!(". {} free of {}.", fmt::size(free), fmt::size(d.total));
            }
        }
        let f = self.ui.f.body;
        self.ui.c.text(&note, Rect::new(r.x + 1.0, r.y + 32.0, r.w, 20.0), f, Align::Left, c2);
        self.f_gap(8.0);
    }

    fn space_body(&mut self, dir: &Path, s: &Space, view: f32) {
        let map = self.form.take((view * 0.52).clamp(200.0, 560.0));
        self.space_map(s, map);
        self.f_gap(16.0);
        self.space_kinds(dir, s);
        let at = self.form.at;
        let two = at.w > 820.0;
        let w = if two { (at.w - 20.0) * 0.5 } else { at.w };
        self.form.at = Rect::new(at.x, at.y, w, 0.0);
        self.f_head("In this folder");
        for b in s.blocks.iter().take(ROWS) {
            let note = if b.dir { format!("{}, {}", percent(b.size, s.total), fmt::plural(b.files, "file", "files")) } else { percent(b.size, s.total) };
            self.space_row(&b.path, b.dir, b.size, &note, b.size as f32 / s.blocks[0].size as f32);
        }
        self.f_end();
        let left = self.form.at.y;
        self.form.at = if two { Rect::new(at.x + w + 20.0, at.y, w, 0.0) } else { Rect::new(at.x, left, w, 0.0) };
        self.f_head("Largest files");
        for (p, size) in &s.largest {
            let up = p.parent().unwrap_or(p);
            let note = up.strip_prefix(dir).ok().filter(|r| !r.as_os_str().is_empty()).unwrap_or(up).to_string_lossy().into_owned();
            self.space_row(p, false, *size, &note, *size as f32 / s.largest[0].1.max(1) as f32);
        }
        self.f_end();
        self.form.at = Rect::new(at.x, self.form.at.y.max(left), at.w, 0.0);
    }

    fn space_map(&mut self, s: &Space, map: Rect) {
        let sizes: Vec<u64> = s.blocks.iter().map(|b| b.size).collect();
        let loose = s.total.saturating_sub(sizes.iter().sum());
        for (i, r) in lay_out(&sizes, loose, map) {
            let r = r.inset(1.5, 1.5);
            if r.w < 1.0 || r.h < 1.0 {
                continue;
            }
            match i {
                Some(i) => self.space_block(&s.blocks[i], r, s.total, 0),
                None => self.space_rest(r),
            }
        }
    }

    /// What is too small to be seen on its own.
    fn space_rest(&mut self, r: Rect) {
        let ui = &mut self.ui;
        let c = ui.t.surface.mix(ui.t.text3, 0.16);
        ui.c.round(r, 5.0f32.min(r.w * 0.3).min(r.h * 0.3), c);
        if r.w > 74.0 && r.h > 22.0 {
            let ink = ui.t.text3;
            ui.small("Smaller things", r.inset(8.0, 0.0).cut_top(24.0), ink);
        }
    }

    fn space_block(&mut self, b: &Block, r: Rect, whole: u64, level: u8) {
        let id = if b.dir {
            self.on_place(Place::Space(b.path.clone()))
        } else {
            let p = b.path.clone();
            self.on(move |app| app.reveal(&p))
        };
        let (path, dir) = (b.path.clone(), b.dir);
        self.on_menu(id, move |app| app.space_items(&path, dir));
        let name = b.name();
        let mut tip = format!("{name}\n{}, {}", fmt::size(b.size), percent(b.size, whole));
        if b.dir {
            tip += &format!(", {}", fmt::plural(b.files, "file", "files"));
        }
        self.ui.hit_with(id, r, Cursor::Hand, Some(&tip));
        if !self.ui.c.visible(r) {
            return;
        }
        let radius = (if level == 0 { 7.0f32 } else { 4.0 }).min(r.w * 0.3).min(r.h * 0.3);
        let color = CLASSES[b.class as usize % CLASSES.len()].2;
        let open = level == 0 && b.dir && !b.kids.is_empty() && r.w > 60.0 && r.h > 46.0;
        let ui = &mut self.ui;
        let dark = ui.t.dark;
        let fill = if open { ui.t.surface.mix(color, if dark { 0.22 } else { 0.20 }) } else { ui.t.surface.mix(color, if dark { 0.55 } else { 0.62 }) };
        ui.c.round(r, radius, fill);
        ui.wash(id, r, radius);
        let ink = if open { ui.t.text } else { fill.ink() };
        let mut inner = r.inset(3.0, 3.0);
        let head = if open { inner.cut_top(21.0) } else { inner };
        let (strong, small) = (ui.f.small, ui.f.tiny);
        if head.w > 40.0 && head.h > 14.0 {
            let mut t = Rect::new(head.x + 5.0, head.y, head.w - 10.0, head.h.min(20.0));
            let size = fmt::size(b.size);
            let sw = ui.c.measure(&size, small);
            if open || head.h < 38.0 {
                if t.w > sw + 70.0 {
                    let s = t.cut_right(sw);
                    ui.c.text(&size, s, small, Align::Left, ink.a(0.75));
                    t.cut_right(8.0);
                }
            } else if t.w > sw {
                ui.c.text(&size, t.offset(0.0, 17.0), small, Align::Left, ink.a(0.75));
            }
            ui.c.text(&name, t, strong, Align::Left, ink);
        }
        if open {
            let sizes: Vec<u64> = b.kids.iter().map(|k| k.size).collect();
            let loose = b.size.saturating_sub(sizes.iter().sum());
            for (i, k) in lay_out(&sizes, loose, inner) {
                let k = k.inset(1.0, 1.0);
                if k.w < 1.0 || k.h < 1.0 {
                    continue;
                }
                match i {
                    Some(i) => self.space_block(&b.kids[i], k, whole, level + 1),
                    None => {
                        let c = self.ui.t.surface.mix(color, 0.34);
                        self.ui.c.round(k, 4.0f32.min(k.w * 0.3).min(k.h * 0.3), c);
                    }
                }
            }
        }
        if level == 0 {
            self.ui.focus_ring(id, r, radius);
        }
    }

    /// How much there is of each kind, as one bar. A click lists the files.
    fn space_kinds(&mut self, dir: &Path, s: &Space) {
        let bar = self.form.take(12.0);
        let mut order: Vec<usize> = (0..CLASSES.len()).filter(|&i| s.classes[i] > 0).collect();
        order.sort_by_key(|&i| (i == CLASSES.len() - 1, std::cmp::Reverse(s.classes[i])));
        let mut x = bar.x;
        let n = order.len();
        for (k, &i) in order.iter().enumerate() {
            let w = ((s.classes[i] as f64 / s.total as f64) as f32 * bar.w).max(3.0).min(bar.right() - x);
            let w = if k + 1 == n { bar.right() - x } else { w };
            let corners = match (k == 0, k + 1 == n) {
                (true, true) => Corners::ALL,
                (true, false) => Corners::LEFT,
                (false, true) => Corners::RIGHT,
                _ => Corners(0),
            };
            self.ui.c.round_some(Rect::new(x, bar.y, (w - if k + 1 == n { 0.0 } else { 2.0 }).max(1.0), bar.h), 6.0, corners, CLASSES[i].2);
            x += w;
        }
        self.f_gap(8.0);
        let (small, c1, c3) = (self.ui.f.small, self.ui.t.text, self.ui.t.text3);
        let at = self.form.at;
        let (mut x, mut y) = (at.x - 7.0, at.y);
        for i in order {
            let (title, query, color) = CLASSES[i];
            let size = fmt::size(s.classes[i]);
            let (a, b) = (self.ui.c.measure(title, small), self.ui.c.measure(&size, small));
            let w = a + b + 39.0;
            if x + w > at.right() && x > at.x {
                (x, y) = (at.x - 7.0, y + 27.0);
            }
            let r = Rect::new(x, y, w, 26.0);
            x += w + 5.0;
            if !query.is_empty() {
                let within = dir.to_path_buf();
                let id = self.on(move |app| {
                    app.go(Place::Search { text: query.into(), within: Some(within.clone()) });
                    let p = app.here_mut();
                    (p.view.sort, p.view.down) = (Column::Size, true);
                });
                self.ui.hit_with(id, r, Cursor::Hand, Some("List these files"));
                self.ui.wash(id, r, 6.0);
                self.ui.focus_ring(id, r, 6.0);
            }
            self.ui.c.round(Rect::new(r.x + 8.0, r.cy() - 4.5, 9.0, 9.0), 4.5, color);
            self.ui.c.text(title, Rect::new(r.x + 24.0, r.y, a + 2.0, r.h), small, Align::Left, c1);
            self.ui.c.text(&size, Rect::new(r.x + 30.0 + a, r.y, b + 4.0, r.h), small, Align::Left, c3);
        }
        self.form.at.y = y + 34.0;
    }

    fn space_row(&mut self, path: &Path, dir: bool, size: u64, note: &str, part: f32) {
        let r = self.f_line(44.0);
        let id = if dir {
            self.on_place(Place::Space(path.into()))
        } else {
            let p = path.to_path_buf();
            self.on(move |app| app.reveal(&p))
        };
        let p = path.to_path_buf();
        self.on_menu(id, move |app| app.space_items(&p, dir));
        let row = r.inset(-9.0, 1.0);
        self.ui.hit(id, row);
        self.ui.focus_ring(id, row, 7.0);
        if !self.ui.c.visible(row) {
            return;
        }
        self.ui.wash(id, row, 7.0);
        let mut t = r;
        let icon = t.cut_left(24.0);
        self.file_art(path, dir, 0, icon, 22.0);
        t.cut_left(11.0);
        let (small, c1, c3, link) = (self.ui.f.small, self.ui.t.text, self.ui.t.text3, self.ui.t.link);
        let s = t.cut_right(68.0);
        self.ui.c.text(&fmt::size(size), s, small, Align::Right, c1);
        if t.w > 230.0 {
            let bar = t.cut_right(92.0).center(84.0, 5.0);
            self.ui.bar(bar, if size > 0 { part.clamp(0.02, 1.0) } else { 0.0 }, link);
        }
        t.cut_right(10.0);
        let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
        let body = self.ui.f.body;
        self.ui.c.text(&name, Rect::new(t.x, r.cy() - 17.0, t.w, 18.0), body, Align::Left, c1);
        self.ui.small(note, Rect::new(t.x, r.cy() + 1.0, t.w, 16.0), c3);
    }

    fn space_items(&self, path: &Path, dir: bool) -> Vec<Item> {
        let p = path.to_path_buf();
        let mut out = if dir {
            let mut v = self.place_items(&Place::Folder(p.clone()));
            v.retain(|i| i.label != "See what\u{2019}s taking up space");
            v
        } else {
            let (a, b, c) = (p.clone(), p.clone(), p.clone());
            vec![
                Item::new("Open", glyph::OPEN, move |app| app.open_one(&a)),
                Item::new("Show in its folder", glyph::FOLDER, move |app| app.reveal(&b)),
                Item::new("Copy path", glyph::LINK, move |app| app.copy_said(&c.to_string_lossy(), "the path")).line(),
            ]
        };
        out.push(Item { danger: true, ..Item::new("Delete", glyph::DELETE, move |app| app.bin(vec![p.clone()])).line() });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rectangles_fill_the_map_and_keep_their_size() {
        let r = Rect::new(10.0, 20.0, 600.0, 400.0);
        let sizes = [600.0, 300.0, 200.0, 100.0, 50.0, 50.0, 20.0, 1.0];
        let got = squares(&sizes, r);
        let area: f32 = got.iter().map(|g| g.w * g.h).sum();
        assert!((area - r.w * r.h).abs() < 5.0, "{area}");
        let total: f64 = sizes.iter().sum();
        for (g, s) in got.iter().zip(sizes) {
            assert!(((g.w * g.h) as f64 / (600.0 * 400.0) - s / total).abs() < 0.001);
            assert!(g.x >= 9.99 && g.y >= 19.99 && g.right() <= 610.1 && g.bottom() <= 420.1, "{g:?}");
            assert!(s < 20.0 || g.w.max(g.h) / g.w.min(g.h) < 4.0, "{g:?} is too narrow");
        }
        // None covers another.
        for (i, a) in got.iter().enumerate() {
            for b in &got[i + 1..] {
                let (w, h) = (a.right().min(b.right()) - a.x.max(b.x), a.bottom().min(b.bottom()) - a.y.max(b.y));
                assert!(w < 0.01 || h < 0.01, "{a:?} {b:?}");
            }
        }
        assert!(squares(&[], r).is_empty());
        // Things too small to see are put together, in their place among the others.
        let small = lay_out(&[100_000, 50_000, 1, 1], 30_000, r);
        assert_eq!(small.iter().map(|s| s.0).collect::<Vec<_>>(), [Some(0), Some(1), None]);
        assert!(lay_out(&[], 0, r).is_empty());
    }

    #[test]
    fn counts_what_no_index_covers() {
        let root = std::env::temp_dir().join(format!("space-test-{}", std::process::id()));
        std::fs::create_dir_all(root.join("films/old/older")).unwrap();
        std::fs::create_dir_all(root.join("texts")).unwrap();
        for (f, n) in [("films/a.mp4", 500), ("films/old/b.mp4", 300), ("films/old/older/c.mkv", 100), ("films/list.txt", 7), ("texts/d.txt", 40), ("e.zip", 60)] {
            std::fs::write(root.join(f), vec![0u8; n]).unwrap();
        }
        let s = count(&root, &Cancel::new(), &mut |_| {});
        assert_eq!((s.total, s.files, s.partial), (1007, 6, false));
        let show = |b: &Block| (b.name(), b.size, b.files, b.class);
        assert_eq!(s.blocks.iter().map(show).collect::<Vec<_>>(), [("films".into(), 907, 4, 0), ("e.zip".into(), 60, 1, 5), ("texts".into(), 40, 1, 3)]);
        assert_eq!(s.blocks[0].kids.iter().map(show).collect::<Vec<_>>(), [("a.mp4".into(), 500, 1, 0), ("old".into(), 400, 2, 0), ("list.txt".into(), 7, 1, 3)]);
        assert_eq!((s.classes[0], s.classes[3], s.classes[5]), (900, 47, 60));
        assert_eq!(s.largest[0], (root.join("films\\a.mp4"), 500));
        assert_eq!(s.largest.len(), 6);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn indexed_empty_children() {
        let s = crate::app::stage::Stage::new("space-empty", &["mixed/a.txt", "mixed/b.txt"]);
        std::fs::write(s.1.join("mixed/b.txt"), []).unwrap();
        std::fs::write(s.1.join("mixed/a.txt"), [1]).unwrap();
        let o = index::Options { dir: s.1.join("cache"), drives: vec![s.1.clone()], skip: vec![] };
        let stop = AtomicBool::new(false);
        index::update(&o, &stop, &mut |_| {}).unwrap();
        let known = Space::from_index(&index::Index::open(&o.dir), &s.1, &stop).unwrap();
        assert_eq!(known.blocks.iter().find(|b| b.name() == "mixed").unwrap().files, 2);
    }

    #[test]
    fn oversized_index_blocks() {
        let s = crate::app::stage::Stage::new("space-size", &["mixed/a.txt", "mixed/b.zip"]);
        let root = s.1.join("mixed");
        let o = index::Options { dir: s.1.join("cache"), drives: vec![root.clone()], skip: vec![] };
        let stop = AtomicBool::new(false);
        index::update(&o, &stop, &mut |_| {}).unwrap();
        let file = std::fs::read_dir(&o.dir).unwrap().next().unwrap().unwrap().path();
        let mut data = std::fs::read(&file).unwrap();
        // The first column after the header holds the root size and both file sizes.
        data[80..104].fill(255);
        std::fs::write(file, data).unwrap();
        assert!(Space::from_index(&index::Index::open(&o.dir), &root, &stop).is_none());
    }

    #[test]
    fn the_index_says_the_same_as_counting() {
        let home = std::env::temp_dir().join(format!("space-index-test-{}", std::process::id()));
        let root = home.join("root");
        // One of them has nothing but folders in it, and one only an empty file.
        for (f, n) in [("only/folders/film.mp4", 500), ("only/more/deeper/song.mp3", 80), ("texts/d.txt", 40), ("texts/old/e.txt", 5), ("none/empty.txt", 0), ("e.zip", 60)] {
            std::fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
            std::fs::write(root.join(f), vec![0u8; n]).unwrap();
        }
        let o = index::Options { dir: home.join("index"), drives: vec![root.clone()], skip: vec![] };
        index::update(&o, &AtomicBool::new(false), &mut |_| {}).unwrap();
        let known = Space::from_index(&index::Index::open(&o.dir), &root, &AtomicBool::new(false)).unwrap();
        let counted = count(&root, &Cancel::new(), &mut |_| {});
        assert_eq!(known.blocks.iter().map(|b| (b.name(), b.size, b.files)).collect::<Vec<_>>(), [("only".into(), 580, 2), ("e.zip".into(), 60, 1), ("texts".into(), 45, 2)]);
        assert_eq!((&known.blocks, known.total, known.files, known.classes), (&counted.blocks, counted.total, counted.files, counted.classes));
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn every_search_for_a_class_works() {
        for (title, query, _) in CLASSES {
            let q = crate::app::parse_query(query);
            assert!(query.is_empty() || !q.kinds.is_empty() && q.words.is_empty(), "{title}");
        }
        assert_eq!(class_of(kind::of(b"mp4")), 0);
        assert_eq!((percent(1, 2), percent(1, 100), percent(1, 100_000)), ("50%".into(), "1.0%".into(), "< 0.1%".into()));
    }
}
