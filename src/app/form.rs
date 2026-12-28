//! Controls for dialogs and pages.
//!
//! A page describes itself from top to bottom on every frame. Each control hands over what it does
//! as a closure, so there is nothing to connect by hand and nothing to keep in step.

use std::ops::Range;
use std::rc::Rc;

use gfx::{hash_of, Align, Color, FxMap, Rect};

use super::menu::{Do, Item};
use super::{App, Focus};
use crate::cmd::Key;
use crate::ui::{glyph, Button, Cursor, Field, Wid};

type Slide = Rc<dyn Fn(&mut App, f32)>;

#[derive(Default)]
pub struct Form {
    /// Number of the first control. A page and a dialog above it must not share numbers.
    pub base: u16,
    /// What each control does, numbered as they were drawn.
    acts: Vec<Do>,
    slides: Vec<(Rect, f32, Slide)>,
    /// Controls that belong together. Arrow keys move within a group and Tab leaves it.
    groups: Vec<Range<u16>>,
    /// Text being typed, by the name of its field.
    pub fields: FxMap<&'static str, Field>,
    /// What to do after a field changed, and when Enter is pressed in it.
    edits: Vec<(&'static str, Do)>,
    enters: Vec<(&'static str, Do)>,
    /// Where the next row goes. Only its position and width count.
    pub at: Rect,
    /// Rows sit on a card, as in the settings. Dialogs are cards already.
    pub cards: bool,
    /// Where the open card starts, and which one it is.
    card: Option<f32>,
    card_at: usize,
    /// How high each card came out the last time.
    heights: Vec<f32>,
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
        self.groups.clear();
        self.edits.clear();
        self.enters.clear();
        self.card = None;
        self.card_at = 0;
    }
    /// The name of the next control.
    fn next(&self) -> u16 {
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

    pub fn f_gap(&mut self, h: f32) {
        self.form.at.y += h;
    }

    /// A quiet heading above the rows that follow, which share a card in the settings.
    pub fn f_head(&mut self, title: &str) {
        self.f_end();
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
    fn f_row(&mut self, h: f32) -> Rect {
        let first = self.form.card == Some(self.form.at.y);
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

    /// A label with a smaller explanation, cut to what the control beside it leaves.
    fn f_label(&mut self, label: &str, note: &str, r: Rect) {
        let (c1, c3) = (self.ui.t.text, self.ui.t.text3);
        if note.is_empty() {
            self.ui.text(label, r, c1);
        } else {
            let y = r.cy() - 17.0;
            self.ui.text(label, Rect::new(r.x, y, r.w, 18.0), c1);
            self.ui.small(note, Rect::new(r.x, y + 18.0, r.w, 16.0), c3);
        }
    }

    /// Running text.
    pub fn f_note(&mut self, text: &str) {
        let inset = if self.form.cards && self.form.card.is_some() { 16.0 } else { 0.0 };
        let r = self.form.at.inset(inset, 0.0);
        let (f, c) = (self.ui.f.body, self.ui.t.text2);
        let top = if inset > 0.0 { 12.0 } else { 0.0 };
        let mut used = 0.0;
        for part in text.split('\n') {
            used += self.ui.para(part, Rect::new(r.x, r.y + top + used, r.w, 0.0), f, 19.0, 12, Align::Left, c).max(if part.is_empty() { 8.0 } else { 0.0 });
        }
        self.form.at.y += used + top * 2.0;
    }

    /// A text field. In dialogs its label goes above it, in the settings beside it.
    pub fn f_field(&mut self, label: &str, name: &'static str, hint: &str) {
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
    /// What happens after each change to a field.
    pub fn on_edit(&mut self, name: &'static str, f: impl Fn(&mut App) + 'static) {
        self.form.edits.push((name, Rc::new(f)));
    }
    /// What Enter does in a field, in place of the dialog's main button.
    pub fn on_enter(&mut self, name: &'static str, f: impl Fn(&mut App) + 'static) {
        self.form.enters.push((name, Rc::new(f)));
    }

    pub fn f_switch(&mut self, label: &str, note: &str, on: bool, f: impl Fn(&mut App) + 'static) {
        let mut r = self.f_row(if note.is_empty() || self.form.cards { ROW } else { 46.0 });
        let id = self.on(f);
        self.ui.hit(id, r);
        self.ui.switch(id, r, on);
        r.cut_right(50.0);
        self.f_label(label, note, r);
    }

    /// One of a few options, shown next to each other.
    pub fn f_choice(&mut self, label: &str, note: &str, options: &[&str], at: usize, f: impl Fn(&mut App, usize) + 'static) {
        let mut r = self.f_row(ROW);
        let style = self.ui.f.body;
        let widths: Vec<f32> = options.iter().map(|o| self.ui.c.measure(o, style) + 24.0).collect();
        let w = widths.iter().sum::<f32>() + 6.0;
        let b = if label.is_empty() { Rect::new(r.x, r.cy() - 16.0, w, 32.0) } else { r.cut_right(w).center(w, 32.0) };
        r.cut_right(12.0);
        if !label.is_empty() {
            self.f_label(label, note, r);
        }
        self.segments(b, options, &widths, at, f);
    }

    fn segments(&mut self, b: Rect, options: &[&str], widths: &[f32], at: usize, f: impl Fn(&mut App, usize) + 'static) {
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

    /// One of many short names, on as many lines as they need.
    pub fn f_chips(&mut self, options: &[&str], at: Option<usize>, f: impl Fn(&mut App, usize) + 'static) {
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
            let glow = ui.glow(id);
            let (fill, edge, ink) = if on { (ui.t.accent, Color::CLEAR, ui.t.on_accent) } else { (ui.t.field.mix(ui.t.hover, glow), ui.t.border, ui.t.text2.mix(ui.t.text, glow)) };
            ui.c.round(r, 8.0, fill);
            if !on {
                ui.c.stroke(r, 8.0, edge);
            }
            // Tab stops once for all of them, and the arrow keys do the rest.
            if on || at.is_none() && i == 0 || ui.focus == id {
                ui.focus_ring(id, r, 8.0);
            }
            ui.c.text(o, r, style, Align::Center, ink);
        }
        let end = self.form.next();
        self.form.groups.push(start..end);
        self.form.at.y = y + CHIP + 8.0;
    }

    /// A value that is chosen from a menu.
    pub fn f_pick(&mut self, label: &str, note: &str, value: &str, items: impl Fn(&App) -> Vec<Item> + 'static) {
        let mut r = self.f_row(ROW);
        let style = self.ui.f.body;
        let most = r.w * if label.is_empty() { 1.0 } else { 0.62 };
        let w = (self.ui.c.measure(value, style) + 46.0).clamp(120.0, most.max(120.0));
        let b = if label.is_empty() { Rect::new(r.x, r.cy() - 16.0, r.w, 32.0) } else { r.cut_right(w).center(w, 32.0) };
        r.cut_right(12.0);
        if !label.is_empty() {
            self.f_label(label, note, r);
        }
        self.pick_in(b, value, items);
    }
    pub fn pick_in(&mut self, b: Rect, value: &str, items: impl Fn(&App) -> Vec<Item> + 'static) {
        let id = Wid::Act(self.form.next());
        self.on(move |app| {
            let list = items(app);
            app.open_menu(list, b, id);
        });
        self.ui.field_box(b, false);
        self.ui.hit(id, b);
        self.ui.wash(id, b, 8.0);
        self.ui.focus_ring(id, b, 8.0);
        let (c1, c3) = (self.ui.t.text, self.ui.t.text3);
        let mut t = b.inset(12.0, 0.0);
        let arrow = t.cut_right(10.0);
        t.cut_right(8.0);
        self.ui.c.icon(glyph::DOWN, arrow, 8.0, c3);
        self.ui.text(value, t, c1);
    }

    pub fn f_slider(&mut self, label: &str, note: &str, value: &str, v: f32, f: impl Fn(&mut App, f32) + 'static) {
        let mut r = self.f_row(ROW);
        let b = r.cut_right((r.w * 0.5).clamp(120.0, 260.0));
        r.cut_right(12.0);
        self.f_label(label, note, r);
        let mut b = b;
        let t = b.cut_right(48.0);
        let (small, c2) = (self.ui.f.small, self.ui.t.text2);
        self.ui.c.text(value, t, small, Align::Right, c2);
        let b = b.center(b.w, 24.0);
        let id = Wid::Slide(self.form.base + self.form.slides.len() as u16);
        self.form.slides.push((b, v, Rc::new(f)));
        self.ui.focus_ring(id, b, 8.0);
        super::chrome::draw_slider(&mut self.ui, id, b, v);
    }

    /// A row with a button at its end.
    pub fn f_button(&mut self, label: &str, note: &str, button: &str, kind: Button, f: impl Fn(&mut App) + 'static) {
        let mut r = self.f_row(ROW);
        let w = self.ui.button_width(button, false);
        let b = r.cut_right(w).center(w, 32.0);
        r.cut_right(12.0);
        self.f_label(label, note, r);
        let id = self.on(f);
        self.ui.button(id, b, button, None, kind, true);
    }

    /// A box to tick, for a detail that doesn't need a row of its own.
    pub fn f_check(&mut self, label: &str, on: bool, f: impl Fn(&mut App) + 'static) {
        let r = self.f_row(32.0);
        let id = self.on(f);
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
        let r = self.f_row(if self.form.cards { 28.0 } else { 24.0 });
        let (c1, c3) = (self.ui.t.text, self.ui.t.text3);
        self.ui.small(name, Rect::new(r.x, r.y, 120.0, r.h), c3);
        self.ui.text(value, Rect::new(r.x + 124.0, r.y, r.w - 124.0, r.h), tint.unwrap_or(c1));
    }

    /// A line of buttons.
    pub fn f_buttons(&mut self, list: Vec<(&str, Option<char>, Button, Do)>) {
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

    /// Follows the mouse on a slider.
    pub fn slide_to(&mut self, i: u16, x: f32) {
        if let Some((r, _, f)) = self.form.slides.get(i.wrapping_sub(self.form.base) as usize).cloned() {
            f(self, super::chrome::slider_at(r, x));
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
        f.select_all();
        f.touched = now;
    }

    /// Keys for the control that has the focus. Returns whether one took the key.
    pub fn form_key(&mut self, k: Key) -> bool {
        let id = self.ui.focus;
        if k.code == 0x09 && !k.ctrl && !k.alt {
            self.focus = Focus::Form;
            self.ui.step_focus(k.shift);
            if let Wid::Field(name) = self.ui.focus {
                self.focus_field(name);
            }
            self.show_stop();
            return true;
        }
        if k.ctrl || k.alt || !self.in_form() {
            return false;
        }
        match (id, k.code) {
            (Wid::Field(name), 0x0d) => match self.form.enters.iter().find(|e| e.0 == name).map(|e| e.1.clone()) {
                Some(f) => f(self),
                None => return false,
            },
            (Wid::Act(_), 0x0d | 0x20) => self.form_click(id),
            (Wid::Act(i), 0x25..=0x28) => {
                let back = matches!(k.code, 0x25 | 0x26);
                let Some(g) = self.form.groups.iter().find(|g| g.contains(&i)).cloned() else {
                    // Rows below each other, such as the options of a question.
                    if matches!(k.code, 0x25 | 0x27) {
                        return false;
                    }
                    self.ui.step_focus(back);
                    self.show_stop();
                    return true;
                };
                let to = if back { i.max(g.start + 1) - 1 } else { (i + 1).min(g.end - 1) };
                if to != i {
                    self.ui.focus = Wid::Act(to);
                    self.form_click(Wid::Act(to));
                }
            }
            (Wid::Slide(i), 0x25..=0x28) => {
                if let Some((_, v, f)) = self.form.slides.get(i.wrapping_sub(self.form.base) as usize).cloned() {
                    let d = if matches!(k.code, 0x25 | 0x28) { -0.05 } else { 0.05 };
                    f(self, (v + d).clamp(0.0, 1.0));
                }
            }
            _ => return false,
        }
        true
    }
}
