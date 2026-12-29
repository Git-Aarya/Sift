//! Compare the paths in this pane. A load, including its progress, belongs to just one Run.

mod data;
mod draw;

use super::{input::Mods, load::Run, palette::ANY, place::Place, undo::Change, App, Focus};
use crate::{
    cmd::Key,
    helper::Ask,
    sys::fmt,
    ui::{glyph, Wid},
};
use connect::Cancel;
use data::{Content, Tree};
use diff::State::*;
use gfx::Rect;
use std::path::{Path, PathBuf};

const MIXED: &str = "Choose two files or two folders. A file and a folder can\u{2019}t be compared";
const ROW: f32 = 21.0;
const ITEM: f32 = 44.0;
type Target = (PathBuf, bool);

#[derive(Debug, PartialEq)]
enum Choice {
    Pair(PathBuf, PathBuf),
    Pick(Target),
    Mixed,
    Invalid,
}

fn choose(picks: &[Vec<Target>], dirs: &[PathBuf], active: usize) -> Choice {
    let pair = |a: &Target, b: &Target| if a.1 == b.1 { Choice::Pair(a.0.clone(), b.0.clone()) } else { Choice::Mixed };
    if let Some([a, b]) = picks.get(active).map(Vec::as_slice) {
        return pair(a, b);
    }
    let mut all = picks.iter().flatten();
    match (all.next(), all.next(), all.next()) {
        (None, None, None) if dirs.len() == 2 => Choice::Pair(dirs[0].clone(), dirs[1].clone()),
        (Some(a), None, None) => Choice::Pick(a.clone()),
        (Some(a), Some(b), None) => pair(a, b),
        _ => Choice::Invalid,
    }
}

#[derive(Clone, Copy, Default)]
struct Options {
    ignore: diff::Ignore,
    only: bool,
    hidden: bool,
    filter: u8,
}

#[derive(Default)]
pub struct Compare {
    paths: [PathBuf; 2],
    options: Options,
    meta: Option<[diff::Side; 2]>,
    content: Content,
    progress: Option<usize>,
    offset: f32,
    over: f32,
    pub(super) body: Rect,
}

impl Compare {
    pub fn sideways(&mut self, by: f32) {
        self.offset = (self.offset + by).clamp(0., self.over);
    }
    fn file_pair(&self, i: usize) -> Option<Place> {
        let Content::Tree(t) = &self.content else { return None };
        let e = &t.entries[*t.shown.get(i)?];
        (!e.dir && matches!(e.state, Same | Different))
            .then(|| Place::Compare { left: self.paths[0].join(&e.path), right: self.paths[1].join(&e.path) })
    }
}

impl App {
    fn comparison_choice(&self) -> Choice {
        let tab = &self.tabs[self.tab];
        let mut dirs = Vec::new();
        let mut picks = Vec::new();
        for p in &tab.panes {
            if let Place::Folder(f) = &p.place {
                dirs.push(f.clone());
            }
            if !p.on_disk() && p.picked.count > 0 {
                return Choice::Invalid;
            }
            picks.push(p.chosen().into_iter().take(3).map(|i| (p.path(i), p.entry(i).is_dir())).collect());
        }
        choose(&picks, &dirs, tab.active)
    }

    pub fn compare_pair_ready(&self) -> bool {
        matches!(self.comparison_choice(), Choice::Pair(..) | Choice::Mixed)
    }

    pub fn compare_selection(&mut self) {
        match self.comparison_choice() {
            Choice::Pair(left, right) => self.go(Place::Compare { left, right }),
            Choice::Mixed => self.warn(MIXED),
            Choice::Invalid => self.warn("Select one or two files or folders on disk to compare"),
            Choice::Pick((left, dir)) => {
                let title = "Compare with\u{2026}";
                if dir {
                    self.pick_old_folder(title, glyph::SPLIT, move |app, right| app.go(Place::Compare { left: left.clone(), right }));
                } else {
                    self.pick_file(title, glyph::SPLIT, ANY, move |app, right| app.go(Place::Compare { left: left.clone(), right }));
                }
            }
        }
    }

    fn comparing(&mut self, run: Run) -> Option<&mut Compare> {
        self.pane_by_id(run.id).filter(|p| run.is_of(p))?.compare.as_deref_mut()
    }

    pub fn load_compare(&mut self, run: Run, paths: [PathBuf; 2], cancel: Cancel) {
        let hidden = self.cfg.show_hidden;
        let Some(p) = self.pane_by_id(run.id) else { return };
        let c = p.compare.get_or_insert_with(|| {
            Box::new(Compare { paths: paths.clone(), options: Options { filter: 14, ..Default::default() }, ..Default::default() })
        });
        c.options.hidden = hidden;
        let options = c.options;
        c.progress = Some(0);
        self.work.slow(move |tx| {
            let mut meta = None;
            let result = data::read(&paths, options, &cancel, run, &tx, &mut meta);
            if cancel.is_cancelled() {
                return;
            }
            tx.send(move |app| {
                let Some(c) = app.comparing(run) else { return };
                c.progress = None;
                c.meta = meta;
                c.content = result.unwrap_or_else(|e| Content::Message(format!("Couldn\u{2019}t compare these items. {e}")));
                if let Some(p) = app.pane_by_id(run.id) {
                    if let Some(y) = p.restore.take() {
                        p.scroll.content = f32::MAX;
                        p.scroll.jump(y);
                    }
                }
            });
        });
    }

    pub fn check_comparisons(&mut self) {
        for p in self.tabs.iter().flat_map(|t| &t.panes) {
            let Some(c) = p.compare.as_ref().filter(|c| c.progress.is_none() && !matches!(c.content, Content::Tree(_))) else { continue };
            let (id, run, meta, paths) = (p.id, p.run, c.meta, c.paths.clone());
            self.work.run(
                move || paths.map(|p| data::details(&p).ok().map(|d| d.1)),
                move |app, now| {
                    if Some(now) != meta.map(|m| m.map(Some)) && app.pane_by_id(id).is_some_and(|p| p.run == run) {
                        app.reload(id);
                    }
                },
            );
        }
    }

    fn swap_compare(&mut self) {
        let p = self.here_mut();
        let Some(c) = &mut p.compare else { return };
        c.paths.swap(0, 1);
        if let Place::Compare { left, right } = &mut p.place {
            std::mem::swap(left, right);
        }
        c.content = Content::Waiting;
        c.meta = None;
        let id = p.id;
        self.reload(id);
    }

    fn compare_option(&mut self, i: usize) {
        let p = self.here_mut();
        let Some(c) = &mut p.compare else { return };
        let o = &mut c.options;
        match &mut c.content {
            Content::Tree(t) => {
                o.filter = if i == 0 { 30 } else { 1 << i };
                t.filter(o.filter);
                p.scroll.jump(0.);
                return;
            }
            Content::Text(t) => match i {
                0 => o.ignore.space ^= true,
                1 => o.ignore.case ^= true,
                2 => o.ignore.blank_lines ^= true,
                _ => {
                    o.only ^= true;
                    t.fold(o.only);
                    p.scroll.jump(0.);
                    if c.progress.is_none() {
                        return;
                    }
                }
            },
            _ => return,
        }
        let id = p.id;
        self.reload(id);
    }

    fn difference(&mut self, back: bool) {
        let p = self.here_mut();
        let Some(c) = &mut p.compare else { return };
        if let Content::Text(t) = &mut c.content {
            let s = &mut p.scroll;
            let at =
                t.current.filter(|&i| (s.at..s.at + s.view).contains(&(i as f32 * ROW))).or_else(|| (s.to > 0.).then_some((s.to / ROW) as usize));
            t.current = data::next(&t.blocks, at, back);
            if let Some(i) = t.current {
                s.jump(i as f32 * ROW - s.view * 0.3);
            }
        }
    }

    pub fn compare_press(&mut self, id: Wid, clicks: u8, m: Mods) -> bool {
        let Wid::PageButton(side, n) = id else { return false };
        if n >= 200 {
            return false;
        }
        let Some((_, y)) = self.ui.mouse else { return false };
        let Some(c) = self.tabs[self.tab].panes.get(side as usize).and_then(|p| p.compare.as_ref()) else { return false };
        if !matches!(c.content, Content::Tree(_)) {
            return false;
        }
        let i = ((y - c.body.y + self.tabs[self.tab].panes[side as usize].scroll.at) / ITEM) as usize;
        self.activate(side);
        self.ui.focus = Wid::None;
        self.focus = Focus::Files;
        let Some(c) = &mut self.here_mut().compare else { return false };
        if clicks >= 2 {
            if let Some(place) = c.file_pair(i) {
                self.go(place);
            }
        } else if let Content::Tree(t) = &mut c.content {
            t.select(i, m.ctrl, m.shift);
        }
        true
    }

    pub fn compare_key(&mut self, k: Key) -> bool {
        if k.alt || self.here().compare.is_none() {
            return false;
        }
        if self.focus == Focus::Form && matches!(k.code, 13 | 32 | 0x25 | 0x27) {
            return false;
        }
        if !k.ctrl {
            match k.code {
                0x74 => {
                    self.reload(self.here().id);
                    return true;
                }
                0x53 => {
                    self.swap_compare();
                    return true;
                }
                0x4e | 0x50 | 0x72 => {
                    self.difference(k.code == 0x50 || k.code == 0x72 && k.shift);
                    return true;
                }
                _ => (),
            }
        }
        let p = self.here_mut();
        let Some(c) = &mut p.compare else { return false };
        let s = &mut p.scroll;
        match &mut c.content {
            Content::Tree(t) if !t.shown.is_empty() => {
                let last = t.shown.len() - 1;
                let at = t.cursor.unwrap_or(0);
                let page = (s.view / ITEM).floor().max(1.) as usize;
                let i = match k.code {
                    0x41 if k.ctrl => {
                        t.picked.extend(0..=last);
                        return true;
                    }
                    13 => {
                        if let Some(place) = c.file_pair(at) {
                            self.go(place)
                        }
                        return true;
                    }
                    32 => {
                        t.select(at, true, k.shift);
                        return true;
                    }
                    0x26 => at.saturating_sub(1),
                    0x28 => t.cursor.map_or(0, |n| n + 1).min(last),
                    0x21 => at.saturating_sub(page),
                    0x22 => (at + page).min(last),
                    0x24 => 0,
                    0x23 => last,
                    _ => return false,
                };
                if k.ctrl && !k.shift {
                    t.cursor = Some(i);
                } else {
                    t.select(i, k.ctrl, k.shift);
                }
                s.reveal(i as f32 * ITEM, ITEM, 0.);
            }
            Content::Text(t) if !k.ctrl => match k.code {
                13 => {
                    let first = (s.at / ROW) as usize;
                    if let Some(i) = (first..(first + (s.view / ROW).ceil() as usize).min(t.shown.len())).find(|&i| t.shown[i].len() > 1) {
                        t.expand(i);
                        s.jump(i as f32 * ROW - ROW * 3.);
                    }
                }
                0x26 => s.by(-ROW),
                0x28 => s.by(ROW),
                0x21 => s.by(-s.view * 0.9),
                0x22 => s.by(s.view * 0.9),
                0x24 => s.jump(0.),
                0x23 => s.jump(s.max()),
                0x25 => c.sideways(-60.),
                0x27 => c.sideways(60.),
                _ => return false,
            },
            _ => return false,
        }
        self.focus = Focus::Files;
        self.ui.focus = Wid::None;
        true
    }

    fn compare_copy(&mut self, right: bool) {
        let p = self.here();
        let Some(c) = &p.compare else { return };
        let Content::Tree(t) = &c.content else { return };
        let (from, to) = (&c.paths[usize::from(!right)], &c.paths[usize::from(right)]);
        let pairs = t.pairs(from, to, right);
        if pairs.is_empty() {
            return self.warn("There\u{2019}s nothing to copy in this direction");
        }
        let dest = to.clone();
        let title = format!("Copying to {}", name(to));
        // What is there already is asked about while it runs, as with any other copy.
        self.start(title, glyph::COPY, Ask::CopyPairs(pairs), move |app, o| {
            app.say_failures("Some files couldn\u{2019}t be copied", &o);
            let made: Vec<_> = o.done.into_iter().chain(o.merged).map(|p| p.1).collect();
            let mut dirs = vec![dest];
            dirs.extend(made.iter().filter_map(|p| p.parent().map(Path::to_owned)));
            app.touch(&dirs);
            app.did("copying files", Change::New(made));
        });
    }
}

fn name(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_rows_in_a_small_compare() {
        let mut s = crate::app::stage::Stage::new("compare-small", &["left.txt", "right.txt"]);
        let (left, right) = (s.1.join("left.txt"), s.1.join("right.txt"));
        std::fs::write(&left, "left\n".repeat(8)).unwrap();
        std::fs::write(&right, "right\n".repeat(8)).unwrap();
        s.0.go(Place::Compare { left, right });
        s.until(|a| a.here().compare.as_ref().is_some_and(|c| matches!(&c.content, Content::Text(t) if t.shown.len() >= 4)));
        let a = &mut s.0;
        a.cfg.status = true;
        for (w, h, scale, zoom) in [(420, 300, 1., 1.), (525, 375, 1.25, 1.1)] {
            a.cfg.zoom = zoom;
            a.frame(w, h, scale, a.ui.now + 0.05);
            let body = a.here().compare.as_ref().unwrap().body;
            assert!(body.h >= 4. * ROW, "{body:?}");
            let filters: Vec<_> = a.ui.hits.iter().filter(|hit| hit.tip.as_deref().is_some_and(|tip| tip.starts_with("Ignore ") || tip == "Only differences")).collect();
            assert_eq!(filters.len(), 4);
            assert!(filters.iter().all(|hit| hit.r.y == filters[0].r.y && hit.r.bottom() < body.y));
        }
    }

    #[test]
    fn ordered_choices() {
        let a = ("z".into(), false);
        let b = ("a".into(), false);
        let pair = Choice::Pair("z".into(), "a".into());
        assert_eq!(choose(&[vec![a.clone(), b.clone()]], &[], 0), pair);
        assert_eq!(choose(&[vec![a.clone()], vec![b]], &[], 1), pair);
        assert_eq!(choose(&[vec![], vec![]], &["z".into(), "a".into()], 0), pair);
        assert_eq!(choose(&[vec![a.clone()]], &[], 0), Choice::Pick(a.clone()));
        assert_eq!(choose(&[vec![a, ("dir".into(), true)]], &[], 0), Choice::Mixed);
        assert_eq!(choose(&[vec![]], &[], 0), Choice::Invalid);
    }
}
