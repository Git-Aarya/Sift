//! What is in a file, without opening it: beside the list in the preview pane, and large above the
//! window when Space is pressed. This part finds out what there is to show. `viewer` draws it.
//!
//! Everything is read by the shell helper, so a broken file can't hurt the window. While someone
//! moves through a list quickly nothing is loaded at all.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use connect::{Cancel, Service};
use convert::How;
use gfx::{hash_of, Bitmap, Color, Rect};

use super::doc::Doc;
use super::pane::State;
use super::place::{Place, PHONE};
use super::copies;
use super::remote::{self, Inner};
use super::source::{unpack, Source};
use super::table::Grid;
use super::thumbs::{Art, LATER};
use super::App;
use crate::helper::{Ask, Role, Tell, Words};
use crate::sys::fmt::{self, Ticks};
use crate::sys::kind::Kind;
use crate::sys::list::{self, Listing, CLOUD_ONLY};
use crate::sys::sort::natural;
use crate::sys::wide::os;
use crate::ui::theme::Theme;
use crate::ui::{glyph, Scroll};

/// When things change quickly, the last one has to stay this long before it is loaded.
const SETTLE: f64 = 0.09;
/// What was shown before stays for up to this long while the next is on its way.
const KEEP: f64 = 0.22;
/// Between two looks at a file that is still being written.
const PULSE: f64 = 0.7;
/// No picture is made larger than this. Closer than that, it is only stretched.
const MOST_SIDE: f32 = 3200.0;
/// So many entries of a folder or an archive are listed.
const ROWS: usize = 400;

#[derive(Default)]
pub struct Look {
    /// The large view is open, since `born`.
    pub open: bool,
    pub born: f64,
    /// What is selected, as a number that changes when anything about it does.
    key: u64,
    since: f64,
    due: Option<f64>,
    pub now: Option<Box<View>>,
    next: Option<Box<View>>,
    runs: u32,
    /// Where the preview pane is, and nothing when it is closed.
    pub pane: Rect,
    /// Lines of code are broken when they don't fit.
    pub wrap: Option<bool>,
}

/// What is looked at.
#[derive(Clone)]
pub struct Subject {
    /// The same for the same file, and for the same version of it.
    key: u64,
    stamp: u64,
    pub name: String,
    pub kind: Kind,
    pub dir: bool,
    pub size: Option<u64>,
    pub modified: Ticks,
    pub created: Ticks,
    /// The folder it is in, when that isn't the open one, or who sent it.
    pub from: String,
    pub at: At,
    /// Only in the cloud, so reading it would download it.
    far: bool,
    /// The open folder itself, because nothing in it is selected. Then how many files and folders
    /// are in it.
    pub here: Option<(u64, u64)>,
    /// Its sign, for what is no file and no folder.
    pub mark: Option<char>,
}

#[derive(Clone)]
pub enum At {
    Nothing,
    Many { files: u64, dirs: u64 },
    Disk(PathBuf),
    Inner(Inner),
}

impl Subject {
    pub fn ext(&self) -> &[u8] {
        if self.dir { &[] } else { list::extension(self.name.as_bytes()) }
    }
    pub fn disk(&self) -> Option<&Path> {
        match &self.at {
            At::Disk(p) => Some(p),
            _ => None,
        }
    }
}

pub enum Body {
    Loading,
    /// Only its icon and what is known about it.
    Plain,
    Picture(Art),
    Text(Box<Source>),
    Page(Doc),
    Table(Grid),
    List(Inside),
    Failed(String),
    /// It isn't on this PC, and getting it takes a moment.
    Offer,
}

impl Body {
    /// The names of the sheets, when there are several.
    pub fn sheets(&self) -> Option<Vec<String>> {
        match self {
            Body::Table(g) if g.sheets.len() > 1 => Some(g.sheets.iter().map(|s| s.name.clone()).collect()),
            _ => None,
        }
    }
}

/// What a folder or an archive holds.
pub struct Inside {
    /// The first ones, folders before files.
    pub list: Listing,
    /// How many there are, here and in all folders below when that is known.
    pub count: usize,
    pub files: u64,
    pub dirs: u64,
    pub bytes: Option<u64>,
}

/// A sound that can be listened to right here.
#[derive(Default)]
pub struct Sound {
    /// What the helper plays it with, unless it is paused.
    id: Option<u32>,
    /// Which second it is at, and how many there are, once that is known.
    pub at: f64,
    pub of: f64,
}

impl Sound {
    pub fn is_on(&self) -> bool {
        self.id.is_some()
    }
}

pub struct View {
    run: u32,
    pub of: Subject,
    pub body: Body,
    /// Why there is only its icon.
    pub say: &'static str,
    /// What the file says about itself.
    pub facts: Vec<(String, String)>,
    pub scroll: Scroll,
    /// The part of the window its bar belongs to.
    pub area: Rect,
    /// 1 fits the window. Then how far its middle was moved.
    pub zoom: f32,
    pub pan: (f32, f32),
    pub page: u32,
    pub pages: u32,
    /// How far the wheel was turned towards another page.
    pub turn: f32,
    /// The size in pixels and the page that were asked for last, and when a better one should be.
    asked: (u32, u32, u32),
    ask_at: Option<f64>,
    /// The theme's colours behind it, to notice when the theme changes.
    squares: Option<(Color, Color)>,
    /// The picture is all there is, and not made smaller.
    pub whole: bool,
    /// What the helper is still busy with: the picture, the text, and the rest.
    picture: Option<u32>,
    reading: Option<u32>,
    others: Vec<(Role, u32)>,
    pub sound: Option<Sound>,
    cancel: Cancel,
    /// Where it can be read, and the folder that has it only for this.
    file: Option<PathBuf>,
    held: Option<Held>,
    pub how: How,
    pub other: Option<How>,
    /// Shows what is added to the file as it happens, and stays at the end.
    pub follow: bool,
    pub stick: bool,
    pub size: u64,
    pub to: u64,
    check_at: f64,
    /// When something that couldn't be shown is tried again, and how often it was.
    again: Option<f64>,
    tries: usize,
    pub born: f64,
}

/// A folder for a copy of something from an archive or account. It goes when nobody looks at it
/// any more.
struct Held(PathBuf);
impl Drop for Held {
    fn drop(&mut self) {
        let dir = std::mem::take(&mut self.0);
        super::work::spawn("held", move || {
            // Something may still be reading it.
            for _ in 0..20 {
                copies::remove(&dir);
                if !dir.exists() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
        });
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Way {
    Picture,
    Words,
    Archive,
    Plain,
}

/// How a file is best shown.
fn way(kind: Kind, name: &str) -> Way {
    let ext = list::extension(name.as_bytes()).to_ascii_lowercase();
    match (&*ext, kind) {
        // Subtitles and playlists are text, whatever they belong to.
        (b"srt" | b"vtt" | b"ass" | b"m3u" | b"m3u8", _) => Way::Words,
        (_, Kind::Image | Kind::Pdf | Kind::Video | Kind::Audio | Kind::Font | Kind::Model) => Way::Picture,
        (b"epub" | b"cbz", _) => Way::Archive,
        (_, Kind::Archive | Kind::Installer | Kind::App | Kind::DiskImage) if archive::is_archive(Path::new(name)) => Way::Archive,
        (_, Kind::Archive | Kind::Installer | Kind::App | Kind::DiskImage | Kind::Shortcut) => Way::Plain,
        _ => Way::Words,
    }
}

/// Videos often have no picture. For documents, fonts and images, explain what went wrong.
fn no_picture(kind: Kind, ext: &[u8]) -> &'static str {
    match (kind, &*ext.to_ascii_lowercase()) {
        (Kind::Image, b"png" | b"jpg" | b"jpeg" | b"jpe" | b"jfif" | b"gif" | b"bmp" | b"ico" | b"tif" | b"tiff" | b"svg") => "It can\u{2019}t be shown. It may be damaged, or not a picture at all.",
        (Kind::Image, _) => "It can\u{2019}t be shown. Windows may not know this kind of picture, or it is damaged.",
        (Kind::Pdf, _) => "It can\u{2019}t be shown. It may be damaged or need a password.",
        (Kind::Font, _) => "Windows couldn\u{2019}t read this font. It may be damaged or in a format Windows doesn\u{2019}t support.",
        _ => "",
    }
}

/// Puts what Windows knows about a file into the words people use.
fn tidy(list: Vec<(String, String)>) -> Vec<(String, String)> {
    let get = |k: &str| list.iter().find(|f| f.0 == k).map(|f| f.1.as_str());
    let digits = |s: &str| s.chars().filter(char::is_ascii_digit).collect::<String>();
    let mut out = Vec::new();
    if let Some((w, h)) = get("Width").zip(get("Height")).or(get("Frame width").zip(get("Frame height"))) {
        out.push(("Dimensions".to_string(), format!("{} \u{d7} {}", digits(w), digits(h))));
    }
    let maker = get("Camera maker").unwrap_or_default().to_string();
    for (k, v) in &list {
        let (k, v) = match k.as_str() {
            "Width" | "Height" | "Frame width" | "Frame height" | "Camera maker" => continue,
            "Length" => ("Length", length(v)),
            "Date taken" => ("Taken", v.clone()),
            // "Canon Canon EOS 5D" helps nobody.
            "Camera" if !maker.is_empty() && !v.to_lowercase().starts_with(&maker.to_lowercase()) => ("Camera", format!("{maker} {v}")),
            k => (k, v.clone()),
        };
        out.push((k.to_string(), v));
    }
    out
}

/// "00:03:25" as a number.
fn seconds(s: &str) -> Option<f64> {
    let parts: Vec<f64> = s.split(':').map(|p| p.trim().parse().ok()).collect::<Option<_>>()?;
    (parts.len() == 3).then(|| parts.iter().fold(0.0, |all, p| all * 60.0 + p))
}

/// "00:03:25" as people say it: "3:25".
fn length(s: &str) -> String {
    let parts: Vec<u32> = s.split(':').map_while(|p| p.trim().parse().ok()).collect();
    match parts[..] {
        [0, m, s] => format!("{m}:{s:02}"),
        [h, m, s] => format!("{h}:{m:02}:{s:02}"),
        _ => s.to_string(),
    }
}

/// The two colours of the pattern: close to the theme, or to its opposite.
fn square_colors(theme: &Theme, turned: bool) -> (Color, Color) {
    let surface = theme.surface.opaque();
    let ink = if theme.dark { Color::WHITE } else { Color::BLACK };
    let from = if turned { 0.78 } else { 0.0 };
    (surface.mix(ink, from), surface.mix(ink, from + 0.037))
}

/// Whether what can be seen in a picture is as dark as a dark theme, or as light as a light one.
fn drowns(px: &[u32], dark: bool) -> bool {
    let (mut light, mut seen) = (0u64, 0u64);
    for p in px.iter().filter(|p| **p >> 24 > 0) {
        light += u64::from((p >> 16 & 255) * 54 + (p >> 8 & 255) * 183 + (p & 255) * 19) >> 8;
        seen += u64::from(p >> 24);
    }
    if dark { light * 100 < seen * 28 } else { light * 100 > seen * 82 }
}

/// A pattern behind pictures with transparent parts, so that what is in them can be seen whatever
/// colour it has.
fn on_squares(px: &mut [u32], w: usize, side: usize, (a, b): (Color, Color)) {
    let (a, b) = (a.premul(), b.premul());
    for (y, row) in px.chunks_exact_mut(w.max(1)).enumerate() {
        for (x, p) in row.iter_mut().enumerate().filter(|(_, p)| **p >> 24 < 255) {
            let back = if (x / side + y / side).is_multiple_of(2) { a } else { b };
            *p = gfx::over(back, *p);
        }
    }
}

impl Look {
    pub fn view(&mut self, run: u32) -> Option<&mut View> {
        [&mut self.next, &mut self.now].into_iter().flatten().find(|v| v.run == run).map(|v| &mut **v)
    }

    /// When something has to happen next.
    pub fn next_due(&self) -> Option<f64> {
        let grown = self.now.as_ref().filter(|v| v.follow && matches!(v.body, Body::Text(_))).map(|v| v.check_at);
        let better = self.now.as_ref().and_then(|v| v.ask_at);
        let again = self.now.as_ref().and_then(|v| v.again);
        let swap = self.next.as_ref().map(|v| v.born + KEEP);
        self.due.into_iter().chain(grown).chain(better).chain(again).chain(swap).min_by(f64::total_cmp)
    }
}

impl View {
    /// Whether it can be read right now, even if only byte by byte.
    pub fn is_here(&self) -> bool {
        self.file.is_some()
    }

    fn new(run: u32, of: Subject, now: f64) -> Self {
        Self {
            run,
            size: of.size.unwrap_or(0),
            of,
            body: Body::Loading,
            say: "",
            facts: Vec::new(),
            scroll: Scroll::default(),
            area: Rect::default(),
            zoom: 1.0,
            pan: (0.0, 0.0),
            page: 0,
            pages: 1,
            turn: 0.0,
            asked: (0, 0, 0),
            ask_at: None,
            squares: None,
            whole: false,
            picture: None,
            reading: None,
            others: Vec::new(),
            sound: None,
            cancel: Cancel::new(),
            file: None,
            held: None,
            how: How::Auto,
            other: None,
            follow: false,
            stick: false,
            to: 0,
            check_at: 0.0,
            again: None,
            tries: 0,
            born: now,
        }
    }

    /// It couldn't be shown, which may only be because someone is still busy with the file.
    fn try_later(&mut self, now: f64) {
        self.again = LATER.get(self.tries).map(|w| now + w);
        self.tries += 1;
    }

    /// Whether there is something in it that only fits on a screen when it is zoomed out.
    pub fn picture(&self) -> Option<&Art> {
        match &self.body {
            Body::Picture(a) => Some(a),
            _ => None,
        }
    }

    /// How large the picture is on screen, in a room of a certain size.
    pub fn shown(&self, room: (f32, f32), scale: f32) -> (f32, f32) {
        let Some(a) = self.picture() else { return (0.0, 0.0) };
        let (w, h) = (a.img.w.max(1) as f32, a.img.h.max(1) as f32);
        let fit = (room.0 / w).min(room.1 / h);
        // Small pictures aren't blown up. A frame of a video stands for something larger, though.
        let k = if self.whole && self.of.kind != Kind::Video { fit.min(1.0 / scale) } else { fit } * self.zoom;
        (w * k, h * k)
    }
}

impl App {
    /// The position in the list of what is looked at. The large view follows the keyboard, and the
    /// pane shows what is selected.
    fn looked_at(&self) -> Option<usize> {
        let p = self.here();
        let here = p.cursor.filter(|&c| c < p.len());
        if self.look.open {
            return here.or_else(|| p.chosen().first().copied());
        }
        match p.picked.count {
            1 => here.filter(|&c| p.is_picked(c)).or_else(|| p.chosen().first().copied()),
            _ => None,
        }
    }

    fn look_key_now(&self) -> u64 {
        let p = self.here();
        if let Some(pos) = self.looked_at() {
            let i = p.row(pos);
            let e = &p.list.entries[i];
            let dir = p.list.dirs.get(e.dir as usize).map(|d| d.as_os_str().as_encoded_bytes());
            let id = p.list.remote.get(i).map(|r| r.id.as_str());
            return hash_of(&(1u8, dir, p.list.name_bytes(i), id, e.modified, e.known_size().filter(|_| !e.is_dir()), e.attrs));
        }
        if p.picked.count > 1 {
            return hash_of(&(2u8, p.id, p.list.len(), p.picked.iter().fold(0u64, |h, i| (h.rotate_left(7) ^ i as u64 ^ p.list.entries.get(i).and_then(|e| e.known_size()).unwrap_or(0).rotate_left(32)).wrapping_mul(0x9e37_79b9_7f4a_7c15))));
        }
        hash_of(&(3u8, p.id, p.place.to_text(), p.list.len(), p.list.entries.iter().all(|e| e.known_size().is_some()), matches!(p.state, State::Failed { .. })))
    }

    fn subject(&self) -> Subject {
        let p = self.here();
        if let Some(pos) = self.looked_at() {
            let i = p.row(pos);
            let e = &p.list.entries[i];
            let remote = p.list.remote.get(i);
            let dir = p.list.dirs.get(e.dir as usize);
            let at = match p.bin.get(i) {
                Some(b) => At::Disk(b.stored.clone()),
                None if p.on_disk() => At::Disk(p.path(pos)),
                None => Inner::at(p, &[pos]).map_or(At::Nothing, At::Inner),
            };
            let from = match &p.place {
                Place::Folder(_) | Place::Archive { .. } | Place::Net(_) => String::new(),
                Place::Cloud { .. } => remote.map(|r| r.who.clone()).unwrap_or_default(),
                _ => dir.map(|d| d.to_string_lossy().into_owned()).unwrap_or_default(),
            };
            // Two accounts may call different things the same.
            let whose = if let Place::Cloud { account, .. } = &p.place { account.as_str() } else { "" };
            return Subject {
                key: hash_of(&(dir.map(|d| d.as_os_str().as_encoded_bytes()), p.list.name_bytes(i), remote.map(|r| (whose, r.id.as_str())))),
                stamp: hash_of(&(e.modified, e.size, e.attrs)),
                name: p.list.name(i).into_owned(),
                kind: e.kind,
                dir: e.is_dir(),
                size: e.known_size(),
                modified: e.modified,
                created: e.created,
                from,
                at,
                far: e.attrs & CLOUD_ONLY != 0,
                here: None,
                mark: (p.place == Place::Net(String::new())).then_some(glyph::DESKTOP),
            };
        }
        let none = Subject { key: 0, stamp: 0, name: String::new(), kind: Kind::Folder, dir: true, size: None, modified: 0, created: 0, from: String::new(), at: At::Nothing, far: false, here: None, mark: None };
        if p.picked.count > 1 {
            let (mut files, mut dirs, mut size) = (0, 0, 0);
            for i in p.picked.iter().filter(|&i| i < p.list.len()) {
                let e = &p.list.entries[i];
                if e.is_dir() { dirs += 1 } else { files += 1 }
                size += e.known_size().unwrap_or(0);
            }
            return Subject { key: 2, stamp: self.look_key_now(), name: fmt::plural(files + dirs, "item", "items"), size: Some(size), at: At::Many { files, dirs }, dir: false, kind: Kind::Other, ..none };
        }
        // Something that can't be opened has nothing to tell but its name.
        if matches!(p.state, State::Failed { .. }) {
            return Subject { key: 3, stamp: self.look_key_now(), name: self.names().title(&p.place), mark: Some(self.names().glyph(&p.place)), ..none };
        }
        let at = p.place.folder().map_or(At::Nothing, |f| At::Disk(f.to_path_buf()));
        let mark = p.place.folder().is_none().then(|| self.names().glyph(&p.place));
        let dirs = p.list.entries.iter().filter(|e| e.is_dir()).count();
        // What all of it adds up to is only known when nothing in it is still being measured.
        let size = p.list.entries.iter().try_fold(0, |n, e| e.known_size().map(|s| n + s)).filter(|_| !p.list.is_empty());
        Subject { key: hash_of(&p.place.to_text()), stamp: hash_of(&(p.list.len(), size)), name: self.names().title(&p.place), size, at, here: Some(((p.list.len() - dirs) as u64, dirs as u64)), mark, ..none }
    }

    /// Keeps what is shown in step with what is selected. Runs before every frame.
    pub fn look_tick(&mut self, now: f64) {
        if self.look.open && (self.here().place.is_page() || self.looked_at().is_none() && !matches!(self.here().state, State::Loading)) {
            self.look.open = false;
        }
        if !self.look.open && !self.preview_on() {
            if self.look.now.is_some() || self.look.next.is_some() {
                let (a, b) = (self.look.now.take(), self.look.next.take());
                self.put_down(a);
                self.put_down(b);
            }
            (self.look.key, self.look.due) = (0, None);
            return;
        }
        if matches!(self.here().state, State::Loading) && self.here().list.is_empty() {
            return;
        }
        let key = self.look_key_now();
        if key != self.look.key {
            let calm = now - self.look.since > 0.25;
            (self.look.key, self.look.since) = (key, now);
            self.look.due = Some(if calm { now } else { now + SETTLE });
        }
        if self.look.due.is_some_and(|d| d <= now) {
            self.look.due = None;
            self.load_look(now);
        }
        if self.look.next.as_ref().is_some_and(|n| !matches!(n.body, Body::Loading) || now - n.born >= KEEP || self.look.now.is_none()) {
            self.swap_look();
        }
        if let Some(v) = self.look.now.as_mut().filter(|v| v.again.is_some_and(|t| t <= now)) {
            (v.again, v.asked) = (None, (0, 0, 0));
            let run = v.run;
            self.begin_look(run, false);
        }
        self.look_grown(now);
    }

    /// The one file that is looked at, to be asked for before it gets another name.
    pub fn looked_file(&self) -> Option<Subject> {
        self.look.now.as_ref().and_then(|_| self.looked_at()).map(|_| self.subject())
    }

    /// The file that is looked at has another name now. It is still the same file, so what is shown
    /// of it stays, unless the name says that it is something else.
    pub fn look_renamed(&mut self, was: Option<Subject>) {
        let (Some(was), is, key) = (was, self.subject(), self.look_key_now()) else { return };
        let same = is.kind == was.kind && is.ext().eq_ignore_ascii_case(was.ext());
        let Some(v) = self.look.now.as_mut().filter(|v| same && v.of.key == was.key && v.of.stamp == was.stamp) else { return };
        if let (Some(a), Some(b)) = (was.disk(), is.disk()) {
            if v.file.as_deref() == Some(a) {
                v.file = Some(b.to_path_buf());
            }
        }
        v.of = Subject { far: v.of.far, ..is };
        self.look.key = key;
    }

    /// What couldn't be shown gets another try, because something about it is different now.
    pub fn look_again(&mut self) {
        let now = self.ui.now;
        self.look.now.iter_mut().filter(|v| matches!(v.body, Body::Failed(_))).for_each(|v| v.again = Some(now));
    }

    fn swap_look(&mut self) {
        let Some(mut v) = self.look.next.take() else { return };
        let old = self.look.now.take();
        if let Some(o) = old.as_ref().filter(|o| o.of.key == v.of.key && o.how == v.how) {
            // The same file, only newer.
            (v.scroll, v.pan, v.area) = (o.scroll, o.pan, o.area);
            match (&mut v.body, &o.body) {
                (Body::Text(a), Body::Text(b)) => (a.wrap, a.side) = (b.wrap, b.side),
                (Body::Table(a), Body::Table(b)) => {
                    a.show(b.at);
                    a.side = b.side;
                }
                _ => {}
            }
        }
        self.put_down(old);
        self.look.now = Some(v);
    }

    /// Ends whatever is still being done for something that isn't looked at any more.
    fn put_down(&mut self, v: Option<Box<View>>) {
        let Some(mut v) = v else { return };
        v.cancel.cancel();
        let sound = v.sound.take().and_then(|s| s.id);
        let shell = v.picture.take().into_iter().chain(v.reading.take()).chain(sound).map(|id| (Role::Shell, id));
        for (role, id) in shell.chain(std::mem::take(&mut v.others)).collect::<Vec<_>>() {
            self.forget(role, id);
        }
    }

    fn load_look(&mut self, now: f64) {
        let of = self.subject();
        if of.disk().is_some_and(|p| self.names_to_come.iter().any(|n| n == p)) {
            // The file is only just getting this name.
            self.look.due = Some(now + 0.03);
            return;
        }
        let waiting = self.look.next.take();
        self.put_down(waiting);
        self.look.runs += 1;
        let run = self.look.runs;
        let mut v = View::new(run, of, now);
        if let Some(o) = self.look.now.as_mut().filter(|o| o.of.key == v.of.key) {
            if o.of.stamp == v.of.stamp || o.follow && matches!(o.body, Body::Text(_)) {
                // Nothing changed after all, or it is being watched already.
                o.of = v.of;
                return;
            }
            (v.zoom, v.page, v.how, v.follow) = (o.zoom, o.page, o.how, o.follow);
        }
        self.look.next = Some(Box::new(v));
        self.begin_look(run, false);
    }

    /// Finds out what can be shown. With `force` it is fetched, wherever it is.
    fn begin_look(&mut self, run: u32, force: bool) {
        let (large, private) = (self.look.open, self.is_mail_here());
        let Some(v) = self.look.view(run) else { return };
        match v.of.at.clone() {
            At::Nothing | At::Many { .. } => v.body = Body::Plain,
            At::Disk(_) if v.of.here.is_some() => v.body = Body::Plain,
            At::Disk(p) if v.of.dir => self.look_in_folder(run, p),
            At::Disk(_) if v.of.far && !force => v.body = Body::Offer,
            At::Disk(p) => {
                v.file = Some(p);
                self.show_file(run);
            }
            At::Inner(Inner::Zip { file, inner }) if v.of.dir => {
                let Some(all) = self.archives.iter().find(|a| a.file == file).map(|a| a.entries.clone()) else { return v.body = Body::Plain };
                let inner = inner.first().cloned().unwrap_or_default();
                v.body = Body::List(inside(remote::rows(&all, &file, &inner), &all, &inner));
            }
            At::Inner(_) if v.of.dir => v.body = Body::Plain,
            At::Inner(inner) => {
                let most = match (&inner, large) {
                    // What came with mails isn't kept anywhere, unless someone asks to see it.
                    _ if private => 0,
                    (Inner::Zip { .. }, false) => 8,
                    (Inner::Zip { .. }, true) => 50,
                    // Nobody pays for what goes over a cable, and it is quick.
                    (Inner::Cloud { account, .. }, _) if account.starts_with(PHONE) => if large { 60 } else { 16 },
                    (Inner::Cloud { .. }, false) => 1,
                    (Inner::Cloud { .. }, true) => 20,
                };
                if way(v.of.kind, &v.of.name) == Way::Plain {
                    v.body = Body::Plain;
                } else if force || !private && v.of.size.is_some_and(|s| s <= most << 20) {
                    self.look_fetch(run, inner);
                } else {
                    v.body = Body::Offer;
                }
            }
        }
    }

    fn is_mail_here(&self) -> bool {
        match &self.here().place {
            Place::Cloud { account, .. } => self.cfg.accounts.iter().any(|a| a.id == *account && matches!(a.service, Service::Gmail | Service::Outlook | Service::Imap)),
            _ => false,
        }
    }

    /// Plays the sound that is looked at, or pauses it.
    pub fn look_play(&mut self) {
        let Some(v) = &mut self.look.now else { return };
        let (run, Some(path), Some(s)) = (v.run, v.file.clone(), &mut v.sound) else { return };
        if let Some(id) = s.id.take() {
            return self.forget(Role::Shell, id);
        }
        // Once it is over it starts again.
        let from = if s.of > 0.0 && s.at > s.of - 0.3 { 0.0 } else { s.at };
        let id = self.ask(Role::Shell, Ask::Play { path, from }, move |app, tell, _| app.sound_came(run, tell));
        if let Some(s) = self.look.view(run).and_then(|v| v.sound.as_mut()) {
            (s.id, s.at) = (Some(id), from);
        }
    }

    /// Goes to another second of it.
    pub fn look_hear(&mut self, at: f64) {
        let Some(s) = self.look.now.as_mut().and_then(|v| v.sound.as_mut()).filter(|s| s.of > 0.0) else { return };
        s.at = at.clamp(0.0, s.of);
        if s.is_on() {
            self.look_play();
            self.look_play();
        }
    }

    fn sound_came(&mut self, run: u32, tell: Tell) -> bool {
        let Some(v) = self.look.view(run) else { return false };
        let Some(s) = &mut v.sound else { return false };
        match tell {
            Tell::Playing { at, of } => {
                (s.at, s.of) = (at, if of > 0.0 { of } else { s.of });
                return true;
            }
            Tell::Done(o) if o.failed.is_empty() => *s = Sound { of: s.of, ..Sound::default() },
            tell => {
                *s = Sound { of: s.of, ..Sound::default() };
                let why = if let Tell::Done(o) = tell { o.failed.into_iter().next().map(|f| f.text) } else { None };
                self.warn(why.unwrap_or_else(|| "The sound stopped.".into()));
            }
        }
        false
    }

    /// Someone wants to see it although it has to be fetched first.
    pub fn look_anyway(&mut self) {
        let Some(v) = &mut self.look.now else { return };
        (v.body, v.born) = (Body::Loading, self.ui.now);
        let run = v.run;
        self.begin_look(run, true);
    }

    /// Gets a copy of something that isn't on this PC, for as long as it is looked at.
    fn look_fetch(&mut self, run: u32, inner: Inner) {
        let dir = copies::open_dir().join(format!("look-{run}-{}", self.id()));
        let made = std::fs::create_dir_all(&dir);
        let Some(v) = self.look.view(run) else { return };
        if let Err(e) = made {
            return v.body = Body::Failed(fileops::Error::from(e).to_string());
        }
        v.held = Some(Held(dir.clone()));
        let cancel = v.cancel.clone();
        match inner {
            Inner::Zip { file, inner } => {
                let password = self.passwords.get(&file).cloned();
                let ask = Ask::Extract { archives: vec![file.clone()], inner: inner.clone(), to: Some(dir), password };
                let id = self.ask(Role::Work, ask, move |app, tell, _| {
                    match tell {
                        Tell::Done(o) => match (o.password, o.done.into_iter().next()) {
                            (Some(wrong), _) => app.look_locked(run, &file, wrong),
                            (None, Some((_, to))) => app.look_came(run, Ok(to)),
                            (None, None) => app.look_came(run, Err(o.failed.first().map(|f| f.text.clone()).unwrap_or_else(|| "It couldn\u{2019}t be taken out of the archive.".into()))),
                        },
                        Tell::Gone => app.look_came(run, Err("The archive couldn\u{2019}t be read.".into())),
                        _ => return true,
                    }
                    false
                });
                if let Some(v) = self.look.view(run) {
                    v.others.push((Role::Work, id));
                }
            }
            Inner::Cloud { account, items } => {
                let source = self.source(&account);
                let Some(item) = items.into_iter().next() else { return };
                self.work.slow(move |tx| {
                    let path = dir.join(connect::safe_file_name(item.name.rsplit('/').next().unwrap_or(&item.name)));
                    let got = source.open(&tx).and_then(|p| p.download(&item, &path, &cancel, &mut |_, _| {}));
                    if !cancel.is_cancelled() {
                        tx.send(move |app| app.look_came(run, got.map(|()| path).map_err(|e| e.to_string())));
                    }
                });
            }
        }
    }

    fn look_came(&mut self, run: u32, got: Result<PathBuf, String>) {
        let Some(v) = self.look.view(run) else { return };
        match got {
            Ok(p) => {
                v.file = Some(p);
                self.show_file(run);
            }
            Err(e) => v.body = Body::Failed(e),
        }
    }

    /// The archive has a password. It is only asked for when someone wants to see the file.
    fn look_locked(&mut self, run: u32, file: &Path, wrong: bool) {
        let knew = self.passwords.contains_key(file);
        let Some(v) = self.look.view(run) else { return };
        v.body = Body::Offer;
        if v.of.far || knew {
            self.ask_password(file, wrong, |app| app.look_anyway());
        }
        // The next press on "Show it" means it.
        if let Some(v) = self.look.view(run) {
            v.of.far = true;
        }
    }

    /// The file is here: finds the best way to show it.
    fn show_file(&mut self, run: u32) {
        let Some(v) = self.look.view(run) else { return };
        let Some(file) = v.file.clone().filter(|_| v.of.size == Some(0) && !v.of.ext().eq_ignore_ascii_case(b"log")) else { return self.show_contents(run) };
        // Links, and what Linux makes up while it is read, say so too although there is something
        // in them.
        let empty = move || std::fs::File::open(&file).and_then(|mut f| f.read(&mut [0u8])).is_ok_and(|n| n == 0);
        self.work.run(empty, move |app, empty| match app.look.view(run) {
            Some(v) if empty => (v.body, v.say) = (Body::Plain, "This file is empty."),
            _ => app.show_contents(run),
        });
    }

    fn show_contents(&mut self, run: u32) {
        let Some(v) = self.look.view(run) else { return };
        let Some(file) = v.file.clone() else { return };
        let (kind, ext) = (v.of.kind, v.of.ext().to_ascii_lowercase());
        let way = way(kind, &v.of.name);
        if v.sound.is_none() && kind == Kind::Audio && way == Way::Picture {
            v.sound = Some(Sound::default());
        }
        if way == Way::Words && ext == b"log" {
            v.follow = true;
        }
        match way {
            _ if v.how != How::Auto && way != Way::Words => self.look_words(run, None),
            Way::Picture => self.look_picture(run),
            Way::Words => self.look_words(run, None),
            Way::Archive => self.look_in_archive(run, file.clone()),
            Way::Plain => v.body = Body::Plain,
        }
        if kind == Kind::Shortcut && ext == b"lnk" {
            let id = self.ask(Role::Shell, Ask::Resolve(file), move |app, tell, _| {
                if let (Tell::Done(o), Some(v)) = (tell, app.look.view(run)) {
                    v.facts.extend(o.done.into_iter().map(|d| ("Leads to".to_string(), d.1.to_string_lossy().into_owned())));
                }
                false
            });
            self.look.view(run).into_iter().for_each(|v| v.others.push((Role::Shell, id)));
        } else if matches!(kind, Kind::Image | Kind::Video | Kind::Audio | Kind::Pdf | Kind::Document | Kind::Sheet | Kind::Slides | Kind::App | Kind::Installer | Kind::System | Kind::Font) {
            let id = self.ask(Role::Shell, Ask::Facts { path: file }, move |app, tell, _| {
                if let (Tell::Facts(f), Some(v)) = (tell, app.look.view(run)) {
                    let long = f.iter().find(|f| f.0 == "Length").and_then(|f| seconds(&f.1));
                    if let (Some(s), Some(n)) = (v.sound.as_mut().filter(|s| s.of == 0.0), long) {
                        s.of = n;
                    }
                    v.facts = tidy(f);
                }
                false
            });
            self.look.view(run).into_iter().for_each(|v| v.others.push((Role::Shell, id)));
        }
    }

    // Pictures

    /// Asks for the picture at the size it has on screen.
    fn look_picture(&mut self, run: u32) {
        let (room, scale) = (self.look_room(), self.ui.c.scale);
        let Some(v) = self.look.view(run) else { return };
        v.ask_at = None;
        let want = wanted(room, scale, v.zoom, v.page);
        let squares = (v.of.kind == Kind::Image).then(|| square_colors(&self.ui.t, false));
        let Some(path) = v.file.clone().filter(|_| v.asked != want || v.squares != squares) else { return };
        (v.asked, v.squares) = (want, squares);
        let old = v.picture.take();
        let (w, h, page) = want;
        if let Some(id) = old {
            self.forget(Role::Shell, id);
        }
        let id = self.ask(Role::Shell, Ask::Look { path, w, h, page }, move |app, tell, blob| {
            app.picture_came(run, want, tell, blob);
            false
        });
        if let Some(v) = self.look.view(run) {
            v.picture = Some(id);
        }
    }

    fn picture_came(&mut self, run: u32, asked: (u32, u32, u32), tell: Tell, blob: Vec<u8>) {
        let (side, now) = ((9.0 * self.ui.c.scale) as usize, self.ui.now);
        let Some(v) = self.look.view(run) else { return };
        v.picture = None;
        match tell {
            Tell::Picture { w, h, pages } if w > 0 && h > 0 && blob.len() == w as usize * h as usize * 4 => {
                let mut px: Vec<u32> = blob.chunks_exact(4).map(|p| u32::from_le_bytes([p[0], p[1], p[2], p[3]])).collect();
                drop(blob);
                if v.of.kind == Kind::Image {
                    let turned = drowns(&px, self.ui.t.dark);
                    on_squares(&mut px, w as usize, side.max(4), square_colors(&self.ui.t, turned));
                    v.squares = Some(square_colors(&self.ui.t, false));
                }
                let solid = [0, w - 1, w * (h - 1), w * h - 1].iter().all(|&at| px[at as usize] >> 24 > 250);
                v.pages = pages.max(1);
                v.page = v.page.min(v.pages - 1);
                // Less than there was room for means that this is all of it.
                v.whole = w + 1 < asked.0 && h + 1 < asked.1;
                v.body = Body::Picture(Art { img: Arc::new(Bitmap::new(w, h, px.into_boxed_slice())), solid });
                if v.of.ext().eq_ignore_ascii_case(b"svg") {
                    v.other = Some(How::Source);
                }
            }
            // Nothing larger to be had, so the one that is there has to do.
            _ if matches!(v.body, Body::Picture(_)) => {}
            tell => {
                v.other = Some(How::Hex);
                v.body = Body::Plain;
                if matches!(tell, Tell::NoPicture { later: true }) {
                    v.try_later(now);
                }
                if v.again.is_none() {
                    v.say = no_picture(v.of.kind, v.of.ext());
                }
            }
        }
    }

    /// Asks for a better picture when the one on screen doesn't suit its size any more, but not at
    /// every step of a zoom or while the window is being resized.
    pub fn better_picture(&mut self, v: &mut View, room: (f32, f32)) {
        let (scale, now) = (self.ui.c.scale, self.ui.now);
        let Some(a) = v.picture() else { return };
        let want = wanted(room, scale, v.zoom, v.page);
        let (w, h) = (a.img.w as f32, a.img.h as f32);
        let k = (want.0 as f32 / w).min(want.1 as f32 / h);
        let fits = (k - 1.0).abs() * w.max(h) < 2.0 || v.whole && k >= 1.0;
        let recolor = v.of.kind == Kind::Image && v.squares != Some(square_colors(&self.ui.t, false));
        if !recolor && (want == v.asked || fits && want.2 == v.asked.2) {
            v.ask_at = None;
            return;
        }
        let at = *v.ask_at.get_or_insert(if want.2 != v.asked.2 { now } else { now + 0.14 });
        if recolor || at <= now {
            v.ask_at = None;
            let run = v.run;
            // The view is being drawn, and only comes back afterwards.
            self.work.tx.send(move |app| app.look_picture(run));
        }
    }

    // Text

    /// Reads the file, or with `from` only what was added to it.
    pub fn look_words(&mut self, run: u32, from: Option<u64>) {
        let Some(v) = self.look.view(run) else { return };
        let Some(path) = v.file.clone() else { return };
        let ask = Ask::Read { path, name: v.of.name.clone(), how: v.how, from, end: v.follow };
        let old = v.reading.take();
        if let Some(id) = old {
            self.forget(Role::Shell, id);
        }
        let id = self.ask(Role::Shell, ask, move |app, tell, blob| {
            app.words_came(run, tell, blob, from.is_some());
            false
        });
        if let Some(v) = self.look.view(run) {
            v.reading = Some(id);
        }
    }

    fn words_came(&mut self, run: u32, tell: Tell, blob: Vec<u8>, more: bool) {
        let (wrap, now) = (self.look.wrap, self.ui.now);
        let Some(v) = self.look.view(run) else { return };
        v.reading = None;
        let pictured = way(v.of.kind, &v.of.name) == Way::Picture;
        let Tell::Read(r) = tell else {
            if !more {
                v.body = Body::Failed("Something went wrong while it was being read.".into());
            }
            return;
        };
        if !matches!(r.words, Words::Over | Words::Wrong(_)) {
            (v.size, v.to) = (r.size, r.to);
        }
        match r.words {
            Words::Text { lang, len } => {
                let parts = unpack(blob.get(len..).unwrap_or_default());
                let text = String::from_utf8(blob.get(..len).unwrap_or_default().to_vec()).unwrap_or_default();
                match &mut v.body {
                    Body::Text(s) if more => {
                        v.stick = v.scroll.to >= v.scroll.max() - 2.0;
                        s.add(&text, &parts);
                    }
                    _ => {
                        let mut s = Source::new(text, parts, lang);
                        if let Some(w) = wrap.filter(|_| s.lang.is_some()) {
                            s.wrap = w;
                        }
                        v.other = if pictured { Some(How::Auto) } else { r.other };
                        v.stick = v.follow;
                        v.body = Body::Text(Box::new(s));
                    }
                }
            }
            Words::Page(b) => (v.body, v.other) = (Body::Page(Doc::new(b)), r.other),
            Words::Table(t) => (v.body, v.other) = (Body::Table(Grid::new(t)), r.other),
            // The log was started over.
            Words::Over => self.look_words(run, None),
            // Not text. Windows may know what it looks like.
            Words::Nothing if v.asked == (0, 0, 0) && v.how == How::Auto => self.look_picture(run),
            Words::Nothing => (v.body, v.other) = (Body::Plain, r.other),
            Words::Wrong(_) if more => {}
            Words::Wrong(e) => {
                v.body = Body::Failed(e);
                v.try_later(now);
            }
        }
    }

    /// Shows it the other way: as it is written, or formatted.
    pub fn look_other(&mut self, how: How) {
        let Some(v) = &mut self.look.now else { return };
        let picture = way(v.of.kind, &v.of.name) == Way::Picture;
        (v.how, v.scroll, v.ask_at) = (how, Scroll::default(), None);
        // Bytes aren't added at the end of what is shown.
        v.follow &= how != How::Hex;
        // What is on its way belongs to how it was shown before.
        let (run, late) = (v.run, [v.picture.take(), v.reading.take()]);
        v.asked = (0, 0, 0);
        for id in late.into_iter().flatten() {
            self.forget(Role::Shell, id);
        }
        if picture && how == How::Auto {
            self.look_picture(run);
        } else {
            self.look_words(run, None);
        }
    }

    /// Looks whether a file that is being followed has grown.
    fn look_grown(&mut self, now: f64) {
        let active = self.ui.window_active;
        let Some(v) = self.look.now.as_mut().filter(|v| v.follow && v.check_at <= now && v.reading.is_none() && matches!(v.body, Body::Text(_))) else { return };
        let Some(file) = v.file.clone() else { return };
        v.check_at = now + if active { PULSE } else { PULSE * 3.0 };
        let (run, size, to) = (v.run, v.size, v.to);
        self.work.maybe(
            move || list::stat(&file).ok().map(|m| m.size).filter(|s| *s != size),
            move |app, _| app.look_words(run, Some(to)),
        );
    }

    // Folders and archives

    fn look_in_folder(&mut self, run: u32, dir: PathBuf) {
        let Some(v) = self.look.view(run) else { return };
        let (stop, index) = (v.cancel.clone(), self.index.open.clone());
        let hidden = self.cfg.show_hidden;
        let from = dir.clone();
        self.work.run(
            move || {
                let mut l = list::read(&dir, &mut |_| !stop.is_cancelled()).map_err(|t| t.text().1.to_string())?;
                if !hidden {
                    let mut seen = Listing::of(dir.clone());
                    for i in (0..l.len()).filter(|&i| !l.entries[i].is_hidden()) {
                        seen.push_os(os(l.name_bytes(i)), meta(&l, i));
                    }
                    l = seen;
                }
                let bytes = l.entries.iter().filter(|e| !e.is_dir()).filter_map(|e| e.known_size()).sum();
                let (files, dirs) = (l.entries.iter().filter(|e| !e.is_dir()).count(), l.entries.iter().filter(|e| e.is_dir()).count());
                let mut out = Inside { count: l.len(), files: files as u64, dirs: dirs as u64, bytes: (dirs == 0).then_some(bytes), list: first(l) };
                // The index knows what all of it adds up to.
                if out.bytes.is_none() {
                    let ix = index.get();
                    out.bytes = ix.find(&dir).and_then(|id| ix.info(id)).map(|i| i.size).filter(|s| *s >= bytes);
                }
                Ok(out)
            },
            move |app, got: Result<Inside, String>| {
                let Some(v) = app.look.view(run).filter(|v| v.of.disk() == Some(&from)) else { return };
                match got {
                    Ok(i) => {
                        v.of.size = i.bytes;
                        v.body = Body::List(i);
                    }
                    Err(e) => v.body = Body::Failed(e),
                }
            },
        );
    }

    fn look_in_archive(&mut self, run: u32, file: PathBuf) {
        let Some(v) = self.look.view(run) else { return };
        if let Some(all) = self.archives.iter().find(|a| a.file == file).map(|a| a.entries.clone()) {
            return v.body = Body::List(inside(remote::rows(&all, &file, ""), &all, ""));
        }
        let hold = move |app: &mut App, id| match app.look.view(run) {
            Some(v) => v.others.push((Role::Work, id)),
            None => app.forget(Role::Work, id),
        };
        self.look_inside(file, None, hold, move |app, got| {
            let show = move |app: &mut App, body| {
                if let Some(v) = app.look.view(run) {
                    v.body = body;
                }
            };
            match got {
                Ok(c) => app.work.run(move || Body::List(inside(remote::rows(&c.entries, &c.file, ""), &c.entries, "")), show),
                Err(f) => show(app, Body::Failed(f.text)),
            }
        });
    }

    // Moving through it

    /// Opens the large view for what is selected, or closes it.
    pub fn toggle_look(&mut self) {
        if self.look.open {
            return self.look.open = false;
        }
        if self.here().place.is_page() || self.here().len() == 0 {
            return;
        }
        let p = self.here_mut();
        if p.cursor.is_none_or(|c| c >= p.len() || p.picked.count > 0 && !p.is_picked(c)) {
            let first = p.chosen().first().copied().unwrap_or(0);
            if p.picked.count == 0 {
                p.pick_only(first);
            }
            p.cursor = Some(first);
        }
        (self.look.open, self.look.born, self.look.since) = (true, self.ui.now, 0.0);
        if let Some(v) = &mut self.look.now {
            (v.zoom, v.pan) = (1.0, (0.0, 0.0));
        }
    }

    /// The items the large view goes through: those that are selected when there are several, and
    /// otherwise all of them. Returns how many, and which one it is at.
    pub fn look_place(&self) -> (usize, usize) {
        let p = self.here();
        let at = p.cursor.unwrap_or(0);
        if p.picked.count > 1 && p.is_picked(at) {
            let all = p.chosen();
            return (all.len(), all.iter().position(|&c| c == at).unwrap_or(0));
        }
        (p.len(), at)
    }

    pub fn look_step(&mut self, by: i32) {
        let (n, at) = self.look_place();
        let to = (at as i64 + by as i64).clamp(0, n.max(1) as i64 - 1) as usize;
        let p = self.here_mut();
        if to == at || p.len() == 0 {
            return;
        }
        if n < p.len() || p.picked.count > 1 {
            p.cursor = p.chosen().get(to).copied();
        } else {
            p.pick_only(to);
        }
        p.reveal();
    }

    pub fn look_page(&mut self, by: i32) {
        let Some(v) = &mut self.look.now else { return };
        let to = (v.page as i64 + by as i64).clamp(0, v.pages.max(1) as i64 - 1) as u32;
        if to != v.page {
            (v.page, v.pan) = (to, (0.0, 0.0));
        }
    }

    /// Follows what is added to a file, or stops doing that.
    pub fn look_follow(&mut self) {
        let Some(v) = &mut self.look.now else { return };
        v.follow = !v.follow;
        if v.follow {
            (v.check_at, v.scroll.to) = (0.0, v.scroll.max());
            if v.to < v.size {
                // Only the beginning is here, and the end is what matters now.
                let run = v.run;
                self.look_words(run, None);
            }
        }
    }
}

/// The size in pixels a picture should have, and its page.
fn wanted(room: (f32, f32), scale: f32, zoom: f32, page: u32) -> (u32, u32, u32) {
    let (w, h) = (room.0.max(16.0) * scale * zoom, room.1.max(16.0) * scale * zoom);
    let k = (MOST_SIDE / w.max(h)).min(1.0);
    ((w * k) as u32, (h * k) as u32, page)
}

fn meta(l: &Listing, i: usize) -> list::Meta {
    let e = &l.entries[i];
    list::Meta { size: e.size, modified: e.modified, created: e.created, attrs: e.attrs, dir: 0, link: e.link }
}

/// The first entries, with folders before files and in the usual order.
fn first(l: Listing) -> Listing {
    let mut order: Vec<usize> = (0..l.len()).collect();
    let before = |a: &usize, b: &usize| l.entries[*b].is_dir().cmp(&l.entries[*a].is_dir()).then_with(|| natural(l.name_bytes(*a), l.name_bytes(*b)));
    if order.len() > ROWS {
        order.select_nth_unstable_by(ROWS, before);
        order.truncate(ROWS);
    }
    order.sort_by(before);
    let mut out = Listing::of(l.dirs.first().cloned().unwrap_or_default());
    order.into_iter().for_each(|i| out.push_os(os(l.name_bytes(i)), meta(&l, i)));
    out
}

/// A folder of an archive, and what all below it adds up to.
fn inside(l: Listing, all: &[archive::Entry], inner: &str) -> Inside {
    let below = |e: &&archive::Entry| inner.is_empty() || e.path.strip_prefix(inner).is_some_and(|r| r.starts_with('/'));
    let (mut files, mut dirs, mut bytes) = (0, 0, 0);
    for e in all.iter().filter(below) {
        if e.is_dir { dirs += 1 } else { files += 1 }
        bytes += e.size;
    }
    Inside { count: l.len(), files, dirs, bytes: Some(bytes), list: first(l) }
}

#[cfg(test)]
mod tests {
    use super::super::stage::Stage;
    use super::*;
    use crate::cmd::Cmd;
    use crate::sys::kind;

    #[test]
    fn each_file_is_shown_its_own_way() {
        let of = |name: &str| way(kind::of(list::extension(name.as_bytes())), name);
        for (name, want) in [
            ("a.jpg", Way::Picture),
            ("a.PDF", Way::Picture),
            ("film.srt", Way::Words),
            ("a.rs", Way::Words),
            ("LICENSE", Way::Words),
            ("a.docx", Way::Words),
            ("a.xlsx", Way::Words),
            ("a.zip", Way::Archive),
            ("a.jar", Way::Archive),
            ("a.apk", Way::Archive),
            ("book.epub", Way::Archive),
            ("setup.exe", Way::Plain),
            ("a.lnk", Way::Plain),
        ] {
            assert_eq!(of(name), want, "{name}");
        }
    }

    #[test]
    fn empty_files_say_so() {
        let mut s = Stage::new("empty-files", &["a.jpg", "b.log", "c.txt"]);
        for f in ["a.jpg", "b.log", "c.txt"] {
            std::fs::write(s.1.join(f), b"").unwrap();
        }
        s.0.run(Cmd::Refresh);
        s.settle();
        s.0.cfg.preview = true;
        for (i, name, say) in [(0, "a.jpg", "This file is empty."), (2, "c.txt", "This file is empty."), (1, "b.log", "")] {
            s.0.here_mut().pick_only(i);
            s.until(|a| a.look.now.as_ref().is_some_and(|v| v.of.name == name && !matches!(v.body, Body::Loading)));
            let v = s.0.look.now.as_ref().unwrap();
            assert_eq!((v.say, matches!(v.body, Body::Plain)), (say, !say.is_empty()), "{name}");
        }
        assert!(no_picture(Kind::Image, b"PNG").contains("damaged") && no_picture(Kind::Video, b"mp4").is_empty());
    }

    #[test]
    fn a_new_name_keeps_the_preview() {
        let mut s = Stage::new("new-name", &["a.txt", "b.txt"]);
        let enter = crate::cmd::Key::parse("Enter").unwrap();
        let view = |s: &Stage| s.0.look.now.as_ref().map(|v| (v.run, v.of.name.clone(), v.file.clone())).unwrap();
        s.0.cfg.preview = true;
        s.0.here_mut().pick_only(0);
        s.until(|a| a.look.now.as_ref().is_some_and(|v| v.of.name == "a.txt" && !matches!(v.body, Body::Loading)));
        let (run, ..) = view(&s);
        s.0.run(Cmd::Rename);
        s.0.typed('z');
        s.0.key(enter);
        assert_eq!(view(&s), (run, "z.txt".into(), Some(s.1.join("z.txt"))), "shown at once");
        s.settle();
        assert_eq!(view(&s), (run, "z.txt".into(), Some(s.1.join("z.txt"))), "and not read again");
        assert!(s.0.names_to_come.is_empty() && s.1.join("z.txt").is_file());
        // The same with another ending is something else.
        s.0.run(Cmd::Rename);
        s.0.key(crate::cmd::Key::parse("Ctrl+A").unwrap());
        "z.md".chars().for_each(|c| s.0.typed(c));
        s.0.key(enter);
        s.settle();
        assert!(view(&s).0 != run && view(&s).1 == "z.md", "{:?}", view(&s));
    }

    #[test]
    fn what_could_not_be_shown_is_tried_again() {
        let mut s = Stage::new("try-again", &["a.txt"]);
        s.0.cfg.preview = true;
        s.0.here_mut().pick_only(0);
        // Nobody reads files in tests, so this fails.
        s.until(|a| a.look.now.as_ref().is_some_and(|v| matches!(v.body, Body::Failed(_))));
        let now = s.0.ui.now;
        let v = s.0.look.now.as_mut().unwrap();
        for wait in LATER {
            v.try_later(now);
            assert_eq!(v.again, Some(now + wait));
        }
        v.try_later(now);
        assert_eq!(v.again, None, "it was tried often enough");
        s.0.look_again();
        assert_eq!(s.0.look.next_due(), Some(now));
        s.frame();
        assert!(s.0.look.now.as_ref().unwrap().reading.is_some(), "it is being read once more");
    }

    #[test]
    fn facts_are_put_into_words() {
        let f = |list: &[(&str, &str)]| tidy(list.iter().map(|x| (x.0.to_string(), x.1.to_string())).collect());
        let out = f(&[("Width", "4000 pixels"), ("Height", "3000 pixels"), ("Date taken", "1/2/2026 3:04 PM"), ("Camera maker", "Canon"), ("Camera", "Canon EOS R6")]);
        let words: Vec<String> = out.iter().map(|x| format!("{}={}", x.0, x.1)).collect();
        assert_eq!(words, ["Dimensions=4000 \u{d7} 3000", "Taken=1/2/2026 3:04 PM", "Camera=Canon EOS R6"]);
        assert_eq!(f(&[("Camera maker", "Google"), ("Camera", "Pixel 9")])[0].1, "Google Pixel 9");
        assert_eq!(f(&[("Length", "00:03:25")])[0].1, "3:25");
        assert_eq!(f(&[("Length", "00:00:07")])[0].1, "0:07");
        assert_eq!(f(&[("Length", "01:12:07")])[0].1, "1:12:07");
    }

    #[test]
    fn mail_needs_a_click_even_at_zero_bytes() {
        let mut s = Stage::new("empty-mail", &["note.txt"]);
        let account = "../test".to_string();
        s.0.cfg.accounts.push(connect::Account {
            id: account.clone(), service: Service::Imap, label: "test".into(), name: String::new(),
            client_id: String::new(), host: String::new(), write: false,
        });
        let p = s.0.here_mut();
        p.place = Place::Cloud { account, trail: Vec::new() };
        p.list = remote::listing(&[connect::Item { name: "note.txt".into(), size: Some(0), ..Default::default() }]);
        p.pick_only(0);
        s.0.load_look(1.0);
        let v = s.0.look.next.as_ref().unwrap();
        assert!(matches!(v.body, Body::Offer) && v.held.is_none());
    }

    #[test]
    fn a_sound_is_played_where_it_is_looked_at() {
        let mut s = super::super::stage::Stage::new("play-sound", &["a.mp3", "b.txt"]);
        s.0.here_mut().pick_only(0);
        s.keys("Space");
        s.until(|a| a.look.now.as_ref().is_some_and(|v| v.sound.is_some()));
        s.settle();
        let run = s.0.look.now.as_ref().unwrap().run;
        let now = |s: &super::super::stage::Stage| s.0.look.now.as_ref().unwrap().sound.as_ref().map(|x| (x.is_on(), x.at, x.of)).unwrap();
        // Nothing plays it in a test, which is said, and the button is one to play again.
        s.keys("P");
        s.settle();
        assert_eq!((now(&s), s.0.toasts.last().unwrap().text()), ((false, 0.0, 0.0), "The sound stopped."));
        s.0.look.now.as_mut().unwrap().sound.as_mut().unwrap().id = Some(7);
        assert!(s.0.sound_came(run, Tell::Playing { at: 3.0, of: 200.0 }));
        s.keys("P");
        assert_eq!(now(&s), (false, 3.0, 200.0));
        // Somewhere else in it, with the mouse and with keys.
        let r = s.0.ui.rect_of(crate::ui::Wid::Look(20)).unwrap();
        s.0.mouse_down(super::super::input::Mouse::Left, r.cx(), r.cy(), 1, Default::default());
        s.0.mouse_up(super::super::input::Mouse::Left, r.cx(), r.cy(), Default::default());
        assert!((now(&s).1 - 100.0).abs() < 1.0, "{:?}", now(&s));
        s.keys("Ctrl+Right Ctrl+Right Ctrl+Left");
        assert!((now(&s).1 - 110.0).abs() < 1.0);
        assert!(!s.0.sound_came(run, Tell::Done(Default::default())));
        assert_eq!(now(&s), (false, 0.0, 200.0));
        // A text has none of that, and there P isn't a key.
        s.keys("Right");
        s.settle();
        assert!(s.0.look.now.as_ref().unwrap().sound.is_none() && s.0.ui.rect_of(crate::ui::Wid::Look(20)).is_none());
        assert_eq!((seconds("00:03:25"), seconds("3 minutes"), fmt::clock(3725.9), fmt::clock(65.0)), (Some(205.0), None, "1:02:05".into(), "1:05".into()));
    }

    #[test]
    fn pictures_are_asked_for_at_the_size_they_have() {
        assert_eq!(wanted((800.0, 600.0), 1.25, 1.0, 2), (1000, 750, 2));
        // Never more than there is a use for.
        assert_eq!(wanted((800.0, 600.0), 2.0, 4.0, 0), (3200, 2400, 0));
        assert_eq!(wanted((0.0, 0.0), 1.0, 1.0, 0), (16, 16, 0));
    }

    #[test]
    fn a_long_folder_is_cut_after_sorting() {
        let mut l = Listing::of("C:\\x".into());
        for i in (0..1000).rev() {
            l.push(&format!("file {i}.txt"), list::Meta { size: 1, ..Default::default() });
        }
        l.push("zoo", list::Meta { attrs: list::DIRECTORY, ..Default::default() });
        let f = first(l);
        assert_eq!(f.len(), ROWS);
        assert_eq!((f.name(0), f.name(1), f.name(2)), ("zoo".into(), "file 0.txt".into(), "file 1.txt".into()));
        assert_eq!(f.name(ROWS - 1), "file 398.txt");
    }

    #[test]
    fn squares_only_show_through_what_is_clear() {
        let (a, b) = (Color::hex(0x0f1013), Color::hex(0x17181b));
        let mut px = [0, 0xff112233, 0, 0];
        on_squares(&mut px, 2, 1, (a, b));
        assert_eq!(px, [0xff0f1013, 0xff112233, 0xff17181b, 0xff0f1013]);
    }

    #[test]
    fn squares_never_hide_the_picture() {
        let level = |c: Color| (c.premul() >> 8 & 255) as i32;
        for theme in crate::ui::theme::presets().into_iter().map(Theme::new) {
            for ink in [0xff000000u32, 0xff1c1c1c, 0xffd8d8d8, 0xffffffff] {
                let px = [0, ink, 0, ink];
                let (a, b) = square_colors(&theme, drowns(&px, theme.dark));
                for square in [a, b] {
                    assert!((level(square) - (ink >> 8 & 255) as i32).abs() > 100, "{ink:x} on {square:?}");
                }
                assert!((level(a) - level(b)).abs() <= 12);
            }
        }
    }
}
