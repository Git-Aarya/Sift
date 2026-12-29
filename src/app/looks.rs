//! How everything looks: themes and their editor, the colour picker, text and shapes.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use gfx::{Align, Bitmap, Color, Corners, Rect};

use super::dialog::Dialog;
use super::menu::Item;
use super::App;
use crate::config::{Density, ThemeMode};
use crate::ui::theme::{presets, Palette};
use crate::ui::{glyph, Button};

/// Accents to choose from. The first one is the accent of the theme itself.
const ACCENTS: [u32; 9] = [0x0047ff, 0x6549f0, 0xa23bd9, 0xd6336c, 0xd92d20, 0xd9600a, 0xa87900, 0x178a4a, 0x0b8a8f];

type Show = Rc<dyn Fn(&mut App, Color)>;

/// What the colour picker remembers while it is open.
struct Picker {
    hsv: Cell<(f32, f32, f32)>,
    start: Color,
    show: Show,
    /// All shades of one hue, and which one that is.
    shades: RefCell<Option<(u32, Arc<Bitmap>)>>,
    hues: Arc<Bitmap>,
}

impl Picker {
    fn color(&self) -> Color {
        let (h, s, v) = self.hsv.get();
        Color::from_hsv(h, s, v)
    }
    fn shades(&self) -> Arc<Bitmap> {
        let hue = self.hsv.get().0;
        let mut kept = self.shades.borrow_mut();
        match &*kept {
            Some((h, b)) if *h == hue.to_bits() => b.clone(),
            _ => {
                const N: u32 = 64;
                let at = |i: u32| (i % N, i / N);
                let px = (0..N * N).map(at).map(|(x, y)| Color::from_hsv(hue, x as f32 / (N - 1) as f32, 1.0 - y as f32 / (N - 1) as f32).premul()).collect();
                let b = Arc::new(Bitmap::new(N, N, px));
                *kept = Some((hue.to_bits(), b.clone()));
                b
            }
        }
    }
}

impl App {
    pub fn settings_looks(&mut self) {
        const MODES: [ThemeMode; 3] = [ThemeMode::Dark, ThemeMode::Light, ThemeMode::Auto];
        let mode = self.cfg.theme_mode;
        self.f_head("Theme");
        self.f_choice("Dark or light mode", "", &["Dark", "Light", "Like Windows"], MODES.iter().position(|m| *m == mode).unwrap_or(0), |app, i| app.set_theme_mode(MODES[i]));
        for dark in [true, false] {
            if mode == ThemeMode::Auto || dark == (mode == ThemeMode::Dark) {
                self.theme_cards(dark, if mode != ThemeMode::Auto { "" } else if dark { "While Windows is dark" } else { "While Windows is light" });
            }
        }
        let own = self.own_theme().is_some();
        if !self.f_skip(&["theme own custom make copy paste share"]) {
            let mut list: Vec<(&str, Option<char>, Button, super::menu::Do)> = vec![(if own { "Another one like this" } else { "Make my own from this" }, Some(glyph::ADD), Button::Plain, Rc::new(App::copy_theme))];
            list.push(("Paste one", Some(glyph::PASTE), Button::Quiet, Rc::new(App::paste_theme)));
            if own {
                list.push(("Copy it for someone", Some(glyph::SHARE), Button::Quiet, Rc::new(App::share_theme)));
            }
            self.f_buttons(list);
        }
        if own {
            self.theme_editor();
        }

        self.f_head("Colours");
        let base = {
            let mut c = self.cfg.clone();
            c.accent.clear();
            c.palette(self.system_dark).accent
        };
        let mut colors = vec![base];
        colors.extend(ACCENTS.map(Color::hex).into_iter().filter(|c| *c != base));
        let now = Color::parse(&self.cfg.accent);
        if let Some(c) = now.filter(|c| !colors.contains(c)) {
            colors.push(c);
        }
        let at = now.map_or(0, |n| colors.iter().position(|c| *c == n).unwrap_or(0));
        // The last one stands for any other colour.
        colors.push(Color::CLEAR);
        let list = colors.clone();
        self.f_colors("Accent", "Buttons, selection and links", &colors, Some(at), move |app, i| {
            if i + 1 == list.len() {
                let (now, old) = (app.ui.t.accent, app.cfg.accent.clone());
                app.pick_color("Accent", now, move |app, c| {
                    // Closing the picker brings back what was there, which may have been nothing.
                    let text = if c == now { old.clone() } else { c.to_hex() };
                    app.set_accent(text);
                });
            } else {
                app.set_accent(if i == 0 { String::new() } else { list[i].to_hex() });
            }
        });
        self.flag("Folders in the same colour", "When an accent of your own is set", |c| &mut c.tint_folders, App::restyle);

        self.f_head("Text and spacing");
        let font = if self.cfg.font.is_empty() { "Segoe UI (standard)".to_string() } else { self.cfg.font.clone() };
        self.f_pick("Font", "", &font, |app| app.font_items());
        let zoom = self.cfg.zoom;
        self.f_pick("Size of everything", "", &format!("{:.0}%", zoom * 100.0), move |_| {
            [75, 80, 90, 100, 110, 125, 150, 175, 200].map(|p| Item::plain(format!("{p}%"), move |app| app.set(|c| c.zoom = p as f32 / 100.0)).on((zoom * 100.0).round() as i32 == p)).to_vec()
        });
        const SPACE: [Density; 3] = [Density::Compact, Density::Cozy, Density::Roomy];
        self.f_choice("Space between rows", "", &["Compact", "Cozy", "Roomy"], SPACE.iter().position(|d| *d == self.cfg.density).unwrap_or(1), |app, i| app.set_density(SPACE[i]));

        self.f_head("Details");
        let corner = self.cfg.corner;
        self.f_slider("Round corners", "", &if corner < 0.5 { "None".into() } else { format!("{corner:.0}") }, corner / 16.0, |app, v| {
            app.cfg.corner = (v * 16.0).round();
            app.ui.corner = app.cfg.corner;
            app.changed();
        });
        self.flag("Animations", "", |c| &mut c.animations, App::restyle);
        self.flag("Icons of Windows", "In place of the ones Sift draws itself", |c| &mut c.system_icons, App::restyle);
    }

    fn set_accent(&mut self, text: String) {
        self.cfg.accent = text;
        self.restyle();
        self.changed();
    }

    fn font_items(&self) -> Vec<Item> {
        let now = &self.cfg.font;
        let item = |name: &str| {
            let n = name.to_string();
            Item::plain(name, move |app| {
                app.cfg.font = n.clone();
                app.restyle();
                app.changed();
            })
            .on(now == name)
        };
        let mut out = vec![Item::plain("Segoe UI (standard)", |app| {
            app.cfg.font.clear();
            app.restyle();
            app.changed();
        })
        .on(now.is_empty())];
        let all = self.ui.c.fonts.installed();
        // Fonts made for reading on a screen, which not everybody finds in a list of hundreds.
        const GOOD: [&str; 14] = ["Aptos", "Inter", "Bahnschrift", "Calibri", "Candara", "Cascadia Code", "Corbel", "Ebrima", "Roboto", "Open Sans", "Segoe UI Variable Small", "Tahoma", "Trebuchet MS", "Verdana"];
        let good: Vec<Item> = GOOD.iter().filter(|g| all.iter().any(|a| a == *g)).map(|g| item(g)).collect();
        out.extend(good.into_iter().enumerate().map(|(i, m)| if i == 0 { m.line() } else { m }));
        out.push(Item::sub("All fonts", glyph::FONT, all.iter().filter(|a| !a.contains("Icons") && !a.contains("MDL2")).map(|a| item(a)).collect()).line());
        out
    }

    // Themes

    /// The name of the theme that is in use.
    fn theme_name(&self) -> &String {
        if self.ui_is_dark() { &self.cfg.dark_theme } else { &self.cfg.light_theme }
    }
    /// Whether the dark theme is the one in use. A theme of one's own can be light and still be
    /// used for the dark.
    fn ui_is_dark(&self) -> bool {
        match self.cfg.theme_mode {
            ThemeMode::Dark => true,
            ThemeMode::Light => false,
            ThemeMode::Auto => self.system_dark,
        }
    }
    fn own_theme(&self) -> Option<usize> {
        let name = self.theme_name();
        self.cfg.custom_themes.iter().position(|t| t.name == *name)
    }

    fn theme_cards(&mut self, dark: bool, title: &str) {
        let name = if dark { self.cfg.dark_theme.clone() } else { self.cfg.light_theme.clone() };
        let all: Vec<Palette> = presets().into_iter().chain(self.cfg.custom_themes.iter().cloned()).filter(|p| p.dark == dark || p.name == name).collect();
        let words: Vec<&str> = all.iter().map(|p| p.name.as_str()).chain(["theme colours dark light"]).collect();
        if self.f_skip(&words) {
            return;
        }
        let old = self.form.at;
        self.form.at = Rect::new(old.x + 16.0, old.y + 12.0, old.w - 32.0, 0.0);
        if !title.is_empty() {
            let r = self.form.take(24.0);
            let c = self.ui.t.text3;
            self.ui.small(title, Rect::new(r.x, r.y - 4.0, r.w, 20.0), c);
        }
        self.f_tiles(all.len(), 118.0, 96.0, 20, |app, i, r| {
            let p = &all[i];
            let (on, pick) = (p.name == name, p.name.clone());
            let id = app.on(move |app| {
                if dark {
                    app.cfg.dark_theme = pick.clone();
                } else {
                    app.cfg.light_theme = pick.clone();
                }
                app.restyle();
                app.changed();
            });
            let card = Rect::new(r.x, r.y, r.w, r.h - 24.0);
            app.ui.hit(id, r);
            draw_sample(&mut app.ui, p, card);
            let g = app.ui.glow(id);
            let (edge, w) = if on { (app.ui.t.link, 2.0) } else { (app.ui.t.border.mix(app.ui.t.text3, g), 1.0) };
            app.ui.c.stroke_w(card, 9.0, w, Corners::ALL, edge);
            app.ui.focus_ring(id, card, 9.0);
            let (f, ink) = (app.ui.f.small, if on { app.ui.t.text } else { app.ui.t.text2 });
            app.ui.c.text(&p.name, Rect::new(r.x + 2.0, card.bottom() + 3.0, r.w - 4.0, 20.0), f, Align::Center, ink);
        });
        self.form.at = Rect::new(old.x, self.form.at.y + 2.0, old.w, 0.0);
    }

    /// Changes the theme that is in use and shows it.
    fn edit_theme(&mut self, f: impl FnOnce(&mut Palette)) {
        if let Some(i) = self.own_theme() {
            f(&mut self.cfg.custom_themes[i]);
            self.restyle();
            self.changed();
        }
    }
    /// Adds a theme under a name that isn't taken, and uses it.
    fn add_theme(&mut self, mut p: Palette) {
        let taken = |n: &str| presets().iter().chain(&self.cfg.custom_themes).any(|t| t.name.eq_ignore_ascii_case(n));
        if taken(&p.name) {
            let base = p.name.trim_end_matches(|c: char| c.is_ascii_digit() || c == ' ').to_string();
            p.name = (2..).map(|i| format!("{base} {i}")).find(|n| !taken(n)).unwrap_or_default();
        }
        if self.ui_is_dark() {
            self.cfg.dark_theme = p.name.clone();
        } else {
            self.cfg.light_theme = p.name.clone();
        }
        self.cfg.custom_themes.push(p);
        // Its own accent is what someone wants to see now.
        self.cfg.accent.clear();
        self.new_theme = true;
        self.restyle();
        self.changed();
    }
    fn copy_theme(&mut self) {
        let p = Palette { name: "My theme".into(), ..self.cfg.palette(self.system_dark) };
        self.add_theme(p);
    }
    fn share_theme(&mut self) {
        if let Some(text) = self.own_theme().and_then(|i| serde_json::to_string_pretty(&self.cfg.custom_themes[i]).ok()) {
            self.copy_said(&text, "the theme. Someone else can paste it here");
        }
    }
    fn paste_theme(&mut self) {
        match self.clip_text().and_then(|t| serde_json::from_str::<Palette>(t.trim()).ok()) {
            Some(mut p) => {
                p.name = p.name.trim().chars().take(40).collect();
                if p.name.is_empty() {
                    p.name = "My theme".into();
                }
                self.add_theme(p);
            }
            None => self.warn("There is no theme on the clipboard. Copy one here on another PC first."),
        }
    }

    fn theme_editor(&mut self) {
        let Some(i) = self.own_theme() else { return };
        let mut p = self.cfg.custom_themes[i].clone();
        if std::mem::take(&mut self.new_theme) {
            // Its colours are what comes next.
            self.ui.focus_rect = Some(Rect { h: 360.0, ..self.form.at });
            self.reveal_stop = true;
        }
        self.f_head(&format!("Edit \u{201c}{}\u{201d}", p.name));
        // Better to say so while it can still be changed.
        let hard = [("The text", p.text, p.surface, 7.0), ("Secondary text", p.text2, p.surface, 4.5), ("Accent text", p.link, p.surface, 4.0)].into_iter().find(|t| t.1.contrast(t.2) < t.3);
        for (n, (name, note)) in Palette::PARTS.iter().enumerate() {
            if self.f_skip(&[name, note, "theme colour"]) {
                continue;
            }
            let c = *p.part(n);
            let mut r = self.f_row(40.0);
            let id = self.on(move |app| app.pick_color(name, c, move |app, c| app.edit_theme(|p| {
                *p.part(n) = c;
                p.dark = p.back.luminance() < 0.2;
            })));
            let whole = r.inset(-8.0, 0.0);
            let ui = &mut self.ui;
            ui.hit(id, whole);
            ui.wash(id, whole, 7.0);
            ui.focus_ring(id, whole, 7.0);
            let b = r.cut_right(44.0).center(40.0, 24.0);
            let (edge, small, c3) = (ui.t.text3.a(0.5), ui.f.small, ui.t.text3);
            ui.c.round(b, 7.0, c);
            ui.c.stroke(b, 7.0, edge);
            r.cut_right(10.0);
            let hex = r.cut_right(64.0);
            ui.c.text(&c.to_hex(), hex, small, Align::Right, c3);
            r.cut_right(10.0);
            self.f_label(name, note, r);
        }
        if self.f_skip(&["theme rename delete remove"]) {
            return;
        }
        if let Some((what, ..)) = hard {
            let mut r = self.f_row(26.0);
            let c = self.ui.t.warn;
            let icon = r.cut_left(26.0);
            self.ui.c.icon(glyph::WARNING, Rect::new(icon.x, icon.y, 18.0, icon.h), 14.0, c);
            self.ui.small(&format!("{what} is hard to read on this surface."), r, c);
        }
        let name = p.name.clone();
        self.f_buttons(vec![
            ("Rename", Some(glyph::RENAME), Button::Plain, Rc::new(move |app: &mut App| {
                app.prompt("Rename this theme", glyph::RENAME, "Name", &name, "Rename", |app, s| app.rename_theme(s));
            })),
            ("Delete", Some(glyph::DELETE), Button::Quiet, Rc::new(App::drop_theme)),
        ]);
    }

    fn rename_theme(&mut self, name: String) {
        let Some(i) = self.own_theme() else { return };
        if presets().iter().chain(&self.cfg.custom_themes).any(|t| t.name.eq_ignore_ascii_case(&name) && t.name != self.cfg.custom_themes[i].name) {
            return self.warn("Another theme has that name already.");
        }
        let old = std::mem::replace(&mut self.cfg.custom_themes[i].name, name.clone());
        for t in [&mut self.cfg.dark_theme, &mut self.cfg.light_theme] {
            if *t == old {
                *t = name.clone();
            }
        }
        self.changed();
    }
    fn drop_theme(&mut self) {
        let Some(i) = self.own_theme() else { return };
        let gone = self.cfg.custom_themes.remove(i);
        let used = (self.cfg.dark_theme.clone(), self.cfg.light_theme.clone());
        // The palette falls back to the standard theme, so its name has to be there as well.
        let usual = crate::config::Config::default();
        if self.cfg.dark_theme == gone.name {
            self.cfg.dark_theme = usual.dark_theme;
        }
        if self.cfg.light_theme == gone.name {
            self.cfg.light_theme = usual.light_theme;
        }
        self.restyle();
        self.changed();
        self.toast_with(glyph::PALETTE, format!("Deleted \u{201c}{}\u{201d}", gone.name), "Undo", move |app| {
            app.cfg.custom_themes.push(gone.clone());
            (app.cfg.dark_theme, app.cfg.light_theme) = used.clone();
            app.restyle();
            app.changed();
        });
    }

    /// Lets the person choose a colour. `show` hears of every change while they look, and of the
    /// old colour when they leave without choosing.
    pub fn pick_color(&mut self, title: &str, start: Color, show: impl Fn(&mut App, Color) + 'static) {
        const N: u32 = 192;
        let hues = Arc::new(Bitmap::new(N, 1, (0..N).map(|x| Color::from_hsv(x as f32 * 360.0 / N as f32, 1.0, 1.0).premul()).collect()));
        let p = Rc::new(Picker { hsv: Cell::new(start.to_hsv()), start, show: Rc::new(show), shades: RefCell::default(), hues });
        let q = p.clone();
        let d = Dialog::new(title, glyph::PALETTE, move |app| app.draw_picker(&p)).wide(400.0).field("hex", &start.to_hex()).ok("Use this colour", |_| {}).dismissed(move |app| (q.show)(app, q.start));
        self.open_dialog(d);
    }

    fn draw_picker(&mut self, p: &Rc<Picker>) {
        let set = |p: &Rc<Picker>, f: fn(&mut (f32, f32, f32), f32, f32)| {
            let p = p.clone();
            move |app: &mut App, x: f32, y: f32| {
                let mut v = p.hsv.get();
                f(&mut v, x, y);
                p.hsv.set(v);
                let c = p.color();
                app.form.set("hex", &c.to_hex());
                (p.show)(app, c);
            }
        };
        let (h, s, v) = p.hsv.get();
        let r = self.form.take(172.0);
        self.pad_in(r, (s, 1.0 - v), set(p, |hsv, x, y| (hsv.1, hsv.2) = (x, 1.0 - y)));
        self.ui.c.image(&p.shades(), r, 9.0, 1.0);
        let dot = |ui: &mut crate::ui::Ui, x: f32, y: f32, c: Color| {
            let b = Rect::new(x - 8.0, y - 8.0, 16.0, 16.0);
            ui.c.shadow(b, 8.0, 5.0, 1.0, Color::BLACK.a(0.5));
            ui.c.round(b, 8.0, Color::WHITE);
            ui.c.round(b.inset(2.5, 2.5), 5.5, c);
        };
        dot(&mut self.ui, r.x + s * r.w, r.y + (1.0 - v) * r.h, p.color());
        self.f_gap(14.0);
        let r = self.form.take(14.0);
        self.pad_in(r, (h / 360.0, 0.0), set(p, |hsv, x, _| hsv.0 = (x * 360.0).min(359.9)));
        self.ui.c.image(&p.hues, r, 7.0, 1.0);
        dot(&mut self.ui, r.x + h / 360.0 * r.w, r.cy(), Color::from_hsv(h, 1.0, 1.0));
        self.f_gap(16.0);
        let mut r = self.form.take(36.0);
        let edge = self.ui.t.border;
        for (c, corners) in [(p.start, Corners::LEFT), (p.color(), Corners::RIGHT)] {
            let b = r.cut_left(52.0);
            self.ui.c.round_some(b, 8.0, corners, c);
            self.ui.c.stroke_w(b, 8.0, 1.0, corners, edge);
        }
        r.cut_left(12.0);
        self.field_in(r.center(r.w, 34.0), "hex", "#0047ff");
        let q = p.clone();
        self.on_edit("hex", move |app| {
            if let Some(c) = Color::parse(app.form.text("hex")) {
                let c = c.opaque();
                q.hsv.set(c.to_hsv());
                (q.show)(app, c);
            }
        });
        self.f_gap(6.0);
    }
}

/// A small window in the colours of a theme.
fn draw_sample(ui: &mut crate::ui::Ui, p: &Palette, r: Rect) {
    ui.c.round(r, 9.0, p.back);
    let side = Rect::new(r.x + 8.0, r.y + 11.0, 22.0, r.h);
    for (i, w) in [18.0, 14.0, 16.0, 12.0].into_iter().enumerate() {
        ui.c.round(Rect::new(side.x, side.y + i as f32 * 9.0, w, 3.0), 1.5, p.text3);
    }
    let sheet = Rect::new(r.x + 34.0, r.y + 8.0, r.w - 42.0, r.h - 16.0);
    ui.c.round(sheet, 5.0, p.surface);
    ui.c.stroke(sheet, 5.0, p.border);
    let h = (sheet.h - 10.0) / 4.0;
    for i in 0..4 {
        let line = Rect::new(sheet.x + 5.0, sheet.y + 5.0 + i as f32 * h, sheet.w - 10.0, h);
        if i == 1 {
            ui.c.round(line, 3.0, p.accent.a(if p.dark { 0.42 } else { 0.22 }));
        }
        ui.c.round(Rect::new(line.x + 4.0, line.cy() - 3.0, 7.0, 6.0), 1.5, p.folder);
        let w = [0.55, 0.42, 0.62, 0.35][i];
        ui.c.round(Rect::new(line.x + 16.0, line.cy() - 1.5, (line.w - 22.0) * w, 3.0), 1.5, if i == 1 { p.text } else { p.text2 });
    }
    ui.c.round(Rect::new(sheet.right() - 21.0, sheet.bottom() - 11.0, 16.0, 6.0), 3.0, p.accent);
}
