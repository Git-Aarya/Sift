//! The pieces every part of the window is drawn with.
//!
//! Each frame is described from scratch: code draws a widget and registers the area that reacts
//! to the mouse under a [`Wid`]. Events are then matched against the areas of the last frame.
//! There is no tree of widget objects to keep in step with the data.

pub mod area;
pub mod field;
pub mod glyph;
pub mod icons;
pub mod theme;
pub mod wid;

use gfx::{hash_of, Align, Canvas, Color, Corners, Family, FxMap, Rect, Style};

pub use field::Field;
pub use theme::Theme;
pub use wid::Wid;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Cursor {
    #[default]
    Arrow,
    Text,
    SizeH,
    SizeV,
    Hand,
}

/// An area that reacts to the mouse.
pub struct Hit {
    pub r: Rect,
    pub id: Wid,
    pub cursor: Cursor,
    pub tip: Option<Box<str>>,
}

struct Anim {
    v: f32,
    frame: u32,
}

/// Text styles. The zoom setting is part of the canvas scale, so sizes here never change.
#[derive(Clone, Copy)]
pub struct Fonts {
    pub body: Style,
    pub strong: Style,
    pub small: Style,
    pub tiny: Style,
    pub title: Style,
    pub huge: Style,
    pub mono: Style,
}

impl Fonts {
    pub fn new() -> Self {
        let s = Style::new;
        Self {
            body: s(Family::Ui, 13.0, 400),
            strong: s(Family::Ui, 13.0, 600),
            small: s(Family::Ui, 12.0, 400),
            tiny: s(Family::Ui, 11.0, 600),
            title: s(Family::Display, 17.0, 600),
            huge: s(Family::Display, 26.0, 600),
            mono: s(Family::Mono, 12.0, 400),
        }
    }
}

pub struct Ui {
    pub c: Canvas,
    pub t: Theme,
    pub f: Fonts,
    pub corner: f32,
    pub hits: Vec<Hit>,
    pub speech: Option<Box<crate::app::voice::Speech>>,
    pub mouse: Option<(f32, f32)>,
    /// What the mouse is over, and what it was over when the button went down.
    pub hot: Wid,
    pub down: Wid,
    /// The widget the keyboard acts on in dialogs and settings.
    pub focus: Wid,
    /// Where that is, for scrolling to it.
    pub focus_rect: Option<Rect>,
    /// Widgets that can take the focus, in order, and where they are.
    pub stops: Vec<(Wid, Rect)>,
    /// Set once Tab is used, so mouse users never see focus rings.
    pub show_focus: bool,
    /// Whether the last thing somebody did was to press a key.
    pub by_key: bool,
    anims: FxMap<u64, Anim>,
    frame: u32,
    /// Seconds since the last frame.
    pub dt: f32,
    /// Something is still moving, so another frame is needed.
    pub moving: bool,
    /// A size came out differently than expected, so this frame has to be described again.
    pub again: bool,
    pub animate: bool,
    /// Seconds since the app started.
    pub now: f64,
    hot_since: f64,
    tip_shown: bool,
    /// While something is dragged, tips would only cover where it could go.
    pub no_tips: bool,
    /// When to draw again even if nothing happens.
    pub wake: Option<f64>,
    pub window_active: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Main,
    Plain,
    Quiet,
    Danger,
}

const TIP_DELAY: f64 = 0.55;

impl Ui {
    pub fn new(c: Canvas, t: Theme) -> Self {
        Self {
            c,
            t,
            f: Fonts::new(),
            corner: 10.0,
            hits: Vec::new(),
            speech: None,
            mouse: None,
            hot: Wid::None,
            down: Wid::None,
            focus: Wid::None,
            focus_rect: None,
            stops: Vec::new(),
            show_focus: false,
            by_key: false,
            anims: FxMap::default(),
            frame: 0,
            dt: 0.0,
            moving: false,
            again: false,
            animate: true,
            now: 0.0,
            hot_since: 0.0,
            tip_shown: false,
            no_tips: false,
            wake: None,
            window_active: true,
        }
    }

    pub fn begin(&mut self, w: i32, h: i32, scale: f32, now: f64) {
        // After an idle stretch, animations should start gently and not jump to the end.
        self.dt = ((now - self.now) as f32).clamp(0.001, 0.034);
        self.now = now;
        self.frame = self.frame.wrapping_add(1);
        self.moving = false;
        self.again = false;
        self.wake = None;
        self.hits.clear();
        if let Some(s) = &mut self.speech { s.clear(); }
        self.stops.clear();
        self.focus_rect = None;
        self.c.begin(w, h, scale);
    }

    /// Finishes a frame. Returns true if the mouse is now over something else and the frame
    /// should be described again.
    pub fn end(&mut self) -> bool {
        self.draw_tip();
        let frame = self.frame;
        self.anims.retain(|_, a| a.frame == frame);
        let over = self.at_mouse();
        if over != self.hot {
            self.hot = over;
            self.hot_since = self.now;
            self.tip_shown = false;
            return true;
        }
        self.again
    }

    pub fn at_mouse(&self) -> Wid {
        self.mouse.map(|(x, y)| self.at(x, y)).unwrap_or(Wid::None)
    }
    pub fn at(&self, x: f32, y: f32) -> Wid {
        self.hits.iter().rev().find(|h| h.r.contains(x, y)).map(|h| h.id).unwrap_or(Wid::None)
    }
    pub fn rect_of(&self, id: Wid) -> Option<Rect> {
        self.hits.iter().rev().find(|h| h.id == id).map(|h| h.r)
    }
    pub fn cursor(&self) -> Cursor {
        let id = if self.down != Wid::None { self.down } else { self.hot };
        self.hits.iter().rev().find(|h| h.id == id).map(|h| h.cursor).unwrap_or_default()
    }

    /// Registers an area that reacts to the mouse. Later ones are on top.
    pub fn hit(&mut self, id: Wid, r: Rect) {
        self.hit_with(id, r, Cursor::Arrow, None);
    }
    pub fn hit_with(&mut self, id: Wid, r: Rect, cursor: Cursor, tip: Option<&str>) {
        // What has been scrolled out of view can't be clicked either.
        let r = r.and(&self.c.seen());
        if r.is_empty() {
            return;
        }
        self.hits.push(Hit { r, id, cursor, tip: tip.filter(|t| !t.is_empty()).map(Into::into) });
    }

    /// A value that eases towards `to`. `tau` is roughly how long it takes, in seconds. New ones
    /// start at `from`.
    pub fn ease(&mut self, key: u64, from: f32, to: f32, tau: f32) -> f32 {
        let (dt, frame, animate) = (self.dt, self.frame, self.animate);
        let a = self.anims.entry(key).or_insert(Anim { v: from, frame });
        a.frame = frame;
        if !animate || (a.v - to).abs() < 0.004 {
            a.v = to;
        } else {
            a.v += (to - a.v) * (1.0 - (-dt / tau).exp());
            self.moving = true;
        }
        a.v
    }

    /// 0 to 1 as the mouse arrives over a widget and leaves it again.
    pub fn glow(&mut self, id: Wid) -> f32 {
        let on = self.hot == id && (self.down == Wid::None || self.down == id);
        let key = hash_of(&(1u8, id));
        if !on && !self.anims.contains_key(&key) {
            return 0.0;
        }
        self.ease(key, 0.0, on as u8 as f32, if on { 0.035 } else { 0.09 })
    }
    pub fn pressed(&self, id: Wid) -> bool {
        self.down == id && self.hot == id
    }

    /// The highlight behind something clickable.
    pub fn wash(&mut self, id: Wid, r: Rect, radius: f32) {
        let g = self.glow(id);
        let c = if self.pressed(id) { self.t.press } else { self.t.hover };
        self.c.round(r, radius, c.a(g));
    }

    /// Lets Tab stop at a widget.
    pub fn stop(&mut self, id: Wid, r: Rect) {
        self.stops.push((id, r));
        if self.focus == id {
            self.focus_rect = Some(r);
        }
    }
    pub fn focus_ring(&mut self, id: Wid, r: Rect, radius: f32) {
        self.ring(id, r, radius, 2.0);
    }
    /// The same around something that is filled with a colour, with a gap between the two.
    pub fn focus_ring_apart(&mut self, id: Wid, r: Rect, radius: f32) {
        self.ring(id, r, radius, 4.0);
    }
    fn ring(&mut self, id: Wid, r: Rect, radius: f32, out: f32) {
        self.stop(id, r);
        if self.focus == id && self.show_focus {
            let c = self.t.link;
            self.c.stroke_w(r.inset(-out, -out), radius + out, 2.0, Corners::ALL, c);
        }
    }

    pub fn text(&mut self, s: &str, r: Rect, c: Color) -> f32 {
        if self.speech.is_some() {
            if let Some(hit) = self.hits.last().filter(|h| matches!(h.id, Wid::Act(_)) && h.r.contains(r.cx(), r.cy())) {
                self.describe(hit.id, |n| { if n.name.is_empty() { n.name = s.into(); } });
            }
        }
        let f = self.f.body;
        self.c.text(s, r, f, Align::Left, c)
    }
    pub fn small(&mut self, s: &str, r: Rect, c: Color) -> f32 {
        let f = self.f.small;
        self.c.text(s, r, f, Align::Left, c)
    }

    /// Lights up parts of a text that is drawn in the same place.
    pub fn marks(&mut self, s: &str, marks: &[(usize, usize)], r: Rect, style: Style) {
        let fill = self.t.accent.a(if self.t.dark { 0.42 } else { 0.24 });
        let h = style.size * 1.4;
        // What doesn't fit is replaced by three dots, which match nothing.
        let end = if marks.is_empty() || self.c.measure(s, style) <= r.w { r.w } else { r.w - self.c.measure("\u{2026}", style) };
        for &(a, b) in marks {
            let (xa, xb) = (self.c.measure(&s[..a], style), self.c.measure(&s[..b], style).min(end));
            if xb > xa {
                self.c.round(Rect::new(r.x + xa - 1.0, r.cy() - h * 0.5, xb - xa + 2.0, h), 3.0, fill);
            }
        }
    }
    pub fn marked(&mut self, s: &str, marks: &[(usize, usize)], r: Rect, style: Style, c: Color) {
        self.marks(s, marks, r, style);
        self.c.text(s, r, style, Align::Left, c);
    }

    /// Several lines of text from the top of `r`. Returns the height used.
    pub fn para(&mut self, s: &str, r: Rect, style: Style, line: f32, max: usize, align: Align, c: Color) -> f32 {
        let lines = self.c.wrap(s, style, r.w, max);
        let n = lines.len();
        for (i, (a, b)) in lines.into_iter().enumerate() {
            self.c.text(s[a..b].trim_end(), Rect::new(r.x, r.y + i as f32 * line, r.w, line), style, align, c);
        }
        n as f32 * line
    }

    /// A square button with only an icon.
    pub fn icon_button(&mut self, id: Wid, r: Rect, ch: char, size: f32, tip: &str, enabled: bool, on: bool) {
        if enabled {
            self.hit_with(id, r, Cursor::Arrow, Some(tip));
        }
        if on {
            let c = self.t.select;
            self.c.round(r, 7.0, c);
        }
        let c = if !enabled {
            self.t.text3.a(0.45)
        } else if on {
            self.t.link
        } else {
            let g = self.glow(id);
            self.t.text2.mix(self.t.text, g)
        };
        if enabled {
            self.wash(id, r, 7.0);
        }
        self.c.icon(ch, r, size, c);
    }

    pub fn button_width(&mut self, label: &str, icon: bool) -> f32 {
        let f = self.f.body;
        self.c.measure(label, f) + if icon { 46.0 } else { 28.0 }
    }

    pub fn button(&mut self, id: Wid, r: Rect, label: &str, icon: Option<char>, kind: Button, enabled: bool) {
        if enabled {
            self.describe(id, |n| n.name = label.into());
            self.hit_with(id, r, Cursor::Arrow, None);
            self.focus_ring_apart(id, r, 7.0);
        } else {
            self.disabled_button(id, r, label);
        }
        let g = if enabled { self.glow(id) } else { 0.0 };
        let t = &self.t;
        let (fill, ink, edge) = match kind {
            Button::Main => (t.accent.mix(t.accent_hover, g), t.on_accent, Color::CLEAR),
            Button::Danger => (t.bad.a(0.14 + 0.08 * g), t.bad, t.bad.a(0.35)),
            Button::Plain => (t.hover.a(0.75 + 0.5 * g), t.text, t.border),
            Button::Quiet => (t.hover.a(g), t.text2.mix(t.text, g), Color::CLEAR),
        };
        let dim = if enabled { 1.0 } else { 0.4 };
        let pressed = self.pressed(id);
        self.c.round(r, 7.0, fill.a(dim * if pressed { 0.85 } else { 1.0 }));
        self.c.stroke(r, 7.0, edge.a(dim));
        let f = self.f.body;
        let w = self.c.measure(label, f);
        match icon {
            Some(ch) => {
                let gap = if label.is_empty() { 0.0 } else { 8.0 };
                let x = r.x + (r.w - w - 16.0 - gap) * 0.5;
                self.c.icon(ch, Rect::new(x, r.y, 16.0, r.h), 14.0, ink.a(dim));
                self.c.text(label, Rect::new(x + 16.0 + gap, r.y, w + 2.0, r.h), f, Align::Left, ink.a(dim));
            }
            None => {
                self.c.text(label, r.inset(6.0, 0.0), f, Align::Center, ink.a(dim));
            }
        }
    }

    pub fn switch(&mut self, id: Wid, r: Rect, on: bool) {
        self.describe(id, |n| { n.role = access::Role::Check; n.checked = Some(on); });
        let b = Rect::new(r.right() - 38.0, r.cy() - 10.0, 38.0, 20.0);
        self.focus_ring_apart(id, b, 10.0);
        let v = self.ease(hash_of(&(2u8, id)), on as u8 as f32, on as u8 as f32, 0.05);
        let g = self.glow(id);
        let off = self.t.text3.a(0.35 + 0.15 * g);
        let fill = off.mix(self.t.accent.mix(self.t.accent_hover, g), v);
        self.c.round(b, 10.0, fill);
        let d = 14.0;
        let x = b.x + 3.0 + v * (b.w - d - 6.0);
        let knob = if on { self.t.on_accent } else { Color::WHITE };
        self.c.round(Rect::new(x, b.cy() - d * 0.5, d, d), d * 0.5, knob);
    }

    pub fn check(&mut self, r: Rect, on: bool, c: Color) {
        let s = 16.0;
        let b = r.center(s, s);
        if on {
            self.c.round(b, 4.0, c);
            let ink = c.ink();
            self.c.icon(glyph::CHECK, b, 11.0, ink);
        } else {
            let e = self.t.text3;
            self.c.stroke(b, 4.0, e);
        }
    }

    /// A box to type in. The caller draws an icon or buttons inside if it wants them.
    pub fn field_box(&mut self, r: Rect, focused: bool) {
        let (fill, edge) = (self.t.field, if focused { self.t.link } else { self.t.border });
        self.c.round(r, 8.0, fill);
        self.c.stroke(r, 8.0, edge);
    }

    /// The text, caret and selection of a field.
    pub fn field(&mut self, id: Wid, f: &mut Field, r: Rect, hint: &str, focused: bool, style: Style) {
        self.hit_with(id, r, Cursor::Text, None);
        self.describe(id, |n| {
            n.role = access::Role::Edit;
            n.name = hint.into();
            if !f.secret { n.value = f.text.clone(); }
        });
        self.c.push_clip(r);
        let k = self.c.scale;
        let text_c = self.t.text;
        let secret = f.secret;
        let shown = |s: &str| if secret { "\u{2022}".repeat(s.chars().count()) } else { s.to_string() };
        let (whole, before) = (shown(&f.text), shown(&f.text[..f.caret]));
        let marked = f.selection().map(|(a, b)| (shown(&f.text[..a]), shown(&f.text[..b])));
        if f.text.is_empty() {
            let c = self.t.text3;
            self.c.text(hint, r, style, Align::Left, c);
        }
        let caret = self.c.measure(&before, style);
        // Scroll sideways so the caret stays in view.
        let total = self.c.measure(&whole, style);
        f.scroll = f.scroll.min((total + 2.0 - r.w).max(0.0)).min(caret).max(caret + 2.0 - r.w).max(0.0);
        let x0 = r.x - f.scroll;
        let h = (style.size * 1.45).min(r.h);
        let line = Rect::new(x0, r.cy() - h * 0.5, total + 4.0, h);
        if let Some((a, b)) = marked {
            let (xa, xb) = (self.c.measure(&a, style), self.c.measure(&b, style));
            let c = if focused { self.t.accent.a(0.55) } else { self.t.select_dim };
            self.c.round(Rect::new(x0 + xa, line.y, xb - xa, line.h), 2.0, c);
        }
        self.c.text(&whole, line, style, Align::Left, text_c);
        if focused && self.window_active {
            // Steady right after a keystroke, then blinking.
            let since = self.now - f.touched;
            let on = since < 0.53 || (since / 0.53) as i64 % 2 == 0;
            if on {
                let w = k.round().max(1.0) / k;
                let c = self.t.text;
                self.c.fill(Rect::new(x0 + caret, line.y, w, line.h), c);
            }
            self.wake_in(0.53 - (since.max(0.0) % 0.53) + 0.001);
        }
        f.area = r;
        f.style = Some(style);
        self.c.pop_clip();
    }

    /// Asks for another frame in `secs` seconds, or sooner if something else needs one.
    pub fn wake_in(&mut self, secs: f64) {
        let at = self.now + secs;
        self.wake = Some(self.wake.map_or(at, |w| w.min(at)));
    }

    /// A slim progress bar. `v` below 0 means the end isn't known, which shows a moving block.
    pub fn bar(&mut self, r: Rect, v: f32, c: Color) {
        let back = self.t.text3.a(0.22);
        let rad = r.h * 0.5;
        self.c.round(r, rad, back);
        if v < 0.0 {
            let t = (self.now * 0.7).fract() as f32;
            let w = r.w * 0.3;
            let x = r.x - w + (r.w + w) * t;
            self.c.push_clip(r);
            self.c.round(Rect::new(x, r.y, w, r.h), rad, c);
            self.c.pop_clip();
            self.moving = true;
        } else if v > 0.0 {
            self.c.round(Rect::new(r.x, r.y, (r.w * v.min(1.0)).max(r.h), r.h), rad, c);
        }
    }

    /// A floating panel: shadow, fill and a thin edge.
    pub fn panel(&mut self, r: Rect, radius: f32) {
        let (sh, fill, edge) = (self.t.shadow, self.t.raised, self.t.border);
        self.c.shadow(r, radius, 26.0, 8.0, sh);
        self.c.round(r, radius, fill);
        self.c.stroke(r, radius, edge);
    }

    fn draw_tip(&mut self) {
        if self.hot == Wid::None || self.down != Wid::None || self.no_tips {
            return;
        }
        let Some((r, tip)) = self.hits.iter().rev().find(|h| h.id == self.hot).and_then(|h| h.tip.as_ref().map(|t| (h.r, t.clone()))) else { return };
        let left = self.hot_since + TIP_DELAY - self.now;
        if left > 0.0 && !self.tip_shown {
            self.wake_in(left);
            return;
        }
        self.tip_shown = true;
        let a = self.ease(hash_of(&(3u8, self.hot)), 0.0, 1.0, 0.05);
        let f = self.f.small;
        let (sw, sh) = self.c.size();
        let pad = 9.0;
        let mut lines: Vec<&str> = Vec::new();
        for l in tip.lines() {
            // Long paths go on in the next line.
            let cut = self.c.wrap(l, f, (sw - 30.0).clamp(80.0, 420.0), 4);
            lines.extend(cut.into_iter().map(|(a, b)| l[a..b].trim_end()));
        }
        let lh = 17.0;
        let w = lines.iter().map(|l| self.c.measure(l, f)).fold(0.0, f32::max).min(420.0) + pad * 2.0;
        let h = lh * lines.len() as f32 + 9.0;
        let mut b = Rect::new((r.cx() - w * 0.5).clamp(6.0, (sw - w - 6.0).max(6.0)), r.bottom() + 6.0, w, h);
        if b.bottom() > sh - 4.0 {
            b.y = r.y - h - 6.0;
        }
        let old = self.c.set_fade(a);
        let (fill, edge, ink, shadow) = (self.t.raised, self.t.border, self.t.text, self.t.shadow);
        self.c.shadow(b, 6.0, 10.0, 3.0, shadow.a(0.6));
        self.c.round(b, 6.0, fill);
        self.c.stroke(b, 6.0, edge);
        for (i, l) in lines.iter().enumerate() {
            self.c.text(l, Rect::new(b.x + pad, b.y + 4.0 + i as f32 * lh, w - pad * 2.0 + 1.0, lh), f, Align::Left, ink);
        }
        self.c.set_fade(old);
    }

    /// Moves the focus to the next or previous widget that can take it.
    pub fn step_focus(&mut self, back: bool) {
        self.show_focus = true;
        if self.stops.is_empty() {
            return;
        }
        let n = self.stops.len();
        let at = self.stops.iter().position(|s| s.0 == self.focus);
        let next = match (at, back) {
            (None, false) => 0,
            (None, true) => n - 1,
            (Some(i), false) => (i + 1) % n,
            (Some(i), true) => (i + n - 1) % n,
        };
        self.focus = self.stops[next].0;
    }

    /// Moves the focus to the closest widget in the direction of an arrow key.
    pub fn move_focus(&mut self, code: u16) -> bool {
        self.show_focus = true;
        let Some(from) = self.stops.iter().find(|s| s.0 == self.focus).map(|s| s.1) else {
            let Some(&(id, _)) = self.stops.first() else { return false };
            self.focus = id;
            return true;
        };
        let apart = |a0: f32, a1: f32, b0: f32, b1: f32| (b0 - a1).max(a0 - b1).max(0.0);
        let mut best: Option<(f32, Wid)> = None;
        for &(id, r) in self.stops.iter().filter(|s| s.0 != self.focus) {
            let (beside, below) = (apart(from.x, from.right(), r.x, r.right()), apart(from.y, from.bottom(), r.y, r.bottom()));
            // How far it is that way, how far off to the side, and how well it lines up.
            let (ahead, aside, line) = match code {
                0x25 => (from.x - r.right(), below, (from.cy() - r.cy()).abs()),
                0x27 => (r.x - from.right(), below, (from.cy() - r.cy()).abs()),
                0x26 => (from.y - r.bottom(), beside, (from.cx() - r.cx()).abs()),
                _ => (r.y - from.bottom(), beside, (from.cx() - r.cx()).abs()),
            };
            // Left and right stay in the row.
            if ahead < -6.0 || (matches!(code, 0x25 | 0x27) && aside > 0.0) {
                continue;
            }
            let score = ahead.max(0.0) + aside * 2.0 + line * 0.05;
            if best.is_none_or(|b| score < b.0) {
                best = Some((score, id));
            }
        }
        if let Some((_, id)) = best {
            self.focus = id;
        }
        best.is_some()
    }
}

/// A scrolling area. `to` is where it is heading and `at` is what is on screen.
#[derive(Clone, Copy, Default, Debug)]
pub struct Scroll {
    pub at: f32,
    pub to: f32,
    /// Heights of the content and of the window onto it, from the last frame.
    pub content: f32,
    pub view: f32,
}

impl Scroll {
    pub fn max(&self) -> f32 {
        (self.content - self.view).max(0.0)
    }
    pub fn by(&mut self, d: f32) {
        self.to = (self.to + d).clamp(0.0, self.max());
    }
    pub fn jump(&mut self, to: f32) {
        self.to = to.clamp(0.0, self.max());
        self.at = self.to;
    }
    /// Scrolls just enough to bring a row into view.
    pub fn reveal(&mut self, y: f32, h: f32, pad: f32) {
        if y - pad < self.to {
            self.to = y - pad;
        } else if y + h + pad > self.to + self.view {
            self.to = y + h + pad - self.view;
        }
        self.to = self.to.clamp(0.0, self.max());
    }
    /// Moves one frame closer to the target.
    pub fn step(&mut self, ui: &mut Ui, content: f32, view: f32) {
        (self.content, self.view) = (content, view);
        self.to = self.to.clamp(0.0, self.max());
        let d = self.to - self.at;
        // Long jumps would blur past thousands of rows, so start them closer.
        if d.abs() > view * 3.0 {
            self.at = self.to - d.signum() * view * 1.2;
        }
        if !ui.animate || d.abs() < 0.4 {
            self.at = self.to;
        } else {
            self.at += (self.to - self.at) * (1.0 - (-ui.dt / 0.05).exp());
            ui.moving = true;
        }
    }

    /// Where the thumb goes in a track of height `h`: its offset and length.
    fn thumb(&self, h: f32) -> (f32, f32) {
        let len = (h * self.view / self.content.max(1.0)).max(32.0).min(h);
        let k = if self.max() > 0.0 { self.at / self.max() } else { 0.0 };
        ((h - len) * k, len)
    }
    /// Draws the bar along the right edge of `area`.
    pub fn bar(&self, ui: &mut Ui, id: Wid, area: Rect) {
        if self.max() < 1.0 || area.h < 40.0 {
            return;
        }
        let track = Rect::new(area.right() - 12.0, area.y + 2.0, 12.0, area.h - 4.0);
        ui.hit(id, track);
        let g = if ui.down == id { ui.ease(hash_of(&(1u8, id)), 1.0, 1.0, 0.05) } else { ui.glow(id) };
        let (y, len) = self.thumb(track.h);
        let w = 4.0 + 4.0 * g;
        let c = ui.t.scroll.a(0.75 + 1.2 * g);
        ui.c.round(Rect::new(track.right() - w - 3.0, track.y + y, w, len), w * 0.5, c);
    }
    /// Follows the mouse while the bar is dragged. `grab` is where on the thumb it was picked up.
    pub fn drag(&mut self, area: Rect, mouse_y: f32, grab: f32) {
        let h = area.h - 4.0;
        let (_, len) = self.thumb(h);
        if h > len {
            self.jump((mouse_y - area.y - 2.0 - grab) / (h - len) * self.max());
        }
    }
    /// Where on the thumb a press landed. A press on the track jumps there first.
    pub fn grab(&mut self, area: Rect, mouse_y: f32) -> f32 {
        let (y, len) = self.thumb(area.h - 4.0);
        let on = mouse_y - area.y - 2.0 - y;
        if (0.0..=len).contains(&on) {
            on
        } else {
            self.drag(area, mouse_y, len * 0.5);
            len * 0.5
        }
    }
}
