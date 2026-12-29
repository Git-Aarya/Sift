//! The settings page about Windows itself: the ways to get here from anywhere, starting along
//! with Windows, and installing and removing the program.

use std::path::Path;

use gfx::hash_of;
use integrate::winkey::Guard;
use integrate::{State, Way};
use windows::Win32::Foundation::HANDLE;

use super::dialog::Dialog;
use super::keys::Recorder;
use super::place::Place;
use super::{Act, App};
use crate::cmd::Key;
use crate::config::Config;
use crate::helper::{Ask, Role, Tell, Wish};
use crate::sys::drives::Known;
use crate::ui::{glyph, Button};

/// What Windows knows about Sift, as far as this window knows.
#[derive(Default)]
pub struct Desktop {
    state: Option<State>,
    /// The state was read since someone last came back to this window.
    pub fresh: bool,
    busy: bool,
    /// Settings go as well when the program is removed.
    wipe: bool,
    /// Keeps Win+E here, if Sift has it.
    guard: Option<Guard>,
}

impl Desktop {
    /// Is set when it is time to look after Win+E.
    pub fn event(&self) -> Option<HANDLE> {
        self.guard.as_ref().map(Guard::event)
    }
    pub fn check_watches(&self) {
        self.guard.iter().for_each(Guard::look);
    }
}

/// Keys the way Windows keeps them in a shortcut file, and back.
fn from_windows(v: u16) -> Option<Key> {
    let m = v >> 8;
    (v & 0xff != 0).then_some(Key { code: v & 0xff, shift: m & 1 != 0, ctrl: m & 2 != 0, alt: m & 4 != 0 })
}
fn to_windows(k: Key) -> u16 {
    // Arrows and the keys around them have doubles on the number pad and are marked for that.
    let extended = matches!(k.code, 0x21..=0x28 | 0x2d | 0x2e);
    let m = k.shift as u16 | (k.ctrl as u16) << 1 | (k.alt as u16) << 2 | (extended as u16) << 3;
    k.code & 0xff | m << 8
}

/// Whether Windows takes these keys for a shortcut that works everywhere.
pub fn works_anywhere(k: Key) -> bool {
    let held = k.ctrl as u8 + k.shift as u8 + k.alt as u8;
    held >= 2 || held == 1 && matches!(k.code, 0x70..=0x87)
}

/// Whether Win+E goes to File Explorer after Windows starts, until Sift is opened.
fn waits_in_vain(s: &State) -> bool {
    s.win_e && s.direct && !s.startup
}

fn same_file(a: &Path, b: &Path) -> bool {
    a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
}

/// The picture Windows has for a folder.
fn icon_of(k: Option<Known>) -> i32 {
    match k {
        Some(Known::Desktop) => -183,
        Some(Known::Documents) => -112,
        Some(Known::Downloads) => -184,
        Some(Known::Pictures) => -113,
        Some(Known::Music) => -108,
        Some(Known::Videos) => -189,
        Some(Known::Home) => -123,
        None => -3,
    }
}

impl App {
    /// Keeps the menu of the button in the taskbar in step with the pinned folders.
    pub fn tell_taskbar(&mut self) {
        let list: Vec<(String, String, i32)> = self
            .cfg
            .pins
            .iter()
            .map(|p| {
                let place = Place::at(p.path.clone());
                let title = if p.name.is_empty() { self.names().title(&place) } else { p.name.clone() };
                (title, place.to_text(), icon_of(self.world.known.iter().find(|k| k.1 == p.path).map(|k| k.0)))
            })
            .collect();
        // Another copy of the program has a button of its own.
        let key = hash_of(&(std::env::current_exe().ok(), &list));
        if self.headless || self.cfg.pins_told == key || Config::home().is_some() {
            return;
        }
        self.cfg.pins_told = key;
        self.changed();
        self.ask(Role::Shell, Ask::Taskbar(list), |_, _, _| false);
    }

    /// Sees to it that Win+E stays with Sift, if it was given to Sift.
    pub fn guard_keys(&mut self) {
        if self.headless || Config::home().is_some() || self.desktop.guard.is_some() {
            return;
        }
        self.work.maybe(Guard::new, |app, g| app.desktop.guard = Some(g));
    }

    /// Asks Windows something, or tells it. What it says back is what the page shows.
    fn windows_side(&mut self, wish: Wish, then: impl FnOnce(&mut App) + 'static) {
        (self.desktop.busy, self.desktop.fresh) = (true, true);
        let was_there = self.desktop.state.as_ref().is_none_or(|s| s.installed.is_some());
        let removing = matches!(wish, Wish::Remove { .. });
        let mut then = Some(then);
        self.ask(Role::Shell, Ask::Windows(wish), move |app, tell, _| {
            app.desktop.busy = false;
            match tell {
                Tell::Windows { state, wrong } => {
                    let new = state.installed.is_some() && !was_there && !removing;
                    if state.win_e {
                        app.guard_keys();
                    } else {
                        app.desktop.guard = None;
                    }
                    app.desktop.state = Some(state);
                    match wrong {
                        Some(e) => app.warn(e),
                        None => {
                            if new {
                                app.toast(glyph::CHECK, "Sift is installed. You find it in the Start menu.");
                            }
                            if let Some(f) = then.take() {
                                f(app);
                            }
                        }
                    }
                }
                _ => app.warn("Windows didn\u{2019}t answer. Please try again."),
            }
            false
        });
    }

    fn windows_switch(&mut self, label: &str, note: &str, get: fn(&mut State) -> &mut bool, way: Way) {
        let mut s = self.desktop.state.clone().unwrap_or_default();
        let on = *get(&mut s);
        self.f_switch(label, note, on, move |app| {
            if app.desktop.busy {
                return;
            }
            // Shown at once. What Windows says in a moment has the last word.
            if let Some(s) = &mut app.desktop.state {
                *get(s) = !on;
            }
            app.windows_side(Wish::Turn(way, !on), move |app| {
                if way == Way::WinE && app.desktop.state.as_ref().is_some_and(waits_in_vain) {
                    app.windows_side(Wish::Turn(Way::Startup, true), |app| app.toast(glyph::CHECK, "Sift now starts with Windows as well, so File Explorer can\u{2019}t take Win + E back"));
                }
            });
        });
    }

    pub fn settings_windows(&mut self) {
        if !self.desktop.fresh && !self.desktop.busy {
            self.windows_side(Wish::Look, |_| {});
        }
        let known = self.desktop.state.is_some();
        let s = self.desktop.state.clone().unwrap_or_default();
        let here = std::env::current_exe().unwrap_or_default();
        let seeking = !self.form.seek.is_empty();

        self.f_head("Get here from anywhere");
        if known && s.installed.is_none() && !seeking {
            self.f_note("Turning one of these on installs Sift first, so it keeps working when the file you started is moved or deleted. It is only for you and needs no administrator.");
        }
        self.windows_switch("Win + E opens Sift", "In place of File Explorer. Turn it off and File Explorer is back.", |s| &mut s.win_e, Way::WinE);
        if waits_in_vain(&s) && !seeking {
            self.f_note("On this version of Windows, File Explorer takes Win + E back each time Windows starts. Turn on \u{201c}Start with Windows\u{201d} as well, and Sift has it from the start.");
        }
        self.windows_switch("Folders open in Sift", "On the desktop, and when another program shows a folder", |s| &mut s.folders, Way::Folders);
        self.windows_switch("\u{201c}Open in Sift\u{201d} in the right-click menu", "For folders and drives. Windows 11 keeps it under \u{201c}Show more options\u{201d}.", |s| &mut s.menu, Way::Menu);
        let keys = from_windows(s.hotkey).map(|k| k.label());
        let note = match &keys {
            Some(k) => format!("{k} works in every program"),
            None => "Works in every program".into(),
        };
        self.f_button("Keys that open Sift", &note, if keys.is_some() { "Change\u{2026}" } else { "Choose\u{2026}" }, Button::Plain, |app| app.record_anywhere());

        self.f_head("Starting");
        self.windows_switch("Start with Windows", "Sift waits unseen and opens at once when you need it.", |s| &mut s.startup, Way::Startup);
        self.flag("Stay ready after the last window is closed", "Opens faster and keeps a few MB of memory. Ctrl+Q quits for real.", |c| &mut c.background, |_| {});

        self.f_head("This PC");
        match s.installed.clone() {
            Some(p) => {
                self.windows_switch("In the Start menu", "", |s| &mut s.start_menu, Way::StartMenu);
                self.windows_switch("On the desktop", "", |s| &mut s.desktop, Way::Desktop);
                if !same_file(&p, &here) {
                    let note = format!("This window runs version {} from {}", env!("CARGO_PKG_VERSION"), here.display());
                    self.f_button("Put this version in place of the installed one", &note, "Replace", Button::Plain, |app| {
                        app.windows_side(Wish::Install, |app| app.toast(glyph::CHECK, "This version is the installed one now."));
                    });
                }
                self.f_fact("Installed in", &p.parent().unwrap_or(&p).to_string_lossy(), None);
                self.f_button("Remove Sift", "Puts everything on this page back to how it was", "Remove\u{2026}", Button::Danger, |app| app.ask_to_remove());
            }
            None => {
                self.f_button("Install Sift", "Adds it to the Start menu and to the list of apps in Windows. It is only for you and needs no administrator.", "Install", Button::Main, |app| {
                    if !app.desktop.busy {
                        app.windows_side(Wish::Install, |_| {});
                    }
                });
            }
        }
    }

    /// Asks for the keys that open Sift wherever someone is.
    fn record_anywhere(&mut self) {
        let keys = self.desktop.state.as_ref().and_then(|s| from_windows(s.hotkey)).into_iter().collect();
        self.recording = Some(Recorder { cmd: None, keys, full: false });
        let d = Dialog::new("Keys that open Sift", glyph::KEYBOARD, |app| app.draw_recorder())
            .wide(420.0)
            .ok("Save", |app| {
                let keys = app.recording.take().and_then(|r| r.keys.first().copied()).map_or(0, to_windows);
                app.windows_side(Wish::Keys(keys), |_| {});
            })
            .dismissed(|app| app.recording = None);
        self.open_dialog(d);
    }

    /// Asks whether Sift should go, and what else should.
    pub fn ask_to_remove(&mut self) {
        self.desktop.wipe = false;
        let d = Dialog::new("Remove Sift from this PC?", glyph::DELETE, |app| {
            app.f_note("Win+E, folders and the menus go back to how they were, and the program is deleted. Your files stay as they are.");
            app.f_gap(6.0);
            let on = app.desktop.wipe;
            app.f_check("Delete settings, sign-ins and the search list too", on, |app| app.desktop.wipe = !app.desktop.wipe);
        })
        .danger()
        .ok("Remove", |app| app.remove_sift());
        self.open_dialog(d);
    }

    fn remove_sift(&mut self) {
        if !self.jobs.is_empty() {
            return self.warn("Something is still being copied or converted. Please wait for it or stop it first.");
        }
        let wipe = self.desktop.wipe;
        self.toast(glyph::DELETE, "Removing Sift\u{2026}");
        let accounts = if wipe { self.cfg.accounts.clone() } else { Vec::new() };
        let headless = self.headless;
        self.work.slow(move |tx| {
            // Other windows would write the settings again, and keep the program's file in use.
            let alone = headless || crate::win::close_others();
            if alone {
                let cancel = connect::Cancel::new();
                for a in accounts.iter().filter(|a| a.host != "git" && a.service != connect::Service::Rclone) {
                    // Without a connection the service keeps the sign-in, but nobody has it any more.
                    let _ = connect::sign_out(a, &super::remote::secrets(), &cancel);
                }
            }
            tx.send(move |app| {
                if !alone {
                    return app.warn("Another window of Sift is still busy. Please close it first.");
                }
                app.index.open.shut();
                app.rest_role(Role::Quiet);
                app.windows_side(Wish::Remove { settings: wipe }, move |app| {
                    app.gone = wipe;
                    app.acts.push(Act::Quit);
                });
            });
        });
    }

    /// Puts settings to use that were changed somewhere else.
    pub(super) fn take_settings(&mut self, new: Config) {
        // Where people went and what they opened changes all the time and redraws nothing.
        let old = std::mem::replace(&mut self.cfg, new);
        for a in &old.accounts {
            if !self.cfg.accounts.contains(a) {
                self.clouds.remove(&a.id);
                self.account_changed(&a.id);
            }
        }
        if old.tidy != self.cfg.tidy {
            self.keeper.again(self.ui.now);
        }
        let n = &mut self.cfg;
        let same = Config { visits: n.visits.clone(), launches: n.launches.clone(), recent: n.recent.clone(), sent: n.sent.clone(), ..old.clone() } == *n;
        self.side.stale = true;
        if (&old.shelf, old.show_shelf) != (&self.cfg.shelf, self.cfg.show_shelf) {
            self.look_at_shelf();
        }
        if !same {
            self.keys = crate::cmd::Keymap::new(&self.cfg.keys);
            self.restyle();
            self.views_changed();
            if (old.show_hidden, old.show_system) != (self.cfg.show_hidden, self.cfg.show_system) {
                self.reload_all();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::stage::Stage;
    use super::super::{lock, Store};
    use super::*;

    #[test]
    fn another_window_disconnects() {
        let mut s = Stage::new("disconnect-elsewhere", &[]);
        let before = s.0.cfg.clone();
        s.0.cfg.accounts.push(connect::rclone::account(&connect::rclone::Remote { name: "test".into(), kind: "drive".into() }));
        let id = s.0.cfg.accounts[0].id.clone();
        s.0.clouds.insert(id.clone(), connect::github::public("test"));
        s.0.remember(format!("{id}|"), vec![], Default::default());
        s.0.take_settings(before);
        assert!(!s.0.clouds.contains_key(&id) && s.0.seen.is_empty());
    }

    #[test]
    fn settings_of_two_windows() {
        let (mut a, mut b) = (Stage::new("window-one", &["x"]), Stage::new("window-two", &["x"]));
        let file = b.1.join("home").join("settings.json");
        for s in [&mut a, &mut b] {
            s.0.use_store(Store::open(file.clone()).0, None);
        }
        b.0.cfg.notes.insert("k".into(), "v".into());
        b.0.cfg.show_hidden = true;
        let sent = b.0.cfg.clone();
        let done = lock(&b.0.store).save(&sent, 1, 0);
        // Something else is changed while that is on its way to the disk.
        b.0.cfg.zoom = 1.25;
        b.0.saved(1, done, Some(sent));
        assert!(b.0.acts.contains(&Act::Saved) && b.0.cfg.zoom == 1.25);
        a.0.cfg.accent = "#ff0000".into();
        a.0.read_settings();
        a.settle();
        assert_eq!((a.0.cfg.notes.len(), a.0.cfg.show_hidden, a.0.cfg.zoom, &*a.0.cfg.accent), (1, true, 1.0, "#ff0000"));
        let done = lock(&a.0.store).save(&a.0.cfg, 2, 1);
        a.0.saved(2, done, None);
        let sent = b.0.cfg.clone();
        let done = lock(&b.0.store).save(&sent, 2, 1);
        b.0.cfg.notes.insert("later".into(), "w".into());
        b.0.saved(2, done, Some(sent));
        assert_eq!((b.0.cfg.notes.len(), b.0.cfg.zoom, &*b.0.cfg.accent), (2, 1.25, "#ff0000"));
        // What came back with a save counts as heard, also when somebody else is next.
        a.0.cfg.zoom = 1.5;
        let done = lock(&a.0.store).save(&a.0.cfg, 3, 2);
        a.0.saved(3, done, None);
        b.0.cfg.show_system = true;
        let sent = b.0.cfg.clone();
        let done = lock(&b.0.store).save(&sent, 3, 2);
        b.0.saved(3, done, Some(sent));
        assert_eq!(b.0.cfg.zoom, 1.5);
        a.0.cfg.zoom = 2.0;
        let done = lock(&a.0.store).save(&a.0.cfg, 4, 3);
        a.0.saved(4, done, None);
        b.0.saves = 3;
        b.0.read_settings();
        b.settle();
        assert_eq!((b.0.cfg.zoom, a.0.cfg.show_system), (2.0, true));
        // What can't be written is said once and tried again.
        for _ in 0..2 {
            b.0.saved(3, Err(std::io::Error::from_raw_os_error(5)), None);
        }
        assert_eq!(b.0.toasts.iter().filter(|t| t.text().starts_with("Your settings can")).count(), 1);
        assert!(b.0.save_at.is_some());
    }

    #[test]
    fn keys_go_to_windows_and_back() {
        for t in ["Ctrl+Alt+E", "Ctrl+Shift+Home", "Shift+F9", "Ctrl+Alt+Shift+7"] {
            let k = Key::parse(t).unwrap();
            assert!(works_anywhere(k), "{t}");
            assert_eq!(from_windows(to_windows(k)), Some(k), "{t}");
        }
        // As the shortcut's own window in Windows has it: Ctrl is 2, Alt is 4.
        assert_eq!(to_windows(Key::parse("Ctrl+Alt+E").unwrap()), 0x0645);
        assert_eq!(from_windows(0), None);
        for t in ["Ctrl+E", "F5", "Alt+Left"] {
            assert!(!works_anywhere(Key::parse(t).unwrap()), "{t}");
        }
    }
}
