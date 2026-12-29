//! Dialogs. Each one is a closure that draws its rows and another for its main button. Whatever it
//! needs to remember lives in the closures, so a new dialog is one function and nothing else.

use std::rc::Rc;

use gfx::{hash_of, Align, Rect};

use super::form::Form;
use super::menu::Do;
use super::{Act, App, Focus};
use crate::cmd::Key;
use crate::ui::area::Writes;
use crate::ui::wid::Bar;
use crate::ui::{glyph, Button, Scroll, Ui, Wid};

pub struct Dialog {
    pub title: String,
    pub glyph: char,
    pub w: f32,
    body: Do,
    pub footer: Option<Rc<dyn Fn(&mut App, Rect)>>,
    ok: String,
    pub danger: bool,
    /// Whether the main button can be pressed.
    ready: Rc<dyn Fn(&App) -> bool>,
    run: Do,
    /// What the other button says, and what happens when the dialog is dismissed.
    pub cancel: String,
    pub dismissed: Option<Do>,
    /// A third way out, on the left.
    pub other: Option<(String, Do)>,
    /// Closes when something outside is clicked. Off once there is something to lose.
    pub light: bool,
    /// The field that starts with the keyboard, or the number of the control that does.
    pub first: Option<&'static str>,
    start: Option<u16>,
    pub form: Form,
    /// How high the body came out the last time.
    h: f32,
    scroll: Scroll,
    /// The part of the window that scrolls.
    area: Rect,
    born: f64,
}

fn sure(title: &str, text: &str, ok: &str, run: impl Fn(&mut App) + 'static) -> Dialog {
    let text = text.to_string();
    Dialog::new(title, glyph::WARNING, move |app| {
        app.f_note(&text);
        app.f_gap(4.0);
    })
    .ok(ok, run)
    .danger()
}

/// Numbers of controls in dialogs start here, so they can't be mixed up with those of a page.
const BASE: u16 = 10_000;

impl Dialog {
    pub fn new(title: impl Into<String>, glyph: char, body: impl Fn(&mut App) + 'static) -> Self {
        Self {
            title: title.into(),
            glyph,
            w: 440.0,
            body: Rc::new(body),
            footer: None,
            ok: String::new(),
            danger: false,
            ready: Rc::new(|_| true),
            run: Rc::new(|_| {}),
            cancel: "Cancel".into(),
            dismissed: None,
            other: None,
            light: true,
            first: None,
            start: None,
            form: Form::default(),
            h: 0.0,
            scroll: Scroll::default(),
            area: Rect::default(),
            born: 0.0,
        }
    }
    /// The main button. The dialog is closed before `run`, so it can open another one.
    pub fn ok(mut self, label: impl Into<String>, run: impl Fn(&mut App) + 'static) -> Self {
        self.ok = label.into();
        self.run = Rc::new(run);
        self
    }
    pub fn ready(mut self, f: impl Fn(&App) -> bool + 'static) -> Self {
        self.ready = Rc::new(f);
        self
    }
    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }
    pub fn wide(mut self, w: f32) -> Self {
        self.w = w;
        self
    }
    /// A field with its text at the start. The first one gets the keyboard.
    pub fn field(mut self, name: &'static str, text: &str) -> Self {
        self.form.set(name, text);
        self.first = self.first.or(Some(name));
        self.light = false;
        self
    }
    /// A field for text with several lines.
    pub fn area(self, name: &'static str, text: &str, writes: Writes) -> Self {
        let mut d = self.field(name, text);
        if let Some(f) = d.form.fields.get_mut(name) {
            f.with_lines(writes, None);
        }
        d
    }
    /// A field that shows dots.
    pub fn secret(self, name: &'static str) -> Self {
        let mut d = self.field(name, "");
        if let Some(f) = d.form.fields.get_mut(name) {
            f.secret = true;
        }
        d
    }
    /// The control the keyboard starts on, by its number. Otherwise that is the first field, or the
    /// main button.
    pub fn start(mut self, n: u16) -> Self {
        (self.start, self.first) = (Some(n), None);
        self
    }
    pub fn dismissed(mut self, f: impl Fn(&mut App) + 'static) -> Self {
        self.dismissed = Some(Rc::new(f));
        self
    }
    pub fn other(mut self, label: impl Into<String>, f: impl Fn(&mut App) + 'static) -> Self {
        self.other = Some((label.into(), Rc::new(f)));
        self
    }
    #[cfg(test)]
    pub fn is_ready(&self, app: &App) -> bool {
        (self.ready)(app)
    }
    pub fn cancel_says(mut self, s: &str) -> Self {
        self.cancel = s.into();
        self
    }
}

impl App {
    pub fn open_dialog(&mut self, mut d: Dialog) {
        self.menu = None;
        // The window may be out of sight while it finishes something.
        if self.close_when_done {
            self.acts.push(Act::Show);
        }
        d.born = self.ui.now;
        d.form.base = BASE;
        // `form` belongs to whatever is on top. The one below waits until this dialog is gone.
        let old = std::mem::replace(&mut self.form, std::mem::take(&mut d.form));
        match self.dialogs.last_mut() {
            Some(below) => below.form = old,
            None => self.page_form = old,
        }
        self.dialogs.push(d);
        self.settle_dialog();
    }

    /// Takes the dialog on top away, together with what was typed in it.
    fn pop_dialog(&mut self) -> Option<(Dialog, Form)> {
        let d = self.dialogs.pop()?;
        let below = std::mem::take(match self.dialogs.last_mut() {
            Some(b) => &mut b.form,
            None => &mut self.page_form,
        });
        let form = std::mem::replace(&mut self.form, below);
        self.settle_dialog();
        Some((d, form))
    }

    fn next_dialog(&mut self) {
        if self.dialogs.is_empty() && !self.queued.is_empty() {
            let next = self.queued.remove(0);
            self.open_dialog(next);
        }
    }

    /// Opens a dialog once the one that is open now has been closed.
    pub fn queue_dialog(&mut self, d: Dialog) {
        if self.dialogs.is_empty() {
            self.open_dialog(d);
        } else {
            self.queued.push(d);
        }
    }

    /// Gives the keyboard to the dialog on top.
    fn settle_dialog(&mut self) {
        let Some(d) = self.dialogs.last() else {
            self.focus = Focus::Files;
            self.ui.focus = Wid::None;
            return;
        };
        self.focus = Focus::Form;
        // This is how people without a mouse see what Enter does, and everybody else where there is no
        // main button.
        self.ui.show_focus = self.ui.by_key || d.start.is_some() && d.ok.is_empty();
        self.ui.focus = match d.start {
            Some(n) => Wid::Act(BASE + n),
            None if d.ok.is_empty() => Wid::DialogCancel,
            None => Wid::DialogOk,
        };
        if let Some(f) = d.first {
            self.focus_field(f);
        }
    }

    /// Takes the dialog away without doing anything else.
    pub fn close_dialog(&mut self) -> Option<Dialog> {
        let (d, _) = self.pop_dialog()?;
        self.next_dialog();
        Some(d)
    }

    pub fn dismiss_dialog(&mut self) {
        let Some(d) = self.dialogs.last() else { return };
        let run = d.dismissed.clone().unwrap_or_else(|| Rc::new(|_| {}));
        self.leave_with(run);
    }

    pub fn accept_dialog(&mut self) {
        let Some(d) = self.dialogs.last() else { return };
        if d.ok.is_empty() {
            return self.dismiss_dialog();
        }
        if !(d.ready.clone())(self) {
            return;
        }
        let run = d.run.clone();
        self.leave_with(run);
    }

    /// Whether there is a main button that Enter can press from anywhere.
    pub fn takes_enter(&self) -> bool {
        self.dialogs.last().is_some_and(|d| !d.ok.is_empty())
    }

    /// Closes the dialog and then does something, with its fields still readable.
    fn leave_with(&mut self, run: Do) {
        let Some((_, form)) = self.pop_dialog() else { return };
        self.form_said = form;
        run(self);
        self.form_said = Form::default();
        self.next_dialog();
    }

    /// What was typed in a field of the dialog that was just accepted, or that is open.
    pub fn said(&self, name: &str) -> String {
        self.form_said.fields.get(name).or(self.form.fields.get(name)).map(|f| f.text.clone()).unwrap_or_default()
    }

    pub fn draw_dialogs(&mut self) {
        let Some(d) = self.dialogs.last_mut() else { return };
        let (sw, sh) = self.ui.c.size();
        let ui = &mut self.ui;
        let v = ui.ease(hash_of(&("dialog", d.born.to_bits())), 0.0, 1.0, 0.045);
        let scrim = ui.t.scrim;
        ui.c.fill(Rect::new(0.0, 0.0, sw, sh), scrim.a(v));
        ui.hit(Wid::Scrim, Rect::new(0.0, 0.0, sw, sh));
        // Only what is in the dialog can be reached with Tab.
        ui.stops.clear();
        let w = d.w.min(sw - 24.0);
        const HEAD: f32 = 58.0;
        let foot = 66.0;
        let body = d.h.min(sh - 24.0 - HEAD - foot).max(0.0);
        let h = HEAD + body + foot;
        let r = Rect::new(((sw - w) * 0.5).round(), ((sh - h) * 0.45).round() + (1.0 - v) * 10.0, w, h);
        let old = ui.c.set_fade(v);
        ui.panel(r, 14.0);
        ui.hit(Wid::Solid, r);
        let (c1, link) = (ui.t.text, if d.danger { ui.t.bad } else { ui.t.link });
        ui.c.icon(d.glyph, Rect::new(r.x + 20.0, r.y + 19.0, 20.0, 24.0), 17.0, link);
        let title = ui.f.title;
        ui.c.text(&d.title, Rect::new(r.x + 50.0, r.y + 18.0, w - 72.0, 26.0), title, Align::Left, c1);

        let area = Rect::new(r.x, r.y + HEAD, w, body);
        d.area = area;
        let (full, known) = (d.h, d.h > 0.0);
        d.scroll.step(ui, full, area.h);
        let top = area.y - d.scroll.at;
        let draw = d.body.clone();
        ui.c.push_clip(area.inset(0.0, -2.0));
        self.form.clear();
        self.form.cards = false;
        self.form.at = Rect::new(r.x + 22.0, top, w - 44.0, 0.0);
        draw(self);
        self.f_end();
        let used = self.form.at.y - top;
        self.ui.c.pop_clip();
        let Some(d) = self.dialogs.last_mut() else { return };
        if (used - d.h).abs() > 0.5 {
            // Sizes are only known after drawing once, so go around again.
            d.h = used;
            self.ui.again = true;
        }
        if known && full > body + 1.0 {
            let c = self.ui.t.border;
            self.ui.c.line_h(r.x, area.bottom(), w, c);
            d.scroll.bar(&mut self.ui, Wid::Bar(Bar::Dialog), area);
        }
        d.scroll.view = area.h;
        if std::mem::take(&mut self.reveal_stop) {
            if let Some(f) = self.ui.focus_rect {
                d.scroll.reveal(f.y - top, f.h, 14.0);
            }
        }

        let ready = d.ready.clone();
        let (ok, danger, cancel, other) = (d.ok.clone(), d.danger, d.cancel.clone(), d.other.as_ref().map(|o| o.0.clone()));
        let ready = ready(self);
        let mut b = Rect::new(r.x + 22.0, r.bottom() - 50.0, w - 44.0, 34.0);
        let ui = &mut self.ui;
        let mut put = |ui: &mut Ui, id: Wid, label: &str, kind: Button, on: bool| {
            let bw = ui.button_width(label, false).max(84.0);
            let q = b.cut_right(bw);
            b.cut_right(8.0);
            ui.button(id, q, label, None, kind, on);
        };
        if !ok.is_empty() {
            put(ui, Wid::DialogOk, &ok, if danger { Button::Danger } else { Button::Main }, ready);
        }
        put(ui, Wid::DialogCancel, &cancel, Button::Plain, true);
        if let Some(label) = other {
            let bw = ui.button_width(&label, false);
            let q = b.cut_left(bw);
            ui.button(Wid::DialogOther, q, &label, None, Button::Quiet, true);
        }
        if let Some(draw) = self.dialogs.last().and_then(|d| d.footer.clone()) {
            draw(self, b);
        }
        self.ui.c.set_fade(old);
    }

    /// The third button.
    pub fn dialog_other(&mut self) {
        if let Some((_, f)) = self.dialogs.last().and_then(|d| d.other.clone()) {
            self.leave_with(f);
        }
    }

    /// Returns whether the dialog on top took the key. It doesn't take letters, which may still
    /// end up in one of its fields.
    pub fn dialog_key(&mut self, k: Key) -> bool {
        if self.form_key(k) {
            return true;
        }
        match k.code {
            0x1b => self.dismiss_dialog(),
            0x0d => match self.ui.focus {
                Wid::DialogCancel => self.dismiss_dialog(),
                Wid::DialogOther => self.dialog_other(),
                _ => self.accept_dialog(),
            },
            0x20 if self.ui.focus == Wid::DialogCancel => self.dismiss_dialog(),
            0x20 if self.ui.focus == Wid::DialogOk => self.accept_dialog(),
            // Left and right move between the buttons.
            0x25..=0x28 if matches!(self.ui.focus, Wid::DialogOk | Wid::DialogCancel) => {
                self.ui.show_focus = true;
                self.ui.focus = if self.ui.focus == Wid::DialogOk { Wid::DialogCancel } else { Wid::DialogOk };
            }
            0x21 | 0x22 => {
                if let Some(d) = self.dialogs.last_mut() {
                    let page = d.scroll.view * 0.9;
                    d.scroll.by(if k.code == 0x21 { -page } else { page });
                }
            }
            _ => return false,
        }
        true
    }

    pub fn dialog_scroll(&mut self) -> Option<(&mut Scroll, Rect)> {
        self.dialogs.last_mut().map(|d| (&mut d.scroll, d.area))
    }

    /// Keeps the focused control in view inside a dialog or page.
    pub fn show_stop(&mut self) {
        self.reveal_stop = true;
    }

    /// Asks before something that can't be taken back.
    pub fn confirm(&mut self, title: &str, text: &str, ok: &str, run: impl Fn(&mut App) + 'static) {
        self.open_dialog(sure(title, text, ok, run));
    }
    /// The same when it takes a moment to know that it has to be asked. Another question may be open
    /// by then, and the key that answers it must not end up here.
    pub fn confirm_next(&mut self, title: &str, text: &str, ok: &str, run: impl Fn(&mut App) + 'static) {
        self.queue_dialog(sure(title, text, ok, run));
    }

    /// Says something that needs more room than a notice.
    pub fn tell(&mut self, title: &str, text: &str) {
        let text = text.to_string();
        self.queue_dialog(
            Dialog::new(title, glyph::INFO, move |app| {
                app.f_note(&text);
                app.f_gap(4.0);
            })
            .cancel_says("Close"),
        );
    }

    /// Asks for one line of text.
    pub fn prompt(&mut self, title: &str, glyph: char, label: &'static str, text: &str, ok: &str, run: impl Fn(&mut App, String) + 'static) {
        let d = Dialog::new(title, glyph, move |app| app.f_field(label, "text", ""))
            .field("text", text)
            .ready(|app| !app.said("text").trim().is_empty())
            .ok(ok, move |app| {
                let s = app.said("text").trim().to_string();
                run(app, s);
            });
        self.open_dialog(d);
    }
}
