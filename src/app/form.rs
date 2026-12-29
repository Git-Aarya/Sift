//! Controls for dialogs and pages.
//!
//! A page describes itself from top to bottom on every frame. Each control hands over what it does
//! as a closure, so there is nothing to connect by hand and nothing to keep in step.

use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;

use gfx::{hash_of, Align, Color, FxMap, Rect};

use super::menu::{Do, Item};
use super::place::Place;
use super::thumbs::Want;
use super::{App, Focus, Grab};
use crate::cmd::Key;
use crate::sys::fmt;
use crate::ui::area::Writes;
use crate::ui::wid::Bar;
use crate::ui::{glyph, Button, Cursor, Field, Wid};

type Items = Rc<dyn Fn(&App) -> Vec<Item>>;
/// Puts the row at the first number where the second one is.
type Moved = Rc<dyn Fn(&mut App, usize, usize)>;
/// Opens a row.
type Opened = Rc<dyn Fn(&mut App, usize)>;

/// What somebody did to a row of a long list.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Press {
    Open,
    Tick,
    /// Folds it or unfolds it.
    Fold(bool),
}

/// A row of a list that can be put in order.
pub struct Line {
    pub title: String,
    pub note: String,
    pub glyph: char,
    pub end: End,
}

/// Something to drag inside of: a slider, or an area with two directions.
#[derive(Clone)]
struct Slide {
    r: Rect,
    at: (f32, f32),
    pad: bool,
    f: Rc<dyn Fn(&mut App, f32, f32)>,
}

/// A list whose rows can be put in another order.
struct Order {
    y: f32,
    n: usize,
    /// The control of the first row. Each row has one.
    first: u16,
    moved: Moved,
    opened: Option<Opened>,
}

#[derive(Default)]
pub struct Form {
    /// Number of the first control. A page and a dialog above it must not share numbers.
    pub base: u16,
    /// Whether the first control of what was looked for gets the keyboard, once it is there.
    pub land: bool,
    /// What each control does, numbered as they were drawn.
    acts: Vec<Do>,
    slides: Vec<Slide>,
    orders: Vec<Order>,
    /// Where controls lead, so they can also be opened in a tab or have files dropped on them.
    places: Vec<(u16, Place)>,
    /// What the second mouse button offers.
    menus: Vec<(u16, Items)>,
    /// Controls that belong together. Arrow keys move within a group and Tab leaves it.
    groups: Vec<Range<u16>>,
    /// The names of all pages, beside a page. Up and down turn them right away.
    pub pages: Range<u16>,
    /// Boxes to tick. Enter doesn't work them, as it says yes to the dialog they are in.
    checks: Vec<Wid>,
    /// The long list in a dialog: how many rows it has, and what they do.
    lines: Option<(u32, Rc<dyn Fn(&mut App, u32, Press)>)>,
    /// Text being typed, by the name of its field.
    pub fields: FxMap<&'static str, Field>,
    /// What to do after a field changed.
    edits: Vec<(&'static str, Do)>,
    /// Where the next row goes. Only its position and width count.
    pub at: Rect,
    /// Rows sit on a card, as in the settings. Dialogs are cards already.
    pub cards: bool,
    /// Where the open card starts, and which one it is.
    card: Option<f32>,
    card_at: usize,
    /// How high each card came out the last time.
    heights: Vec<f32>,
    /// What someone is looking for on the page. Rows about other things are left out.
    pub seek: String,
    /// The heading that rows belong to, and whether it still has to be drawn.
    head: String,
    head_waits: bool,
    /// The heading, name and words of every row, while they are only being listed.
    pub listen: Option<Vec<(String, String, String)>>,
    /// The page a heading comes from, while all of them are being searched.
    pub part: &'static str,
    /// Space that the open card still needs below its last row.
    pad: f32,
}

/// What is at the end of a row in a list that can be put in order.
#[derive(Clone, Copy, PartialEq)]
pub enum End {
    Switch(bool),
    Remove,
    Nothing,
}

impl Form {
    pub fn text(&self, name: &str) -> &str {
        self.fields.get(name).map_or("", |f| f.text.as_str())
    }
    pub fn set(&mut self, name: &'static str, text: &str) {
        self.fields.entry(name).or_default().set(text);
    }
    /// Forgets last frame's controls.
    pub fn clear(&mut self) {
        self.acts.clear();
        self.slides.clear();
        self.orders.clear();
        self.places.clear();
        self.menus.clear();
        self.head.clear();
        self.head_waits = false;
        self.groups.clear();
        self.pages = 0..0;
        self.checks.clear();
        self.lines = None;
        self.edits.clear();
        self.card = None;
        self.card_at = 0;
    }
    /// The name of the next control.
    pub fn next(&self) -> u16 {
        self.base + self.acts.len() as u16
    }
    /// Sets aside the next `h` pixels.
    pub fn take(&mut self, h: f32) -> Rect {
        let r = Rect::new(self.at.x, self.at.y, self.at.w, h);
        self.at.y += h;
        r
    }
}

/// How high a chip and the space below it are.
const CHIP: f32 = 30.0;
/// How high a row with one control is.
const ROW: f32 = 40.0;
/// A line of an explanation below a label.
const NOTE_LINE: f32 = 16.0;
/// How high a row in a list that can be put in order is.
const STEP: f32 = 40.0;

impl App {
    /// Whether the keyboard belongs to the controls of a dialog or page.
    pub fn in_form(&self) -> bool {
        self.focus == Focus::Form || !self.dialogs.is_empty()
    }

    /// Remembers what a control does. Returns the name it goes by until the next frame.
    pub fn on(&mut self, f: impl Fn(&mut App) + 'static) -> Wid {
        self.on_do(Rc::new(f))
    }
    pub fn on_do(&mut self, f: Do) -> Wid {
        let id = Wid::Act(self.form.next());
        self.form.acts.push(f);
        id
    }

    /// A control that leads to a place.
    pub fn on_place(&mut self, place: Place) -> Wid {
        let to = place.clone();
        let id = self.on(move |app| app.go(to.clone()));
        if let Wid::Act(i) = id {
            self.form.places.push((i, place.clone()));
        }
        self.on_menu(id, move |app| app.place_items(&place));
        id
    }
    /// A control that opens a menu below `from`.
    pub fn on_drop_down(&mut self, from: Rect, items: impl Fn(&App) -> Vec<Item> + 'static) -> Wid {
        let id = Wid::Act(self.form.next());
        self.on(move |app| {
            let list = items(app);
            app.open_menu(list, from, id);
        })
    }
    /// What the second mouse button offers on a control.
    pub fn on_menu(&mut self, id: Wid, f: impl Fn(&App) -> Vec<Item> + 'static) {
        if let Wid::Act(i) = id {
            self.form.menus.push((i, Rc::new(f)));
        }
    }
    /// A long list, of which only the rows in view are drawn. They go by [`Wid::Line`].
    pub fn on_lines(&mut self, n: usize, f: impl Fn(&mut App, u32, Press) + 'static) {
        self.form.lines = Some((n as u32, Rc::new(f)));
    }
    /// Where a control on the page leads.
    pub fn place_of(&self, id: Wid) -> Option<&Place> {
        let Wid::Act(i) = id else { return None };
        self.form.places.iter().find(|p| p.0 == i).map(|p| &p.1)
    }

    pub fn f_gap(&mut self, h: f32) {
        self.form.at.y += h;
    }

    /// Whether a row is left out because someone is looking for something else. Its heading counts
    /// as well, so "sidebar" finds everything about it.
    pub fn f_skip(&mut self, words: &[&str]) -> bool {
        if let Some(heard) = &mut self.form.listen {
            heard.push((self.form.head.clone(), words.first().copied().unwrap_or_default().into(), fmt::plain(&words.join(" "))));
            return true;
        }
        if self.form.seek.is_empty() {
            return false;
        }
        let all = fmt::plain(&words.iter().copied().chain([self.form.head.as_str()]).collect::<Vec<_>>().join(" "));
        if !self.form.seek.split_whitespace().all(|w| fmt::has_word(&all, w)) {
            return true;
        }
        if std::mem::take(&mut self.form.head_waits) {
            let title = self.form.head.clone();
            self.draw_head(&title);
        }
        false
    }

    /// A quiet heading above the rows that follow, which share a card in the settings.
    pub fn f_head(&mut self, title: &str) {
        self.f_end();
        self.form.head = title.into();
        self.form.head_waits = !self.form.seek.is_empty();
        if !self.form.head_waits {
            self.draw_head(title);
        }
    }
    fn draw_head(&mut self, title: &str) {
        let from = if self.form.seek.is_empty() || self.form.part.is_empty() { String::new() } else { format!("{}  \u{203a}  ", self.form.part) };
        let title = &format!("{from}{title}");
        let first = self.form.cards;
        let r = self.form.take(if first { 40.0 } else { 26.0 });
        let (f, c) = (self.ui.f.strong, self.ui.t.text2);
        self.ui.c.text(title, Rect::new(r.x + 2.0, r.bottom() - 27.0, r.w, 22.0), f, Align::Left, c);
        self.f_card();
    }
    /// Starts a card. Its height is only known at the end, so it is drawn from what the last frame
    /// measured.
    pub fn f_card(&mut self) {
        if !self.form.cards {
            return;
        }
        let y = self.form.at.y;
        self.form.card = Some(y);
        let h = self.form.heights.get(self.form.card_at).copied().unwrap_or(0.0);
        if h > 0.0 {
            let r = Rect::new(self.form.at.x, y, self.form.at.w, h);
            let (fill, edge) = (self.ui.t.raised, self.ui.t.border);
            self.ui.c.round(r, 10.0, fill);
            self.ui.c.stroke(r, 10.0, edge);
        }
    }
    /// Ends the open card.
    pub fn f_end(&mut self) {
        if let Some(y) = self.form.card.take() {
            self.form.at.y += std::mem::take(&mut self.form.pad);
            let (h, i) = (self.form.at.y - y, self.form.card_at);
            self.form.card_at += 1;
            if self.form.heights.len() <= i {
                self.form.heights.resize(i + 1, 0.0);
            }
            if (self.form.heights[i] - h).abs() > 0.5 {
                self.form.heights[i] = h;
                self.ui.again = true;
            }
        }
    }
    /// The space for one row, with a line between it and the one above.
    pub fn f_row(&mut self, h: f32) -> Rect {
        let first = self.form.card == Some(self.form.at.y);
        self.form.pad = 0.0;
        let r = self.form.take(if self.form.cards { h + 8.0 } else { h });
        if self.form.cards {
            if !first {
                let c = self.ui.t.border.a(0.7);
                self.ui.c.line_h(r.x + 14.0, r.y, r.w - 28.0, c);
            }
            return r.inset(16.0, 4.0);
        }
        r
    }

    /// The space for one row of a dense list, without lines between them.
    pub fn f_line(&mut self, h: f32) -> Rect {
        if !self.form.cards {
            return self.form.take(h);
        }
        if self.form.card == Some(self.form.at.y) {
            self.f_gap(7.0);
        }
        self.form.pad = 7.0;
        self.form.take(h).inset(16.0, 0.0)
    }

    /// How wide a row is inside.
    fn f_width(&self) -> f32 {
        self.form.at.w - if self.form.cards { 32.0 } else { 0.0 }
    }
    /// A row with a control this wide. It grows when the explanation needs more than one line.
    fn f_row_beside(&mut self, note: &str, control: f32) -> Rect {
        let (w, small) = ((self.f_width() - control).max(60.0), self.ui.f.small);
        let lines = if note.is_empty() { 1 } else { self.ui.c.wrap(note, small, w, 3).len().max(1) };
        self.f_row(ROW + (lines - 1) as f32 * NOTE_LINE)
    }
    /// A label with a smaller explanation, in as many lines as there is room for.
    pub fn f_label(&mut self, label: &str, note: &str, r: Rect) {
        let (c1, c3) = (self.ui.t.text, self.ui.t.text3);
        if note.is_empty() {
            self.ui.text(label, r, c1);
            return;
        }
        let most = 1 + ((r.h - ROW + 1.0) / NOTE_LINE).max(0.0) as usize;
        let small = self.ui.f.small;
        let lines = if most == 1 { 1 } else { self.ui.c.wrap(note, small, r.w, most).len().max(1) };
        let y = r.cy() - (18.0 + lines as f32 * NOTE_LINE) / 2.0;
        self.ui.text(label, Rect::new(r.x, y, r.w, 18.0), c1);
        let below = Rect::new(r.x, y + 18.0, r.w, NOTE_LINE);
        if lines == 1 {
            self.ui.small(note, below, c3);
        } else {
            self.ui.para(note, below, small, NOTE_LINE, lines, Align::Left, c3);
        }
    }

    /// Running text.
    pub fn f_note(&mut self, text: &str) {
        if !self.form.seek.is_empty() {
            return;
        }
        let inset = if self.form.cards && self.form.card.is_some() { 16.0 } else { 0.0 };
        let r = self.form.at.inset(inset, 0.0);
        let (f, c) = (self.ui.f.body, self.ui.t.text2);
        let top = if inset > 0.0 { 12.0 } else { 0.0 };
        let mut used = 0.0;
        for part in text.split('\n') {
            used += self.ui.para(part, Rect::new(r.x, r.y + top + used, r.w, 0.0), f, 19.0, 12, Align::Left, c).max(if part.is_empty() { 8.0 } else { 0.0 });
        }
        self.form.at.y += used + top * 2.0;
        if self.ui.speech.is_some() && !self.dialogs.is_empty() {
            self.ui.spoken_text(Rect { h: used, ..r }, 0, text, None);
        }
    }

    /// A text field. In dialogs its label goes above it, in the settings beside it.
    pub fn f_field(&mut self, label: &str, name: &'static str, hint: &str) {
        if self.f_skip(&[label, hint]) {
            return;
        }
        let r = if self.form.cards {
            let mut r = self.f_row(ROW);
            let b = r.cut_right((r.w * 0.5).clamp(120.0, 300.0));
            r.cut_right(12.0);
            self.f_label(label, "", r);
            b.center(b.w, 32.0)
        } else {
            if !label.is_empty() {
                let l = self.form.take(22.0);
                let c = self.ui.t.text2;
                self.ui.small(label, l, c);
            }
            let r = self.form.take(34.0);
            self.f_gap(8.0);
            r
        };
        self.field_in(r, name, hint);
        if !label.is_empty() { self.ui.describe(Wid::Field(name), |n| n.name = label.into()); }
    }
    /// A text field anywhere.
    pub fn field_in(&mut self, r: Rect, name: &'static str, hint: &str) {
        let id = Wid::Field(name);
        let on = self.in_form() && self.ui.focus == id;
        let App { ui, form, .. } = self;
        ui.field_box(r, on);
        ui.stop(id, r);
        let style = ui.f.body;
        let f = form.fields.entry(name).or_default();
        ui.field(id, f, r.inset(11.0, 2.0), hint, on, style);
    }
    /// A field with room for several lines.
    pub fn area_in(&mut self, r: Rect, name: &'static str, hint: &str, writes: Writes, lang: Option<&'static syntax::Lang>) {
        let id = Wid::Field(name);
        let on = self.in_form() && self.ui.focus == id;
        let App { ui, form, .. } = self;
        ui.field_box(r, on);
        ui.stop(id, r);
        let style = if writes == Writes::Code { ui.f.mono } else { ui.f.body };
        let f = form.fields.entry(name).or_default();
        f.with_lines(writes, lang);
        ui.area(id, Bar::Field(name), f, r.inset(11.0, 7.0), hint, on, style);
    }
    /// What happens after each change to a field.
    pub fn on_edit(&mut self, name: &'static str, f: impl Fn(&mut App) + 'static) {
        self.form.edits.push((name, Rc::new(f)));
    }
    pub fn f_switch(&mut self, label: &str, note: &str, on: bool, f: impl Fn(&mut App) + 'static) {
        if self.f_skip(&[label, note]) {
            return;
        }
        let mut r = if note.is_empty() || self.form.cards { self.f_row_beside(note, 50.0) } else { self.f_row(46.0) };
        let id = self.on(f);
        self.ui.hit(id, r);
        self.ui.switch(id, r, on);
        self.ui.describe(id, |n| { n.name = label.into(); n.help = note.into(); });
        r.cut_right(50.0);
        self.f_label(label, note, r);
    }

    /// One of a few options, shown next to each other.
    pub fn f_choice(&mut self, label: &str, note: &str, options: &[&str], at: usize, f: impl Fn(&mut App, usize) + 'static) {
        if self.f_skip(&[&[label, note], options].concat()) {
            return;
        }
        let style = self.ui.f.body;
        let widths: Vec<f32> = options.iter().map(|o| self.ui.c.measure(o, style) + 24.0).collect();
        let w = widths.iter().sum::<f32>() + 6.0;
        // Where both don't fit next to each other, the options go below.
        if !label.is_empty() && self.f_width() - w - 12.0 < self.ui.c.measure(label, style).min(self.f_width()) {
            let mut r = self.f_row(ROW + 38.0);
            let b = r.cut_bottom(38.0);
            self.f_label(label, note, r);
            return self.segments(Rect::new(b.x, b.y, w.min(b.w), 32.0), label, options, &widths, at, f);
        }
        let mut r = self.f_row_beside(note, w + 12.0);
        let b = if label.is_empty() { Rect::new(r.x, r.cy() - 16.0, w, 32.0) } else { r.cut_right(w).center(w, 32.0) };
        r.cut_right(12.0);
        if !label.is_empty() {
            self.f_label(label, note, r);
        }
        self.segments(b, label, options, &widths, at, f);
    }

    fn segments(&mut self, b: Rect, label: &str, options: &[&str], widths: &[f32], at: usize, f: impl Fn(&mut App, usize) + 'static) {
        let f = Rc::new(f);
        let start = self.form.next();
        let (back, edge) = (self.ui.t.field, self.ui.t.border);
        self.ui.c.round(b, 8.0, back);
        self.ui.c.stroke(b, 8.0, edge);
        let mut x = b.x + 3.0;
        let home = x + widths.iter().take(at).sum::<f32>();
        let key = hash_of(&("seg", start, options.first().copied().unwrap_or("")));
        let tx = self.ui.ease(key, home, home, 0.045);
        let tw = widths.get(at).copied().unwrap_or(0.0);
        let tw = self.ui.ease(key ^ 1, tw, tw, 0.045);
        let thumb = Rect::new(tx, b.y + 3.0, tw, b.h - 6.0);
        let c = self.ui.t.select;
        self.ui.c.round(thumb, 6.0, c);
        let style = self.ui.f.body;
        for (i, (o, w)) in options.iter().zip(widths).enumerate() {
            let r = Rect::new(x, b.y + 3.0, *w, b.h - 6.0);
            x += w;
            let g = f.clone();
            let id = self.on(move |app| g(app, i));
            self.ui.hit(id, r);
            self.ui.describe(id, |n| { n.name = format!("{label} {o}").trim().into(); n.role = access::Role::Radio; n.selected = Some(i == at); });
            if i == at {
                self.ui.focus_ring(id, b, 8.0);
            }
            let glow = self.ui.glow(id);
            let ink = if i == at { self.ui.t.text } else { self.ui.t.text2.mix(self.ui.t.text, glow) };
            self.ui.c.text(o, r, style, Align::Center, ink);
        }
        let end = self.form.next();
        self.form.groups.push(start..end);
    }

    /// One of several ways, below each other, with an example of what each one does.
    pub fn f_radios(&mut self, options: &[(&str, &str)], at: Option<usize>, f: impl Fn(&mut App, usize) + 'static) {
        let f = Rc::new(f);
        let start = self.form.next();
        for (i, (label, like)) in options.iter().enumerate() {
            let r = self.form.take(30.0);
            let g = f.clone();
            let id = self.on(move |app| g(app, i));
            let on = at == Some(i);
            let ui = &mut self.ui;
            ui.hit(id, r);
            ui.describe(id, |n| {
                n.name = (*label).into();
                n.help = (*like).into();
                n.role = access::Role::Radio;
                n.selected = Some(on);
            });
            let b = r.inset(-6.0, 0.0);
            if on {
                let c = ui.t.select;
                ui.c.round(b, 7.0, c);
            } else {
                ui.wash(id, b, 7.0);
            }
            if on || at.is_none() && i == 0 || ui.focus == id {
                ui.focus_ring(id, b.inset(2.0, 2.0), 6.0);
            }
            let (c1, c3, accent) = (ui.t.text, ui.t.text3, ui.t.accent);
            let dot = Rect::new(r.x + 1.0, r.y, 16.0, r.h).center(16.0, 16.0);
            if on {
                ui.c.round(dot, 8.0, accent);
                ui.c.round(dot.inset(5.0, 5.0), 3.0, accent.ink());
            } else {
                ui.c.stroke(dot, 8.0, c3);
            }
            let t = Rect::new(r.x + 27.0, r.y, r.w - 27.0, r.h);
            let w = ui.text(label, t, c1);
            let (left, style) = (t.w - w - 14.0, ui.f.small);
            if ui.c.measure(like, style) <= left {
                ui.c.text(like, t, style, Align::Right, c3);
            }
        }
        let end = self.form.next();
        self.form.groups.push(start..end);
    }

    /// One of many short names, on as many lines as they need.
    pub fn f_chips(&mut self, options: &[&str], at: Option<usize>, f: impl Fn(&mut App, usize) + 'static) {
        if self.f_skip(options) {
            return;
        }
        let f = Rc::new(f);
        let start = self.form.next();
        let inset = if self.form.cards { 16.0 } else { 0.0 };
        let (left, right) = (self.form.at.x + inset, self.form.at.right() - inset);
        let style = self.ui.f.body;
        let (mut x, mut y) = (left, self.form.at.y);
        for (i, o) in options.iter().enumerate() {
            let w = self.ui.c.measure(o, style) + 24.0;
            if x + w > right && x > left {
                (x, y) = (left, y + CHIP + 8.0);
            }
            let r = Rect::new(x, y, w.min(right - left), CHIP);
            x += w + 8.0;
            let g = f.clone();
            let id = self.on(move |app| g(app, i));
            let on = at == Some(i);
            let ui = &mut self.ui;
            ui.hit(id, r);
            ui.describe(id, |n| { n.name = (*o).into(); n.role = access::Role::Radio; n.selected = Some(on); });
            let glow = ui.glow(id);
            let (fill, edge, ink) = if on { (ui.t.accent, Color::CLEAR, ui.t.on_accent) } else { (ui.t.field.mix(ui.t.hover, glow), ui.t.border, ui.t.text2.mix(ui.t.text, glow)) };
            ui.c.round(r, 8.0, fill);
            if !on {
                ui.c.stroke(r, 8.0, edge);
            }
            // Tab stops once for all of them, and the arrow keys do the rest.
            if on || at.is_none() && i == 0 || ui.focus == id {
                ui.focus_ring_apart(id, r, 8.0);
            }
            ui.c.text(o, r, style, Align::Center, ink);
        }
        let end = self.form.next();
        self.form.groups.push(start..end);
        self.form.at.y = y + CHIP + 8.0;
    }

    /// A value that is chosen from a menu.
    pub fn f_pick(&mut self, label: &str, note: &str, value: &str, items: impl Fn(&App) -> Vec<Item> + 'static) {
        if self.f_skip(&[label, note, value]) {
            return;
        }
        let style = self.ui.f.body;
        let most = self.f_width() * if label.is_empty() { 1.0 } else { 0.62 };
        let w = (self.ui.c.measure(value, style) + 46.0).clamp(120.0, most.max(120.0));
        let mut r = self.f_row_beside(note, w + 12.0);
        let b = if label.is_empty() { Rect::new(r.x, r.cy() - 16.0, r.w, 32.0) } else { r.cut_right(w).center(w, 32.0) };
        r.cut_right(12.0);
        if !label.is_empty() {
            self.f_label(label, note, r);
        }
        let id = Wid::Act(self.form.next());
        self.pick_in(b, value, items);
        if !label.is_empty() { self.ui.describe(id, |n| n.name = label.into()); }
    }
    pub fn pick_in(&mut self, b: Rect, value: &str, items: impl Fn(&App) -> Vec<Item> + 'static) {
        self.pick_with(b, value, None, false, items);
    }
    /// The same with the icon of a program. A quiet value is one that nobody chose.
    pub fn pick_with(&mut self, b: Rect, value: &str, program: Option<PathBuf>, quiet: bool, items: impl Fn(&App) -> Vec<Item> + 'static) {
        let id = self.on_drop_down(b, items);
        self.ui.describe(id, |n| { n.name = value.into(); n.value = value.into(); n.expanded = Some(false); });
        self.ui.field_box(b, false);
        self.ui.hit(id, b);
        self.ui.wash(id, b, 8.0);
        self.ui.focus_ring(id, b, 8.0);
        let (ink, c3) = (if quiet { self.ui.t.text2 } else { self.ui.t.text }, self.ui.t.text3);
        let mut t = b.inset(12.0, 0.0);
        let arrow = t.cut_right(10.0);
        t.cut_right(8.0);
        self.ui.c.icon(glyph::DOWN, arrow, 8.0, c3);
        if let Some(p) = program {
            let App { ui, thumbs, .. } = self;
            let scale = ui.c.scale;
            let at = Rect::new(t.x - 2.0, t.y, 16.0, t.h);
            match thumbs.of(&p, 0, Want::Icon, 16.0 * scale, ui.now) {
                Some((art, v)) => {
                    let (w, h) = art.img.fit(16.0 * scale, 16.0 * scale);
                    ui.moving |= v < 1.0;
                    ui.c.image(&art.img, at.center(w.round() / scale, h.round() / scale), 0.0, v);
                }
                None => ui.c.icon(glyph::APPS, at, 12.0, c3),
            }
            t.cut_left(21.0);
        }
        self.ui.text(value, t, ink);
    }

    pub fn f_slider(&mut self, label: &str, note: &str, value: &str, v: f32, f: impl Fn(&mut App, f32) + 'static) {
        if self.f_skip(&[label, note]) {
            return;
        }
        let w = (self.f_width() * 0.5).clamp(120.0, 260.0);
        let mut r = self.f_row_beside(note, w + 12.0);
        let b = r.cut_right(w);
        r.cut_right(12.0);
        self.f_label(label, note, r);
        let mut b = b;
        let t = b.cut_right(48.0);
        let (small, c2) = (self.ui.f.small, self.ui.t.text2);
        self.ui.c.text(value, t, small, Align::Right, c2);
        let b = b.center(b.w, 24.0);
        let id = self.on_slide(b, (v, 0.0), false, move |app, x, _| f(app, x));
        self.ui.focus_ring(id, b, 8.0);
        super::chrome::draw_slider(&mut self.ui, id, b, v);
        self.ui.describe(id, |n| { n.name = label.into(); n.role = access::Role::Slider; n.value = (v * 100.0).to_string(); n.help = value.into(); });
    }
    fn on_slide(&mut self, r: Rect, at: (f32, f32), pad: bool, f: impl Fn(&mut App, f32, f32) + 'static) -> Wid {
        let id = Wid::Slide(self.form.base + self.form.slides.len() as u16);
        self.form.slides.push(Slide { r, at, pad, f: Rc::new(f) });
        id
    }
    /// An area to drag in, in both directions. The caller draws what it shows.
    pub fn pad_in(&mut self, r: Rect, at: (f32, f32), f: impl Fn(&mut App, f32, f32) + 'static) -> Wid {
        let id = self.on_slide(r, at, true, f);
        self.ui.hit(id, r);
        self.ui.focus_ring(id, r, 8.0);
        id
    }

    /// Colours to choose from, as dots at the end of a row.
    pub fn f_colors(&mut self, label: &str, note: &str, colors: &[Color], at: Option<usize>, f: impl Fn(&mut App, usize) + 'static) {
        if self.f_skip(&[label, note]) {
            return;
        }
        let f = Rc::new(f);
        let mut r = self.f_row(ROW);
        const D: f32 = 29.0;
        let mut b = r.cut_right((colors.len() as f32 * D).min(r.w));
        r.cut_right(12.0);
        self.f_label(label, note, r);
        let start = self.form.next();
        for (i, &c) in colors.iter().enumerate() {
            let g = f.clone();
            let id = self.on(move |app| g(app, i));
            let dot = b.cut_left(D).center(20.0, 20.0);
            let ui = &mut self.ui;
            ui.hit(id, dot.inset(-4.0, -4.0));
            let on = at == Some(i);
            ui.describe(id, |n| {
                n.name = if c == Color::CLEAR { "Choose a colour".into() } else { format!("{label} {}", c.to_hex()) };
                n.role = access::Role::Radio;
                n.selected = Some(on);
            });
            let glow = ui.glow(id);
            if on || glow > 0.01 {
                let ring = if on { ui.t.text } else { ui.t.text3.a(glow) };
                ui.c.stroke_w(dot.inset(-3.0, -3.0), 13.0, 1.5, gfx::Corners::ALL, ring);
            }
            if c == Color::CLEAR {
                // Not a colour yet, but a way to choose one.
                let (edge, ink) = (ui.t.text3, ui.t.text2);
                ui.c.stroke(dot, 10.0, edge);
                ui.c.icon(glyph::ADD, dot, 9.0, ink);
            } else {
                ui.c.round(dot, 10.0, c);
            }
            if on || at.is_none() && i == 0 || ui.focus == id {
                ui.focus_ring(id, dot.inset(-1.0, -1.0), 11.0);
            }
        }
        let end = self.form.next();
        self.form.groups.push(start..end);
    }

    /// A list that is put in order by dragging its rows, or with Alt and the arrow keys.
    pub fn f_order(&mut self, rows: &[(String, char, End)], moved: impl Fn(&mut App, usize, usize) + 'static, turned: impl Fn(&mut App, usize) + 'static) {
        let rows: Vec<Line> = rows.iter().map(|(t, ch, end)| Line { title: t.clone(), note: String::new(), glyph: *ch, end: *end }).collect();
        self.f_list(&rows, moved, turned, None);
    }
    /// The same with a line about each row, and rows that open with a click or Enter.
    pub fn f_list(&mut self, rows: &[Line], moved: impl Fn(&mut App, usize, usize) + 'static, turned: impl Fn(&mut App, usize) + 'static, opened: Option<Opened>) {
        let turned = Rc::new(turned);
        let (n, list) = (rows.len(), self.form.orders.len());
        let area = self.form.take(n as f32 * STEP);
        let first = self.form.next();
        let side = if self.form.cards { 6.0 } else { 0.0 };
        let opens = opened.is_some();
        self.form.orders.push(Order { y: area.y, n, first, moved: Rc::new(moved), opened });
        for i in 0..n {
            let g = turned.clone();
            self.on(move |app| g(app, i));
        }
        let held = match self.grab {
            Grab::Order { list: l, row, moved: true, .. } if l as usize == list => Some(row),
            _ => None,
        };
        // The one being moved goes on top of the others.
        for i in (0..n).filter(|&i| held != Some(i)).chain(held.filter(|&h| h < n)) {
            let Line { title, note, glyph: ch, end: on } = &rows[i];
            let id = Wid::Act(first + i as u16);
            let ui = &mut self.ui;
            let home = i as f32 * STEP;
            let key = hash_of(&("order", list, title.as_str()));
            let lifted = held == Some(i);
            let dy = match ui.mouse {
                Some(m) if lifted => {
                    let to = (m.1 - area.y - STEP * 0.5).clamp(0.0, (n - 1) as f32 * STEP);
                    ui.ease(key, to, to, 0.001)
                }
                _ => ui.ease(key, home, home, 0.05),
            };
            let b = Rect::new(area.x, area.y + dy, area.w, STEP);
            let grip = Wid::Grip(list as u16, i as u16);
            ui.hit_with(grip, b, if opens && !lifted { Cursor::Arrow } else { Cursor::SizeV }, None);
            if lifted {
                let (fill, edge, shadow) = (ui.t.raised, ui.t.border, ui.t.shadow);
                let card = b.inset(side, 2.0);
                ui.c.shadow(card, 8.0, 14.0, 4.0, shadow);
                ui.c.round(card, 8.0, fill);
                ui.c.stroke(card, 8.0, edge);
            } else {
                ui.wash(grip, b.inset(side, 2.0), 7.0);
            }
            let mut r = b.inset(side + 10.0, 0.0);
            let g = ui.glow(grip);
            let dots = ui.t.text3.a(0.45 + 0.55 * g);
            let at = r.cut_left(12.0);
            for (dx, dy) in [(0.0, -5.0), (0.0, 0.0), (0.0, 5.0), (5.0, -5.0), (5.0, 0.0), (5.0, 5.0)] {
                ui.c.round(Rect::new(at.x + dx, at.cy() + dy - 1.0, 2.0, 2.0), 1.0, dots);
            }
            let off = *on == End::Switch(false);
            let (c1, c2, c3) = (ui.t.text, ui.t.text2, ui.t.text3);
            let icon = r.cut_left(24.0);
            ui.c.icon(*ch, icon, 14.0, if off { c3 } else { c2 });
            r.cut_left(8.0);
            match on {
                End::Switch(on) => {
                    ui.hit(id, Rect::new(b.right() - 70.0, b.y, 64.0, b.h));
                    ui.switch(id, r, *on);
                    ui.describe(id, |n| n.name = title.clone());
                }
                End::Nothing => ui.focus_ring(id, b.inset(side, 2.0), 7.0),
                End::Remove => {
                    let x = Rect::new(r.right() - 28.0, r.cy() - 14.0, 28.0, 28.0);
                    ui.icon_button(id, x, glyph::CLOSE, 9.0, "Remove", true, false);
                    ui.focus_ring(id, x, 7.0);
                }
            }
            r.cut_right(46.0);
            let c = if off { c3 } else { c1 };
            if opens {
                let pen = r.cut_right(18.0);
                ui.c.icon(glyph::EDIT, pen, 12.0, c3.a(0.5 + 0.5 * g));
                r.cut_right(6.0);
            }
            if note.is_empty() {
                ui.text(title, r, c);
            } else {
                ui.text(title, Rect::new(r.x, r.cy() - 17.0, r.w, 18.0), c);
                ui.small(note, Rect::new(r.x, r.cy() + 1.0, r.w, 16.0), c3);
            }
        }
    }

    /// The row a control belongs to, in a list that can be put in order.
    fn order_of(&self, id: Wid) -> Option<(usize, usize)> {
        let Wid::Act(i) = id else { return None };
        self.form.orders.iter().enumerate().find(|(_, o)| (o.first..o.first + o.n as u16).contains(&i)).map(|(l, o)| (l, (i - o.first) as usize))
    }
    fn move_row(&mut self, list: usize, from: usize, to: usize) {
        if let Some(f) = self.form.orders.get(list).map(|o| o.moved.clone()) {
            f(self, from, to);
        }
    }
    /// A row was pressed with the mouse.
    pub fn grip(&mut self, list: u16, row: u16, y: f32) {
        if let Some(o) = self.form.orders.get(list as usize) {
            self.focus = Focus::Form;
            self.ui.focus = Wid::Act(o.first + row);
            self.grab = Grab::Order { list, row: row as usize, at: y, moved: false };
        }
    }
    /// It was let go in the same place.
    pub fn open_row(&mut self, list: u16, row: usize) {
        if let Some(f) = self.form.orders.get(list as usize).and_then(|o| o.opened.clone()) {
            f(self, row);
        }
    }
    /// Follows the mouse with a row. The others make room right away.
    pub fn drag_row(&mut self, list: u16, row: usize, at: f32, y: f32) {
        let Some(o) = self.form.orders.get(list as usize) else { return };
        self.grab = Grab::Order { list, row, at, moved: true };
        let to = ((y - o.y) / STEP).floor().clamp(0.0, (o.n.max(1) - 1) as f32) as usize;
        if to != row {
            self.ui.focus = Wid::Act(o.first + to as u16);
            self.move_row(list as usize, row, to);
            self.grab = Grab::Order { list, row: to, at, moved: true };
        }
    }

    /// A row with a button at its end.
    pub fn f_button(&mut self, label: &str, note: &str, button: &str, kind: Button, f: impl Fn(&mut App) + 'static) {
        if self.f_skip(&[label, note, button]) {
            return;
        }
        let w = self.ui.button_width(button, false);
        let mut r = self.f_row_beside(note, w + 12.0);
        let b = r.cut_right(w).center(w, 32.0);
        r.cut_right(12.0);
        self.f_label(label, note, r);
        let id = self.on(f);
        self.ui.button(id, b, button, None, kind, true);
        self.ui.describe(id, |n| n.help = label.into());
    }

    /// A box to tick, for a detail that doesn't need a row of its own.
    pub fn f_check(&mut self, label: &str, on: bool, f: impl Fn(&mut App) + 'static) {
        let r = self.f_row(32.0);
        let id = self.on(f);
        self.form.checks.push(id);
        self.ui.describe(id, |n| { n.name = label.into(); n.checked = Some(on); n.role = access::Role::Check; });
        self.ui.hit(id, r);
        let c = self.ui.t.accent;
        let mark = Rect::new(r.x, r.y, 18.0, r.h);
        self.ui.check(mark, on, c);
        self.ui.focus_ring(id, mark.center(16.0, 16.0), 4.0);
        let ink = self.ui.t.text;
        self.ui.text(label, Rect::new(r.x + 28.0, r.y, r.w - 28.0, r.h), ink);
    }

    /// Two columns of text, such as a fact and what it is about.
    pub fn f_fact(&mut self, name: &str, value: &str, tint: Option<Color>) {
        if self.f_skip(&[name]) {
            return;
        }
        let r = self.f_row(if self.form.cards { 28.0 } else { 24.0 });
        let (c1, c3) = (self.ui.t.text, self.ui.t.text3);
        self.ui.small(name, Rect::new(r.x, r.y, 120.0, r.h), c3);
        self.ui.text(value, Rect::new(r.x + 124.0, r.y, r.w - 124.0, r.h), tint.unwrap_or(c1));
    }

    /// A line of buttons.
    pub fn f_buttons(&mut self, list: Vec<(&str, Option<char>, Button, Do)>) {
        if self.f_skip(&list.iter().map(|b| b.0).collect::<Vec<_>>()) {
            return;
        }
        let r = self.f_row(ROW);
        let mut x = r.x;
        for (label, icon, kind, run) in list {
            let w = self.ui.button_width(label, icon.is_some());
            let id = self.on_do(run);
            self.ui.button(id, Rect::new(x, r.cy() - 16.0, w, 32.0), label, icon, kind, true);
            x += w + 8.0;
        }
    }

    /// One of several ways to go on, as a row with a symbol, a title and what it would do.
    pub fn f_option(&mut self, ch: char, title: &str, note: &str, danger: bool, f: impl Fn(&mut App) + 'static) -> Wid {
        let r = self.form.take(54.0);
        self.f_gap(6.0);
        let id = self.on(f);
        let ui = &mut self.ui;
        ui.hit(id, r);
        ui.describe(id, |n| { n.name = title.into(); n.help = note.into(); });
        let (fill, edge) = (ui.t.field, ui.t.border);
        ui.c.round(r, 9.0, fill);
        ui.wash(id, r, 9.0);
        ui.c.stroke(r, 9.0, edge);
        ui.focus_ring(id, r, 9.0);
        let (c1, c3, mark) = (if danger { ui.t.bad } else { ui.t.text }, ui.t.text3, if danger { ui.t.bad } else { ui.t.link });
        ui.c.icon(ch, Rect::new(r.x + 12.0, r.y, 20.0, r.h), 15.0, mark);
        let t = Rect::new(r.x + 44.0, r.y + 9.0, r.w - 56.0, 18.0);
        ui.text(title, t, c1);
        ui.small(note, t.offset(0.0, 19.0), c3);
        id
    }

    /// A link that opens a page in the browser or does something small.
    pub fn f_link(&mut self, label: &str, f: impl Fn(&mut App) + 'static) {
        let r = self.f_row(28.0);
        let style = self.ui.f.body;
        let w = self.ui.c.measure(label, style);
        let b = Rect::new(r.x, r.y, w, r.h);
        let id = self.on(f);
        self.ui.hit_with(id, b, Cursor::Hand, None);
        self.ui.describe(id, |n| { n.name = label.into(); n.role = access::Role::Link; });
        self.ui.focus_ring(id, b, 4.0);
        let g = self.ui.glow(id);
        let c = self.ui.t.link.mix(self.ui.t.text, g * 0.5);
        self.ui.c.text(label, b, style, Align::Left, c);
        self.ui.c.fill(Rect::new(b.x, b.cy() + 8.0, w, 1.0), c.a(0.35 + 0.4 * g));
    }

    // Input

    /// Runs what a control does.
    pub fn form_click(&mut self, id: Wid) {
        if let Wid::Act(i) = id {
            if let Some(f) = self.form.acts.get(i.wrapping_sub(self.form.base) as usize).cloned() {
                f(self);
            }
        }
    }

    /// Does what a row of the long list does.
    pub fn form_line(&mut self, i: u32, p: Press) {
        if let Some((_, f)) = self.form.lines.clone() {
            f(self, i, p);
        }
    }

    /// Options beside a long list. They stay where they are while the list goes by, and in a low
    /// window they scroll as far as they have to. Takes and returns how high they came out.
    pub fn pinned(&mut self, whole: Rect, w: f32, h: f32, draw: impl FnOnce(&mut App)) -> f32 {
        let Some(area) = self.dialog_scroll().map(|d| d.1) else { return h };
        let from = area.y - (h - area.h).max(0.0).min(area.y - whole.y);
        self.form.at = Rect::new(whole.x, from, w, 0.0);
        draw(self);
        let h = self.form.at.y - from;
        if self.reveal_stop {
            if let Some(f) = self.ui.focus_rect.filter(|f| f.x < whole.x + w && f.y > whole.y - 1.0) {
                self.reveal_stop = false;
                let (y, more, hidden) = (f.y - from, (h - area.h).max(0.0), area.y - from);
                if y - 14.0 < hidden || y + f.h + 14.0 > hidden + area.h {
                    if let Some((scroll, _)) = self.dialog_scroll() {
                        scroll.to = if y - 14.0 < hidden { (y - 14.0).max(0.0) } else { (y + f.h + 14.0 - area.h).min(more) };
                    }
                }
            }
        }
        h
    }

    /// Follows the mouse on a slider.
    pub fn slide_to(&mut self, i: u16, x: f32, y: f32) {
        let Some(s) = self.form.slides.get(i.wrapping_sub(self.form.base) as usize).cloned() else { return };
        let part = |v: f32, from: f32, len: f32| ((v - from) / len.max(1.0)).clamp(0.0, 1.0);
        let (x, y) = if s.pad { (part(x, s.r.x, s.r.w), part(y, s.r.y, s.r.h)) } else { (super::chrome::slider_at(s.r, x), 0.0) };
        (s.f)(self, x, y);
    }

    /// The menu of a control, if it has one.
    pub fn form_menu(&mut self, id: Wid) {
        let Wid::Act(i) = id else { return };
        if let Some(f) = self.form.menus.iter().find(|m| m.0 == i).map(|m| m.1.clone()) {
            let items = f(self);
            self.menu_at_mouse(items);
        }
    }

    pub fn field_edited(&mut self, name: &'static str) {
        if let Some(f) = self.form.edits.iter().find(|e| e.0 == name).map(|e| e.1.clone()) {
            f(self);
        }
    }

    /// Puts the keyboard in a field, with its text selected.
    pub fn focus_field(&mut self, name: &'static str) {
        self.focus = Focus::Form;
        self.ui.focus = Wid::Field(name);
        let now = self.ui.now;
        let f = self.form.fields.entry(name).or_default();
        // Nobody wants to replace a whole note with the first letter.
        if f.lines.is_none() {
            f.select_all();
        }
        f.touched = now;
    }

    /// The focus has moved to another control.
    fn stepped(&mut self) {
        self.focus = Focus::Form;
        if let Wid::Field(name) = self.ui.focus {
            self.focus_field(name);
        }
        self.show_stop();
    }

    /// Keys for the control that has the focus. Returns whether one took the key.
    pub fn form_key(&mut self, k: Key) -> bool {
        // What had it can be gone by now, such as a row that was just removed.
        if matches!(self.ui.focus, Wid::Act(i) if i.wrapping_sub(self.form.base) as usize >= self.form.acts.len()) {
            self.ui.focus = Wid::None;
        }
        let id = self.ui.focus;
        if k.code == 0x09 && !k.ctrl && !k.alt {
            let inside = matches!(id, Wid::Line(_));
            self.ui.step_focus(k.shift);
            // Tab passes a list in one go, and the arrow keys move inside of it.
            for _ in 0..self.ui.stops.len() {
                if inside && matches!(self.ui.focus, Wid::Line(_)) {
                    self.ui.step_focus(k.shift);
                }
            }
            self.stepped();
            return true;
        }
        let mine = self.in_form();
        if let (0x26 | 0x28, true, false, Some((list, row))) = (k.code, k.alt && mine, k.ctrl, self.order_of(id)) {
            let o = &self.form.orders[list];
            let to = if k.code == 0x26 { row.checked_sub(1) } else { Some(row + 1).filter(|&t| t < o.n) };
            if let Some(to) = to {
                self.ui.focus = Wid::Act(o.first + to as u16);
                self.ui.show_focus = true;
                self.move_row(list, row, to);
                self.show_stop();
            }
            return true;
        }
        let page = self.dialogs.is_empty() && self.here().place.is_page();
        if k.ctrl || k.alt || !(mine || page && self.focus == Focus::Files) {
            return false;
        }
        let sideways = matches!(k.code, 0x25 | 0x27);
        if let (Wid::Act(_), 0x0d, true, Some((list, row))) = (id, k.code, mine, self.order_of(id)) {
            if self.form.orders[list].opened.is_some() {
                self.open_row(list as u16, row);
                return true;
            }
        }
        match (id, k.code) {
            (Wid::Line(i), 0x0d) => self.form_line(i, Press::Open),
            (Wid::Line(i), 0x20) => self.form_line(i, Press::Tick),
            (Wid::Line(i), 0x25 | 0x27) => self.form_line(i, Press::Fold(k.code == 0x25)),
            (Wid::Line(i), 0x21..=0x28) => {
                let last = self.form.lines.as_ref().map_or(0, |l| l.0).max(1) - 1;
                let to = match k.code {
                    0x21 => i.saturating_sub(10),
                    0x22 => (i + 10).min(last),
                    0x23 => last,
                    0x24 => 0,
                    0x26 if i > 0 => i - 1,
                    0x28 if i < last => i + 1,
                    _ => {
                        self.ui.step_focus(k.code == 0x26);
                        self.stepped();
                        return true;
                    }
                };
                self.ui.show_focus = true;
                self.ui.focus = Wid::Line(to);
                self.stepped();
            }
            (Wid::Field(_), 0x0d) if mine => return false,
            (Wid::Act(i), 0x0d) if mine && (self.form.checks.contains(&id) || self.takes_enter() && self.form.groups.iter().any(|g| g.contains(&i))) => return false,
            (Wid::Act(_), 0x0d | 0x20) if mine => self.form_click(id),
            (Wid::Act(i), 0x26 | 0x28) if self.form.pages.contains(&i) => {
                let g = self.form.pages.clone();
                let to = if k.code == 0x26 { i.max(g.start + 1) - 1 } else { (i + 1).min(g.end - 1) };
                self.ui.show_focus = true;
                if to != i {
                    self.ui.focus = Wid::Act(to);
                    self.form_click(Wid::Act(to));
                }
            }
            (Wid::Act(i), 0x25..=0x28) if (sideways || !page) && self.form.groups.iter().any(|g| g.contains(&i)) => {
                let Some(g) = self.form.groups.iter().find(|g| g.contains(&i)).cloned() else { return false };
                let to = if matches!(k.code, 0x25 | 0x26) { i.max(g.start + 1) - 1 } else { (i + 1).min(g.end - 1) };
                if to != i {
                    self.ui.focus = Wid::Act(to);
                    self.form_click(Wid::Act(to));
                }
            }
            (Wid::Slide(i), 0x25..=0x28) if self.form.slides.get(i.wrapping_sub(self.form.base) as usize).is_some_and(|s| s.pad || sideways || !page) => {
                let s = self.form.slides[(i - self.form.base) as usize].clone();
                let (dx, dy) = match k.code {
                    0x25 => (-0.05, 0.0),
                    0x27 => (0.05, 0.0),
                    0x26 if s.pad => (0.0, -0.05),
                    0x28 if s.pad => (0.0, 0.05),
                    0x26 => (0.05, 0.0),
                    _ => (-0.05, 0.0),
                };
                (s.f)(self, (s.at.0 + dx).clamp(0.0, 1.0), (s.at.1 + dy).clamp(0.0, 1.0));
            }
            (_, 0x25..=0x28) if page => {
                if self.ui.move_focus(k.code) {
                    self.stepped();
                } else if !sideways {
                    let d = if k.code == 0x26 { -120.0 } else { 120.0 };
                    self.here_mut().scroll.by(d);
                }
            }
            (_, 0x21..=0x24) if page => {
                let s = &mut self.here_mut().scroll;
                match k.code {
                    0x21 => s.by(-s.view * 0.9),
                    0x22 => s.by(s.view * 0.9),
                    0x23 => s.by(1e9),
                    _ => s.by(-1e9),
                }
            }
            // Rows below each other, such as the options of a question.
            (Wid::Act(_), 0x26 | 0x28) => {
                self.ui.step_focus(k.code == 0x26);
                self.stepped();
            }
            _ => return false,
        }
        true
    }
}
