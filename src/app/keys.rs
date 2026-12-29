//! The page with every command and its shortcut, and the dialog that changes one.

use std::collections::BTreeMap;

use gfx::{Align, Color, Rect};

use super::dialog::Dialog;
use super::menu::Item;
use super::App;
use crate::cmd::{Cmd, Key, Keymap};
use crate::ui::{glyph, Wid};

/// The commands by what they are about, in the order they are listed everywhere.
pub fn groups() -> Vec<(&'static str, char, &'static [Cmd])> {
    // The first command of each group.
    const STARTS: [(Cmd, &str, char); 6] = [
        (Cmd::Back, "Getting around", glyph::GLOBE),
        (Cmd::Open, "Files", glyph::DOCUMENT),
        (Cmd::Compress, "Archives and conversion", glyph::ZIP),
        (Cmd::Pin, "Organising", glyph::TAG),
        (Cmd::AsDetails, "How things look", glyph::GRID),
        (Cmd::Settings, "Sift itself", glyph::SETTINGS),
    ];
    let at = |c: Cmd| Cmd::ALL.iter().position(|d| *d == c).unwrap_or(0);
    (0..STARTS.len())
        .map(|i| {
            let end = STARTS.get(i + 1).map_or(Cmd::ALL.len(), |s| at(s.0));
            (STARTS[i].1, STARTS[i].2, &Cmd::ALL[at(STARTS[i].0)..end])
        })
        .collect()
}

/// A shortcut that is being changed.
pub struct Recorder {
    /// Nothing for the keys that open Sift itself, wherever someone is.
    pub cmd: Option<Cmd>,
    pub keys: Vec<Key>,
    /// Someone pressed more keys than a command can have.
    pub full: bool,
}

/// Nobody remembers more than that.
const MOST: usize = 3;

/// Every shortcut of a command, in the words of the settings file.
fn written(cfg: &BTreeMap<String, String>, c: Cmd) -> &str {
    cfg.get(c.id()).map_or(c.keys(), String::as_str)
}

/// Gives a command other shortcuts, and takes them away from commands that had them.
pub fn assign(custom: &mut BTreeMap<String, String>, c: Cmd, keys: &[Key]) {
    let text = |k: &[Key]| k.iter().map(|k| k.text()).collect::<Vec<_>>().join(" ");
    for &other in Cmd::ALL.iter().filter(|&&o| o != c) {
        let old: Vec<Key> = written(custom, other).split_whitespace().filter_map(Key::parse).collect();
        let left: Vec<Key> = old.iter().copied().filter(|k| !keys.contains(k)).collect();
        if left.len() != old.len() {
            custom.insert(other.id().into(), text(&left));
        }
    }
    let new = text(keys);
    let same = c.keys().split_whitespace().filter_map(Key::parse).map(|k| k.text()).eq(keys.iter().map(|k| k.text()));
    if same {
        custom.remove(c.id());
    } else {
        custom.insert(c.id().into(), new);
    }
}

/// Gives a command its usual shortcuts back, also when another one has them by now.
fn reset(custom: &mut BTreeMap<String, String>, c: Cmd) {
    let keys: Vec<Key> = c.keys().split_whitespace().filter_map(Key::parse).collect();
    assign(custom, c, &keys);
}

impl App {
    /// Puts changed shortcuts to use.
    fn keys_changed(&mut self) {
        self.keys = Keymap::new(&self.cfg.keys);
        self.changed();
    }

    /// Key caps from right to left. Returns how much room they took.
    fn caps(&mut self, keys: &[String], r: Rect, dim: bool) -> f32 {
        let f = self.ui.f.small;
        let (fill, edge, ink) = (self.ui.t.field, self.ui.t.border, if dim { self.ui.t.text3 } else { self.ui.t.text2 });
        let mut x = r.right();
        for (n, k) in keys.iter().rev().enumerate() {
            if n > 0 {
                x -= 10.0;
            }
            for part in k.split_inclusive('+').collect::<Vec<_>>().into_iter().rev() {
                // The plus sign can be a key itself, but never the only thing before one.
                let part = if part.len() > 1 { part.trim_end_matches('+') } else { part };
                let w = (self.ui.c.measure(part, f) + 13.0).max(24.0);
                if x - w < r.x {
                    return r.right() - x;
                }
                x -= w;
                let b = Rect::new(x, r.cy() - 11.5, w, 23.0);
                self.ui.c.round(b, 5.0, fill);
                self.ui.c.stroke(b, 5.0, edge);
                self.ui.c.text(part, b, f, Align::Center, ink);
                x -= 4.0;
            }
        }
        r.right() - x
    }

    pub fn settings_keyboard(&mut self) {
        if self.form.seek.is_empty() {
            self.f_note("Click a command to change its shortcut. Everything can be done without a mouse: Tab moves between controls, the arrow keys move within lists, and Alt on its own shows a letter on everything that can be pressed. Ctrl and the arrow keys go to a file without selecting it, and Ctrl+Space adds it to what is selected. In the sidebar and in lists, Alt+Up and Alt+Down move a row.");
            self.f_gap(4.0);
        }
        for (title, _, list) in groups() {
            self.f_head(title);
            for &c in list {
                self.key_row(c);
            }
        }
        if !self.cfg.keys.is_empty() {
            self.f_head("All shortcuts");
            let n = crate::sys::fmt::plural(self.cfg.keys.len() as u64, "command has shortcuts of its own", "commands have shortcuts of their own");
            self.f_button("Back to the way they were", &n, "Reset all", crate::ui::Button::Plain, |app| {
                let old = std::mem::take(&mut app.cfg.keys);
                app.keys_changed();
                app.toast_with(glyph::KEYBOARD, "All shortcuts are back to the way they were.", "Undo", move |app| {
                    app.cfg.keys = old.clone();
                    app.keys_changed();
                });
            });
        }
    }

    fn key_row(&mut self, c: Cmd) {
        let own = self.cfg.keys.contains_key(c.id());
        let labels: Vec<String> = written(&self.cfg.keys, c).split_whitespace().filter_map(Key::parse).filter(|k| self.keys.find(*k) == Some(c)).map(|k| k.label()).collect();
        if self.f_skip(&[c.title(), c.words(), &labels.join(" ").to_lowercase(), "shortcut"]) {
            return;
        }
        let r = self.f_line(32.0);
        let id = self.on(move |app| app.record_key(c));
        self.on_menu(id, move |app| app.key_items(c));
        let b = r.inset(-10.0, -1.0);
        self.ui.hit(id, b);
        self.ui.wash(id, b, 7.0);
        self.ui.focus_ring(id, b, 7.0);
        if !self.ui.c.visible(b) {
            return;
        }
        let (c1, c2, c3, link) = (self.ui.t.text, self.ui.t.text2, self.ui.t.text3, self.ui.t.link);
        self.ui.c.icon(c.icon(), Rect::new(r.x, r.y, 20.0, r.h), 14.0, if own { link } else { c2 });
        let w = if labels.is_empty() {
            let g = self.ui.glow(id);
            let small = self.ui.f.small;
            self.ui.c.text("Add a shortcut", r, small, Align::Right, c3.a(g)).min(90.0)
        } else {
            self.caps(&labels, r, false)
        };
        self.ui.text(c.title(), Rect::new(r.x + 32.0, r.y, r.w - 44.0 - w, r.h), c1);
    }

    fn key_items(&self, c: Cmd) -> Vec<Item> {
        vec![
            Item::new("Change\u{2026}", glyph::KEYBOARD, move |app| app.record_key(c)),
            Item::new("Take the shortcut away", glyph::CLOSE, move |app| {
                assign(&mut app.cfg.keys, c, &[]);
                app.keys_changed();
            })
            .off(written(&self.cfg.keys, c).is_empty()),
            Item::new("Back to the way it was", glyph::UNDO, move |app| {
                reset(&mut app.cfg.keys, c);
                app.keys_changed();
            })
            .line()
            .off(!self.cfg.keys.contains_key(c.id())),
        ]
    }

    /// Asks for the keys that should run a command.
    pub fn record_key(&mut self, c: Cmd) {
        let keys = written(&self.cfg.keys, c).split_whitespace().filter_map(Key::parse).collect();
        self.recording = Some(Recorder { cmd: Some(c), keys, full: false });
        let d = Dialog::new(c.title().trim_end_matches('\u{2026}'), c.icon(), |app| app.draw_recorder())
            .wide(420.0)
            .ok("Save", move |app| {
                if let Some(r) = app.recording.take() {
                    assign(&mut app.cfg.keys, c, &r.keys);
                    app.keys_changed();
                }
            })
            .other("Use the default", move |app| {
                app.recording = None;
                reset(&mut app.cfg.keys, c);
                app.keys_changed();
            })
            .dismissed(|app| app.recording = None);
        self.open_dialog(d);
    }

    pub fn draw_recorder(&mut self) {
        let Some(r) = &self.recording else { return };
        let (cmd, keys, full) = (r.cmd, r.keys.clone(), r.full);
        self.f_note("Press the keys you want for this.");
        self.f_gap(10.0);
        let area = self.form.take(56.0);
        let (fill, edge, c3) = (self.ui.t.field, self.ui.t.link, self.ui.t.text3);
        self.ui.c.round(area, 9.0, fill);
        self.ui.c.stroke(area, 9.0, edge);
        if keys.is_empty() {
            let f = self.ui.f.body;
            self.ui.c.text("No shortcut", area, f, Align::Center, c3);
        }
        let mut x = area.x + 12.0;
        for (i, k) in keys.iter().enumerate() {
            let label = k.label();
            let f = self.ui.f.body;
            let w = self.ui.c.measure(&label, f) + 42.0;
            let b = Rect::new(x, area.cy() - 15.0, w.min(area.right() - x - 8.0), 30.0);
            let (fill, ink) = (self.ui.t.select, self.ui.t.text);
            self.ui.c.round(b, 7.0, fill);
            self.ui.c.text(&label, Rect::new(b.x + 11.0, b.y, b.w - 36.0, b.h), f, Align::Left, ink);
            let id = self.on(move |app| {
                if let Some(r) = app.recording.as_mut().filter(|r| i < r.keys.len()) {
                    r.keys.remove(i);
                    r.full = false;
                }
                // Enter saves again.
                app.ui.focus = Wid::DialogOk;
            });
            let q = Rect::new(b.right() - 26.0, b.cy() - 10.0, 20.0, 20.0);
            self.ui.icon_button(id, q, glyph::CLOSE, 8.0, "Take this one away", true, false);
            self.ui.focus_ring(id, q, 7.0);
            x = b.right() + 8.0;
        }
        self.f_gap(10.0);
        let used = keys.iter().filter(|_| cmd.is_some());
        let taken: Vec<String> = used.filter_map(|k| self.keys.find(*k).filter(|&o| Some(o) != cmd).map(|o| format!("{} is \u{201c}{}\u{201d} right now. Saving takes it away from there.", k.label(), o.title()))).collect();
        let (small, warn) = (self.ui.f.small, self.ui.t.warn);
        let r = self.form.take(40.0);
        let (text, ink): (String, Color) = if cmd.is_none() {
            ("Windows wants two of Ctrl, Alt and Shift with them. Without any keys, none are set.".into(), c3)
        } else if full {
            ("Three are as many as there can be. Take one away to use other keys.".into(), warn)
        } else if taken.is_empty() {
            ("More than one is fine. Enter saves, Esc goes back.".into(), c3)
        } else {
            (taken.join(" "), warn)
        };
        self.ui.para(&text, r, small, 17.0, 2, Align::Left, ink);
    }

    /// A key while a shortcut is being changed. Returns whether it was taken.
    pub fn record(&mut self, k: Key) -> bool {
        let Some(r) = &mut self.recording else { return false };
        let plain = !k.ctrl && !k.alt && !k.shift;
        // These still have to work the dialog.
        if plain && matches!(k.code, 0x0d | 0x1b) || matches!(k.code, 0x09) && !k.ctrl && !k.alt || matches!(self.ui.focus, Wid::Act(_)) && plain && k.code == 0x20 {
            return false;
        }
        if Key::parse(&k.text()) != Some(k) {
            return true;
        }
        if r.cmd.is_none() {
            if super::desktop::works_anywhere(k) {
                r.keys = vec![k];
            }
            return true;
        }
        if !r.keys.contains(&k) {
            r.full = r.keys.len() >= MOST;
            if !r.full {
                r.keys.push(k);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_cover_every_command_once() {
        let all: Vec<Cmd> = groups().into_iter().flat_map(|g| g.2.iter().copied()).collect();
        assert_eq!(all, Cmd::ALL);
        assert!(groups().iter().all(|g| g.2.len() > 4));
    }

    #[test]
    fn shortcuts_are_changed_with_keys_alone() {
        let mut s = super::super::stage::Stage::new("record-keys", &["a"]);
        // Taking the only one away and saving that.
        s.0.record_key(Cmd::NewTab);
        s.dialog("New tab");
        let had = s.0.recording.as_ref().unwrap().keys.len();
        for _ in 0..had {
            while !matches!(s.0.ui.focus, Wid::Act(_)) {
                s.keys("Tab");
            }
            s.keys("Space");
        }
        assert!(s.0.recording.as_ref().unwrap().keys.is_empty());
        s.keys("Enter");
        assert!(s.0.dialogs.is_empty() && s.0.keys.label(Cmd::NewTab).is_empty());
        assert_eq!(s.0.cfg.keys.get("NewTab").map(String::as_str), Some(""));
        // A fourth one isn't taken, and none of the others goes.
        s.0.record_key(Cmd::NewTab);
        s.frame();
        s.keys("Ctrl+1 Ctrl+2 Ctrl+3 Ctrl+4");
        let r = s.0.recording.as_ref().unwrap();
        assert_eq!((r.keys.iter().map(|k| k.text()).collect::<Vec<_>>().join(" "), r.full), ("Ctrl+1 Ctrl+2 Ctrl+3".into(), true));
        // The same with the mouse: Enter saves, although the button that was clicked is gone.
        let id = Wid::Act(s.0.form.base + 2);
        let b = s.0.ui.rect_of(id).unwrap();
        s.0.mouse_down(super::super::input::Mouse::Left, b.cx(), b.cy(), 1, Default::default());
        s.0.mouse_up(super::super::input::Mouse::Left, b.cx(), b.cy(), Default::default());
        s.frame();
        s.keys("Enter");
        assert!(s.0.dialogs.is_empty());
        assert_eq!(s.0.keys.find(Key::parse("Ctrl+2").unwrap()), Some(Cmd::NewTab));
        assert_ne!(s.0.keys.find(Key::parse("Ctrl+3").unwrap()), Some(Cmd::NewTab));
    }

    #[test]
    fn the_usual_shortcuts_come_back() {
        let k = |s: &str| Key::parse(s).unwrap();
        let mut custom = BTreeMap::new();
        assign(&mut custom, Cmd::Hash, &[k("Ctrl+T"), k("Ctrl+Alt+H")]);
        assert_eq!(Keymap::new(&custom).label(Cmd::NewTab), "");
        reset(&mut custom, Cmd::NewTab);
        let m = Keymap::new(&custom);
        assert_eq!((m.find(k("Ctrl+T")), m.find(k("Ctrl+Alt+H"))), (Some(Cmd::NewTab), Some(Cmd::Hash)));
        reset(&mut custom, Cmd::Hash);
        assert!(custom.is_empty(), "{custom:?}");
    }

    #[test]
    fn a_shortcut_moves_to_its_new_command() {
        let k = |s: &str| Key::parse(s).unwrap();
        let mut custom = BTreeMap::new();
        assign(&mut custom, Cmd::Hash, &[k("Ctrl+T"), k("Ctrl+Alt+H")]);
        let m = Keymap::new(&custom);
        assert_eq!((m.find(k("Ctrl+T")), m.find(k("Ctrl+Alt+H"))), (Some(Cmd::Hash), Some(Cmd::Hash)));
        assert_eq!(m.label(Cmd::NewTab), "");
        // Giving it back leaves nothing behind.
        assign(&mut custom, Cmd::NewTab, &[k("Ctrl+T")]);
        assign(&mut custom, Cmd::Hash, &[]);
        assert!(custom.is_empty(), "{custom:?}");
        assert_eq!(Keymap::new(&custom).find(k("Ctrl+T")), Some(Cmd::NewTab));
        // Others keep the shortcuts they have left.
        assign(&mut custom, Cmd::Hash, &[k("Backspace")]);
        assert_eq!(Keymap::new(&custom).label(Cmd::Back), "Alt+Left");
    }
}
