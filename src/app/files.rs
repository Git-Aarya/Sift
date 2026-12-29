//! The file list, drawn as details, tiles or a grid.

use std::borrow::Cow;
use std::path::PathBuf;

use connect::Service;
use gfx::{hash_of, Align, Color, Corners, FxSet, Rect};

use super::flow::{Flow, Make};
use super::pane::{Fix, Pane, State};
use super::place::{known_glyph, Place, PUBLIC_GITHUB};
use super::thumbs::{self, Thumbs, Want};
use super::world::World;
use super::{App, Focus, Grab, Rename};
use crate::cmd::Cmd;
use crate::config::{Column, Config, Mode};
use crate::sys::fmt::{self, Ticks};
use crate::sys::kind::{self, Kind};
use crate::sys::list::{CLOUD_ONLY, PINNED};
use crate::ui::icons::Icons;
use crate::ui::theme::TAGS;
use crate::ui::wid::Bar;
use crate::ui::{glyph, Button, Cursor, Ui, Wid};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Col {
    pub id: Column,
    pub x: f32,
    pub w: f32,
}

/// Which columns a place shows, before checking what fits.
fn wanted(p: &Pane, cfg: &Config) -> Vec<Column> {
    match &p.place {
        Place::Folder(_) => cfg.columns.clone(),
        Place::Bin => vec![Column::Folder, Column::Modified, Column::Size],
        // Found by what is in the files: show the line.
        Place::Search { .. } if !p.list.remote.is_empty() => vec![Column::Note, Column::Folder, Column::Modified],
        Place::Archive { .. } if p.place.archive_results() => vec![Column::Folder, Column::Modified, Column::Size],
        Place::Archive { .. } => vec![Column::Modified, Column::Type, Column::Size],
        Place::Cloud { account, trail } => {
            let service = cfg.accounts.iter().find(|a| a.id == *account).map(|a| a.service);
            match service {
                Some(Service::Gmail | Service::Outlook | Service::Imap) => vec![Column::From, Column::Note, Column::Modified, Column::Size],
                Some(Service::GitHub) if trail.is_empty() => vec![Column::Note, Column::Modified],
                None if account.starts_with(PUBLIC_GITHUB) && trail.is_empty() => vec![Column::Note, Column::Modified],
                Some(Service::GitHub) | None if !p.place.on_phone() => vec![Column::Type, Column::Size],
                _ => vec![Column::Modified, Column::Type, Column::Size],
            }
        }
        _ => vec![Column::Folder, Column::Modified, Column::Size],
    }
}

/// Lays columns out from the right edge, leaving out the least useful ones when space is tight.
pub fn columns(p: &Pane, cfg: &Config, width: f32) -> Vec<Col> {
    let width_of = |c: Column| cfg.widths.get(c.title()).copied().unwrap_or(c.width());
    let mut cols = wanted(p, cfg);
    let room = width - 12.0;
    // The boxes to tick take their place away from the names.
    let least = (width * 0.38).clamp(150.0, 260.0) + if cfg.checkboxes { 24.0 } else { 0.0 };
    const DROP: [Column; 10] = [Column::Git, Column::Ext, Column::Created, Column::Type, Column::Tags, Column::Note, Column::From, Column::Folder, Column::Modified, Column::Size];
    for d in DROP {
        if room - cols.iter().map(|&c| width_of(c)).sum::<f32>() >= least {
            break;
        }
        cols.retain(|c| *c != d);
    }
    let mut x = room - cols.iter().map(|&c| width_of(c)).sum::<f32>();
    cols.into_iter()
        .map(|id| {
            let w = width_of(id);
            x += w;
            Col { id, x: x - w, w }
        })
        .collect()
}

/// What a cell says.
pub fn cell(c: Column, p: &Pane, i: usize, cfg: &Config, today: Ticks) -> Cow<'static, str> {
    let e = &p.list.entries[i];
    let date = |t: Ticks| if cfg.friendly_dates { fmt::friendly_date(t, today) } else { fmt::date(t) };
    match c {
        Column::Modified => date(e.modified).into(),
        Column::Created => date(e.created).into(),
        Column::Size => e.known_size().map(fmt::size).unwrap_or_default().into(),
        Column::Type => kind::type_name(e.kind, p.list.ext(i)).to_string().into(),
        Column::Ext => String::from_utf8_lossy(p.list.ext(i)).to_lowercase().into(),
        Column::Folder => p.list.dirs.get(e.dir as usize).map(|d| d.to_string_lossy().into_owned()).unwrap_or_default().into(),
        Column::From => p.list.remote.get(i).map(|r| r.who.clone()).unwrap_or_default().into(),
        Column::Note => p.list.remote.get(i).map(|r| r.note.clone()).unwrap_or_default().into(),
        Column::Name | Column::Tags | Column::Git | Column::Rank => "".into(),
    }
}

/// Everything needed to draw rows, apart from the pane.
pub struct Pen<'a> {
    pub ui: &'a mut Ui,
    pub icons: &'a mut Icons,
    pub cfg: &'a Config,
    pub world: &'a World,
    pub cut: &'a FxSet<PathBuf>,
    pub thumbs: &'a mut Thumbs,
    pub rename: Option<&'a mut Rename>,
    pub today: Ticks,
    /// The pane has the keyboard.
    pub active: bool,
    pub side: u8,
    /// The number of a column that stands beside the open list.
    pub strip: Option<u8>,
}

impl Pen<'_> {
    /// Hidden files are paler, and so are those that wait to be moved.
    pub fn alpha(&self, p: &Pane, i: usize) -> f32 {
        let a = if p.list.entries[i].is_hidden() { 0.55 } else { 1.0 };
        if !self.cut.is_empty() && self.cut.contains(&p.list.path(i)) { a * 0.45 } else { a }
    }

    /// What a file looks like, as large as fits into `r`, or else its icon at size `s`.
    pub fn art(&mut self, p: &Pane, i: usize, r: Rect, s: f32, large: bool) {
        let e = &p.list.entries[i];
        let Some(want) = thumbs::want(e.kind, p.list.ext(i), large, self.cfg.system_icons).filter(|w| *w != Want::TypeIcon || !p.extra.colors.contains_key(&(i as u32))) else {
            return self.icon(p, i, r, s);
        };
        let k = self.ui.c.scale;
        let room = if want == Want::Thumb { (r.w, r.h) } else { (s, s) };
        let Some((art, shown)) = self.thumbs.get(p, i, want, room.0.min(room.1) * k, self.ui.now) else {
            return self.icon(p, i, r, s);
        };
        if shown < 1.0 {
            self.ui.moving = true;
            // Fading both at once would let the background shine through in between.
            if shown < 0.5 {
                self.icon(p, i, r, s);
            }
        }
        let alpha = self.alpha(p, i);
        let b = super::page::draw_art(self.ui, &art, shown, r.center(room.0, room.1), e.kind == Kind::Video, alpha);
        if e.link || e.kind == Kind::Shortcut {
            self.arrow(b);
        }
    }

    /// Links get the small arrow everyone knows.
    fn arrow(&mut self, b: Rect) {
        let d = (b.w.min(b.h) * 0.42).clamp(9.0, 22.0);
        let a = Rect::new(b.x, b.bottom() - d, d, d);
        let (fill, ink) = (self.ui.t.surface, self.ui.t.link);
        self.ui.c.round(a, d * 0.25, fill);
        self.ui.c.icon(glyph::FORWARD, a, d * 0.72, ink);
    }

    fn icon(&mut self, p: &Pane, i: usize, r: Rect, s: f32) {
        let e = &p.list.entries[i];
        let alpha = self.alpha(p, i);
        let b = r.center(s, s);
        if matches!(&p.place, Place::Net(host) if host.is_empty()) {
            let c = self.ui.t.link.a(alpha);
            self.ui.c.icon(glyph::DESKTOP, b, s * 0.86, c);
        } else if e.is_dir() {
            let color = p.extra.colors.get(&(i as u32)).map(|&c| TAGS[c as usize % 8].1).unwrap_or(self.ui.t.folder);
            let known = p.list.dirs.get(e.dir as usize).and_then(|d| {
                let name = p.list.name_bytes(i);
                self.world.known.iter().find(|(_, k)| k.file_name().is_some_and(|n| n.as_encoded_bytes() == name) && k.parent() == Some(d)).map(|(k, _)| known_glyph(*k))
            });
            self.icons.folder(self.ui, b, s, color, known.filter(|_| s >= 20.0), alpha);
        } else {
            self.icons.file(self.ui, b, s, e.kind, p.list.ext(i), alpha);
        }
        if e.link || e.kind == Kind::Shortcut {
            self.arrow(b);
        }
    }

    /// The name with matches lit up, keeping its extension in view when it is cut short.
    fn name(&mut self, p: &Pane, i: usize, r: Rect, style: gfx::Style, c: Color) -> f32 {
        let name = p.list.name(i);
        let ext = p.list.ext(i).len();
        let shown = if !self.cfg.show_ext && ext > 0 { &name[..name.len().saturating_sub(ext + 1)] } else { &name[..] };
        let tail = if self.cfg.show_ext && ext > 0 { ext + 1 } else { 0 };
        if !p.query.is_empty() {
            self.ui.marks(shown, &p.query.marks(shown), r, style);
        }
        let c = if p.extra.git.get(&(i as u32)) == Some(&b'!') { self.ui.t.text3 } else { c };
        self.ui.c.text_keep_end(shown, tail, r, style, c)
    }

    /// Dots for the tags, and a sign for a note.
    fn tags(&mut self, p: &Pane, i: usize, x: f32, cy: f32) -> f32 {
        let tags = p.extra.tags.get(&(i as u32)).map_or(&[][..], |t| &t[..t.len().min(4)]);
        for (n, &t) in tags.iter().enumerate() {
            let c = TAGS[t as usize % 8].1;
            self.ui.c.round(Rect::new(x + n as f32 * 11.0, cy - 4.0, 8.0, 8.0), 4.0, c);
        }
        let used = tags.len() as f32 * 11.0;
        if p.extra.notes.contains(&(i as u32)) {
            let c = self.ui.t.text3;
            self.ui.c.icon(glyph::NOTE, Rect::new(x + used, cy - 7.0, 14.0, 14.0), 11.0, c);
            return used + 16.0;
        }
        used
    }

    /// Selection, hover and keyboard highlight behind an item.
    fn back(&mut self, p: &Pane, pos: usize, r: Rect, radius: f32) {
        let id = self.strip.map_or(Wid::Row(self.side, pos as u32), |n| Wid::Strip(self.side, n, pos as u32));
        self.ui.hit(id, r);
        let g = self.ui.glow(id);
        let t = &self.ui.t;
        if p.is_picked(pos) {
            let c = if self.active { t.select.mix(t.select_hover, g) } else { t.select_dim };
            // Rows selected next to each other read as one block.
            let joined = |q: usize| p.flow.cols == 1 && matches!(p.flow.mode, Mode::Details | Mode::Columns) && q < p.len() && p.is_picked(q) && (p.flow.rect(q).y - p.flow.rect(pos).y).abs() < p.flow.step.1 * 1.5;
            let (up, down) = (pos > 0 && joined(pos - 1), joined(pos + 1));
            let corners = match (up, down) {
                (false, false) => Corners::ALL,
                (true, false) => Corners::BOTTOM,
                (false, true) => Corners::TOP,
                (true, true) => Corners(0),
            };
            self.ui.c.round_some(r, radius, corners, c);
        } else {
            self.ui.wash(id, r, radius);
        }
        if self.active && p.cursor == Some(pos) && self.ui.show_focus {
            let c = self.ui.t.link.a(0.8);
            self.ui.c.stroke(r.inset(0.5, 0.5), radius, c);
        }
    }

    fn rename_box(&mut self, r: Rect, style: gfx::Style) {
        let Some(re) = self.rename.as_deref_mut() else { return };
        let (fill, edge) = (self.ui.t.surface, if re.problem.is_some() { self.ui.t.bad } else { self.ui.t.link });
        self.ui.c.round(r, 5.0, fill);
        self.ui.c.stroke(r, 5.0, edge);
        self.ui.field(Wid::RenameField, &mut re.field, r.inset(6.0, 1.0), "", true, style);
    }

    pub fn details(&mut self, p: &Pane, pos: usize, r: Rect, cols: &[Col]) {
        let i = p.row(pos);
        self.back(p, pos, r, 6.0);
        let mut b = r.inset(10.0, 0.0);
        if p.flow.mode == Mode::Columns {
            // Folders lead to the next column.
            let q = b.cut_right(12.0);
            if p.list.entries[i].is_dir() {
                let c = self.ui.t.text3;
                self.ui.c.icon(glyph::RIGHT, q, 8.5, c);
            }
        }
        if self.cfg.checkboxes && self.strip.is_none() {
            self.checkbox(p, pos, b.cut_left(24.0));
        }
        let s = self.cfg.density.icon();
        let icon = b.cut_left(s);
        self.art(p, i, icon, s, false);
        b.cut_left(10.0);
        let right = cols.first().map(|c| r.x + c.x - 8.0).unwrap_or(b.right());
        b.w = (right - b.x).max(20.0);
        let (body, small) = (self.ui.f.body, self.ui.f.small);
        let (text, text2) = (self.ui.t.text, self.ui.t.text2);
        if self.rename.as_ref().is_some_and(|re| re.pane == p.id && re.row == i) {
            let h = 24.0f32.min(r.h);
            self.rename_box(Rect::new(b.x - 7.0, b.cy() - h * 0.5, b.w + 7.0, h), body);
        } else {
            let badges = marks_w(p, i, 6.0);
            let git = p.extra.git.get(&(i as u32)).copied();
            let extra = badges + if git.is_some() { 18.0 } else { 0.0 };
            if p.place.archive_results() && p.flow.mode == Mode::Details && !cols.iter().any(|c| c.id == Column::Folder) {
                let line = b.cut_bottom(20.0);
                self.folder(p, pos, line);
            }
            let name = Rect::new(b.x, b.y, (b.w - extra).max(20.0), b.h);
            let alpha = if p.list.entries[i].is_hidden() { 0.6 } else { 1.0 };
            let mut x = name.x + self.name(p, i, name, body, text.a(alpha)) + 8.0;
            x += self.tags(p, i, x, b.cy());
            if let Some(g) = git {
                let (c, word) = git_mark(self.ui, g);
                let f = self.ui.f.tiny;
                let s = (g as char).to_string();
                let mark = Rect::new(x + 2.0, b.y, 14.0, b.h);
                let id = self.strip.map_or(Wid::Row(self.side, pos as u32), |n| Wid::Strip(self.side, n, pos as u32));
                self.ui.hit_with(id, mark, Cursor::Arrow, Some(word));
                self.ui.c.text(&s, mark, f, Align::Left, c);
            }
        }
        for c in cols {
            let mut q = Rect::new(r.x + c.x, r.y, c.w - 12.0, r.h);
            if c.id == Column::Tags {
                self.tags(p, i, q.x, q.cy());
                continue;
            }
            if c.id == Column::Git {
                if let Some(&g) = p.extra.git.get(&(i as u32)) {
                    let (ink, word) = git_mark(self.ui, g);
                    self.ui.c.text(word, q, small, Align::Left, ink);
                }
                continue;
            }
            if c.id == Column::Folder {
                self.folder(p, pos, q);
                continue;
            }
            let s = cell(c.id, p, i, self.cfg, self.today);
            // Where the contents are kept, for files synced with a cloud drive.
            let attrs = p.list.entries[i].attrs;
            if c.id == Column::Size && attrs & (CLOUD_ONLY | PINNED) != 0 && p.on_disk() {
                let mark = q.cut_right(14.0);
                let ink = self.ui.t.text3;
                self.ui.c.icon(if attrs & CLOUD_ONLY != 0 { glyph::CLOUD } else { glyph::PIN }, mark, 11.0, ink);
                q.cut_right(6.0);
            }
            let align = if c.id == Column::Size { Align::Right } else { Align::Left };
            self.ui.c.text(&s, q, small, align, text2);
        }
    }

    /// Where a file is. The end of it tells more than the beginning, so that part stays.
    fn folder(&mut self, p: &Pane, pos: usize, q: Rect) {
        let Some(dir) = p.list.dirs.get(p.list.entries[p.row(pos)].dir as usize) else { return };
        let s = match &p.place {
            Place::Archive { file, inner } => {
                let base = Place::path_in(file, super::place::archive_parts(inner).0);
                let rest = dir.strip_prefix(base).unwrap_or(dir);
                if rest.as_os_str().is_empty() { "This folder".into() } else { rest.to_string_lossy().into_owned() }
            }
            _ => super::sieve::whereabouts(p, self.world, dir),
        };
        let (small, ink) = (self.ui.f.small, self.ui.t.text2);
        self.ui.hit_with(Wid::Row(self.side, pos as u32), q, Cursor::Arrow, Some(&dir.to_string_lossy()));
        self.ui.c.text_keep_end(&s, s.rfind('\\').map_or(0, |a| s.len() - a), q, small, ink);
    }

    fn checkbox(&mut self, p: &Pane, pos: usize, r: Rect) {
        let id = Wid::RowCheck(self.side, pos as u32);
        self.ui.hit(id, r);
        let on = p.is_picked(pos);
        if on || p.picked.count > 0 || self.ui.hot == id || self.ui.hot == Wid::Row(self.side, pos as u32) {
            let c = self.ui.t.accent;
            self.ui.check(Rect::new(r.x - 2.0, r.y, 18.0, r.h), on, c);
        }
    }

    fn tile(&mut self, p: &Pane, pos: usize, r: Rect) {
        let i = p.row(pos);
        self.back(p, pos, r, 8.0);
        let mut b = r.inset(8.0, 0.0);
        let icon = b.cut_left(42.0);
        self.art(p, i, icon.center(42.0, 42.0), 38.0, true);
        b.cut_left(8.0);
        let (body, small) = (self.ui.f.body, self.ui.f.small);
        let (text, text3) = (self.ui.t.text, self.ui.t.text3);
        let e = p.list.entries[i];
        let line = Rect::new(b.x, r.cy() - 18.0, b.w, 18.0);
        if self.rename.as_ref().is_some_and(|re| re.pane == p.id && re.row == i) {
            self.rename_box(Rect::new(b.x - 6.0, line.y - 2.0, b.w + 6.0, 22.0), body);
        } else {
            let badges = marks_w(p, i, 4.0);
            let w = self.name(p, i, Rect::new(line.x, line.y, line.w - badges, line.h), body, text.a(if e.is_hidden() { 0.6 } else { 1.0 }));
            self.tags(p, i, line.x + w + 6.0, line.cy());
        }
        let about = match (e.is_dir(), e.known_size()) {
            (_, Some(s)) => format!("{}  \u{b7}  {}", kind::type_name(e.kind, p.list.ext(i)), fmt::size(s)),
            (true, None) => cell(Column::Modified, p, i, self.cfg, self.today).into_owned(),
            (false, None) => kind::type_name(e.kind, p.list.ext(i)).to_string(),
        };
        self.ui.c.text(&about, Rect::new(b.x, r.cy() + 1.0, b.w, 17.0), small, Align::Left, text3);
    }

    fn grid(&mut self, p: &Pane, pos: usize, r: Rect) {
        let i = p.row(pos);
        self.back(p, pos, r, 9.0);
        let s = p.view.icon;
        let art = Rect::new(r.x, r.y + 9.0, r.w, s);
        let e = p.list.entries[i];
        self.art(p, i, art.inset(8.0, 0.0), (s * 0.82).min(140.0), true);
        let (body, text) = (self.ui.f.body, self.ui.t.text);
        let label = Rect::new(r.x + 7.0, art.bottom() + 7.0, r.w - 14.0, 34.0);
        if self.rename.as_ref().is_some_and(|re| re.pane == p.id && re.row == i) {
            self.rename_box(Rect::new(label.x - 3.0, label.y - 3.0, label.w + 6.0, 24.0), body);
            return;
        }
        let name = p.list.name(i);
        let ext = p.list.ext(i).len();
        let shown = if !self.cfg.show_ext && ext > 0 { &name[..name.len().saturating_sub(ext + 1)] } else { &name[..] };
        let c = if p.extra.git.get(&(i as u32)) == Some(&b'!') { self.ui.t.text3 } else { text.a(if e.is_hidden() { 0.6 } else { 1.0 }) };
        let lines = self.ui.c.wrap(shown, body, label.w, 2);
        let n = lines.len();
        for (k, (a, b)) in lines.into_iter().enumerate() {
            let line = Rect::new(label.x, label.y + k as f32 * 17.0, label.w, 17.0);
            if k + 1 == n && b < shown.len() {
                // Too long even for two lines: keep the end, which often tells files apart.
                let rest = &shown[a..];
                let tail = rest.char_indices().rev().nth(7).map_or(0, |(j, _)| rest.len() - j);
                self.ui.c.text_keep_end(rest, tail, line, body, c);
            } else {
                self.ui.c.text(shown[a..b].trim(), line, body, Align::Center, c);
            }
        }
        self.tags(p, i, r.right() - 8.0 - marks_w(p, i, 0.0), r.y + 12.0);
        if self.cfg.checkboxes {
            self.checkbox(p, pos, Rect::new(r.x + 8.0, r.y + 6.0, 20.0, 20.0));
        }
    }
}

/// How wide the dots and the sign behind a name are, with a gap before them if there are any.
fn marks_w(p: &Pane, i: usize, gap: f32) -> f32 {
    let i = i as u32;
    let w = p.extra.tags.get(&i).map_or(0, |t| t.len().min(4)) as f32 * 11.0 + if p.extra.notes.contains(&i) { 16.0 } else { 0.0 };
    if w > 0.0 { w + gap } else { 0.0 }
}

/// The colour and word for a git status letter.
fn git_mark(ui: &Ui, g: u8) -> (Color, &'static str) {
    match g {
        b'M' => (ui.t.warn, "Modified"),
        b'A' => (ui.t.good, "Added"),
        b'?' => (ui.t.good, "New"),
        b'D' => (ui.t.bad, "Deleted"),
        b'R' => (ui.t.link, "Renamed"),
        b'U' => (ui.t.bad, "Conflict"),
        b'!' => (ui.t.text3, "Ignored"),
        _ => (ui.t.text3, ""),
    }
}

/// A message in the middle of an area, with up to two buttons under it.
pub fn notice(ui: &mut Ui, r: Rect, ch: char, title: &str, text: &str, buttons: &[(Wid, &str, Button)]) {
    let w = (r.w - 40.0).clamp(80.0, 380.0);
    let h = 116.0 + if buttons.is_empty() { 0.0 } else { 46.0 };
    let b = r.center(w, h);
    let disc = Rect::new(b.cx() - 26.0, b.y, 52.0, 52.0);
    let (wash, c1, c2, c3) = (ui.t.hover, ui.t.text, ui.t.text2, ui.t.text3);
    ui.c.round(disc, 26.0, wash);
    ui.c.icon(ch, disc, 22.0, c3);
    let (strong, body) = (ui.f.strong, ui.f.body);
    ui.c.text(title, Rect::new(b.x, disc.bottom() + 12.0, b.w, 20.0), strong, Align::Center, c1);
    let used = ui.para(text, Rect::new(b.x, disc.bottom() + 35.0, b.w, 60.0), body, 18.0, 3, Align::Center, c2);
    let widths: Vec<f32> = buttons.iter().map(|x| ui.button_width(x.1, false)).collect();
    let mut x = b.cx() - (widths.iter().sum::<f32>() + 8.0 * widths.len().saturating_sub(1) as f32) * 0.5;
    for ((id, label, kind), w) in buttons.iter().zip(widths) {
        ui.button(*id, Rect::new(x, disc.bottom() + 47.0 + used, w, 32.0), label, None, *kind, true);
        x += w + 8.0;
    }
}

impl App {
    pub fn draw_panes(&mut self, r: Rect) {
        let t = &self.tabs[self.tab];
        if t.panes.len() == 1 {
            self.draw_sheet(0, r, false);
            return;
        }
        let gap = 8.0;
        let w = ((r.w - gap) * t.share).round();
        let (a, b) = (Rect::new(r.x, r.y, w, r.h), Rect::new(r.x + w + gap, r.y, r.w - w - gap, r.h));
        self.draw_sheet(0, a, true);
        self.draw_sheet(1, b, true);
        self.ui.hit_with(Wid::PaneEdge, Rect::new(a.right() - 1.0, r.y, gap + 2.0, r.h), Cursor::SizeH, None);
    }

    fn draw_sheet(&mut self, side: u8, r: Rect, split: bool) {
        let active = self.tabs[self.tab].active == side as usize;
        let ui = &mut self.ui;
        let (fill, edge, radius) = (ui.t.surface, if split && active { ui.t.link.a(0.7) } else { ui.t.border }, ui.corner);
        ui.c.round(r, radius, fill);
        ui.c.stroke(r, radius, edge);
        ui.hit(Wid::Blank(side), r);
        let mut r = r.inset(1.0, 1.0);
        if split {
            let mut top = r.cut_top(36.0);
            let c = ui.t.border;
            ui.c.line_h(top.x, top.bottom() - 1.0, top.w, c);
            let x = top.cut_right(36.0).center(26.0, 26.0);
            ui.icon_button(Wid::PageButton(side, 200), x, glyph::CLOSE, 9.0, "Close this side", true, false);
            self.draw_crumbs(side, top);
        }
        if self.tabs[self.tab].panes[side as usize].place.is_page() {
            return self.draw_page(side, r);
        }
        if let (true, Place::Folder(dir)) = (self.cfg.show_notes, &self.tabs[self.tab].panes[side as usize].place) {
            let dir = dir.clone();
            let used = self.draw_note(side, &dir, r, (r.h * 0.42).min(300.0));
            r.cut_top(used);
        }
        let used = self.draw_sieve(side, r);
        r.cut_top(used);
        if self.tabs[self.tab].panes[side as usize].view.mode == Mode::Columns {
            return self.draw_columns(side, r);
        }
        self.draw_list(side, r);
        if active {
            self.draw_actions(r);
        }
    }

    pub fn draw_list(&mut self, side: u8, mut r: Rect) {
        let App { ui, icons, thumbs, tabs, tab, cfg, world, cut, rename, focus, grab, index, .. } = self;
        let t = &mut tabs[*tab];
        let active = t.active == side as usize;
        let p = &mut t.panes[side as usize];
        let today = fmt::today();
        let details = p.view.mode == Mode::Details;
        let cols = if details { columns(p, cfg, r.w - 12.0) } else { Vec::new() };
        if details {
            let head = r.cut_top(33.0);
            let held = match grab {
                super::Grab::Head { side: s, id, moved: true, .. } if *s == side => Some(*id),
                _ => None,
            };
            draw_head(ui, side, p, head, &cols, held);
        }
        p.area = r;
        if let State::Failed { title, text, fix } = &p.state {
            let retry = [(Wid::PageButton(side, 0), "Try again", Button::Plain)];
            let sign_in = [(Wid::PageButton(side, 1), "Reconnect", Button::Main)];
            let account = [(Wid::PageButton(side, 4), "Sign in\u{2026}", Button::Main), (Wid::PageButton(side, 0), "Try again", Button::Plain)];
            let buttons = match fix {
                Fix::Nothing => &[][..],
                Fix::Retry => &retry,
                Fix::Reconnect => &sign_in,
                Fix::SignIn => &account,
            };
            notice(ui, r, glyph::WARNING, title, text, buttons);
            return;
        }
        let loading = matches!(p.state, State::Loading) && ui.now - p.since > 0.12;
        if loading {
            let c = ui.t.link;
            ui.bar(Rect::new(r.x + 8.0, r.y + 1.0, r.w - 16.0, 2.0), -1.0, c);
        }
        if p.order.is_empty() {
            p.flow = Flow::default();
            if matches!(p.state, State::Loading) {
                if ui.now - p.since > 0.6 {
                    let c = ui.t.text3;
                    let f = ui.f.body;
                    let say = match &p.place {
                        Place::Search { .. } if index.seen > 0 => super::search::progress(index.seen),
                        Place::Search { .. } | Place::Twins(_) if !p.note.is_empty() => p.note.clone(),
                        Place::Search { .. } => "Searching\u{2026}".into(),
                        _ => "Loading\u{2026}".into(),
                    };
                    let w = (r.w - 32.0).clamp(80.0, 520.0);
                    let lines = ui.c.wrap(&say, f, w, 4).len() as f32;
                    ui.para(&say, r.center(w, lines * 19.0), f, 19.0, 4, Align::Center, c);
                }
                return;
            }
            draw_empty(ui, side, p, r);
            return;
        }

        let starts: Vec<usize> = p.groups.iter().map(|g| g.start).collect();
        let two = details && p.place.archive_results() && !cols.iter().any(|c| c.id == Column::Folder);
        let row = cfg.density.row() + if two { 20.0 } else { 0.0 };
        p.flow = Flow::new(Make { mode: p.view.mode, width: r.w - 8.0, row, icon: p.view.icon, n: p.order.len(), groups: &starts });
        // Room at the end for the bar that floats over the list.
        let bar = if cfg.action_bar && p.picked.count > 0 { 58.0 } else { 0.0 };
        let content = p.flow.height + bar;
        p.covered = bar;
        if let Some(at_once) = p.see.take() {
            (p.scroll.content, p.scroll.view) = (content, r.h);
            p.bring_up();
            if at_once {
                p.scroll.at = p.scroll.to;
            }
        }
        p.scroll.step(ui, content, r.h);
        let top = p.scroll.at;
        ui.c.push_clip(r);
        let rename = rename.as_mut().filter(|re| re.pane == p.id && *focus == Focus::Rename);
        let mut pen = Pen { ui, icons, thumbs, cfg, world, cut, rename, today, active: active && ui_has_files(*focus), side, strip: None };
        for pos in p.flow.range(top, top + r.h) {
            let q = p.flow.rect(pos).offset(r.x, r.y - top);
            match p.flow.mode {
                Mode::Details | Mode::Columns => pen.details(p, pos, q, &cols),
                Mode::Tiles => pen.tile(p, pos, q),
                Mode::Grid => pen.grid(p, pos, q),
            }
        }
        let ui = pen.ui;
        // Headings stay at the top until the next one pushes them away.
        if p.flow.head > 0.0 {
            let (now, end) = p.flow.part_at(top.max(0.0));
            let heads: Vec<(usize, f32)> = p.flow.heads(top, top + r.h).filter(|h| h.0 != now).chain([(now, top.min(end - p.flow.head).max(0.0))]).collect();
            for (g, y) in heads {
                let b = Rect::new(r.x, r.y + y - top, r.w - 12.0, p.flow.head);
                let stuck = g == now && top > 0.5;
                if stuck {
                    let c = ui.t.surface;
                    ui.c.fill(Rect::new(b.x, b.y, r.w, b.h - 3.0), c);
                }
                let id = Wid::Group(side, g as u16);
                ui.hit(id, b);
                let end = p.groups.get(g + 1).map(|n| n.start).unwrap_or(p.order.len());
                let (c1, c2) = (ui.t.text2, ui.t.text3);
                let glow = ui.glow(id);
                let strong = ui.f.strong;
                let w = ui.c.text(&p.groups[g].title, Rect::new(b.x + 16.0, b.y + 2.0, b.w - 80.0, b.h - 6.0), strong, Align::Left, c1.mix(ui.t.text, glow));
                // Copies of a file are counted in the heading itself.
                if !matches!(p.place, Place::Twins(..)) {
                    ui.small(&fmt::count((end - p.groups[g].start) as u64), Rect::new(b.x + 26.0 + w, b.y + 2.0, 60.0, b.h - 6.0), c2);
                }
                if stuck {
                    let c = ui.t.border;
                    ui.c.line_h(b.x, b.bottom() - 4.0, r.w, c);
                }
            }
        }
        if let Grab::Marquee { side: s, from, .. } = grab {
            if let (true, Some(m)) = (*s == side, ui.mouse) {
                let q = marquee(*from, (m.0, m.1 + top - r.y)).offset(0.0, r.y - top);
                let (fill, edge) = (ui.t.accent.a(0.16), ui.t.link.a(0.8));
                ui.c.round(q, 3.0, fill);
                ui.c.stroke(q, 3.0, edge);
            }
        }
        ui.c.pop_clip();
        p.scroll.bar(ui, Wid::Bar(Bar::Pane(side)), r);
    }

    /// Common actions for what is selected, floating over the bottom of the list.
    pub fn draw_actions(&mut self, r: Rect) {
        let p = self.here();
        let n = p.picked.count;
        // It makes room for a menu, unless that is one of its own, and for things being dragged.
        let menu = self.menu.as_ref().is_some_and(|m| !matches!(m.owner, Wid::Do(_)));
        let show = self.cfg.action_bar && n > 0 && r.w > 380.0 && self.rename.is_none() && self.grab == Grab::None && self.over.is_none() && !menu;
        let key = hash_of(&("actions", p.id));
        // A double click selects too, so wait a little before showing up.
        let waited = self.ui.now - self.picked_at > 0.28;
        if show && !waited {
            self.ui.wake_in(0.3 - (self.ui.now - self.picked_at));
        }
        let v = self.ui.ease(key, 0.0, (show && waited) as u8 as f32, 0.05);
        if v < 0.02 || n == 0 {
            return;
        }
        let mut cmds = self.actions();
        let label = if n == 1 { "1 selected".to_string() } else { format!("{} selected", fmt::count(n as u64)) };
        let f = self.ui.f.strong;
        let lw = self.ui.c.measure(&label, f);
        // In a narrow pane the ones before "More" are left to that menu.
        while cmds.len() > 3 && lw + 54.0 + cmds.len() as f32 * 36.0 > r.w - 16.0 {
            cmds.remove(cmds.len() - 2);
        }
        let w = lw + 44.0 + cmds.len() as f32 * 36.0 + 10.0;
        let b = Rect::new(r.cx() - w * 0.5, r.bottom() - 56.0 + (1.0 - v) * 10.0, w, 44.0);
        self.bar = Some(b);
        let old = self.ui.c.set_fade(v);
        self.ui.panel(b, 13.0);
        self.ui.hit(Wid::Solid, b);
        let c = self.ui.t.text;
        self.ui.c.text(&label, Rect::new(b.x + 16.0, b.y, lw + 2.0, b.h), f, Align::Left, c);
        let mut x = b.x + 16.0 + lw + 12.0;
        let line = self.ui.t.border;
        self.ui.c.line_v(x, b.y + 11.0, b.h - 22.0, line);
        x += 10.0;
        for c in cmds {
            self.cmd_button(c, Rect::new(x, b.cy() - 17.0, 34.0, 34.0), 15.0, true, false);
            x += 36.0;
        }
        self.ui.c.set_fade(old);
    }
}

fn ui_has_files(f: Focus) -> bool {
    matches!(f, Focus::Files | Focus::Rename | Focus::Filter)
}

/// The rectangle between two corners.
pub fn marquee(a: (f32, f32), b: (f32, f32)) -> Rect {
    Rect::new(a.0.min(b.0), a.1.min(b.1), (a.0 - b.0).abs(), (a.1 - b.1).abs())
}

fn draw_head(ui: &mut Ui, side: u8, p: &Pane, r: Rect, cols: &[Col], held: Option<Column>) {
    let c = ui.t.border;
    ui.c.line_h(r.x, r.bottom() - 1.0, r.w, c);
    let x0 = r.x + 6.0;
    let name = Col { id: Column::Name, x: 10.0, w: cols.first().map(|c| c.x).unwrap_or(r.w - 12.0) - 10.0 };
    for (i, c) in std::iter::once(&name).chain(cols).enumerate() {
        let b = Rect::new(x0 + c.x - 8.0, r.y + 3.0, c.w - 2.0, r.h - 7.0);
        let id = Wid::Head(side, i as u8);
        ui.hit(id, b);
        if held == Some(c.id) {
            let c = ui.t.select;
            ui.c.round(b, 6.0, c);
        } else if held.is_none() {
            ui.wash(id, b, 6.0);
        }
        let on = p.view.sort == c.id && p.sets.is_empty();
        let g = ui.glow(id);
        let ink = if on { ui.t.text2 } else { ui.t.text3.mix(ui.t.text2, g) };
        let title = match (c.id, &p.place) {
            (Column::Folder, Place::Bin) => "Original location",
            (Column::Modified, Place::Bin) => "Deleted",
            (Column::Modified, Place::Recent) => "Opened",
            (Column::Note, Place::Search { .. }) => "Matching line",
            (Column::Note, Place::Cloud { .. }) if cols.iter().any(|c| c.id == Column::From) => "Subject",
            (Column::Modified, Place::Cloud { .. }) if cols.iter().any(|c| c.id == Column::From) => "Received",
            (id, _) => id.title(),
        };
        let mut t = b.inset(8.0, 0.0);
        let small = ui.f.small;
        let right = c.id == Column::Size;
        if right {
            // In line with the numbers below.
            t.w = b.right() - 2.0 - t.x;
        }
        let w = ui.c.measure(title, small);
        ui.c.text(title, t, small, if right { Align::Right } else { Align::Left }, ink);
        if on {
            let ch = if p.view.down { glyph::DOWN } else { glyph::CHEVRON_UP };
            let ax = if right { t.right() - w - 16.0 } else { t.x + w + 5.0 };
            let c = ui.t.link;
            if ax + 10.0 < b.right() {
                ui.c.icon(ch, Rect::new(ax, b.y, 10.0, b.h), 7.5, c);
            }
        }
        if i > 0 {
            let id = Wid::HeadEdge(side, i as u8);
            let e = Rect::new(b.x - 4.0, r.y, 7.0, r.h - 1.0);
            ui.hit_with(id, e, Cursor::SizeH, None);
            let g = if ui.down == id { 1.0 } else { ui.glow(id) };
            let c = ui.t.border.mix(ui.t.link, g);
            ui.c.line_v(b.x - 1.0, r.y + 9.0, r.h - 18.0, c);
        }
    }
}

fn draw_empty(ui: &mut Ui, side: u8, p: &Pane, r: Rect) {
    if !p.query.is_empty() {
        let deeper = matches!(p.place, Place::Folder(_)) || p.caps.search;
        let buttons = [(Wid::PageButton(side, 3), "Search subfolders", Button::Main), (Wid::FilterClear(side), "Clear", Button::Plain)];
        let text = if deeper { "Nothing here has that in its name. It might be further down." } else { "Nothing here has that in its name." };
        notice(ui, r, glyph::SEARCH, "No matches", text, if deeper { &buttons } else { &buttons[1..] });
        return;
    }
    let (ch, title, text) = match &p.place {
        Place::Bin => (glyph::DELETE, "The Recycle Bin is empty", "Deleted files wait here until you empty it."),
        Place::Recent => (glyph::RECENT, "Nothing recent yet", "Files you open will show up here."),
        Place::Tag(_) => (glyph::TAG, "Nothing has this tag", "Select files and press Ctrl+J to tag them."),
        Place::Search { text, within: None } if text.is_empty() => (glyph::SEARCH, "What are you looking for?", "Choose a filter above, or click the address to type something."),
        _ if p.place.archive_results() => (glyph::SEARCH, "Nothing found", "Try fewer or different words, or another filter."),
        Place::Search { .. } => (glyph::SEARCH, "Nothing found", "Try fewer or different words, or another filter."),
        Place::Twins(_) => (glyph::STACK, "No duplicates", "Every file here is different."),
        Place::Archive { .. } => (glyph::ZIP, "Nothing in here", ""),
        Place::Net(host) if host.is_empty() => (glyph::NETWORK, "No other computers found", "Type the name of one, such as \\\\nas. Windows only shows the others when network discovery is on."),
        Place::Net(_) => (glyph::NETWORK, "Nothing is shared here", "This computer has no folders that others may open."),
        _ => (glyph::FOLDER, "This folder is empty", "Drop files here, or start with something new."),
    };
    let new = [(Wid::Do(Cmd::NewFolder), "New folder", Button::Plain), (Wid::Do(Cmd::Paste), "Paste", Button::Plain)];
    let net = [(Wid::PageButton(side, 5), "Type a name", Button::Main), (Wid::Do(Cmd::MapDrive), "Connect a network drive\u{2026}", Button::Plain)];
    let buttons = match &p.place {
        Place::Folder(_) => &new[..],
        Place::Net(host) if host.is_empty() => &net,
        _ => &[],
    };
    notice(ui, r, ch, title, text, buttons);
}
