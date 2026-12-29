//! Draws what `look` found out, in the pane beside the list and in the large view above it, and
//! says what the mouse and the keys do there.

use std::path::PathBuf;

use convert::How;
use gfx::{hash_of, Align, Color, Rect};

use super::input::Mods;
use super::look::{At, Body, View};
use super::menu::Item;
use super::place::Place;
use super::remote::Inner;
use super::{App, Grab};
use crate::cmd::{Cmd, Key};
use crate::sys::fmt;
use crate::sys::kind::{self, Kind};
use crate::ui::wid::Bar;
use crate::ui::{glyph, Button, Cursor, Scroll, Wid};

/// The parts of the viewer, as [`Wid::Look`] numbers them.
mod part {
    pub const BODY: u8 = 0;
    pub const CLOSE: u8 = 1;
    pub const BACK: u8 = 2;
    pub const NEXT: u8 = 3;
    pub const OPEN: u8 = 4;
    pub const LARGER: u8 = 5;
    pub const SMALLER: u8 = 6;
    pub const FIT: u8 = 7;
    pub const PAGE_BACK: u8 = 8;
    pub const PAGE_NEXT: u8 = 9;
    pub const OTHER: u8 = 10;
    pub const WRAP: u8 = 11;
    pub const COPY: u8 = 12;
    pub const FOLLOW: u8 = 13;
    pub const SHOW: u8 = 14;
    pub const EXPAND: u8 = 15;
    pub const BYTES: u8 = 16;
    pub const HIDE: u8 = 17;
    pub const PLACE: u8 = 18;
    pub const PLAY: u8 = 19;
    pub const MOMENT: u8 = 20;
    /// The sheets of a table come from here on.
    pub const SHEETS: u8 = 100;
}
use part::*;

/// Heights of the bars above and below the file in the large view, and in the pane.
const HEAD: f32 = 54.0;
const FOOT: f32 = 40.0;
const SMALL_HEAD: f32 = 40.0;
const SMALL_FOOT: f32 = 31.0;
/// The bar above the window's contents, which stays usable.
const TITLE: f32 = 44.0;
/// What a sound is played with.
const PLAYER: f32 = 56.0;
const MOST_ZOOM: f32 = 16.0;

/// What is known about a file, as rows of a name and a value.
fn facts(v: &View) -> Vec<(String, String)> {
    let of = &v.of;
    let mut out: Vec<(String, String)> = Vec::new();
    let mut put = |k: &str, s: String| {
        if !s.is_empty() {
            out.push((k.to_string(), s));
        }
    };
    let holds = |files: u64, dirs: u64| {
        let (f, d) = (fmt::plural(files, "file", "files"), fmt::plural(dirs, "folder", "folders"));
        match (files, dirs) {
            (0, 0) => "Nothing".to_string(),
            (_, 0) => f,
            (0, _) => d,
            _ => format!("{d}, {f}"),
        }
    };
    match &of.at {
        At::Many { files, dirs } => {
            put("Selected", holds(*files, *dirs));
            put("Size", of.size.filter(|s| *s > 0).map(fmt::size).unwrap_or_default());
        }
        At::Nothing => {}
        _ => {
            put("Kind", if of.dir { "Folder".into() } else { kind::type_name(of.kind, of.ext()).to_string() });
            match (&v.body, of.here) {
                (Body::List(i), _) => put("Holds", holds(i.files, i.dirs)),
                (_, Some((files, dirs))) => put("Holds", holds(files, dirs)),
                _ => {}
            }
            put("Size", of.size.map(fmt::size).unwrap_or_default());
        }
    }
    out.extend(v.facts.iter().cloned());
    let mut put = |k: &str, s: String| {
        if !s.is_empty() {
            out.push((k.to_string(), s));
        }
    };
    if of.modified > 0 {
        put("Modified", fmt::date(of.modified));
    }
    if of.created > 0 {
        put("Created", fmt::date(of.created));
    }
    put(if matches!(of.at, At::Disk(_)) { "Folder" } else { "From" }, of.from.clone());
    out
}

/// The page of a map with a place on it, such as "48.85830\u{b0} N, 2.29450\u{b0} E".
fn map(place: &str) -> Option<String> {
    let one = |s: &str| {
        let (n, side) = s.trim().split_once("\u{b0} ")?;
        let n: f64 = n.parse().ok()?;
        Some(if matches!(side, "S" | "W") { -n } else { n })
    };
    let (north, east) = place.split_once(',')?;
    let (north, east) = (one(north)?, one(east)?);
    Some(format!("https://www.openstreetmap.org/?mlat={north}&mlon={east}#map=15/{north}/{east}"))
}

/// One line about what is shown.
fn summary(v: &View) -> String {
    let mut out: Vec<String> = Vec::new();
    let of = &v.of;
    let size = of.size.map(fmt::size);
    match &v.body {
        Body::Text(s) => {
            out.extend(s.lang.clone());
            out.push(fmt::plural(s.lines as u64, "line", "lines"));
            let shown = s.text.len() as u64;
            out.push(if v.size > shown + shown / 8 + 4096 && v.to < v.size {
                format!("the first {} of {}", fmt::size(v.to), fmt::size(v.size))
            } else if v.size > shown * 3 && shown > 500_000 {
                format!("the last {} of {}", fmt::size(shown), fmt::size(v.size))
            } else {
                fmt::size(v.size)
            });
        }
        Body::Table(g) => {
            if let Some(s) = g.sheet() {
                out.push(if s.rows > s.cells.len() { format!("The first {} of {} rows", fmt::count(s.cells.len() as u64), fmt::count(s.rows as u64)) } else { fmt::plural(s.rows as u64, "row", "rows") });
                out.push(fmt::plural(s.cells.iter().map(Vec::len).max().unwrap_or(0) as u64, "column", "columns"));
            }
            out.extend(size);
        }
        Body::List(i) => {
            out.push(fmt::plural(i.files, "file", "files"));
            if i.dirs > 0 {
                out.push(fmt::plural(i.dirs, "folder", "folders"));
            }
            out.extend(i.bytes.filter(|b| *b > 0).map(fmt::size));
        }
        _ => {
            out.push(if of.dir { "Folder".into() } else { kind::type_name(of.kind, of.ext()).to_string() });
            out.extend(size);
            out.extend(v.facts.iter().filter(|f| matches!(f.0.as_str(), "Dimensions" | "Length" | "Taken" | "Camera")).map(|f| f.1.clone()));
        }
    }
    out.retain(|s| !s.is_empty());
    out.join("  \u{b7}  ")
}

/// The button for the other way to show something.
fn other_way(h: How) -> (char, &'static str) {
    match h {
        How::Source => (glyph::CODE, "Show it as it is written"),
        How::Hex => (glyph::HASH, "Show its bytes"),
        How::Page | How::Auto => (glyph::DOCUMENT, "Show it the usual way"),
    }
}

impl App {
    /// Whether there is a preview pane right now. Pages have nothing to preview, and a small
    /// window needs its room for the files.
    pub fn preview_on(&self) -> bool {
        let (w, h) = self.ui.c.size();
        let side = if self.cfg.sidebar && w > 560.0 { self.cfg.sidebar_width } else { 0.0 };
        self.cfg.preview && !self.here().place.is_page() && if self.cfg.preview_below { h > 460.0 } else { w - side > 540.0 }
    }

    /// Takes the room for the preview pane out of the room for the files: the part of it that is
    /// visible while it slides in, and all of it.
    pub fn preview_room(&mut self, all: &mut Rect) -> Option<(Rect, Rect)> {
        let on = self.preview_on() as u8 as f32;
        let below = self.cfg.preview_below;
        let full = if below { self.cfg.preview_height.min(all.h * 0.7) } else { self.cfg.preview_width.min(all.w * 0.7) }.round();
        let v = self.ui.ease(hash_of(&"preview"), on, on, 0.045);
        if v < 0.01 {
            self.look.pane = Rect::default();
            return None;
        }
        let room = ((full + 8.0) * v).round();
        let seen = if below { all.cut_bottom(room) } else { all.cut_right(room) };
        let card = if below { Rect::new(seen.x, seen.y + 8.0, seen.w, full) } else { Rect::new(seen.x + 8.0, seen.y, full, seen.h) };
        self.look.pane = card;
        let edge = if below { Rect::new(seen.x, seen.y - 1.0, seen.w, 10.0) } else { Rect::new(seen.x - 1.0, seen.y, 10.0, seen.h) };
        self.ui.hit_with(Wid::PreviewEdge, edge, if below { Cursor::SizeV } else { Cursor::SizeH }, None);
        Some((seen, card))
    }

    /// The large view, and the room for the file in it.
    fn quick_rects(&self) -> (Rect, Rect) {
        let (w, h) = self.ui.c.size();
        let all = Rect::new(0.0, TITLE, w, h - TITLE);
        let p = all.center((w * 0.86).clamp(w.min(560.0) - 24.0, 1500.0).round(), (all.h * 0.92).clamp(all.h.min(420.0) - 20.0, 1300.0).round());
        let mut b = p.inset(1.0, 1.0);
        b.cut_top(HEAD);
        b.cut_bottom(FOOT);
        (p, b)
    }

    /// How much room there is for a picture where it is shown now.
    pub fn look_room(&self) -> (f32, f32) {
        if self.look.open {
            let b = self.quick_rects().1;
            return (b.w - 24.0, b.h - 24.0);
        }
        let r = self.look.pane;
        let r = if r.is_empty() { Rect::new(0.0, 0.0, self.cfg.preview_width, self.ui.c.size().1 - 130.0) } else { r };
        // What is known about it takes the rest: at its right, or below.
        let (w, h) = if self.cfg.preview_below { (0.6, 1.0) } else { (1.0, 0.62) };
        ((r.w * w - 26.0).max(40.0), ((r.h - SMALL_HEAD) * h - 26.0).max(40.0))
    }

    /// The preview pane.
    pub fn draw_preview(&mut self, seen: Rect, card: Rect) {
        let ui = &mut self.ui;
        ui.c.push_clip(seen);
        let (fill, edge, radius) = (ui.t.surface, ui.t.border, ui.corner);
        ui.c.round(card, radius, fill);
        ui.c.stroke(card, radius, edge);
        ui.hit(Wid::Solid, card);
        let mut r = card.inset(1.0, 1.0);
        let mut head = r.cut_top(SMALL_HEAD);
        ui.c.line_h(head.x, head.bottom() - 1.0, head.w, edge);
        head.cut_right(6.0);
        let b = head.cut_right(28.0).center(26.0, 26.0);
        ui.icon_button(Wid::Look(HIDE), b, glyph::CLOSE, 9.5, "Close the preview pane", true, false);
        let b = head.cut_right(28.0).center(26.0, 26.0);
        let can = self.look.now.as_ref().is_some_and(|v| v.of.here.is_none() && !matches!(v.of.at, At::Nothing));
        ui.icon_button(Wid::Look(EXPAND), b, glyph::FULLSCREEN, 12.0, "Quick look", can, false);
        head.cut_left(12.0);
        head.cut_right(6.0);
        if let Some(mut v) = self.look.now.take() {
            let icon = head.cut_left(26.0);
            self.look_icon(&v, Rect::new(icon.x, icon.y, 18.0, icon.h), 18.0);
            let (f, c) = (self.ui.f.strong, self.ui.t.text);
            let name = v.of.name.clone();
            let tail = name.rfind('.').filter(|_| !v.of.dir).map_or(0, |i| name.len() - i).min(12);
            self.ui.c.text_keep_end(&name, tail, head, f, c);
            // The note on the open folder is above its files already.
            let here = v.of.here.is_some() && self.cfg.show_notes;
            if let Some(path) = v.of.disk().filter(|_| !here).map(PathBuf::from) {
                let used = self.draw_note(super::notes::IN_PREVIEW, &path, r, (r.h * 0.45).min(320.0));
                r.cut_top(used);
            }
            // While the large view is open the file is shown there.
            if !self.look.open {
                self.draw_look(&mut v, r, false);
            }
            self.look.now = Some(v);
        }
        self.ui.c.pop_clip();
    }

    /// The large view above the window.
    pub fn draw_quick(&mut self) {
        if !self.look.open {
            return;
        }
        let (w, h) = self.ui.c.size();
        let a = self.ui.ease(hash_of(&("look", self.look.born.to_bits())), 0.0, 1.0, 0.035);
        let old = self.ui.c.set_fade(a);
        let scrim = self.ui.t.scrim;
        self.ui.c.fill(Rect::new(0.0, 0.0, w, h), scrim);
        // The window can still be moved and closed.
        self.ui.hit(Wid::Scrim, Rect::new(0.0, TITLE, w, h - TITLE));
        let (p, body) = self.quick_rects();
        let up = ((1.0 - a) * 12.0).round();
        let (p, body) = (p.offset(0.0, up), body.offset(0.0, up));
        let ui = &mut self.ui;
        let radius = (ui.corner + 2.0).min(16.0);
        ui.panel(p, radius);
        let (fill, edge) = (ui.t.surface, ui.t.border);
        ui.c.round(p, radius, fill);
        ui.c.stroke(p, radius, edge);
        ui.hit(Wid::Solid, p);
        let mut head = Rect::new(p.x + 1.0, p.y + 1.0, p.w - 2.0, HEAD);
        ui.c.line_h(head.x, head.bottom() - 1.0, head.w, edge);
        head.cut_right(12.0);
        head.cut_left(16.0);
        let b = head.cut_right(32.0).center(30.0, 30.0);
        ui.icon_button(Wid::Look(CLOSE), b, glyph::CLOSE, 11.0, "Close (Space)", true, false);
        head.cut_right(8.0);
        let wide = ui.button_width("Open", true);
        let b = head.cut_right(wide).center(wide, 30.0);
        ui.button(Wid::Look(OPEN), b, "Open", Some(glyph::OPEN), Button::Plain, true);
        head.cut_right(10.0);
        let (n, at) = self.look_place();
        if n > 1 {
            let ui = &mut self.ui;
            let b = head.cut_right(30.0).center(28.0, 30.0);
            ui.icon_button(Wid::Look(NEXT), b, glyph::RIGHT, 11.0, "Next (Right)", at + 1 < n, false);
            let b = head.cut_right(30.0).center(28.0, 30.0);
            ui.icon_button(Wid::Look(BACK), b, glyph::BACK, 11.0, "Previous (Left)", at > 0, false);
            let s = format!("{} of {}", fmt::count(at as u64 + 1), fmt::count(n as u64));
            let (f, c) = (ui.f.small, ui.t.text3);
            let wide = ui.c.measure(&s, f) + 10.0;
            let r = head.cut_right(wide);
            ui.c.text(&s, r, f, Align::Left, c);
        }
        let foot = Rect::new(p.x + 1.0, body.bottom(), p.w - 2.0, FOOT);
        if let Some(mut v) = self.look.now.take() {
            let icon = head.cut_left(40.0);
            self.look_icon(&v, Rect::new(icon.x, icon.y, 28.0, icon.h), 28.0);
            let ui = &mut self.ui;
            let (f, c, c2) = (ui.f.strong, ui.t.text, ui.t.text2);
            let name = v.of.name.clone();
            let tail = name.rfind('.').filter(|_| !v.of.dir).map_or(0, |i| name.len() - i).min(12);
            ui.c.text_keep_end(&name, tail, Rect::new(head.x, head.y + 8.0, head.w - 8.0, 20.0), f, c);
            let mut under = vec![if v.of.dir { "Folder".to_string() } else { kind::type_name(v.of.kind, v.of.ext()).to_string() }];
            under.extend(v.of.size.map(fmt::size));
            if v.of.modified > 0 {
                under.push(fmt::date(v.of.modified));
            }
            ui.small(&under.join("  \u{b7}  "), Rect::new(head.x, head.y + 28.0, head.w - 8.0, 17.0), c2);
            self.draw_look(&mut v, body, true);
            self.draw_foot(&v, foot, true);
            self.look.now = Some(v);
        }
        self.ui.c.set_fade(old);
    }

    /// The icon of what is looked at, `s` large and at the left of `r`.
    fn look_icon(&mut self, v: &View, r: Rect, s: f32) {
        let box_ = Rect::new(r.x, r.cy() - s * 0.5, s, s);
        match &v.of.at {
            At::Disk(p) => {
                let p = p.clone();
                self.file_art(&p, v.of.dir, v.of.modified, box_, s);
            }
            At::Many { files, dirs } => {
                let App { ui, icons, .. } = self;
                let c = ui.t.folder;
                // Two of them behind each other stand for many.
                let (small, off) = (s * 0.8, s * 0.2);
                let a = Rect::new(box_.x + off, box_.y, small, small);
                let b = Rect::new(box_.x, box_.y + off, small, small);
                for (n, r) in [(1, a), (0, b)] {
                    if *files > 0 && (n == 0 || *dirs == 0) {
                        icons.file(ui, r, small, Kind::Text, b"", if n == 1 { 0.6 } else { 1.0 });
                    } else {
                        icons.folder(ui, r, small, c, None, if n == 1 { 0.6 } else { 1.0 });
                    }
                }
            }
            _ => {
                let App { ui, icons, .. } = self;
                let c = ui.t.folder;
                if let Some(ch) = v.of.mark {
                    let c = ui.t.link;
                    ui.c.icon(ch, box_, s * 0.72, c);
                } else if v.of.dir {
                    icons.folder(ui, box_, s, c, None, 1.0);
                } else {
                    icons.file(ui, box_, s, v.of.kind, v.of.ext(), 1.0);
                }
            }
        }
    }

    /// The contents, in the pane or in the large view.
    fn draw_look(&mut self, v: &mut View, mut r: Rect, large: bool) {
        // The pane has its line below only where there is something to say or to do.
        let plain = matches!(v.body, Body::Loading | Body::Plain | Body::Offer | Body::Failed(_) | Body::Picture(_));
        let foot = (!large && !plain).then(|| r.cut_bottom(SMALL_FOOT));
        if let Some(names) = v.body.sheets() {
            let tabs = r.cut_bottom(34.0);
            let at = if let Body::Table(g) = &v.body { g.at } else { 0 };
            self.draw_sheets(&names, at, tabs);
        }
        if v.sound.is_some() && matches!(v.body, Body::Plain | Body::Picture(_)) {
            let bar = r.cut_bottom(PLAYER);
            self.draw_player(v, bar);
        }
        v.area = r;
        let id = Wid::Look(BODY);
        match &mut v.body {
            Body::Loading => {
                let waited = self.ui.now - v.born;
                if waited > 0.35 {
                    let (f, c) = (self.ui.f.body, self.ui.t.text3);
                    self.ui.c.text("Loading\u{2026}", r, f, Align::Center, c);
                } else {
                    self.ui.wake_in(0.36 - waited);
                }
            }
            Body::Plain | Body::Offer => self.draw_plain(v, r, large),
            Body::Failed(why) => {
                let why = why.clone();
                let bytes = [(Wid::Look(BYTES), "Look at its bytes", Button::Plain)];
                super::files::notice(&mut self.ui, r, glyph::WARNING, "It can\u{2019}t be shown", &why, if v.is_here() { &bytes } else { &[] });
            }
            Body::Picture(_) => self.draw_picture(v, r, large),
            Body::Text(s) => {
                if v.stick {
                    let first = v.scroll.content == 0.0;
                    s.fit(&mut self.ui, &mut v.scroll, r);
                    v.scroll.to = v.scroll.max();
                    if first {
                        v.scroll.at = v.scroll.to;
                    }
                    v.stick = false;
                }
                s.draw(&mut self.ui, &mut v.scroll, r, id);
                v.scroll.bar(&mut self.ui, Wid::Bar(Bar::Preview), r);
            }
            Body::Page(d) => {
                self.ui.hit(id, r);
                d.draw(&mut self.ui, &mut v.scroll, r);
                v.scroll.bar(&mut self.ui, Wid::Bar(Bar::Preview), r);
            }
            Body::Table(g) => {
                v.area = g.draw(&mut self.ui, &mut v.scroll, r, id);
                v.scroll.bar(&mut self.ui, Wid::Bar(Bar::Preview), v.area);
            }
            Body::List(_) => self.draw_inside(v, r),
        }
        if let Some(f) = foot {
            self.draw_foot(v, f, false);
        }
    }

    /// The button that plays a sound, and where it is.
    fn draw_player(&mut self, v: &View, mut r: Rect) {
        let Some(s) = &v.sound else { return };
        let ui = &mut self.ui;
        ui.c.line_h(r.x, r.y, r.w, ui.t.border);
        // Not from one end of a large window to the other.
        r = r.center(r.w.min(560.0) - 28.0, r.h);
        let b = r.cut_left(34.0).center(34.0, 34.0);
        let (ch, tip) = if s.is_on() { (glyph::PAUSE, "Pause (P)") } else { (glyph::PLAY, "Play (P)") };
        ui.icon_button(Wid::Look(PLAY), b, ch, 15.0, tip, true, false);
        let (f, c) = (ui.f.small, ui.t.text2);
        let (now, all) = (fmt::clock(s.at), if s.of > 0.0 { fmt::clock(s.of) } else { String::new() });
        // As wide as the longest it can get, so that nothing moves while it plays.
        let w = ui.c.measure(&all.replace(|c: char| c.is_ascii_digit(), "0"), f).max(26.0) + 4.0;
        r.cut_left(6.0);
        ui.c.text(&now, r.cut_left(w), f, Align::Right, c);
        ui.c.text(&all, r.cut_right(w), f, Align::Left, c);
        let line = r.inset(10.0, 0.0).center(r.w - 20.0, 24.0);
        if s.of > 0.0 && line.w > 30.0 {
            let id = Wid::Look(MOMENT);
            ui.hit_with(id, line, Cursor::Hand, None);
            super::chrome::draw_slider(ui, id, line, (s.at / s.of).clamp(0.0, 1.0) as f32);
        }
    }

    /// Its icon and what is known about it, for what can't be shown any better.
    fn draw_plain(&mut self, v: &mut View, r: Rect, large: bool) {
        let content = v.scroll.content;
        v.scroll.step(&mut self.ui, content, r.h);
        let w = (r.w - 36.0).clamp(60.0, 400.0);
        let x = (r.x + (r.w - w) * 0.5).round();
        let s = if large { 112.0 } else { 84.0 };
        // In the middle of the large view, and at the top of the pane.
        let room = if large { ((r.h - content) * 0.42).max(0.0) } else { 0.0 };
        let top = (r.y + room - v.scroll.at).round();
        self.ui.c.push_clip(r);
        self.ui.hit(Wid::Look(BODY), r);
        let mut y = top + 26.0;
        self.look_icon(v, Rect::new(x + (w - s) * 0.5, y, s, s), s);
        y += s + 16.0;
        let ui = &mut self.ui;
        let (c1, c2) = (ui.t.text, ui.t.text2);
        let title = ui.f.title;
        y += ui.para(&v.of.name, Rect::new(x, y, w, 80.0), title, 23.0, 3, Align::Center, c1);
        let say = match (&v.of.at, v.of.here) {
            _ if matches!(v.of.mark, Some(glyph::NETWORK | glyph::DESKTOP)) => "",
            (At::Nothing, _) | (_, Some(_)) => "Select a file to see what is in it",
            _ if matches!(v.body, Body::Offer) => "This file isn\u{2019}t on this PC. Showing it downloads it.",
            _ => "",
        };
        let say = if matches!((&v.body, &v.of.at), (Body::Offer, At::Inner(Inner::Zip { .. }))) { "It has to be taken out of the archive first." } else if say.is_empty() { v.say } else { say };
        if !say.is_empty() {
            let f = ui.f.body;
            y += 6.0;
            y += ui.para(say, Rect::new(x, y, w, 60.0), f, 18.0, 3, Align::Center, c2);
        }
        y += 18.0;
        if matches!(v.body, Body::Offer) {
            let label = format!("Show it{}", v.of.size.map(|s| format!(" ({})", fmt::size(s))).unwrap_or_default());
            let bw = self.ui.button_width(&label, true);
            self.ui.button(Wid::Look(SHOW), Rect::new(x + (w - bw) * 0.5, y, bw, 32.0), &label, Some(glyph::EYE), Button::Main, true);
            y += 32.0 + 20.0;
        }
        let rows = facts(v);
        if !rows.is_empty() {
            y += self.draw_facts(&rows, Rect::new(x, y, w, 0.0)) + 10.0;
        }
        let file = !v.of.dir && !matches!(v.of.at, At::Many { .. } | At::Nothing) && !matches!(v.body, Body::Offer);
        if file && v.of.size != Some(0) {
            let label = "Look at its bytes";
            let bw = self.ui.button_width(label, true);
            self.ui.button(Wid::Look(BYTES), Rect::new(x + (w - bw) * 0.5, y, bw, 30.0), label, Some(glyph::HASH), Button::Quiet, true);
            y += 30.0;
        }
        self.ui.c.pop_clip();
        let used = y - top + 20.0;
        if (used - content).abs() > 0.5 {
            v.scroll.content = used;
            self.ui.again = true;
        }
        v.scroll.bar(&mut self.ui, Wid::Bar(Bar::Preview), r);
    }

    /// Rows with a name and a value. Returns how high they are.
    fn draw_facts(&mut self, rows: &[(String, String)], r: Rect) -> f32 {
        let ui = &mut self.ui;
        let (f, c1, c2) = (ui.f.small, ui.t.text3, ui.t.text);
        let left = (rows.iter().map(|x| ui.c.measure(&x.0, f)).fold(0.0, f32::max) + 16.0).min(r.w * 0.45).round();
        let mut y = r.y;
        for (k, v) in rows {
            ui.c.text(k, Rect::new(r.x, y, left - 8.0, 18.0), f, Align::Left, c1);
            let b = Rect::new(r.x + left, y, r.w - left, 18.0);
            let c2 = if k == "Place" && map(v).is_some() {
                let (id, w) = (Wid::Look(PLACE), ui.c.measure(v, f).min(b.w));
                ui.hit_with(id, Rect { w, ..b }, Cursor::Hand, Some("Show it on a map in your browser"));
                ui.t.link.mix(ui.t.text, ui.glow(id))
            } else {
                c2
            };
            let h = ui.para(v, b, f, 18.0, 3, Align::Left, c2);
            y += h.max(18.0) + 6.0;
        }
        y - r.y
    }

    fn draw_picture(&mut self, v: &mut View, r: Rect, large: bool) {
        let scale = self.ui.c.scale;
        let room = self.look_room();
        let beside = !large && self.cfg.preview_below;
        // In the pane, the picture is on top or at the left, and what is known about it follows.
        let (frame, rest) = if large {
            (r, None)
        } else {
            let zoomed = std::mem::replace(&mut v.zoom, 1.0);
            let (w, h) = v.shown(room, scale);
            v.zoom = zoomed;
            let mut rest = r;
            if beside {
                let w = if zoomed > 1.0 { r.w * 0.6 } else { (w + 24.0).min(r.w * 0.6) };
                (rest.cut_left(w), Some(rest))
            } else {
                let h = if zoomed > 1.0 { room.1 } else { h.max(48.0) };
                (rest.cut_top(h + 24.0), Some(rest))
            }
        };
        let (w, h) = v.shown(room, scale);
        let inner = frame.inset(12.0, 12.0);
        let far = |size: f32, room: f32| ((size - room) * 0.5).max(0.0);
        let (fx, fy) = (far(w, inner.w), far(h, inner.h));
        v.pan = (v.pan.0.clamp(-fx, fx), v.pan.1.clamp(-fy, fy));
        // On whole pixels, or a picture of the right size would be blurred for nothing.
        let snap = |x: f32| (x * scale).round() / scale;
        let p = Rect::new(snap(inner.cx() + v.pan.0 - w * 0.5), snap(inner.cy() + v.pan.1 - h * 0.5), snap(w).max(1.0), snap(h).max(1.0));
        let ui = &mut self.ui;
        ui.hit_with(Wid::Look(BODY), frame, if fx + fy > 0.0 { Cursor::Hand } else { Cursor::Arrow }, None);
        ui.c.push_clip(if v.zoom > 1.0 { frame } else { r });
        if let Some(a) = v.picture() {
            let round = if a.solid && v.zoom <= 1.0 { 4.0f32.min(p.w * 0.1) } else { 0.0 };
            ui.c.image(&a.img, p, round, 1.0);
            if a.solid {
                let c = ui.t.text.a(0.12);
                ui.c.stroke(p, round, c);
            }
        }
        if v.of.kind == Kind::Video {
            let d = if large { 64.0 } else { 44.0 };
            let b = p.center(d, d);
            let id = Wid::Look(OPEN);
            ui.hit_with(id, b, Cursor::Hand, Some("Play"));
            let g = ui.glow(id);
            ui.c.round(b, d * 0.5, Color::BLACK.a(0.55 + 0.2 * g));
            ui.c.icon(glyph::PLAY, b, d * 0.42, Color::WHITE);
        }
        ui.c.pop_clip();
        if v.pages > 1 && !large {
            let s = format!("{} / {}", v.page + 1, v.pages);
            let f = ui.f.small;
            let w = ui.c.measure(&s, f) + 64.0;
            let b = Rect::new((frame.cx() - w * 0.5).round(), frame.bottom() - 40.0, w, 26.0);
            ui.hit(Wid::Solid, b);
            ui.c.round(b, 13.0, Color::BLACK.a(0.66));
            ui.c.text(&s, b, f, Align::Center, Color::WHITE);
            for (id, ch, x, on) in [(PAGE_BACK, glyph::BACK, b.x, v.page > 0), (PAGE_NEXT, glyph::RIGHT, b.right() - 28.0, v.page + 1 < v.pages)] {
                let q = Rect::new(x, b.y, 28.0, b.h);
                if on {
                    ui.hit_with(Wid::Look(id), q, Cursor::Arrow, Some(if id == PAGE_BACK { "Previous page" } else { "Next page" }));
                }
                let g = ui.glow(Wid::Look(id));
                ui.c.icon(ch, q, 10.0, Color::WHITE.a(if on { 0.7 + 0.3 * g } else { 0.25 }));
            }
        }
        if let Some(mut r) = rest {
            let c = ui.t.border;
            if beside {
                ui.c.line_v(r.x, r.y, r.h, c);
            } else {
                ui.c.line_h(r.x, r.y, r.w, c);
                r.cut_top(1.0);
            }
            v.area = r;
            let rows = facts(v);
            let content = v.scroll.content;
            v.scroll.step(&mut self.ui, content, r.h);
            self.ui.c.push_clip(r);
            let mut used = self.draw_facts(&rows, Rect::new(r.x + 14.0, (r.y + 13.0 - v.scroll.at).round(), r.w - 28.0, 0.0)) + 20.0;
            if let Some(h) = v.other.filter(|h| *h == How::Source) {
                let (ch, tip) = other_way(h);
                let b = Rect::new(r.x + 8.0, r.y + used - v.scroll.at - 4.0, self.ui.button_width(tip, true), 30.0);
                self.ui.button(Wid::Look(OTHER), b, tip, Some(ch), Button::Quiet, true);
                used += 34.0;
            }
            self.ui.c.pop_clip();
            if (used - content).abs() > 0.5 {
                v.scroll.content = used;
                self.ui.again = true;
            }
            v.scroll.bar(&mut self.ui, Wid::Bar(Bar::Preview), r);
        }
        self.better_picture(v, room);
    }

    /// The entries of a folder or an archive.
    fn draw_inside(&mut self, v: &mut View, r: Rect) {
        const ROW: f32 = 28.0;
        let Body::List(i) = &v.body else { return };
        let App { ui, icons, .. } = self;
        let n = i.list.len();
        let more = i.count - n;
        ui.hit(Wid::Look(BODY), r);
        if n == 0 {
            return super::files::notice(ui, r, glyph::FOLDER, "Nothing in here", "", &[]);
        }
        v.scroll.step(ui, n as f32 * ROW + 14.0 + if more > 0 { ROW } else { 0.0 }, r.h);
        ui.c.push_clip(r);
        let from = ((v.scroll.at - 7.0) / ROW).max(0.0) as usize;
        let to = (from + (r.h / ROW) as usize + 2).min(n);
        let (c1, c2, f) = (ui.t.text, ui.t.text3, ui.f.small);
        for k in from..to {
            let e = &i.list.entries[k];
            let q = Rect::new(r.x + 7.0, (r.y + 7.0 + k as f32 * ROW - v.scroll.at).round(), r.w - 20.0, ROW);
            let id = Wid::LookRow(k as u16);
            ui.hit(id, q);
            ui.wash(id, q, 6.0);
            let b = Rect::new(q.x + 7.0, q.cy() - 9.0, 18.0, 18.0);
            if e.is_dir() {
                let c = ui.t.folder;
                icons.folder(ui, b, 18.0, c, None, 1.0);
            } else {
                icons.file(ui, b, 18.0, e.kind, i.list.ext(k), 1.0);
            }
            let size = e.known_size().filter(|_| !e.is_dir()).map(fmt::size).unwrap_or_default();
            let sw = if size.is_empty() { 0.0 } else { ui.c.measure(&size, f) + 10.0 };
            let name = i.list.name(k);
            let tail = name.rfind('.').filter(|_| !e.is_dir()).map_or(0, |i| name.len() - i).min(10);
            let body = ui.f.body;
            ui.c.text_keep_end(&name, tail, Rect::new(q.x + 33.0, q.y, q.w - 41.0 - sw, q.h), body, c1);
            ui.c.text(&size, Rect::new(q.right() - sw - 6.0, q.y, sw, q.h), f, Align::Right, c2);
        }
        if more > 0 {
            let y = (r.y + 7.0 + n as f32 * ROW - v.scroll.at).round();
            ui.c.text(&format!("and {} more", fmt::count(more as u64)), Rect::new(r.x + 40.0, y, r.w - 50.0, ROW), f, Align::Left, c2);
        }
        ui.c.pop_clip();
        v.scroll.bar(ui, Wid::Bar(Bar::Preview), r);
    }

    /// The names of the sheets in a workbook.
    fn draw_sheets(&mut self, names: &[String], at: usize, r: Rect) {
        let ui = &mut self.ui;
        let c = ui.t.border;
        ui.c.line_h(r.x, r.y, r.w, c);
        let f = ui.f.small;
        let mut x = r.x + 8.0;
        for (i, n) in names.iter().enumerate().take(120) {
            let w = (ui.c.measure(n, f) + 22.0).min(180.0);
            if x + w > r.right() - 8.0 {
                break;
            }
            let b = Rect::new(x, r.y + 5.0, w, r.h - 10.0);
            let id = Wid::Look(SHEETS + i as u8);
            ui.hit_with(id, b, Cursor::Arrow, Some(n));
            if i == at {
                let c = ui.t.select;
                ui.c.round(b, 6.0, c);
            }
            ui.wash(id, b, 6.0);
            let c = if i == at { ui.t.text } else { ui.t.text2 };
            ui.c.text(n, b.inset(6.0, 0.0), f, Align::Center, c);
            x += w + 2.0;
        }
    }

    /// The line below: what it is, and what can be done with the way it is shown.
    fn draw_foot(&mut self, v: &View, r: Rect, large: bool) {
        let ui = &mut self.ui;
        let c = ui.t.border;
        ui.c.line_h(r.x, r.y, r.w, c);
        let mut r = Rect::new(r.x, r.y + 1.0, r.w, r.h - 1.0);
        r.cut_right(if large { 12.0 } else { 6.0 });
        r.cut_left(if large { 16.0 } else { 12.0 });
        let s = if large { 28.0 } else { 25.0 };
        let mut put = |ui: &mut crate::ui::Ui, id: u8, ch: char, size: f32, tip: &str, enabled: bool, on: bool| {
            let b = r.cut_right(s + 2.0).center(s, s);
            ui.icon_button(Wid::Look(id), b, ch, size, tip, enabled, on);
        };
        match &v.body {
            Body::Picture(_) if large => {
                put(ui, FIT, glyph::FIT, 13.0, "Fit to the window (0)", v.zoom != 1.0, false);
                put(ui, LARGER, glyph::ZOOM_IN, 13.0, "Larger (+)", v.zoom < MOST_ZOOM, false);
                put(ui, SMALLER, glyph::ZOOM_OUT, 13.0, "Smaller (-)", v.zoom > 1.0, false);
            }
            Body::Text(t) => {
                put(ui, COPY, glyph::COPY, 13.0, "Copy the text", true, false);
                if t.can_wrap() {
                    put(ui, WRAP, glyph::WRAP, 13.0, "Break long lines", true, t.wrap);
                }
                if matches!(v.how, How::Auto | How::Source) && matches!(v.of.at, At::Disk(_)) {
                    put(ui, FOLLOW, glyph::TO_END, 12.0, "Follow the end while it is being written", true, v.follow);
                }
            }
            Body::Page(_) => put(ui, COPY, glyph::COPY, 13.0, "Copy the text", true, false),
            Body::Table(_) => put(ui, COPY, glyph::COPY, 13.0, "Copy the table", true, false),
            _ => {}
        }
        if let Some(h) = v.other.filter(|_| !matches!(v.body, Body::Plain | Body::Loading | Body::Offer)) {
            let (ch, tip) = other_way(h);
            put(ui, OTHER, ch, 13.0, tip, true, false);
        }
        let (f, c) = (ui.f.small, ui.t.text2);
        if v.pages > 1 && large {
            r.cut_right(10.0);
            let q = r.cut_right(30.0).center(28.0, 28.0);
            ui.icon_button(Wid::Look(PAGE_NEXT), q, glyph::RIGHT, 11.0, "Next page (Page Down)", v.page + 1 < v.pages, false);
            let say = format!("Page {} of {}", v.page + 1, v.pages);
            let w = ui.c.measure(&say, f) + 12.0;
            let q = r.cut_right(w);
            ui.c.text(&say, q, f, Align::Center, c);
            let q = r.cut_right(30.0).center(28.0, 28.0);
            ui.icon_button(Wid::Look(PAGE_BACK), q, glyph::BACK, 11.0, "Previous page (Page Up)", v.page > 0, false);
        }
        let mut say = summary(v);
        if v.zoom > 1.0 {
            say = format!("{}%  \u{b7}  {say}", (v.zoom * 100.0).round());
        }
        ui.c.text(&say, Rect::new(r.x, r.y, r.w - 10.0, r.h), f, Align::Left, c);
    }

    // What the mouse does

    pub fn look_click(&mut self, n: u8) {
        match n {
            CLOSE => self.look.open = false,
            BACK => self.look_step(-1),
            NEXT => self.look_step(1),
            OPEN => self.look_open(),
            LARGER => self.look_zoom(1.5, None),
            SMALLER => self.look_zoom(1.0 / 1.5, None),
            FIT => self.look_zoom(0.0, None),
            PAGE_BACK => self.look_page(-1),
            PAGE_NEXT => self.look_page(1),
            PLAY => self.look_play(),
            MOMENT => {
                let long = self.look.now.as_ref().and_then(|v| v.sound.as_ref()).map_or(0.0, |s| s.of);
                if let Some((r, (x, _))) = self.ui.rect_of(Wid::Look(MOMENT)).zip(self.ui.mouse) {
                    self.look_hear(super::chrome::slider_at(r, x) as f64 * long);
                }
            }
            OTHER => {
                if let Some(h) = self.look.now.as_ref().and_then(|v| v.other) {
                    self.look_other(h);
                }
            }
            WRAP => {
                if let Some(Body::Text(s)) = self.look.now.as_mut().map(|v| &mut v.body) {
                    s.wrap = !s.wrap;
                    if s.lang.is_some() {
                        self.look.wrap = Some(s.wrap);
                    }
                }
            }
            COPY => {
                self.look_copy(true);
            }
            FOLLOW => self.look_follow(),
            SHOW => self.look_anyway(),
            EXPAND => self.toggle_look(),
            BYTES => self.look_other(How::Hex),
            HIDE => self.run(Cmd::TogglePreview),
            PLACE => {
                let at = self.look.now.as_ref().and_then(|v| map(&v.facts.iter().find(|f| f.0 == "Place")?.1));
                if let Some(url) = at {
                    self.open_page(&url);
                }
            }
            n if n >= SHEETS => {
                if let Some(v) = &mut self.look.now {
                    if let Body::Table(g) = &mut v.body {
                        g.show((n - SHEETS) as usize);
                        v.scroll = Scroll::default();
                    }
                }
            }
            _ => {}
        }
    }

    /// Opens what is looked at, the way a double click in the list would.
    fn look_open(&mut self) {
        let large = std::mem::take(&mut self.look.open);
        let p = self.here();
        let one = if large { p.cursor } else { p.chosen().first().copied() };
        let Some(pos) = one.filter(|&c| c < p.len()) else { return };
        match self.enter(pos) {
            Some(to) => self.go(to),
            None => self.open_files(vec![pos]),
        }
    }

    /// Goes to an entry of the folder or archive that is looked at.
    pub fn look_row(&mut self, i: usize) {
        let Some(v) = &self.look.now else { return };
        let Body::List(l) = &v.body else { return };
        if i >= l.list.len() {
            return;
        }
        let (name, dir) = (l.list.name(i).into_owned(), l.list.entries[i].is_dir());
        let archive = match &v.of.at {
            At::Disk(_) if v.of.dir => None,
            At::Disk(p) => Some((p.clone(), String::new())),
            At::Inner(Inner::Zip { file, inner }) if v.of.dir => Some((file.clone(), inner.first().cloned().unwrap_or_default())),
            _ => return,
        };
        let path = l.list.path(i);
        self.look.open = false;
        match archive {
            None if dir => self.go(Place::Folder(path)),
            None => self.reveal(&path),
            Some((file, inner)) if dir => self.go(Place::Archive { file, inner: if inner.is_empty() { name } else { format!("{inner}/{name}") } }),
            Some((file, inner)) => {
                self.go(Place::Archive { file, inner });
                self.here_mut().want = vec![name.into()];
            }
        }
    }

    /// Opens a link in formatted text: pages in the browser, and files next to this one here.
    pub fn look_link(&mut self, i: u16) {
        let (link, dir) = match self.note_link(i) {
            Some((link, dir)) => (link, Some(dir)),
            None => {
                let Some(v) = &self.look.now else { return };
                let Body::Page(d) = &v.body else { return };
                let Some(link) = d.link(i) else { return };
                (link.to_string(), v.of.disk().and_then(|p| p.parent()).map(PathBuf::from))
            }
        };
        let low = link.to_ascii_lowercase();
        if ["https://", "http://", "mailto:"].iter().any(|s| low.starts_with(s)) {
            return self.open_page(&link);
        }
        // Anything else that names a program or a protocol isn't followed.
        // What it says only counts once every sign is what it stands for.
        let path = percent(link.split(['#', '?']).next().unwrap_or_default()).replace('/', "\\");
        let Some(dir) = dir.filter(|_| is_beside(&path)) else { return };
        let to = dir.join(path);
        self.go_where(to, "What this leads to isn\u{2019}t there.");
    }

    pub fn look_press(&mut self, x: f32, y: f32, clicks: u8, m: Mods) {
        let large = self.look.open;
        let Some(v) = &mut self.look.now else { return };
        match &mut v.body {
            Body::Text(s) => {
                s.press(x, y, clicks, m.shift);
                self.grab = Grab::Look { at: (x, y), pan: (0.0, 0.0) };
            }
            _ if clicks == 2 && !large => self.toggle_look(),
            Body::Picture(_) if clicks == 2 => {
                let by = if v.zoom > 1.0 { 0.0 } else { 2.5 };
                self.look_zoom(by, Some((x, y)));
            }
            Body::Picture(_) => self.grab = Grab::Look { at: (x, y), pan: v.pan },
            _ => {}
        }
    }

    pub fn look_drag(&mut self, at: (f32, f32), pan: (f32, f32), x: f32, y: f32) {
        let dt = self.ui.dt;
        let Some(v) = &mut self.look.now else { return };
        match &mut v.body {
            Body::Text(s) => {
                s.drag(x, y);
                // Goes on scrolling when the mouse leaves it.
                let r = s.area;
                let d = if y < r.y { y - r.y } else { (y - r.bottom()).max(0.0) };
                let side = if x < r.x + 8.0 { x - r.x - 8.0 } else { (x - r.right() + 8.0).max(0.0) };
                if d != 0.0 || side != 0.0 {
                    let to = v.scroll.to + d.clamp(-80.0, 80.0) * 14.0 * dt;
                    v.scroll.jump(to);
                    s.move_side(side.clamp(-60.0, 60.0) * 14.0 * dt);
                    self.ui.moving = true;
                }
            }
            Body::Picture(_) => v.pan = (pan.0 + x - at.0, pan.1 + y - at.1),
            _ => {}
        }
    }

    /// Makes a picture larger or smaller by a factor, around a point that stays where it is.
    /// Nothing at all fits it into the window again.
    pub fn look_zoom(&mut self, by: f32, around: Option<(f32, f32)>) {
        let middle = self.ui.rect_of(Wid::Look(BODY)).map(|r| (r.cx(), r.cy())).unwrap_or_default();
        let Some(v) = self.look.now.as_mut().filter(|v| v.picture().is_some()) else { return };
        let old = v.zoom;
        let mut to = (old * by).clamp(1.0, MOST_ZOOM);
        if (to - 1.0).abs() < 0.06 {
            to = 1.0;
        }
        let at = around.unwrap_or(middle);
        let from = (at.0 - middle.0 - v.pan.0, at.1 - middle.1 - v.pan.1);
        let k = to / old;
        v.pan = if to == 1.0 { (0.0, 0.0) } else { (at.0 - middle.0 - from.0 * k, at.1 - middle.1 - from.1 * k) };
        v.zoom = to;
    }

    /// The wheel over the pane, or anywhere while the large view is open.
    pub fn look_wheel(&mut self, x: f32, y: f32, dy: f32, m: Mods) {
        let large = self.look.open;
        let Some(v) = &mut self.look.now else { return };
        if v.picture().is_some() && (m.ctrl || large && v.pages < 2) {
            return self.look_zoom(1.22f32.powf(-dy), Some((x, y)));
        }
        let over = self.ui.rect_of(Wid::Look(BODY)).is_some_and(|r| r.contains(x, y));
        if v.picture().is_some() && (large || over) {
            // Turns the pages, after moving to the end of the one that is shown.
            let step = -dy * 110.0;
            let (room, scale) = (self.look_room(), self.ui.c.scale);
            let Some(v) = &mut self.look.now else { return };
            let far = ((v.shown(room, scale).1 - room.1) * 0.5).max(0.0);
            let to = (v.pan.1 + step).clamp(-far, far);
            if v.zoom > 1.0 && (to - v.pan.1).abs() > 0.5 {
                v.pan.1 = to;
            } else if v.pages > 1 {
                // Touchpads send many small steps, and one page is enough for a turn of the wheel.
                v.turn += dy;
                if v.turn.abs() >= 1.0 {
                    let by = v.turn.signum() as i32;
                    v.turn = 0.0;
                    let page = v.page;
                    self.look_page(by);
                    if let Some(v) = self.look.now.as_mut().filter(|v| v.page != page) {
                        v.pan.1 = far * by as f32;
                    }
                }
            }
            return;
        }
        if m.shift {
            match &mut v.body {
                Body::Text(s) => s.move_side(dy * 90.0),
                Body::Table(g) => g.move_side(dy * 120.0),
                _ => {}
            }
            return;
        }
        if dy.fract() == 0.0 {
            v.scroll.by(dy * 84.0);
        } else {
            let to = v.scroll.to + dy * 84.0;
            v.scroll.jump(to);
        }
    }

    /// Copies what is marked, or all of it when `all`. Returns whether there was anything.
    pub fn look_copy(&mut self, all: bool) -> bool {
        let Some(v) = &self.look.now else { return false };
        let (text, what) = match &v.body {
            Body::Text(s) if !s.picked().is_empty() => (s.picked().replace('\n', "\r\n"), "the marked text"),
            Body::Text(s) if all => (s.text.replace('\n', "\r\n"), "the text"),
            Body::Page(d) if all => (d.text().replace('\n', "\r\n"), "the text"),
            Body::Table(g) if all => (g.text(), "the table"),
            _ => return false,
        };
        self.copy_said(&text, what);
        true
    }

    /// Forgets what is marked, because attention moved elsewhere.
    pub fn look_unmark(&mut self) {
        if let Some(Body::Text(s)) = self.look.now.as_mut().map(|v| &mut v.body) {
            s.clear_mark();
        }
    }

    pub fn look_menu(&mut self) {
        let Some(v) = &self.look.now else { return };
        let mut items = Vec::new();
        match &v.body {
            Body::Text(s) => {
                items.push(Item::new(if s.picked().is_empty() { "Copy all" } else { "Copy" }, glyph::COPY, |app| {
                    app.look_copy(true);
                }));
                items.push(Item::new("Select all", glyph::SELECT_ALL, |app| {
                    if let Some(Body::Text(s)) = app.look.now.as_mut().map(|v| &mut v.body) {
                        s.mark_all();
                    }
                }));
                if s.can_wrap() {
                    items.push(Item::new("Break long lines", glyph::WRAP, |app| app.look_click(WRAP)).on(s.wrap));
                }
            }
            Body::Page(_) | Body::Table(_) => items.push(Item::new("Copy all", glyph::COPY, |app| {
                app.look_copy(true);
            })),
            Body::Picture(_) => {
                items.push(Item::new("Larger", glyph::ZOOM_IN, |app| app.look_click(LARGER)));
                items.push(Item::new("Smaller", glyph::ZOOM_OUT, |app| app.look_click(SMALLER)).off(v.zoom <= 1.0));
                items.push(Item::new("Fit", glyph::FIT, |app| app.look_click(FIT)).off(v.zoom <= 1.0));
            }
            _ => {}
        }
        if let Some(s) = &v.sound {
            let (tip, ch) = if s.is_on() { ("Pause", glyph::PAUSE) } else { ("Play", glyph::PLAY) };
            items.push(Item::new(tip, ch, |app| app.look_click(PLAY)));
        }
        if let Some(h) = v.other {
            let (ch, tip) = other_way(h);
            items.push(Item::new(tip, ch, |app| app.look_click(OTHER)));
        }
        if !matches!(v.of.at, At::Nothing | At::Many { .. }) && v.of.here.is_none() {
            items.push(Item::new("Open", glyph::OPEN, |app| app.look_click(OPEN)).line());
        }
        let below = self.cfg.preview_below;
        if !self.look.open {
            items.push(Item::new(if below { "Move the preview to the right" } else { "Move the preview below the files" }, if below { glyph::PANEL_RIGHT } else { glyph::DOWN }, move |app| app.set(|c| c.preview_below = !below)));
        }
        if !items.is_empty() {
            self.menu_at_mouse(items);
        }
    }

    // What the keys do while the large view is open

    pub fn look_key(&mut self, k: Key) -> bool {
        let plain = !k.ctrl && !k.alt && !k.shift;
        let paged = self.look.now.as_ref().is_some_and(|v| v.pages > 1);
        let sound = self.look.now.as_ref().and_then(|v| v.sound.as_ref()).map(|s| s.at);
        let scroll = |app: &mut App, f: &dyn Fn(&mut Scroll)| {
            if let Some(v) = &mut app.look.now {
                f(&mut v.scroll);
            }
        };
        match k.code {
            0x1b | 0x20 if !k.ctrl && !k.alt => self.look.open = false,
            0x0d if plain => self.look_open(),
            0x50 if plain && sound.is_some() => self.look_play(),
            0x25 | 0x27 if k.ctrl && !k.alt && !k.shift && sound.is_some() => self.look_hear(sound.unwrap_or_default() + if k.code == 0x25 { -10.0 } else { 10.0 }),
            0x25 | 0x26 if plain => self.look_step(-1),
            0x27 | 0x28 if plain => self.look_step(1),
            0x21 | 0x22 if paged => self.look_page(if k.code == 0x21 { -1 } else { 1 }),
            0x21 => scroll(self, &|s| s.by(-s.view * 0.9)),
            0x22 => scroll(self, &|s| s.by(s.view * 0.9)),
            0x24 | 0x23 if paged => self.look_page(if k.code == 0x24 { -100_000 } else { 100_000 }),
            0x24 => scroll(self, &|s| s.to = 0.0),
            0x23 => scroll(self, &|s| s.to = s.max()),
            0x09 => self.look_click(OTHER),
            0xbb | 0x6b if !k.alt => self.look_zoom(1.5, None),
            0xbd | 0x6d if !k.alt => self.look_zoom(1.0 / 1.5, None),
            0x30 | 0x60 if !k.alt && !k.shift => self.look_zoom(0.0, None),
            0x41 if k.ctrl && !k.alt && !k.shift => {
                if let Some(Body::Text(s)) = self.look.now.as_mut().map(|v| &mut v.body) {
                    s.mark_all();
                }
            }
            0x43 if k.ctrl && !k.alt && !k.shift && self.look_copy(false) => {}
            _ => match self.keys.find(k) {
                // These work on the file that is shown, and the view stays open for the next one.
                Some(c @ (Cmd::Copy | Cmd::Cut | Cmd::Delete | Cmd::Undo | Cmd::Redo | Cmd::CopyPath | Cmd::CopyName | Cmd::CopyOther | Cmd::MoveOther | Cmd::RotateLeft | Cmd::RotateRight | Cmd::MoveTo | Cmd::CopyTo | Cmd::NextTheme | Cmd::FullScreen)) => {
                    let p = self.here_mut();
                    if let Some(at) = p.cursor.filter(|&c| c < p.len() && p.picked.count < 2) {
                        p.pick_only(at);
                    }
                    self.run(c);
                }
                Some(Cmd::QuickLook) => self.look.open = false,
                Some(c) => {
                    self.look.open = false;
                    self.run(c);
                }
                None => return !k.alt,
            },
        }
        true
    }
}

/// Whether a link stays with the file it is in, and doesn't lead to another drive or computer.
fn is_beside(path: &str) -> bool {
    !path.is_empty() && !path.starts_with('\\') && !path.contains([':', '\0'])
}

/// Undoes the escapes in a link to a file.
fn percent(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| b.get(i + 1..i + 3)).flatten().and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(h) => {
                out.push(h);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::{map, percent};

    #[test]
    fn places_lead_to_a_map() {
        let page = |s: &str| map(s).unwrap_or_default();
        assert_eq!(page("48.85830\u{b0} N, 2.29450\u{b0} E"), "https://www.openstreetmap.org/?mlat=48.8583&mlon=2.2945#map=15/48.8583/2.2945");
        assert!(page("33.85680\u{b0} S, 151.21530\u{b0} E").contains("mlat=-33.8568&mlon=151.2153"));
        assert!(page("40.68920\u{b0} N, 74.04450\u{b0} W").contains("mlat=40.6892&mlon=-74.0445"));
        assert_eq!(page("Room 5, second floor"), "");
    }

    #[test]
    fn links_to_files_are_read() {
        assert_eq!(percent("My%20notes/a%2Bb.md"), "My notes/a+b.md");
        assert_eq!(percent("100%"), "100%");
        assert_eq!(percent("%zz%4"), "%zz%4");
        assert_eq!(percent("%ff"), "%ff", "not text");
        let goes = |link: &str| super::is_beside(&percent(link).replace('/', "\\"));
        assert!(goes("notes/a.md") && goes("../b.md") && goes("a%20b.md"));
        // Not to another computer or drive, and not into something hidden, however it is written.
        for away in ["//server/share/x.md", "%5C%5Cserver%5Cshare%5Cx.md", "\\\\?\\C:\\x.md", "C:/x.md", "C%3A/x.md", "a.md:hidden", "/x.md", "a%00.md", ""] {
            assert!(!goes(away), "{away}");
        }
    }
}
